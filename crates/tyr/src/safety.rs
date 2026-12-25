//! Who commands each robot, and when a robot has to stand still.
//!
//! Pure functions over messages. The rule behind all of them: a robot moves only while
//! everything that has to agree does agree, and in every other case it is told to halt. It
//! is never told nothing, because a robot that hears nothing may go on with its last command.
//! (The AI's commands are not checked for numbers that are not finite. The encoders in `proto`
//! turn those into halts.)
//!
//! There are two places in the driver for this:
//!
//! 1. [`arbitrate`] picks one source for each robot. Call it right after the AI's tick, with the last
//!    good [`AiTick`] when that one panicked.
//! 2. [`check_at_link`] runs just before the commands leave, on the thread that sends them.
//!    It repeats the two rules that must hold even when the AI's thread hangs.
//!
//! One [`SharedLatch`] serves the whole process, both teams included.

use std::sync::atomic::{AtomicU64, Ordering};

use base::containers::FixedVec;
use base::ids::{MAX_ROBOTS, RobotId, TeamColor};
use base::msg::{
    Aim, CommandOwner, Commands, Facing, GameState, Kick, Manual, ManualOrder, RobotCommand, WorldFrame,
};
use base::time::{Duration, Timestamp};
use base::{Record, Vec2};

use crate::shell_cfg::SafetyCfg;

/// What the emergency stop is at one moment, for a tick and for the recording. While it is set
/// every robot halts, whoever commands it. Only [`SharedLatch`] can change it.
#[derive(Record, Clone, Copy, Debug, Default, PartialEq)]
#[repr(C)]
pub struct StopLatch {
    pub stop: Option<Stop>,
}

#[derive(Record, Clone, Copy, Debug, Default, PartialEq)]
#[repr(C)]
pub struct Stop {
    /// The first one, since that says what went wrong.
    pub reason: StopReason,
    /// When it was set, or when a person last asked for it again. A re-arm names this time.
    pub time: Timestamp,
}

#[derive(Record, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum StopReason {
    /// A person pressed the button.
    #[default]
    Operator,
    /// Ticks kept panicking.
    Panics,
}

impl StopLatch {
    pub fn is_set(&self) -> bool {
        self.stop.is_some()
    }

    fn trip(&mut self, reason: StopReason, now: Timestamp) {
        let before = self.stop;
        let stop = self.stop.get_or_insert(Stop { reason, time: now });
        // A person who presses stop once more has seen something new. A re-arm that somebody decided
        // on before must not undo it. Panics go on and on, and would keep everybody from re-arming.
        if before.is_some() && reason == StopReason::Operator {
            stop.time = now;
        }
    }
}

/// The emergency stop of the process, which any thread can set.
///
/// It is one atomic number, so nobody waits for anybody, no reader sees the reason of one stop with
/// the time of another, and no change can undo a stop that another thread sets at the same time.
///
/// It is only in memory: a process that is started again starts with the stop clear, also
/// after a crash. The driver decides what to do about that, for example set it again when the
/// previous recording ended with it set.
#[derive(Debug)]
pub struct SharedLatch(AtomicU64);

/// The time in nanoseconds in the upper 63 bits and the reason in the lowest, or [`CLEAR`]. That
/// number would be a panic at the end of 2262, one step after the last time that [`pack`] uses.
const CLEAR: u64 = u64::MAX;

fn pack(latch: StopLatch) -> u64 {
    let Some(Stop { reason, time }) = latch.stop else { return CLEAR };
    let reason = match reason {
        StopReason::Operator => 0,
        StopReason::Panics => 1,
    };
    (time.as_nanos().clamp(0, i64::MAX - 1) as u64) << 1 | reason
}

fn unpack(bits: u64) -> StopLatch {
    let reason = if bits & 1 == 0 { StopReason::Operator } else { StopReason::Panics };
    let stop = Stop { reason, time: Timestamp::from_nanos((bits >> 1) as i64) };
    StopLatch { stop: (bits != CLEAR).then_some(stop) }
}

impl Default for SharedLatch {
    fn default() -> Self {
        Self(AtomicU64::new(CLEAR))
    }
}

impl SharedLatch {
    pub fn get(&self) -> StopLatch {
        unpack(self.0.load(Ordering::Acquire))
    }

    /// Stops everything. When it is stopped already the first reason stays, and only a person moves
    /// the time.
    pub fn trip(&self, reason: StopReason, now: Timestamp) {
        let tripped = |bits| {
            let mut latch = unpack(bits);
            latch.trip(reason, now);
            pack(latch)
        };
        self.0.update(Ordering::AcqRel, Ordering::Acquire, tripped);
    }

    /// Lets the robots move again, if the stop that is set has this time. Returns whether it did.
    /// Only for a person's explicit request.
    pub fn rearm(&self, stop: Timestamp) -> bool {
        let lifted = |bits| unpack(bits).stop.is_some_and(|set| set.time == stop).then_some(CLEAR);
        self.0.try_update(Ordering::AcqRel, Ordering::Acquire, lifted).is_ok()
    }

    /// Counts a tick that panicked, and stops everything when that makes `panic_limit` of them
    /// within `panic_window`.
    ///
    /// Only counting ticks in a row would miss a module that fails on every second tick, once
    /// its fresh state has filled up, and the robots would twitch for ever.
    pub fn tick_panicked(&self, panics: &mut PanicCount, now: Timestamp, cfg: &SafetyCfg) {
        panics.total = panics.total.saturating_add(1);
        panics.recent.retain(|&time| !is_stale(time, now, cfg.panic_window));
        // Without room for it there are too many already.
        let _ = panics.recent.push(now);
        if panics.recent.len() >= (cfg.panic_limit as usize).min(MAX_PANIC_LIMIT) {
            self.trip(StopReason::Panics, now);
        }
    }
}

/// The highest [`SafetyCfg::panic_limit`].
pub const MAX_PANIC_LIMIT: usize = 16;

/// How often the ticks of one module have panicked.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PanicCount {
    pub total: u32,
    /// The times of those within the last `panic_window`.
    recent: FixedVec<Timestamp, MAX_PANIC_LIMIT>,
}

