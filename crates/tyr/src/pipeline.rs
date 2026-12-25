//! What happens between "these bytes arrived at this time" and "these commands go to the robots".
//!
//! All three drivers run this code: live, replay and the in-process simulator. They differ only
//! in where packets and time come from and where commands go. So nothing in here reads a clock, a
//! socket or shared state, and the same calls give the same results.
//!
//! **Perception**, on one thread: [`perception_packet`] for each packet, then
//! [`perception_step`], which fills a [`World`]. The driver publishes that and then calls
//! [`perception_record`].
//!
//! **A team**, on a thread each: [`team_step`] makes the commands, the driver sends
//! `out.arbitrated.commands` (through [`check_at_link`](crate::safety::check_at_link)) and then
//! calls [`team_record`].
//!
//! Recording comes last in both, so that it delays nobody. Call it for every step, also when
//! there is no recording: it looks after the descriptions of debug call sites. [`crate::streams`]
//! lists what it writes.
//!
//! A panic in a module comes back as a [`Panic`]. The module has fresh state by then, as
//! [`guard`] asks. What is left for the driver is to count it with
//! [`SharedLatch::tick_panicked`](crate::safety::SharedLatch::tick_panicked). The debug buffer
//! is kept: the sink hands it back whole, and what a tick logged before it panicked is what one
//! wants to read.

use base::Record;
use base::field::Division;
use base::ids::{Module, TeamColor};
use base::msg::raw::{CameraFrame, Geometry, Referee};
use base::msg::shell::{Arbitrated, Operator};
use base::msg::{CommandOwner, Commands, Feedback, Manual, TickInfo, WorldFrame};
use base::time::{Duration, Timestamp};
use jobs::Jobs;
use record::buffer::Buffer;
use record::log;
use record::reader::Message;
use record::recorder::Producer;
use record::sink::{Context, install};
use record::store::TickRecord;

use crate::modules::{self, Modules, PerceptionDebug, Roles, VisionInput};
#[cfg(feature = "hot-reload")]
use crate::reload::Code;
use crate::safety::{AiTick, Sources, arbitrate};
use crate::shell_cfg::Cfg;
use crate::streams::{PERCEPTION_DEBUG, SNAPSHOT_PERIOD, Source, TEAM_DEBUG};
use guard::{self, Panic};

/// The most camera frames one step takes. A step usually has one; this is 100 ms of eight cameras
/// at 80 Hz, after which the oldest say nothing that matters.
pub const MAX_FRAMES: usize = 64;
/// The same for the game controller, which sends about 40 packets a second.
pub const MAX_REFEREE: usize = 16;

/// Perception runs with no packet after this long without one. Silence is news too: the referee module
/// must notice that nothing comes.
pub const SILENCE: Duration = Duration::from_millis(20);

/// A robot that has not reported for this long is left out of the feedback, so that an old ball
/// contact does not linger. A simulator answers every command, and a real robot reports every
/// 10 ms.
pub const FEEDBACK_AGE: Duration = Duration::from_millis(300);

/// Counts the ticks of one module.
#[derive(Default)]
struct Ticks {
    next: u64,
    last: Option<Timestamp>,
}

impl Ticks {
    /// The step of the first tick is zero.
    fn advance(&mut self, now: Timestamp) -> TickInfo {
        let dt = self.last.map_or(Duration::ZERO, |last| now - last);
        let tick = TickInfo { index: self.next, time: now, dt };
        self.next = self.next.saturating_add(1);
        self.last = Some(now);
        tick
    }

    /// Makes the next tick the recorded one, also when the one before it was not recorded.
    fn resume(&mut self, tick: &TickRecord) {
        self.next = tick.index;
        self.last = Some(tick.time - tick.dt);
    }
}

/// When the next snapshot goes into the recording.
#[derive(Default)]
struct Snapshots {
    newest: Option<Timestamp>,
}

impl Snapshots {
    /// Whether one is due after a tick at `now`. The start of a run needs none.
    fn due(&mut self, now: Timestamp) -> bool {
        now - *self.newest.get_or_insert(now) >= SNAPSHOT_PERIOD
    }
}