/// What [`arbitrate`] decides from, for one team.
#[derive(Clone, Copy)]
pub struct Sources<'a> {
    pub team: TeamColor,
    pub now: Timestamp,
    pub latch: StopLatch,
    /// The team's AI is switched on. When it is not, it still carries out manual orders.
    pub run: bool,
    /// The AI's newest tick that did not panic. It counts until it is older than `commands_timeout`, so
    /// robots go on with it for that long when later ticks panic. `None` when there is none since the
    /// AI was last switched on or off.
    pub ai: Option<AiTick<'a>>,
    /// The newest there is, not the one the AI's tick used.
    pub manual: &'a Manual,
    /// The newest world and the referee state in it. `None` before the first one.
    pub world: Option<&'a WorldFrame>,
}

/// A tick of the AI. Its commands were computed for the owners in `manual`, so the two go
/// together.
#[derive(Clone, Copy)]
pub struct AiTick<'a> {
    /// They also carry out the orders of manually controlled robots.
    pub commands: &'a Commands,
    /// What the tick had as its input.
    pub manual: &'a Manual,
}

/// The commands for the link, and why they are what they are.
///
/// This is what the arbiter decided and what is recorded. The check just before the commands are sent
/// ([`check_at_link`] and [`hold_still`]) can still turn them into halts, and that is not in here:
/// replay has to get the same result from the recorded inputs. The recording shows such a halt by its
/// reason: a stop in the operator's input of the next tick, or a line in the debug log of the tick when
/// the housekeeping thread hangs.
#[derive(Record, Clone, Copy, Debug, Default, PartialEq)]
#[repr(C)]
pub struct Arbitrated {
    /// Has every robot id, so that a robot nobody thought of is told to halt. When a command
    /// of the AI is among them, the time is that of the AI's tick, so that the link counts
    /// their age from there.
    pub commands: Commands,
    /// By robot id.
    pub owners: [CommandOwner; MAX_ROBOTS],
    /// By robot id: why the robot halts although its owner did not ask for that.
    pub overruled: [Option<HaltCause>; MAX_ROBOTS],
}

#[derive(Record, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum HaltCause {
    /// The emergency stop is set.
    #[default]
    Stopped,
    /// The person who holds the robot has not been heard from.
    ManualTimeout,
    /// The referee says halt or went silent, or the AI has no referee. A robot on the bench
    /// also gets this when the world is stale, since the referee's state in it is too.
    Referee,
    /// Vision has nothing new.
    StaleWorld,
    /// The AI has not finished a tick.
    StaleCommands,
    /// The AI said nothing about this robot.
    NoCommand,
    /// The robot changed hands since the AI's tick, whose command was for the other owner.
    OwnerChanged,
    /// The person's order has a number that is not finite or far beyond what a robot can do.
    InvalidOrder,
    /// The team's AI is switched off and nobody holds the robot.
    Off,
}

/// Gives each robot the command of its one owner, or a halt.
///
/// A robot whose owner may not move it halts. It never falls through to another source.
pub fn arbitrate(from: &Sources<'_>, cfg: &SafetyCfg) -> Arbitrated {
    let commands = Commands { team: from.team, time: from.now, ..Default::default() };
    let mut out = Arbitrated { commands, ..Default::default() };
    for id in RobotId::all() {
        let i = id.index();
        out.owners[i] = owner(from.manual, from.team, id);
        let mut command = match command_for(from, cfg, id, out.owners[i]) {
            Ok(command) => {
                if out.owners[i] != CommandOwner::Bench
                    && let Some(ai) = from.ai
                {
                    // Never later than now, which would make them last longer.
                    out.commands.time = ai.commands.time.min(from.now);
                }
                command
            }
            Err(cause) => {
                out.overruled[i] = Some(cause);
                RobotCommand::HALT
            }
        };
        if command.halt {
            command.discharge |= people_may_come(from, out.owners[i]);
        }
        out.commands.robots.insert(id, command);
    }
    out
}

/// Whether people may walk up to a robot of `owner`, so that its kicker's capacitors have to be
/// empty while it halts.
///
/// It goes by everything that is known and not by the one [`HaltCause`] that is reported: when
/// vision dies and the referee then calls a halt, the cause is still the vision, and people go to
/// the cameras. For the same reason the referee's state counts however old the world is that has it.
///
/// In every other case the charge is kept. The robot is only out of sight or out of reach for a
/// moment, and charging again takes seconds of play.
fn people_may_come(from: &Sources<'_>, owner: CommandOwner) -> bool {
    let by_ai = owner == CommandOwner::Ai;
    let game = from.world.map(|world| world.referee.game).unwrap_or_default();
    from.latch.is_set()
        || matches!(game, GameState::Halt | GameState::Lost)
        || by_ai && (game == GameState::Unknown || !from.run)
}

const fn halt(discharge: bool) -> RobotCommand {
    if discharge { RobotCommand::HALT_DISCHARGE } else { RobotCommand::HALT }
}

fn owner(manual: &Manual, team: TeamColor, id: RobotId) -> CommandOwner {
    if manual.team == team { manual.owner(id) } else { CommandOwner::Ai }
}

fn command_for(
    from: &Sources<'_>,
    cfg: &SafetyCfg,
    id: RobotId,
    owner: CommandOwner,
) -> Result<RobotCommand, HaltCause> {
    if from.latch.is_set() {
        return Err(HaltCause::Stopped);
    }
    let by_hand = owner != CommandOwner::Ai;
    if !by_hand && !from.run {
        return Err(HaltCause::Off);
    }
    if by_hand && is_stale(from.manual.time, from.now, cfg.manual_timeout) {
        return Err(HaltCause::ManualTimeout);
    }
    // All but the bench is driven by the AI's code, which needs to see the field.
    let stale_world = from.world.is_none_or(|world| is_stale(world.time, from.now, cfg.world_timeout));
    if stale_world && owner != CommandOwner::Bench {
        return Err(HaltCause::StaleWorld);
    }
    let may_move = match from.world.map(|world| world.referee.game).unwrap_or_default() {
        // Nobody has refereed since the start: a lab, where a person may drive but the AI may
        // not play.
        GameState::Unknown => by_hand,
        // A referee that went silent counts as its halt: losing the cable must not lift one.
        // Nor may the last state of a world that is no longer updated hide one.
        GameState::Halt | GameState::Lost => by_hand && cfg.manual_ignores_halt,
        _ if stale_world => by_hand && cfg.manual_ignores_halt,
        _ => true,
    };
    if !may_move {
        return Err(HaltCause::Referee);
    }
    let order = from.manual.orders.get(id).filter(|_| by_hand);
    if order.is_some_and(|order| !is_possible(order)) {
        return Err(HaltCause::InvalidOrder);
    }

    let ai = from.ai.filter(|ai| {
        ai.commands.team == from.team && !is_stale(ai.commands.time, from.now, cfg.commands_timeout)
    });
    if ai.is_some_and(|ai| self::owner(ai.manual, from.team, id) != owner) {
        return Err(HaltCause::OwnerChanged);
    }
    if let Some(ManualOrder::Bench { command }) = order {
        return Ok(*command);
    }
    let commands = ai.ok_or(HaltCause::StaleCommands)?.commands;
    commands.robots.get(id).copied().ok_or(HaltCause::NoCommand)
}

/// Whether the numbers of an order are finite and in a range that is far wider than anything
/// a person means. It finds broken input; it does not limit how a robot drives.
fn is_possible(order: &ManualOrder) -> bool {
    /// mm from the centre of the field.
    const FAR: f32 = 50_000.0;
    /// mm/s.
    const DRIVE: f32 = 10_000.0;
    /// mm/s. TyrSharp's gamepad goes to 12 000.
    const DRIBBLE: f32 = 50_000.0;
    /// mm/s for a flat kick, mm for a chip.
    const KICK: f32 = 20_000.0;
    /// Newtons.
    const FORCE: f32 = 100.0;

    // NaN is in no range.
    let point = |p: Vec2| p.abs().cmple(Vec2::splat(FAR)).all();
    let kick = |kick: Kick| match kick {
        Kick::None => true,
        Kick::Flat { speed: size } | Kick::Chip { distance: size } => (0.0..=KICK).contains(&size),
    };
    let aim = |aim: Aim| match aim {
        Aim::Point { point: at } => point(at),
        Aim::OpenGoal => true,
    };
    match *order {
        ManualOrder::Hold | ManualOrder::Intercept | ManualOrder::Capture => true,
        ManualOrder::GoTo { target, facing } => {
            point(target)
                && match facing {
                    Facing::Angle { angle } => angle.rad().is_finite(),
                    Facing::Point { point: at } => point(at),
                }
        }
        ManualOrder::KickBall { aim: at, kick: how }
        | ManualOrder::OneTouch { aim: at, kick: how }
        | ManualOrder::TurnAndShoot { aim: at, kick: how } => aim(at) && kick(how),
        ManualOrder::WaitForBall { position } => point(position),
        ManualOrder::Dribble { target } => point(target),
        ManualOrder::Bench { command } => {
            command.velocity.length() <= DRIVE
                && command.angle.rad().is_finite()
                && command.target_angle.rad().is_finite()
                && kick(command.kick)
                && command.dribbler.is_none_or(|dribbler| {
                    dribbler.speed.abs() <= DRIBBLE && (0.0..=FORCE).contains(&dribbler.force)
                })
        }
    }
}

/// The last look at arbitrated commands before they are sent: they pass when the stop is not
/// set and they are not too old, and otherwise everything halts. This is what stops the
/// robots when the thread that makes the commands hangs. That may be for a moment, so it alone keeps
/// the charge; the stop does not.
pub fn check_at_link(commands: &Commands, latch: StopLatch, now: Timestamp, cfg: &SafetyCfg) -> Commands {
    if latch.is_set() {
        return halt_all(commands.team, now, true);
    }
    if is_stale(commands.time, now, cfg.commands_timeout) {
        return halt_all(commands.team, now, false);
    }
    *commands
}

/// The same commands with a halt for every robot that would move. What is a halt already stays, so
/// that one which discharges still does.
pub fn hold_still(commands: &Commands) -> Commands {
    let mut held = *commands;
    for id in RobotId::all() {
        if let Some(command) = held.robots.get_mut(id).filter(|command| !command.halt) {
            *command = RobotCommand::HALT;
        }
    }
    held
}

/// A halt for every robot id, whether or not vision or the AI knows of the robot. On shutdown
/// the driver sends it for `final_halt` as the last thing the robots hear, with `discharge`
/// set: whoever ends a run is about to pick the robots up.
pub fn halt_all(team: TeamColor, now: Timestamp, discharge: bool) -> Commands {
    let mut commands = Commands { team, time: now, ..Default::default() };
    for id in RobotId::all() {
        commands.robots.insert(id, halt(discharge));
    }
    commands
}

/// Whether something from `time` is too old to act on. A time that is as far in the future is
/// no better: whatever set it uses another clock, and it would seem fresh for ever.
pub(crate) fn is_stale(time: Timestamp, now: Timestamp, limit: Duration) -> bool {
    now.as_nanos().abs_diff(time.as_nanos()) > limit.as_nanos().max(0) as u64
}

#[cfg(test)]
mod tests {
    use super::*;
    use base::Angle;
    use base::msg::{Dribbler, PenaltyPhase, RefereeState};
    use base::rng::Rng;

    const TEAM: TeamColor = TeamColor::Blue;
    const NOW: Timestamp = Timestamp::from_nanos(1_700_000_000_000_000_000);

    fn moving(speed: f32) -> RobotCommand {
        RobotCommand { halt: false, velocity: Vec2::new(speed, 0.0), ..RobotCommand::HALT }
    }

    fn id(index: usize) -> RobotId {
        RobotId::from_index(index)
    }

    /// A game in full swing: robots 0 to 7 are the AI's, 1 is manual and 2 is on the bench.
    struct Scene {
        latch: StopLatch,
        run: bool,
        ai: Commands,
        /// What the AI's tick saw, if not `manual`.
        tick_manual: Option<Manual>,
        manual: Manual,
        world: WorldFrame,
        cfg: SafetyCfg,
    }

    const AI: RobotId = RobotId::from_index(0);
    const MANUAL: RobotId = RobotId::from_index(1);
    const BENCH: RobotId = RobotId::from_index(2);
    const ALL_KINDS: [RobotId; 3] = [AI, MANUAL, BENCH];
    const AI_SPEED: f32 = 1000.0;
    const BENCH_SPEED: f32 = 50.0;