/// What the shell remembers from one step of perception to the next, beside the states of the modules
/// and what is in the tick records.
#[derive(Record, Clone, Copy, Debug, Default, PartialEq)]
#[repr(C)]
pub struct PerceptionMemory {
    /// Whether the state of vision, and of the referee, is a new one that has not ticked yet: after a
    /// panic in the last step. The good geometry or packet is among the inputs of the next step then.
    pub fresh: [bool; 2],
    /// The `id` of the newest world, 0 before the first.
    pub world: u64,
    /// The newest geometry that vision got through without a panic, and the newest packet of the referee.
    pub good_geometry: Option<Geometry>,
    pub good_packet: Option<Referee>,
    /// See [`World`].
    pub packet_arrival: Option<Timestamp>,
    pub frame_arrival: Option<Timestamp>,
}

/// The same for the ticks of a team.
#[derive(Record, Clone, Copy, Debug, PartialEq)]
#[repr(C)]
pub struct TeamMemory {
    /// The AI has to be reset before it ticks.
    pub fresh: bool,
    /// Whether the AI was switched on in the last tick.
    pub run: bool,
    /// Whether the AI sees the world turned.
    pub mirror: bool,
    /// The newest tick of the AI that did not panic.
    pub good: Option<GoodTick>,
}

/// The commands of the AI and the manual input it had, both in the world frame.
#[derive(Record, Clone, Copy, Debug, PartialEq)]
#[repr(C)]
pub struct GoodTick {
    pub commands: Commands,
    pub manual: Manual,
}

/// A world frame with what the shell knows about it.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct World {
    /// Its `id` counts from 1, so 0 means that there was no frame yet.
    pub frame: WorldFrame,
    /// Arrival of the newest packet behind the frame.
    pub packet_arrival: Option<Timestamp>,
    /// Arrival of the newest camera frame that vision has seen. `None` before the first.
    pub frame_arrival: Option<Timestamp>,
    /// For the driver to set when it publishes the frame.
    pub published: Option<Timestamp>,
}

impl World {
    /// `None` for one that no step has filled.
    pub fn seen(&self) -> Option<&Self> {
        (self.frame.id != 0).then_some(self)
    }
}

/// Packets that did not make it to a module. Counted since the start.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PacketCounts {
    /// Packets with a part that does not decode or makes no sense, by [`Source`].
    pub undecodable: [u64; 2],
    /// The oldest of more than [`MAX_FRAMES`] or [`MAX_REFEREE`] in one step, by [`Source`].
    pub overflow: [u64; 2],
}

pub struct Perception {
    vision: modules::Vision,
    referee: modules::Referee,
    // The inputs of the next step.
    frames: Vec<CameraFrame>,
    geometry: Option<Geometry>,
    packets: Vec<Referee>,
    memory: PerceptionMemory,
    /// Where the modules write, so that a panic cannot leave half a frame in the caller's world.
    frame: WorldFrame,
    /// Of the last step. The driver may set the filters and read the items before it records.
    pub debug: PerceptionDebug,
    pub counts: PacketCounts,
    ticks: Ticks,
    snapshots: Snapshots,
    next_input: u64,
    /// The number of the first input of the next step.
    first_input: u64,
    /// Of the last step.
    record: TickRecord,
}

impl Perception {
    /// `rec` is where the steps will be recorded, if there is a recording already.
    pub fn new(rec: Option<&Producer>, modules: Modules) -> Self {
        let buffer = || debug_buffer(PERCEPTION_DEBUG, rec);
        Self {
            vision: modules::Vision::new(modules),
            referee: modules::Referee::new(modules),
            frames: Vec::with_capacity(MAX_FRAMES),
            geometry: None,
            packets: Vec::with_capacity(MAX_REFEREE),
            memory: PerceptionMemory::default(),
            frame: WorldFrame::default(),
            debug: PerceptionDebug { vision: buffer(), referee: buffer() },
            counts: PacketCounts::default(),
            ticks: Ticks::default(),
            snapshots: Snapshots::default(),
            next_input: 0,
            first_input: 0,
            record: TickRecord::default(),
        }
    }

    /// Makes the next step the recorded one, which matters only after a gap.
    pub(crate) fn resume(&mut self, tick: &TickRecord) {
        self.ticks.resume(tick);
        if let Some(world) = tick.world {
            self.memory.world = world.saturating_sub(1);
        }
    }

    /// Whether vision and the referee panicked in the last step.
    pub(crate) fn panicked(&self) -> [bool; 2] {
        self.memory.fresh
    }

    /// Goes on after a snapshot: with `memory` and with the states among the messages of vision and the
    /// referee. Returns which of the two have what they had then. One that has another type of state now
    /// starts afresh, but like after a panic it does not forget the field, the cameras and the game.
    pub(crate) fn restore<'r>(
        &mut self,
        memory: &PerceptionMemory,
        [mut vision, mut referee]: [impl Iterator<Item = Message<'r>>; 2],
    ) -> [bool; 2] {
        let [no_vision, no_referee] = memory.fresh;
        let restored = [
            no_vision || vision.any(|message| self.vision.restore(&message)),
            no_referee || referee.any(|message| self.referee.restore(&message)),
        ];
        self.memory =
            PerceptionMemory { fresh: [no_vision || !restored[0], no_referee || !restored[1]], ..*memory };
        if self.memory.fresh[0] {
            self.geometry = memory.good_geometry;
        }
        if self.memory.fresh[1] {
            self.packets.extend(memory.good_packet);
        }
        restored
    }

    /// Records what it remembers after the step `key`, which was at `time`.
    pub(crate) fn snapshot(&mut self, key: u64, time: Timestamp, rec: &mut Producer) {
        let (memory, shell) = (&self.memory, Module::Shell as u8);
        // The last part comes last, so that a snapshot that has it is complete.
        let whole = (memory.fresh[0] || self.vision.save(rec, key, time))
            && (memory.fresh[1] || self.referee.save(rec, key, time))
            && rec.state(shell, None, key, time, PerceptionMemory::DESC, |out| memory.write(out));
        if whole {
            self.snapshots.newest = Some(time);
        }
    }
}

fn debug_buffer(bytes: usize, rec: Option<&Producer>) -> Buffer {
    let mut buffer = Buffer::new(bytes);
    buffer.session = rec.map_or(0, Producer::session);
    buffer
}

/// Takes in one packet for the next step.
///
/// One that does not decode is counted and goes no further. For the referee module that is the
/// same as silence, which halts the robots after a while.
pub fn perception_packet(
    p: &mut Perception,
    source: Source,
    arrival: Timestamp,
    bytes: &[u8],
    rec: Option<&mut Producer>,
) {
    if let Some(rec) = rec {
        rec.input(source as u8, p.next_input, arrival, bytes);
    }
    p.next_input += 1;
    let decoded = match source {
        Source::Vision => take_vision(p, arrival, bytes),
        Source::Referee => take_referee(p, arrival, bytes),
    };
    match decoded {
        Ok(()) => p.memory.packet_arrival = p.memory.packet_arrival.max(Some(arrival)),
        Err(_) => p.counts.undecodable[source as usize] += 1,
    }
}

/// Keeps the detections of a packet whose geometry is unusable, and the other way round.
fn take_vision(p: &mut Perception, arrival: Timestamp, bytes: &[u8]) -> Result<(), proto::Error> {
    let packet = proto::vision::decode(bytes)?;
    let mut result = Ok(());
    if let Some(geometry) = &packet.geometry {
        // Halfway between the two. It matters only for what the packet leaves out.
        let large = geometry.field.field_length > 10_500;
        match io::convert::geometry(geometry, if large { Division::A } else { Division::B }) {
            Ok(geometry) => p.geometry = Some(geometry),
            Err(error) => result = Err(error),
        }
    }
    if let Some(detection) = &packet.detection {
        let frame = io::convert::camera_frame(detection, arrival)?;
        p.counts.overflow[Source::Vision as usize] +=
            u64::from(push_newest(&mut p.frames, MAX_FRAMES, frame));
    }
    result
}

fn take_referee(p: &mut Perception, arrival: Timestamp, bytes: &[u8]) -> Result<(), proto::Error> {
    let packet = io::convert::referee(&proto::referee::decode(bytes)?, arrival)?;
    p.counts.overflow[Source::Referee as usize] +=
        u64::from(push_newest(&mut p.packets, MAX_REFEREE, packet));
    Ok(())
}