    fn scene(game: GameState) -> Scene {
        let mut ai = Commands { team: TEAM, time: NOW, ..Default::default() };
        for i in 0..8 {
            ai.robots.insert(id(i), moving(AI_SPEED));
        }
        let mut manual = Manual { team: TEAM, time: NOW, ..Default::default() };
        manual.orders.insert(MANUAL, ManualOrder::Intercept);
        manual.orders.insert(BENCH, ManualOrder::Bench { command: moving(BENCH_SPEED) });
        let referee = RefereeState { game, ..Default::default() };
        let world = WorldFrame { time: NOW, referee, ..Default::default() };
        Scene {
            latch: StopLatch::default(),
            run: true,
            ai,
            tick_manual: None,
            manual,
            world,
            cfg: SafetyCfg::default(),
        }
    }

    impl Scene {
        fn sources(&self) -> Sources<'_> {
            Sources {
                team: TEAM,
                now: NOW,
                latch: self.latch,
                run: self.run,
                ai: Some(AiTick {
                    commands: &self.ai,
                    manual: self.tick_manual.as_ref().unwrap_or(&self.manual),
                }),
                manual: &self.manual,
                world: Some(&self.world),
            }
        }

        fn run(&self) -> Arbitrated {
            checked(&self.sources(), &self.cfg)
        }