/// Adds to a batch of at most `limit`. Returns whether the oldest had to go.
///
/// The capacity of a `Vec` is no limit: it can be more than was asked for, and replay has to drop
/// the same packets.
fn push_newest<T>(batch: &mut Vec<T>, limit: usize, item: T) -> bool {
    let full = batch.len() >= limit;
    if full {
        batch.remove(0);
    }
    batch.push(item);
    full
}

/// Runs vision and referee on the packets since the last step, of which there may be none.
///
/// `now` is the time the modules see, and `start` is when the step began on the stack's clock;
/// they are the same without a real clock.
///
/// A panic of one module costs the other nothing: that one keeps its state and what it made of its
/// packets, which the next step shows. But no world comes out of this step, since half of it would
/// be old and claim to be new: `world` is what it was. So when a module panics in every step, the
/// robots halt because the world gets old. When both panic, the error is vision's, and the debug
/// items of each have its own.
pub fn perception_step(
    p: &mut Perception,
    start: Timestamp,
    now: Timestamp,
    cfg: &Cfg,
    config_version: u64,
    world: &mut World,
) -> Result<(), Panic> {
    let tick = p.ticks.advance(now);
    p.debug.vision.clear();
    p.debug.referee.clear();
    p.frame = WorldFrame::default();

    let ctx = context(Module::Vision, None, &tick, false);
    let input = VisionInput { tick, frames: &p.frames, geometry: p.geometry.as_ref() };
    let seen = guard::run(|| {
        let _sink = install(&mut p.debug.vision, ctx);
        modules::see(&mut p.vision, &input, cfg, &mut p.frame);
    });
    let geometry = p.geometry.take();
    let newest = p.frames.iter().map(|frame| frame.arrival).max();
    p.frames.clear();
    // Where vision saw it before, when it panicked in this step.
    let ball = match &seen {
        Ok(()) => {
            p.memory.good_geometry = geometry.or(p.memory.good_geometry);
            p.memory.frame_arrival = p.memory.frame_arrival.max(newest);
            p.frame.ball
        }
        Err(panic) => {
            // The fresh state must not forget the field and the cameras. It gets them the way it
            // always does, as input of the next step.
            p.vision.reset();
            p.geometry = p.memory.good_geometry;
            log_panic(&mut p.debug.vision, &ctx, panic);
            world.frame.ball
        }
    };

    let ctx = context(Module::Referee, None, &tick, false);
    let input = referee::Input { tick, packets: &p.packets, ball };
    let obeyed = guard::run(|| {
        let _sink = install(&mut p.debug.referee, ctx);
        modules::obey(&mut p.referee, &input, cfg, &mut p.frame.referee);
    });
    let packet = p.packets.last().copied();
    p.packets.clear();
    match &obeyed {
        Ok(()) => p.memory.good_packet = packet.or(p.memory.good_packet),
        Err(panic) => {
            // Nor a halt.
            p.referee.reset();
            p.packets.extend(p.memory.good_packet);
            log_panic(&mut p.debug.referee, &ctx, panic);
        }
    }

    p.record = TickRecord {
        index: tick.index,
        start,
        time: tick.time,
        dt: tick.dt,
        packet_arrival: p.memory.packet_arrival,
        frame_arrival: p.memory.frame_arrival,
        inputs: p.first_input..p.next_input,
        config_version,
        ..TickRecord::default()
    };
    p.first_input = p.next_input;
    p.memory.fresh = [seen.is_err(), obeyed.is_err()];
    let result = seen.and(obeyed);
    if result.is_ok() {
        p.memory.world = p.memory.world.saturating_add(1);
        p.frame.id = p.memory.world;
        // Only a step with fresh state after a panic can be behind.
        p.frame.time = p.frame.time.max(world.frame.time);
        p.record.world = Some(p.frame.id);
        *world = World {
            frame: p.frame,
            packet_arrival: p.memory.packet_arrival,
            frame_arrival: p.memory.frame_arrival,
            published: None,
        };
    }
    result
}

/// Records the last step, which ended at `end`. The packets are recorded already.
pub fn perception_record(p: &mut Perception, end: Timestamp, rec: Option<&mut Producer>) {
    let session = rec.as_deref().map_or(0, Producer::session);
    if let Some(rec) = rec {
        p.record.end = end;
        if p.record.world.is_some() {
            rec.message(Module::Vision as u8, None, p.frame.id, p.record.time, &p.frame);
        }
        let modules = [(Module::Vision, &mut p.debug.vision), (Module::Referee, &mut p.debug.referee)];
        for ((module, debug), panicked) in modules.into_iter().zip(p.memory.fresh) {
            p.record.module = module as u8;
            p.record.panicked = panicked;
            rec.tick(&p.record, debug);
        }
        if p.snapshots.due(p.record.time) {
            p.snapshot(p.record.index, p.record.time, rec);
        }
    } else {
        p.debug.vision.forget_sites();
        p.debug.referee.forget_sites();
    }
    p.debug.vision.session = session;
    p.debug.referee.session = session;
}

fn context(module: Module, team: Option<TeamColor>, tick: &TickInfo, mirror: bool) -> Context {
    Context { module: module as u8, team, tick: tick.index, time: tick.time, mirror }
}

fn log_panic(debug: &mut Buffer, ctx: &Context, panic: &Panic) {
    let _sink = install(debug, *ctx);
    log::error!("the tick panicked: {panic}");
}

pub struct Team {
    pub color: TeamColor,
    ai: modules::Ai,
    memory: TeamMemory,
    /// Of the last tick. The driver may set the filter and read the items before it records.
    pub debug: Buffer,
    /// The inputs as the AI sees them.
    view: WorldFrame,
    manual: Manual,
    ticks: Ticks,
    snapshots: Snapshots,
    operators: Latest,
    feedbacks: Latest,
    /// Of the last tick.
    record: TickRecord,
}

impl Team {
    /// `rec` is where the ticks will be recorded, if there is a recording already.
    pub fn new(color: TeamColor, rec: Option<&Producer>, modules: Modules) -> Self {
        Self {
            color,
            ai: modules::Ai::new(modules),
            memory: TeamMemory { fresh: true, run: false, mirror: false, good: None },
            debug: debug_buffer(TEAM_DEBUG, rec),
            view: WorldFrame::default(),
            manual: Manual::default(),
            ticks: Ticks::default(),
            snapshots: Snapshots::default(),
            operators: Latest::new::<Operator>(),
            feedbacks: Latest::new::<Feedback>(),
            record: TickRecord::default(),
        }
    }

    /// Makes the next tick the recorded one, which matters only after a gap.
    pub(crate) fn resume(&mut self, tick: &TickRecord) {
        self.ticks.resume(tick);
    }

    /// Goes on after a snapshot: with `memory` and with the state among the `messages` of the AI.
    /// Returns whether it has what it had then. An AI with another type of state starts afresh.
    pub(crate) fn restore<'r>(
        &mut self,
        memory: &TeamMemory,
        mut messages: impl Iterator<Item = Message<'r>>,
    ) -> bool {
        let restored = memory.fresh || messages.any(|message| self.ai.restore(&message));
        self.memory = TeamMemory { fresh: memory.fresh || !restored, ..*memory };
        restored
    }

    /// Records what it remembers after the tick `key`, which was at `time`.
    pub(crate) fn snapshot(&mut self, key: u64, time: Timestamp, rec: &mut Producer) {
        let (memory, color) = (&self.memory, self.color);
        // As in perception.
        let whole = (memory.fresh || self.ai.save(rec, color, key, time))
            && rec.state(Module::Shell as u8, Some(color), key, time, TeamMemory::DESC, |out| {
                memory.write(out)
            });
        if whole {
            self.snapshots.newest = Some(time);
        }
    }

    /// Lets the AI go on with `code` from the next tick on. It keeps its state if that has the same
    /// type as before, and starts afresh otherwise. `None` if it has that code already.
    #[cfg(feature = "hot-reload")]
    pub fn play_with(&mut self, code: Code) -> Option<Reloaded> {
        match &mut self.ai {
            modules::Ai::Real(ai) if !std::ptr::eq(ai.code(), code.table()) => {
                if ai.play_with(code.table()) {
                    return Some(Reloaded::StateKept);
                }
                self.memory.fresh = true;
                Some(Reloaded::Afresh)
            }
            _ => None,
        }
    }
}