        /// Why each of [`ALL_KINDS`] halts; `None` for one that moves.
        fn causes(&self) -> [Option<HaltCause>; 3] {
            ALL_KINDS.map(|id| self.run().overruled[id.index()])
        }
    }

    /// Arbitrates and checks what has to be true of every result.
    fn checked(from: &Sources<'_>, cfg: &SafetyCfg) -> Arbitrated {
        let out = arbitrate(from, cfg);
        assert_eq!(out.commands.team, from.team);
        assert!(out.commands.time <= from.now);
        assert_eq!(out.commands.robots.len(), MAX_ROBOTS, "no robot is met with silence");
        for (id, command) in out.commands.robots.iter() {
            if out.overruled[id.index()].is_some() {
                assert_eq!(*command, halt(command.discharge), "{id}: a halt and nothing else");
            }
            let ai = out.owners[id.index()] == CommandOwner::Ai;
            let discharge = match from.world.map(|world| world.referee.game) {
                Some(GameState::Halt | GameState::Lost) => true,
                None | Some(GameState::Unknown) if ai => true,
                _ => from.latch.is_set() || ai && !from.run,
            };
            assert_eq!(command.discharge, command.halt && discharge, "{id}");
        }
        out
    }

    fn after(limit: Duration) -> Timestamp {
        NOW - limit - Duration::from_nanos(1)
    }

    #[test]
    fn each_robot_gets_the_command_of_its_owner() {
        let out = scene(GameState::Running).run();
        let speed = |id: RobotId| out.commands.robots.get(id).unwrap().velocity.x;
        assert_eq!(ALL_KINDS.map(speed), [AI_SPEED, AI_SPEED, BENCH_SPEED]);
        assert_eq!(
            ALL_KINDS.map(|id| out.owners[id.index()]),
            [CommandOwner::Ai, CommandOwner::Manual, CommandOwner::Bench]
        );
        assert_eq!(out.overruled[..8], [None; 8]);
    }

    /// TyrSharp: the bench window and the AI both sent to the same robot, so whichever came
    /// last won, and a halt from one lasted until the other's next command.
    #[test]
    fn the_bench_and_the_ai_never_mix() {
        let mut scene = scene(GameState::Running);
        scene.manual.orders.insert(BENCH, ManualOrder::Bench { command: RobotCommand::HALT });
        let out = scene.run();
        assert_eq!(out.commands.robots.get(BENCH), Some(&RobotCommand::HALT), "although the AI moves it");
        assert_eq!(out.owners[BENCH.index()], CommandOwner::Bench);
        assert_eq!(out.overruled[BENCH.index()], None, "the halt is what the owner asked for");
    }

    /// TyrSharp: a gamepad halt and the EMERGENCY STOP button were undone by the next stick
    /// input, and the AI did not know of them at all.
    #[test]
    fn a_stop_outlasts_every_input() {
        let mut scene = scene(GameState::Running);
        scene.cfg.manual_ignores_halt = true;
        scene.latch.trip(StopReason::Operator, NOW);
        for _ in 0..3 {
            assert_eq!(scene.causes(), [Some(HaltCause::Stopped); 3]);
            // Fresh input keeps coming, and says "move".
            let command = moving(BENCH_SPEED + 1.0);
            scene.manual.orders.insert(BENCH, ManualOrder::Bench { command });
        }
        assert!(checked(&scene.sources(), &scene.cfg).commands.robots.iter().all(|(_, c)| c.halt));

        scene.latch = StopLatch::default();
        assert_eq!(scene.causes(), [None; 3]);
    }

    #[test]
    fn the_latch_keeps_its_first_reason() {
        let [first, second, third] = [0, 1, 2].map(|s| NOW + Duration::from_secs(s));
        let latch = SharedLatch::default();
        assert!(!latch.get().is_set());
        latch.trip(StopReason::Panics, first);
        let stop = |reason, time| Some(Stop { reason, time });
        assert_eq!(latch.get().stop, stop(StopReason::Panics, first));
        latch.trip(StopReason::Panics, second);
        assert_eq!(latch.get().stop, stop(StopReason::Panics, first), "or nobody could re-arm it");
        latch.trip(StopReason::Operator, second);
        assert_eq!(latch.get().stop, stop(StopReason::Panics, second), "somebody asked again");
        assert!(latch.rearm(second) && !latch.get().is_set());
        latch.trip(StopReason::Operator, third);
        latch.trip(StopReason::Panics, third + Duration::from_secs(1));
        assert_eq!(latch.get().stop, stop(StopReason::Operator, third));
    }

    /// Prevents: one person lifts a stop at the moment another one presses the button, and the
    /// robots drive on.
    #[test]
    fn a_rearm_lifts_only_the_stop_it_names() {
        let [first, second] = [0, 1].map(|s| NOW + Duration::from_secs(s));
        let latch = SharedLatch::default();
        assert!(!latch.rearm(first), "none is set");
        latch.trip(StopReason::Operator, first);
        for other in [second, Timestamp::ZERO, first - Duration::from_nanos(1), Timestamp::MAX] {
            assert!(!latch.rearm(other) && latch.get().is_set());
        }
        // Pressed again while the re-arm was on its way.
        latch.trip(StopReason::Operator, second);
        assert!(!latch.rearm(first) && latch.get().is_set());
        assert!(latch.rearm(second) && !latch.get().is_set());
        assert!(!latch.rearm(second), "it is lifted already");
    }

    /// The time and the reason are in one number, which has to hold both in full.
    #[test]
    fn the_latch_hands_out_what_was_put_in() {
        let last = Timestamp::from_nanos(i64::MAX - 1);
        for reason in [StopReason::Operator, StopReason::Panics] {
            for time in [Timestamp::ZERO, Timestamp::from_nanos(1), NOW, last] {
                let latch = SharedLatch::default();
                latch.trip(reason, time);
                assert_eq!(latch.get().stop, Some(Stop { reason, time }));
                assert!(latch.rearm(time));
            }
            // A clock that is broken still stops the robots.
            for time in [Timestamp::MAX, Timestamp::from_nanos(-1), Timestamp::from_nanos(i64::MIN)] {
                let latch = SharedLatch::default();
                latch.trip(reason, time);
                assert!(latch.get().is_set());
            }
        }
    }

    /// Prevents: a reader sees the reason of one stop with the time of another.
    #[test]
    fn a_reader_never_sees_half_a_stop() {
        let latch = SharedLatch::default();
        let done = std::sync::atomic::AtomicBool::new(false);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                for n in 0..200_000_i64 {
                    let reason = if n % 2 == 0 { StopReason::Operator } else { StopReason::Panics };
                    latch.trip(reason, Timestamp::from_nanos(n));
                    assert!(latch.rearm(Timestamp::from_nanos(n)));
                }
                done.store(true, Ordering::Release);
            });
            while !done.load(Ordering::Acquire) {
                if let Some(stop) = latch.get().stop {
                    assert_eq!(stop.time.as_nanos() % 2 == 1, stop.reason == StopReason::Panics, "{stop:?}");
                }
            }
        });
    }

    /// Prevents: the operator presses stop while a tick panics, the panicking thread writes
    /// back the latch as it was before, and the robots drive on.
    #[test]
    fn a_panic_at_the_same_time_does_not_undo_a_stop() {
        let cfg = SafetyCfg::default();
        let latch = SharedLatch::default();
        let start = std::sync::Barrier::new(2);
        for round in 0..2000 {
            latch.rearm(NOW);
            std::thread::scope(|scope| {
                scope.spawn(|| {
                    start.wait();
                    latch.tick_panicked(&mut PanicCount::default(), NOW, &cfg);
                });
                start.wait();
                latch.trip(StopReason::Operator, NOW);
            });
            assert!(latch.get().is_set(), "round {round}");
        }
    }

    /// TyrSharp: manual mode returned before the plays ran, and the halt is a play. The bench
    /// window never looked at the referee either.
    #[test]
    fn manual_and_bench_obey_a_referee_halt() {
        // Also when the referee's cable is pulled during the halt.
        for game in [GameState::Halt, GameState::Lost] {
            let mut scene = scene(game);
            assert_eq!(scene.causes(), [Some(HaltCause::Referee); 3]);
            scene.cfg.manual_ignores_halt = true;
            let causes = [Some(HaltCause::Referee), None, None];
            assert_eq!(scene.causes(), causes, "the override is not for the AI");
        }
    }

    /// Prevents: perception hangs during play, the referee says halt, and a robot on the bench
    /// drives on because the last world still says `Running`.
    #[test]
    fn the_referee_of_a_stale_world_moves_nothing() {
        for game in [GameState::Running, GameState::Stop, GameState::Halt, GameState::Lost] {
            let mut scene = scene(game);
            scene.world.time = after(scene.cfg.world_timeout);
            let stale = Some(HaltCause::StaleWorld);
            assert_eq!(scene.causes(), [stale, stale, Some(HaltCause::Referee)], "{game:?}");
            scene.cfg.manual_ignores_halt = true;
            assert_eq!(scene.causes(), [stale, stale, None], "{game:?}");
        }
    }

    /// A lab without cameras or a game controller.
    #[test]
    fn the_bench_works_without_vision_when_nobody_ever_refereed() {
        let mut scene = scene(GameState::Unknown);
        scene.world.time = after(scene.cfg.world_timeout);
        let stale = Some(HaltCause::StaleWorld);
        assert_eq!(scene.causes(), [stale, stale, None], "stale");
        let out = checked(&Sources { world: None, ..scene.sources() }, &scene.cfg);
        assert_eq!([0, 1, 2].map(|i| out.overruled[i]), [stale, stale, None], "none");
    }

    #[test]
    fn a_lab_without_a_referee_allows_manual_control_only() {
        let scene = scene(GameState::Unknown);
        assert_eq!(scene.causes(), [Some(HaltCause::Referee), None, None]);
    }

    /// In the lab a person drives one robot of a team that does not play.
    #[test]
    fn a_team_that_is_switched_off_moves_only_the_robots_that_people_hold() {
        let off = Some(HaltCause::Off);
        for game in [GameState::Unknown, GameState::Stop, GameState::Running] {
            let mut scene = scene(game);
            scene.run = false;
            assert_eq!(scene.causes(), [off, None, None], "{game:?}");
            let out = scene.run();
            assert_eq!(out.commands.robots.get(MANUAL).unwrap().velocity.x, AI_SPEED);
            assert_eq!(out.overruled[3..], [off; MAX_ROBOTS - 3]);
        }

        // It says so whatever else is wrong, except for the emergency stop.
        let mut scene = scene(GameState::Halt);
        scene.run = false;
        let referee = Some(HaltCause::Referee);
        assert_eq!(scene.causes(), [off, referee, referee]);
        let nothing = Sources { ai: None, world: None, ..scene.sources() };
        let stale = Some(HaltCause::StaleWorld);
        assert_eq!(checked(&nothing, &scene.cfg).overruled[..3], [off, stale, None]);
        scene.latch.trip(StopReason::Operator, NOW);
        assert_eq!(scene.causes(), [Some(HaltCause::Stopped); 3]);
    }

    #[test]
    fn every_other_game_state_lets_robots_move() {
        let team = TeamColor::Yellow;
        for game in [
            GameState::Stop,
            GameState::Running,
            GameState::Timeout { team },
            GameState::Kickoff { team, ready: false },
            GameState::Penalty { team, phase: PenaltyPhase::Ready },
            GameState::FreeKick { team },
            GameState::BallPlacement { team, target: Vec2::ZERO },
        ] {
            assert_eq!(scene(game).causes(), [None; 3], "{game:?}");
        }
    }

    /// TyrSharp: manual state had no age, so the robot went on when the window hung.
    #[test]
    fn a_silent_operator_halts_the_robots_they_hold() {
        let mut scene = scene(GameState::Running);
        scene.manual.time = NOW - scene.cfg.manual_timeout;
        assert_eq!(scene.causes(), [None; 3], "at the limit");
        scene.manual.time = after(scene.cfg.manual_timeout);
        let timeout = Some(HaltCause::ManualTimeout);
        assert_eq!(scene.causes(), [None, timeout, timeout], "and they do not go back to the AI");
        assert_eq!(scene.run().owners[BENCH.index()], CommandOwner::Bench);

        // Only leaving a robot out gives it back.
        scene.manual.orders.clear();
        assert_eq!(scene.causes(), [None; 3]);
        assert_eq!(scene.run().commands.robots.get(BENCH).unwrap().velocity.x, AI_SPEED);
    }

    /// TyrSharp: the AI's thread did nothing until the next vision frame, so with vision gone
    /// the robots heard nothing more.
    #[test]
    fn robots_that_need_vision_halt_without_it() {
        let mut scene = scene(GameState::Running);
        scene.world.time = NOW - scene.cfg.world_timeout;
        assert_eq!(scene.causes(), [None; 3], "at the limit");
        let stale = Some(HaltCause::StaleWorld);
        scene.world.time = after(scene.cfg.world_timeout);
        assert_eq!(scene.causes()[..2], [stale, stale]);
        scene.world.time = NOW + scene.cfg.world_timeout * 2;
        assert_eq!(scene.causes()[..2], [stale, stale], "a time from another clock is not fresh");
    }

    /// TyrSharp: the sender forwarded what it got, however old, and sent nothing when the AI
    /// had stopped.
    #[test]
    fn robots_halt_when_the_ai_stops_ticking() {
        let mut scene = scene(GameState::Running);
        scene.ai.time = NOW - scene.cfg.commands_timeout;
        assert_eq!(scene.causes(), [None; 3], "at the limit");
        let stale = Some(HaltCause::StaleCommands);
        scene.ai.time = after(scene.cfg.commands_timeout);
        assert_eq!(scene.causes(), [stale, stale, None]);

        let from = Sources { ai: None, ..scene.sources() };
        let out = checked(&from, &scene.cfg);
        assert_eq!([0, 1, 2].map(|i| out.overruled[i]), [stale, stale, None], "after a panic");
    }

    /// TyrSharp: a robot that vision did not see was left out of the commands, and went on
    /// with its last one.
    #[test]
    fn a_robot_the_ai_left_out_is_told_to_halt() {
        let mut scene = scene(GameState::Running);
        scene.ai.robots.remove(AI);
        scene.ai.robots.remove(MANUAL);
        scene.ai.robots.remove(BENCH);
        let none = Some(HaltCause::NoCommand);
        assert_eq!(scene.causes(), [none, none, None]);
        assert_eq!(scene.run().overruled[8..], [none; 8]);
    }

    /// Prevents: a person takes a robot with `Hold` while the AI computes its tick, and the
    /// robot drives at the AI's speed under the person's name.
    #[test]
    fn a_robot_that_changes_hands_halts_for_that_tick() {
        let changed = Some(HaltCause::OwnerChanged);
        let mut scene = scene(GameState::Running);
        let none = Manual { team: TEAM, time: NOW, ..Default::default() };

        // Taken from the AI.
        scene.manual.orders.insert(MANUAL, ManualOrder::Hold);
        scene.tick_manual = Some(none);
        assert_eq!(scene.causes(), [None, changed, changed]);
        assert_eq!(scene.run().owners[MANUAL.index()], CommandOwner::Manual, "the new one");

        // Given back to it: the command still carries out the order.
        (scene.tick_manual, scene.manual) = (Some(scene.manual), none);
        assert_eq!(scene.causes(), [None, changed, changed]);

        // From one hand to the other.
        let held = scene.tick_manual.as_mut().unwrap();
        scene.manual.orders.insert(BENCH, ManualOrder::Hold);
        held.orders.remove(MANUAL);
        assert_eq!(scene.causes(), [None, None, changed]);

        // Orders for the other team own nothing.
        scene.manual = none;
        scene.tick_manual.as_mut().unwrap().team = TEAM.opposite();
        assert_eq!(scene.causes(), [None; 3]);
    }

    /// The comparison is with a tick, and there is none.
    #[test]
    fn the_bench_works_while_the_ai_hangs() {
        let mut scene = scene(GameState::Running);
        scene.tick_manual = Some(Manual { team: TEAM, time: NOW, ..Default::default() });
        scene.ai.time = after(scene.cfg.commands_timeout);
        let stale = Some(HaltCause::StaleCommands);
        assert_eq!(scene.causes(), [stale, stale, None]);
    }

    /// Prevents: commands that were nearly too old at arbitration get the whole timeout again
    /// at the link, so robots drive on for twice as long after the AI hangs.
    #[test]
    fn arbitration_does_not_make_commands_younger() {
        let mut scene = scene(GameState::Running);
        let limit = scene.cfg.commands_timeout;
        scene.ai.time = NOW - limit;
        let out = scene.run().commands;
        assert_eq!(out.time, scene.ai.time);
        let next = NOW + Duration::from_nanos(1);
        assert_eq!(check_at_link(&out, StopLatch::default(), next, &scene.cfg), halt_all(TEAM, next, false));

        scene.ai.time = NOW + limit;
        assert_eq!(scene.run().commands.time, NOW, "nor keep them past their time");
        // Nothing of the AI is in these.
        scene.ai.time = after(limit);
        assert_eq!(scene.run().commands.time, NOW);
    }

    /// Prevents: broken input is recorded as a moving robot, and only the encoders keep it from
    /// being sent.
    #[test]
    fn an_impossible_order_is_a_halt() {
        let bad = [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 1e9, -1e9];
        let flat = |speed| Kick::Flat { speed };
        let bench = |command| ManualOrder::Bench { command };
        let mut scene = scene(GameState::Stop);
        for x in bad {
            let (point, still) = (Vec2::new(0.0, x), moving(0.0));
            let dribbler =
                |speed, force| bench(RobotCommand { dribbler: Some(Dribbler { speed, force }), ..still });
            for order in [
                bench(moving(x)),
                bench(RobotCommand { velocity: point, ..still }),
                bench(RobotCommand { kick: flat(x), ..still }),
                bench(RobotCommand { kick: Kick::Chip { distance: x }, ..still }),
                dribbler(x, 1.0),
                dribbler(1.0, x),
                ManualOrder::GoTo { target: point, facing: Facing::Angle { angle: Angle::ZERO } },
                ManualOrder::GoTo { target: Vec2::ZERO, facing: Facing::Point { point } },
                ManualOrder::KickBall { aim: Aim::Point { point }, kick: Kick::None },
                ManualOrder::OneTouch { aim: Aim::OpenGoal, kick: flat(x) },
                ManualOrder::TurnAndShoot { aim: Aim::OpenGoal, kick: flat(x) },
                ManualOrder::WaitForBall { position: point },
                ManualOrder::Dribble { target: point },
            ] {
                scene.manual.orders.insert(MANUAL, order);
                let causes = [None, Some(HaltCause::InvalidOrder), None];
                assert_eq!(scene.causes(), causes, "{order:?}");
            }
        }
        // As fast as anything on a real field.
        let fast = RobotCommand {
            kick: flat(10_000.0),
            dribbler: Some(Dribbler { speed: 12_000.0, force: 20.0 }),
            ..moving(-5000.0)
        };
        let corner = Vec2::new(-7000.0, 5000.0);
        for order in [bench(fast), ManualOrder::Dribble { target: corner }] {
            scene.manual.orders.insert(MANUAL, order);
            assert_eq!(scene.causes(), [None; 3], "{order:?}");
        }
    }

    #[test]
    fn input_for_the_other_team_is_not_ours() {
        let mut scene = scene(GameState::Running);
        scene.manual.team = TEAM.opposite();
        let out = scene.run();
        assert_eq!(out.owners, [CommandOwner::Ai; MAX_ROBOTS]);
        assert_eq!(out.commands.robots.get(BENCH).unwrap().velocity.x, AI_SPEED);
        scene.ai.team = TEAM.opposite();
        assert!(scene.run().commands.robots.iter().all(|(_, command)| command.halt));
    }

    #[test]
    fn a_robot_moves_only_when_every_rule_agrees() {
        testkit::for_seeds(3000, |seed| {
            let mut rng = Rng::new(seed);
            let games =
                [GameState::Unknown, GameState::Lost, GameState::Halt, GameState::Stop, GameState::Running];
            let mut scene = scene(games[rng.below(5) as usize]);
            let mut coin = || rng.below(3) == 0;
            let (stopped, override_halt) = (coin(), coin());
            let (old_manual, old_world, old_ai) = (coin(), coin(), coin());
            scene.run = !coin();
            scene.cfg.manual_ignores_halt = override_halt;
            if stopped {
                scene.latch.trip(StopReason::Operator, NOW);
            }
            if old_manual {
                scene.manual.time = after(scene.cfg.manual_timeout);
            }
            if old_world {
                scene.world.time = after(scene.cfg.world_timeout);
            }
            if old_ai {
                scene.ai.time = after(scene.cfg.commands_timeout);
            }
            let game = scene.world.referee.game;
            let playing = matches!(game, GameState::Stop | GameState::Running);
            let allowed = game == GameState::Unknown || playing && !old_world || override_halt;
            let hand = !stopped && !old_manual && allowed;
            let sees = !old_world && !old_ai;
            let expected = [scene.run && !stopped && playing && sees, hand && sees, hand];
            let out = scene.run();
            let commands = ALL_KINDS.map(|id| *out.commands.robots.get(id).unwrap());
            assert_eq!(commands.map(|command| !command.halt), expected);
            // Nothing but this decides it, whatever else is wrong at the same time.
            let handled = stopped || matches!(game, GameState::Halt | GameState::Lost);
            let ai = handled || game == GameState::Unknown || !scene.run;
            let discharge = [ai && !expected[0], handled && !expected[1], handled && !expected[2]];
            assert_eq!(commands.map(|command| command.discharge), discharge);
        });
    }

    /// TyrSharp: a hung AI thread left the robots with their last command.
    #[test]
    fn the_link_halts_on_a_stop_or_on_silence() {
        let scene = scene(GameState::Running);
        let cfg = &scene.cfg;
        let commands = scene.run().commands;
        let latch = StopLatch::default();
        let limit = NOW + cfg.commands_timeout;
        assert_eq!(check_at_link(&commands, latch, limit, cfg), commands);
        let late = limit + Duration::from_nanos(1);
        // Silence may be a thread that hangs for a moment: the charge is kept.
        assert_eq!(check_at_link(&commands, latch, late, cfg), halt_all(TEAM, late, false));
        let mut stopped = latch;
        stopped.trip(StopReason::Operator, NOW);
        assert_eq!(check_at_link(&commands, stopped, NOW, cfg), halt_all(TEAM, NOW, true));
    }

    /// Prevents: the thread that hears the stop button hangs in a file, and the robot drives on.
    #[test]
    fn a_robot_that_nobody_could_stop_halts() {
        let mut commands = Commands { team: TEAM, time: NOW, ..Commands::default() };
        commands.robots.insert(id(0), moving(1000.0));
        commands.robots.insert(id(1), RobotCommand::HALT_DISCHARGE);
        commands.robots.insert(id(2), RobotCommand::HALT);
        let held = hold_still(&commands);
        assert_eq!((held.team, held.time, held.robots.len()), (TEAM, NOW, 3));
        assert_eq!(held.robots.get(id(0)), Some(&RobotCommand::HALT), "and keeps its charge");
        assert_eq!(held.robots.get(id(1)), Some(&RobotCommand::HALT_DISCHARGE));
        assert_eq!(held.robots.get(id(2)), Some(&RobotCommand::HALT));
    }

    /// TyrSharp: closing the window ended the threads and sent nothing.
    #[test]
    fn the_final_halt_reaches_every_robot() {
        let commands = halt_all(TEAM, NOW, true);
        assert_eq!((commands.team, commands.time), (TEAM, NOW));
        assert_eq!(commands.robots.len(), MAX_ROBOTS);
        assert!(commands.robots.iter().all(|(_, command)| *command == RobotCommand::HALT_DISCHARGE));
        let kept = halt_all(TEAM, NOW, false);
        assert!(kept.robots.iter().all(|(_, command)| *command == RobotCommand::HALT));
    }

    /// TyrSharp discharged on every halt and sent nothing to a robot it did not see. Here a
    /// robot that is not seen halts, so the charge must not go with every halt.
    #[test]
    fn only_people_on_the_field_discharge() {
        let robot =
            |out: &Arbitrated, id: RobotId| *out.commands.robots.get(id).expect("every id has a command");
        // The referee's halt, a referee that went silent and none at all.
        for game in [GameState::Halt, GameState::Lost, GameState::Unknown] {
            let out = scene(game).run();
            assert_eq!(out.overruled[AI.index()], Some(HaltCause::Referee), "{game:?}");
            assert_eq!(robot(&out, AI), RobotCommand::HALT_DISCHARGE, "{game:?}");
        }
        // The emergency stop: every robot, whoever owns it.
        let mut stopped = scene(GameState::Running);
        stopped.latch.trip(StopReason::Operator, NOW);
        let out = stopped.run();
        assert!(RobotId::all().all(|id| robot(&out, id) == RobotCommand::HALT_DISCHARGE));
        // Vision lost: the robots halt and keep their charge.
        let mut blind = scene(GameState::Running);
        blind.world.time = NOW - blind.cfg.world_timeout - Duration::from_nanos(1);
        let out = blind.run();
        assert_eq!(out.overruled[AI.index()], Some(HaltCause::StaleWorld));
        assert_eq!(robot(&out, AI), RobotCommand::HALT);
        // The AI gave no command for a robot, as it does for one that vision does not see.
        let mut absent = scene(GameState::Running);
        absent.ai.robots.remove(AI);
        let out = absent.run();
        assert_eq!(out.overruled[AI.index()], Some(HaltCause::NoCommand));
        assert_eq!(robot(&out, AI), RobotCommand::HALT);
        // A robot that the AI tells to stand still is not overruled and keeps its charge.
        let mut still = scene(GameState::Running);
        still.ai.robots.insert(AI, RobotCommand::HALT);
        let out = still.run();
        assert_eq!((out.overruled[AI.index()], robot(&out, AI)), (None, RobotCommand::HALT));
        // A team that is switched off, although it said to move just before.
        let mut off = scene(GameState::Running);
        off.run = false;
        assert_eq!(robot(&off.run(), AI), RobotCommand::HALT_DISCHARGE);
    }

    /// Prevents: vision dies, the referee calls a halt so that people can go to the cameras, and the
    /// kickers stay charged because the robots halt for the vision already. The same with a
    /// controller that went silent.
    #[test]
    fn a_halt_discharges_whatever_else_is_wrong() {
        for game in [GameState::Halt, GameState::Lost] {
            for ignores in [false, true] {
                let mut blind = scene(game);
                blind.cfg.manual_ignores_halt = ignores;
                blind.world.time = after(blind.cfg.world_timeout);
                let out = blind.run();
                assert_eq!(blind.causes()[..2], [Some(HaltCause::StaleWorld); 2]);
                for id in [AI, MANUAL] {
                    assert_eq!(out.commands.robots.get(id), Some(&RobotCommand::HALT_DISCHARGE), "{game:?}");
                }

                let mut alone = scene(game);
                alone.cfg.manual_ignores_halt = ignores;
                alone.manual.time = after(alone.cfg.manual_timeout);
                let out = alone.run();
                assert_eq!(alone.causes()[1..], [Some(HaltCause::ManualTimeout); 2]);
                for id in ALL_KINDS {
                    assert_eq!(out.commands.robots.get(id), Some(&RobotCommand::HALT_DISCHARGE), "{game:?}");
                }
            }
        }
        // Without the referee's halt each of them keeps the charge.
        let mut both = scene(GameState::Running);
        both.world.time = after(both.cfg.world_timeout);
        both.manual.time = after(both.cfg.manual_timeout);
        assert!(both.run().commands.robots.iter().all(|(_, command)| *command == RobotCommand::HALT));
    }

    /// TyrSharp: one exception in a tick ended the process, without a halt.
    #[test]
    fn repeated_panics_trip_the_latch() {
        let cfg = SafetyCfg::default();
        let limit = cfg.panic_limit as i64;
        let tick = Duration::from_millis(10);
        // Every tick, every second tick, and one now and then for as long as a match lasts, when
        // each panic costs the module its state.
        for spacing in [tick, tick * 2, Duration::from_millis(2010), Duration::from_secs(14)] {
            let latch = SharedLatch::default();
            let mut panics = PanicCount::default();
            for n in 1..limit {
                latch.tick_panicked(&mut panics, NOW + spacing * n, &cfg);
                assert!(!latch.get().is_set(), "{n} at {spacing}");
            }
            let last = NOW + spacing * limit;
            latch.tick_panicked(&mut panics, last, &cfg);
            assert_eq!(latch.get().stop, Some(Stop { reason: StopReason::Panics, time: last }), "{spacing}");
            assert!(latch.rearm(last));
            latch.tick_panicked(&mut panics, last + tick, &cfg);
            assert!(latch.get().is_set(), "re-armed, not repaired");
        }
        // Fewer than that only halt for their tick.
        let (latch, mut panics) = (SharedLatch::default(), PanicCount::default());
        for n in 1..100 {
            latch.tick_panicked(&mut panics, NOW + (cfg.panic_window + tick) * n, &cfg);
            assert!(!latch.get().is_set());
        }
        assert_eq!(panics.total, 99);
    }

    /// Prevents: a limit larger than what can be counted never stops anything.
    #[test]
    fn every_panic_limit_can_be_reached() {
        for limit in [0, 1, MAX_PANIC_LIMIT as u32, u32::MAX] {
            let cfg = SafetyCfg { panic_limit: limit, ..SafetyCfg::default() };
            let (latch, mut panics) = (SharedLatch::default(), PanicCount::default());
            for n in 1..=MAX_PANIC_LIMIT {
                assert_eq!(latch.get().is_set(), n > limit.max(1) as usize, "{limit} after {}", n - 1);
                latch.tick_panicked(&mut panics, NOW, &cfg);
            }
            assert!(latch.get().is_set(), "{limit}");
        }
    }
}