/// What became of the state of an AI that got new code.
#[cfg(feature = "hot-reload")]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Reloaded {
    StateKept,
    /// The new code has another type for it.
    Afresh,
}

pub struct TeamInput<'a> {
    /// When the tick began on the stack's clock.
    pub start: Timestamp,
    /// The time the AI sees; the same as `start` without a real clock.
    pub now: Timestamp,
    /// The newest one. `None` before the first.
    pub world: Option<&'a World>,
    pub operator: &'a Operator,
    pub feedback: &'a Feedback,
    pub cfg: &'a Cfg,
    pub config_version: u64,
}

#[derive(Default)]
pub struct TeamOutput {
    /// What the AI said in this tick. `None` when it did not run or panicked.
    pub commands: Option<Commands>,
    /// The roles behind `commands`. `None` also with a stand-in, which has none.
    pub roles: Option<Roles>,
    /// What to send. It has a command for every robot, whatever happened to the AI.
    pub arbitrated: Arbitrated,
    pub panic: Option<Panic>,
}

/// One tick of one team, from the world to the commands for the link. Everything that goes in and
/// comes out is in the world frame.
///
/// The AI runs when there is a world and it is switched on or has an order of a person to carry out.
/// It starts from fresh state when it is switched on or off, when it had nothing to do while it was
/// off, when the teams change sides and after a panic. So a person's order starts afresh too when the
/// switch is used, and a team that begins to play knows nothing of what a person did before.
pub fn team_step(team: &mut Team, input: &TeamInput<'_>, jobs: &mut Jobs, out: &mut TeamOutput) {
    let TeamInput { start, now, world, operator, feedback, cfg, config_version } = *input;
    let color = team.color;
    let tick = team.ticks.advance(now);
    team.debug.clear();
    team.record = TickRecord {
        module: Module::Soccer as u8,
        team: Some(color),
        index: tick.index,
        start,
        time: tick.time,
        dt: tick.dt,
        packet_arrival: world.and_then(|world| world.packet_arrival),
        frame_arrival: world.and_then(|world| world.frame_arrival),
        world_published: world.and_then(|world| world.published),
        world: world.map(|world| world.frame.id),
        config_version,
        ..TickRecord::default()
    };
    out.commands = None;
    out.roles = None;
    out.panic = None;

    // Orders for the other team are none for this one, as in `arbitrate`.
    let manual = if operator.manual.team == color {
        operator.manual
    } else {
        Manual { team: color, ..Manual::default() }
    };
    // The bench needs no AI.
    let by_hand = manual.orders.iter().any(|(id, _)| manual.owner(id) == CommandOwner::Manual);
    let runs = operator.run || by_hand;
    let memory = &mut team.memory;
    if operator.run != memory.run || !runs {
        // Nothing of the AI outlasts the switch, neither its last commands nor its state.
        memory.good = None;
        memory.fresh = true;
    }
    memory.run = operator.run;
    if runs && let Some(world) = world {
        let mirror = world.frame.referee.defends_positive_x(color);
        if mirror != memory.mirror {
            memory.mirror = mirror;
            memory.fresh = true;
        }
        team.view = world.frame;
        team.manual = manual;
        if mirror {
            team.view.mirror();
            team.manual.mirror();
        }
        let input = soccer::Input {
            tick,
            team: color,
            world: &team.view,
            world_arrival: world.frame_arrival,
            manual: &team.manual,
            play: operator.run,
            feedback,
        };
        let ctx = context(Module::Soccer, Some(color), &tick, mirror);
        let mut commands = Commands { team: color, time: now, ..Commands::default() };
        let fresh = std::mem::take(&mut memory.fresh);
        let result = guard::run(|| {
            if fresh {
                team.ai.reset(modules::ai_seed(cfg.shell.seed, color));
            }
            modules::think(&mut team.ai, &input, cfg, jobs, &mut team.debug, ctx, &mut commands)
        });
        match result {
            Ok(mut roles) => {
                // The arbiter goes by these two, so they are not left to the AI.
                (commands.team, commands.time) = (color, now);
                if mirror {
                    commands.mirror();
                    if let Some(roles) = &mut roles {
                        roles.mirror();
                    }
                }
                memory.good = Some(GoodTick { commands, manual });
                out.commands = Some(commands);
                out.roles = roles;
            }
            Err(panic) => {
                memory.fresh = true;
                team.record.panicked = true;
                log_panic(&mut team.debug, &ctx, &panic);
                out.panic = Some(panic);
            }
        }
    }

    let sources = Sources {
        team: color,
        now,
        latch: operator.latch,
        run: operator.run,
        ai: team.memory.good.as_ref().map(|good| AiTick { commands: &good.commands, manual: &good.manual }),
        manual: &operator.manual,
        world: world.map(|world| &world.frame),
    };
    out.arbitrated = arbitrate(&sources, &cfg.shell.safety);
}

/// Records the last tick with the `input` and the `out` it had. `commands_sent` is when the link
/// got the commands, `None` if it did not.
pub fn team_record(
    team: &mut Team,
    input: &TeamInput<'_>,
    out: &TeamOutput,
    end: Timestamp,
    commands_sent: Option<Timestamp>,
    rec: Option<&mut Producer>,
) {
    let Some(rec) = rec else {
        team.debug.forget_sites();
        team.debug.session = 0;
        return;
    };
    if team.debug.session != rec.session() {
        // A new recording, which has neither the call sites nor the values of the old one. The
        // sites that this tick used are described again at their next use.
        team.debug.session = rec.session();
        team.operators.recorded = false;
        team.feedbacks.recorded = false;
    }
    let (shell, color, now) = (Module::Shell as u8, Some(team.color), input.now);
    let tick = &mut team.record;
    tick.end = end;
    tick.commands_sent = commands_sent;
    tick.manual = team.operators.record(rec, color, now, input.operator);
    tick.feedback = team.feedbacks.record(rec, color, now, input.feedback);
    if let Some(commands) = &out.commands {
        rec.message(Module::Soccer as u8, color, tick.index, now, commands);
    }
    if let Some(roles) = &out.roles {
        rec.message(Module::Soccer as u8, color, tick.index, now, roles);
    }
    rec.message(shell, color, tick.index, now, &out.arbitrated);
    rec.tick(tick, &mut team.debug);
    if team.snapshots.due(now) {
        team.snapshot(team.record.index, now, rec);
    }
}

/// A shell message that is recorded only when it changes.
struct Latest {
    /// Encoding of the last one. Values can be equal and still differ to a computation, as 0 and
    /// -0 do, so the bytes are compared.
    bytes: Vec<u8>,
    scratch: Vec<u8>,
    /// Whether the last one is in the recording.
    recorded: bool,
    next: u64,
}

impl Latest {
    fn new<T: Record>() -> Self {
        // Ones, so that the memory is there before a real-time thread writes to it.
        Self { bytes: vec![1; T::SIZE], scratch: vec![1; T::SIZE], recorded: false, next: 0 }
    }

    /// Returns the range that names `value` in a tick record.
    fn record<T: Record>(
        &mut self,
        rec: &mut Producer,
        team: Option<TeamColor>,
        time: Timestamp,
        value: &T,
    ) -> std::ops::Range<u64> {
        value.write(&mut self.scratch);
        if !self.recorded || self.scratch != self.bytes {
            std::mem::swap(&mut self.scratch, &mut self.bytes);
            // When there was no room this number stays unused, so that replay sees the gap, and
            // the next tick tries again.
            self.recorded = rec.message(Module::Shell as u8, team, self.next, time, value);
            self.next += 1;
        }
        self.next - 1..self.next
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Prevents: which packets are dropped depends on how much memory a `Vec` happened to get.
    #[test]
    fn a_batch_has_its_own_limit() {
        let mut batch = Vec::with_capacity(100);
        let dropped = [1, 2, 3, 4].map(|item| push_newest(&mut batch, 3, item));
        assert_eq!((dropped, &batch[..]), ([false, false, false, true], &[2, 3, 4][..]));
    }
}
