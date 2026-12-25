//! The in-process driver: the simulator and the stack in one loop on virtual time.
//!
//! No sockets, no threads and no clock, so a run is as fast as the machine allows and the same
//! [`Scenario`] gives the same run on the same binary, bit for bit. Two seeds decide everything random:
//! [`Scenario::seed`] what the simulator does, and `cfg.shell.seed` the planners of both teams.
//! [`Scenario::seeded`] sets both.
//!
//! ```no_run
//! use base::{Duration, TeamColor};
//! use jobs::Jobs;
//! use tyr::simdrive::{RefereeOrder, Scenario, line_up, start, step, truth};
//!
//! let scenario = Scenario {
//!     play: [true, false],
//!     robots: line_up(base::field::Division::A, 6),
//!     referee: vec![(Duration::ZERO, RefereeOrder::Stop)],
//!     ..Scenario::default()
//! };
//! let mut run = start(&scenario, Jobs::inline());
//! while step(&mut run) {
//!     let truth = truth(&run);
//!     for (id, robot) in truth.robots[TeamColor::Yellow.index()].iter() {
//!         assert!(robot.velocity.length() < 1500.0, "robot {id} at {}", truth.time);
//!     }
//! }
//! ```
//!
//! # One step
//!
//! A step is one tick period of the teams:
//!
//! 1. The commands of the tick before go to the simulator, which moves on to the time of this tick.
//!    How long commands and frames travel is the simulator's to say (`realism.command_delay` and
//!    `realism.vision_delay`); the driver adds nothing.
//! 2. Perception runs once for each moment at which packets arrived, with that moment as its time. So
//!    it can run several times in a step, or not at all. After 20 ms without a packet it runs with none.
//! 3. Each team that is played ticks on the newest world: yellow, then blue.
//!
//! # Where live differs
//!
//! - Live, perception and the teams are threads, so a tick can fall anywhere between two packets, and
//!   steps take time. Here a step takes none, and a packet that arrives at the very time of a tick is
//!   seen by that tick. Live allows that order too.
//! - Live, a packet waits while perception is busy, and shares a step with those that come meanwhile.
//!   Here only packets of the same moment share one.
//! - Commands start on their way at the time of their tick, and not after the tick has run. What a tick
//!   takes in reality can go into `realism.command_delay`.
//! - A team that is played sends in every tick, also while its AI is off and nobody holds a robot, and to
//!   every robot on the field. Live, both end a while (`safety.final_halt`) after the last halt.
//! - Nobody watches for hanging threads, since there are none.
//!
//! The rest is the same code. Camera frames are the bytes that the simulator would send over UDP, and the
//! referee's packets are encoded and decoded like real ones. Mirroring happens in
//! [`team_step`](crate::pipeline::team_step), so commands come out in the world frame, and the last check is
//! [`check_at_link`]. The simulator turns commands into what a robot gets with the arithmetic of
//! `io::convert::sim_control` and the limits in [`Cfg::link`].
//!
//! # Panics in a tick
//!
//! They are handled as live: the module starts afresh and too many of them set the stop. The run goes on,
//! so a test should look at [`panics`] at the end.
//!
//! # Recording
//!
//! [`start_recorded`] records what a live run does, and [`replay`](crate::replay) repeats it. The
//! simulator's settings are not part of [`Cfg`], so they are recorded as changes of configuration version
//! 1, for people: each that is not at its default, under `sim`, the seed included.

use std::path::{Path, PathBuf};

use base::field::Division;
use base::ids::{RobotId, TeamColor};
use base::msg::shell::Operator;
use base::msg::{Commands, Feedback, Manual};
use base::time::{Duration, Timestamp};
use base::{Angle, RobotArray, Vec2};
use config::{Change, Config as _};
use io::convert::expire;
use jobs::Jobs;
use proto::Message as _;
use proto::referee::{Command, Point, Stage};
use record::recorder::{Producer, Recorder};
use record::store::{ConfigPart, Error, SegmentSize};
use sim::adapter::{Input, Output, Sim};
use sim::{SimConfig, World};
use sim_net::datagrams::{self, Datagrams};

pub use sim::adapter::{BallTruth, Event, Truth};

use crate::headless::{Headless, referee_packet};
use crate::modules::{Modules, Roles};
use crate::pipeline::{FEEDBACK_AGE, SILENCE};
use crate::safety::{PanicCount, SharedLatch, check_at_link};
use crate::session;
use crate::shell_cfg::Cfg;
use crate::streams::{HEADLESS_ROOM, Source};

/// The stack time at which every run starts, the first moment of 2025. Any time would do that
/// a referee's packet can carry.
pub const START: Timestamp = Timestamp::from_nanos(1_735_689_600_000_000_000);

/// The version of [`Scenario::cfg`] in the recording.
const CONFIG_VERSION: u64 = 1;

/// How long after its last packet the referee sends the next one.
const REFEREE_INTERVAL: Duration = Duration::from_millis(25);

/// Everything that decides a run.
///
/// The default is an empty field of division A with the ball in the centre, no referee, both teams
/// played by the real modules, and 10 s.
#[derive(Clone, Debug)]
pub struct Scenario {
    /// Of the simulator; it replaces the one in `sim`. The stack has its own, `cfg.shell.seed`.
    pub seed: u64,
    /// Which teams our stack plays, by [`TeamColor::index`]. The robots of another team stand still.
    pub play: [bool; 2],
    pub cfg: Cfg,
    /// The simulator's settings. Its `initial_robots_per_team` is ignored: `robots` says who is there.
    pub sim: SimConfig,
    pub division: Division,
    /// By [`TeamColor::index`].
    pub robots: [RobotArray<Placed>; 2],
    /// At rest. The simulator always has a ball, so `None` puts it in a corner behind the field and
    /// has the cameras miss it in every frame (`realism.missing_ball_detections` is 1). A test that
    /// brings it in later has to set that back.
    pub ball: Option<Vec2>,
    /// What the referee says and when, in time since the start and in any order. Before the first of
    /// these there is no referee, and with none there never is one.
    pub referee: Vec<(Duration, RefereeOrder)>,
    /// What else its packets say from the first one on. Orders can change it.
    pub referee_setup: RefereeSetup,
    pub duration: Duration,
    /// The real vision, referee and AI, or the stand-ins that the shell's own tests use.
    pub modules: Modules,
}

impl Default for Scenario {
    fn default() -> Self {
        Self {
            seed: 0,
            play: [true; 2],
            cfg: Cfg::default(),
            sim: SimConfig::default(),
            division: Division::A,
            robots: Default::default(),
            ball: Some(Vec2::ZERO),
            referee: vec![],
            referee_setup: RefereeSetup::default(),
            duration: Duration::from_secs(10),
            modules: Modules::Real,
        }
    }
}

impl Scenario {
    /// The default with `seed` for the simulator and for the stack.
    pub fn seeded(seed: u32) -> Self {
        let mut scenario = Self { seed: seed.into(), ..Self::default() };
        scenario.cfg.shell.seed = seed;
        scenario
    }
}

/// Where a robot stands at the start.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Placed {
    pub position: Vec2,
    pub angle: Angle,
}

/// What the referee's packets say beside the command. The stage is always the first half, and the
/// score, the cards and the timeouts are always zero.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RefereeSetup {
    /// The robot that each team named as its keeper, by [`TeamColor::index`]. It need not be on the
    /// field.
    pub keeper: [RobotId; 2],
    /// How many robots each team may have on the field, by [`TeamColor::index`]. It does not follow from
    /// [`Scenario::division`]: say 6 for a game of division B.
    pub allowed: [u8; 2],
    /// The time that a team has for a kickoff, a penalty, a free kick or a ball placement. The
    /// packets count it down from the command on, and below zero. It starts again at the normal
    /// start of a kickoff or a penalty. `None` leaves the time out of the packets.
    pub action_time: Option<Duration>,
}

/// Robot 0 keeps both goals, eleven robots are allowed in either division, and there is no action time.
impl Default for RefereeSetup {
    fn default() -> Self {
        Self { keeper: [RobotId::from_index(0); 2], allowed: [11; 2], action_time: None }
    }
}

/// What a test can have the referee say. It is no game controller and does not watch the game: a foul, a
/// goal, a ball that leaves the field or is placed, and a time that is up change nothing in what it says,
/// so a script has to stop the game and restart it. It does not remove a robot that is one too many either.
///
/// Down to `BallPlacement` they are the league's commands. The others are no new command, and what
/// they change stays so. The referee sends a packet at once for each order and goes on sending the
/// newest state every 25 ms. Before the first command the packets say halt, as those of a game
/// controller do when it starts.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum RefereeOrder {
    Halt,
    Stop,
    ForceStart,
    NormalStart,
    /// Prepares it; `NormalStart` starts it.
    Kickoff(TeamColor),
    /// Prepares it; `NormalStart` starts it.
    Penalty(TeamColor),
    FreeKick(TeamColor),
    Timeout(TeamColor),
    /// The team has to bring the ball to this place.
    BallPlacement(TeamColor, Vec2),
    /// This team has its goal on the +x side from now on. It moves no robot. Until the first one yellow
    /// has it, as in [`line_up`].
    PositiveHalf(TeamColor),
    /// See [`RefereeSetup::keeper`].
    Keeper(TeamColor, RobotId),
    /// See [`RefereeSetup::allowed`]. A yellow card takes one away.
    Allowed(TeamColor, u8),
    /// The team's free kick comes next, which a game controller says from the foul on. It stays so
    /// through a stop and a ball placement.
    FreeKickNext(TeamColor),
    /// See [`RefereeSetup::action_time`]. It holds for the commands after this order, so it goes
    /// before the free kick that it is meant for.
    ActionTime(Option<Duration>),
}

/// A run between two steps. A test may read and change what is public here.
pub struct Run {
    /// To move the ball, to take a robot off the field, or to change the realism.
    pub sim: Sim,
    /// The stack: its newest world, and its configuration, which can be changed.
    pub headless: Headless,
    /// What a person orders each team's robots to do. The driver sets the time in it at every tick, as
    /// if the person never let go.
    pub manual: [Manual; 2],
    /// Whether the AI of a team that is played is switched on. It is at the start.
    pub ai_on: [bool; 2],
    /// The emergency stop.
    pub latch: SharedLatch,
    /// What each team's robots reported, as the last tick saw it.
    pub feedback: [Feedback; 2],
    /// What each team sent after the last tick, in the world frame. It reaches the simulator in the next
    /// step.
    pub commands: [Commands; 2],
    /// The role that each team's AI gave to each robot in the last tick, with the places in it in the
    /// world frame. `None` when the AI did not run or panicked, and for a stand-in.
    pub roles: [Option<Roles>; 2],
    /// The time of the last tick.
    pub now: Timestamp,
    end: Timestamp,
    period: Duration,
    play: [bool; 2],
    referee: Referee,
    /// When perception runs if nothing arrives before.
    silent_at: Timestamp,
    /// Of perception and of each team.
    panics: [PanicCount; 3],
    out: Output,
    vision: Datagrams,
}

/// Puts everything in its place. The first tick is one period after [`START`].
pub fn start(scenario: &Scenario, jobs: Jobs) -> Run {
    begin(scenario, jobs, None)
}

/// [`start`], and records the run to a new session in `root`, which is named by `created`. Returns also
/// the recorder, to stop after the last step, and the directory of the session.
pub fn start_recorded(
    scenario: &Scenario,
    jobs: Jobs,
    root: &Path,
    created: Timestamp,
    size: SegmentSize,
) -> Result<(Run, Recorder, PathBuf), Error> {
    let session = session::begin(root, &scenario.cfg, CONFIG_VERSION, created, START, [HEADLESS_ROOM], size)?;
    let [rec] = session.producers;
    Ok((begin(scenario, jobs, Some(rec)), session.recorder, session.dir))
}

/// `rec` belongs to a session with `scenario.cfg` as [`CONFIG_VERSION`].
fn begin(scenario: &Scenario, jobs: Jobs, mut rec: Option<Producer>) -> Run {
    // Beyond any field. The walls hold it back, so it ends up in their corner.
    const OUT_OF_THE_WAY: Vec2 = Vec2::splat(100_000.0);

    let mut config = SimConfig { seed: scenario.seed, initial_robots_per_team: 0, ..scenario.sim.clone() };
    if scenario.ball.is_none() {
        config.realism.missing_ball_detections = 1.0;
    }
    let mut sim = Sim::new(World::new(config, division_to_sim(scenario.division)), START);
    if let Some(rec) = &mut rec {
        let changes = config::changes_toml(&settings(sim.world.config()));
        rec.config(ConfigPart::Change, CONFIG_VERSION, START, changes.as_bytes());
    }
    sim.place_ball(scenario.ball.unwrap_or(OUT_OF_THE_WAY), Vec2::ZERO);
    for (team, robots) in TeamColor::BOTH.into_iter().zip(&scenario.robots) {
        for (id, robot) in robots.iter() {
            sim.place_robot(team, id, robot.position, robot.angle);
        }
    }
    Run {
        sim,
        headless: Headless::new(&scenario.cfg, CONFIG_VERSION, jobs, rec, scenario.modules),
        manual: TeamColor::BOTH.map(|team| Operator::playing(team).manual),
        ai_on: [true; 2],
        latch: SharedLatch::default(),
        feedback: TeamColor::BOTH.map(|team| Feedback { team, ..Feedback::default() }),
        commands: TeamColor::BOTH.map(|team| Commands { team, ..Commands::default() }),
        roles: [None; 2],
        now: START,
        end: START + scenario.duration,
        period: scenario.cfg.shell.tick_period(),
        play: scenario.play,
        referee: Referee::new(&scenario.referee, scenario.referee_setup),
        silent_at: START + SILENCE,
        panics: Default::default(),
        out: Output::default(),
        vision: Datagrams::default(),
    }
}

/// Advances to the next tick of the teams. False when that would be after the end; nothing has
/// happened then.
pub fn step(run: &mut Run) -> bool {
    let now = run.now + run.period;
    if now > run.end {
        return false;
    }
    run.now = now;
    let cfg = *run.headless.cfg();
    // Always yellow first, since the order decides which random numbers a team gets.
    let commands = match run.play {
        [true, true] => &run.commands[..],
        [true, false] => &run.commands[..1],
        [false, true] => &run.commands[1..],
        [false, false] => &[],
    };
    let input = Input { until: now, commands };
    datagrams::step(&mut run.sim, &input, &datagrams::link(&cfg.link), &mut run.out, &mut run.vision);
    perceive(run, &cfg);
    for team in TeamColor::BOTH {
        if run.play[team.index()] {
            tick(run, team, &cfg);
        }
    }
    true
}

/// Where everything really was at the last tick, without the noise and the delay of the cameras.
pub fn truth(run: &Run) -> Truth {
    run.sim.truth()
}

/// What happened in the simulation during the last step, in order.
pub fn events(run: &Run) -> &[Event] {
    &run.out.events
}

/// Of everything the stack put out so far: worlds, commands and arbitrated commands.
pub fn hash(run: &Run) -> u64 {
    run.headless.hash()
}

/// How many ticks of perception and of the teams have panicked.
pub fn panics(run: &Run) -> u32 {
    run.panics.iter().map(|count| count.total).sum()
}

/// `count` robots for each team, with ids from 0, in the simulator's usual formation: blue on the -x
/// side and yellow on the +x side, each in its own half, with robot 0 in front of its goal.
pub fn line_up(division: Division, count: u8) -> [RobotArray<Placed>; 2] {
    let config = SimConfig { initial_robots_per_team: count, ..SimConfig::default() };
    let truth = Sim::new(World::new(config, division_to_sim(division)), START).truth();
    truth.robots.map(|robots| {
        let mut placed = RobotArray::new();
        for (id, robot) in robots.iter() {
            placed.insert(id, Placed { position: robot.position, angle: robot.angle });
        }
        placed
    })
}

/// Everything that arrived since the last tick.
fn perceive(run: &mut Run, cfg: &Cfg) {
    let mut frames = run.vision.iter().peekable();
    loop {
        let frame = frames.peek().map_or(Timestamp::MAX, |&(arrival, _)| arrival);
        let at = run.silent_at.min(frame).min(run.referee.next());
        if at > run.now {
            return;
        }
        while let Some((arrival, bytes)) = frames.next_if(|&(arrival, _)| arrival <= at) {
            run.headless.feed(Source::Vision, arrival, bytes);
        }
        while run.referee.next() <= at {
            let (arrival, bytes) = run.referee.send();
            run.headless.feed(Source::Referee, arrival, bytes);
        }
        if run.headless.perceive(at).is_err() {
            run.latch.tick_panicked(&mut run.panics[0], at, &cfg.shell.safety);
        }
        run.silent_at = at + SILENCE;
    }
}

fn tick(run: &mut Run, team: TeamColor, cfg: &Cfg) {
    let (i, now, safety) = (team.index(), run.now, &cfg.shell.safety);
    if !run.manual[i].orders.is_empty() {
        run.manual[i].time = now;
    }
    let operator = Operator { manual: run.manual[i], latch: run.latch.get(), run: run.ai_on[i] };
    run.feedback[i] = run.out.feedback[i];
    expire(&mut run.feedback[i], now, FEEDBACK_AGE);
    let out = run.headless.tick_team(team, now, &operator, &run.feedback[i]);
    if out.panic.is_some() {
        run.latch.tick_panicked(&mut run.panics[1 + i], now, safety);
    }
    run.roles[i] = out.roles;
    run.commands[i] = check_at_link(&out.arbitrated.commands, run.latch.get(), now, safety);
}

/// The sender of the referee's packets.
struct Referee {
    /// Oldest first.
    orders: Vec<(Timestamp, RefereeOrder)>,
    /// How many of them were sent.
    sent: usize,
    /// When it repeats itself. Never, until the first order.
    repeat_at: Timestamp,
    command: Command,
    counter: u32,
    command_time: Timestamp,
    /// The command that is announced.
    next_command: Option<Command>,
    place: Option<Vec2>,
    positive_half: TeamColor,
    setup: RefereeSetup,
    /// When the time for the action of the command is up, if it has one.
    action_end: Option<Timestamp>,
    bytes: Vec<u8>,
}

impl Referee {
    fn new(script: &[(Duration, RefereeOrder)], setup: RefereeSetup) -> Self {
        let at = |&(time, order): &(Duration, RefereeOrder)| (START + time.max(Duration::ZERO), order);
        let mut orders: Vec<_> = script.iter().map(at).collect();
        // Stable, so orders of the same time keep theirs.
        orders.sort_by_key(|&(time, _)| time);
        Self {
            command_time: orders.first().map_or(START, |&(time, _)| time),
            orders,
            sent: 0,
            repeat_at: Timestamp::MAX,
            command: Command::Halt,
            counter: 0,
            next_command: None,
            place: None,
            positive_half: TeamColor::Yellow,
            setup,
            action_end: None,
            bytes: vec![],
        }
    }

    /// The time of the next packet.
    fn next(&self) -> Timestamp {
        self.orders.get(self.sent).map_or(self.repeat_at, |&(time, _)| time.min(self.repeat_at))
    }

    /// That packet. It takes one order at most, so that the stack hears of each: a kickoff and
    /// its normal start at the same time come out as two packets.
    fn send(&mut self) -> (Timestamp, &[u8]) {
        let now = self.next();
        if let Some(&(_, order)) = self.orders.get(self.sent).filter(|&&(time, _)| time <= now) {
            self.sent += 1;
            self.obey(order, now);
        }
        self.repeat_at = now + REFEREE_INTERVAL;
        let stage = Stage::NormalFirstHalf;
        let mut packet = referee_packet(self.command, stage, self.counter, self.command_time, now);
        packet.next_command = self.next_command.map(Into::into);
        packet.designated_position = self.place.map(|place| Point { x: place.x, y: place.y });
        packet.blue_team_on_positive_half = Some(self.positive_half == TeamColor::Blue);
        for (i, team) in [&mut packet.yellow, &mut packet.blue].into_iter().enumerate() {
            team.goalkeeper = self.setup.keeper[i].get().into();
            team.max_allowed_bots = Some(self.setup.allowed[i].into());
        }
        packet.current_action_time_remaining = self.action_end.map(|end| (end - now).as_nanos() / 1000);
        self.bytes.clear();
        packet.encode(&mut self.bytes).expect("a vector grows as needed");
        (now, &self.bytes)
    }

    fn obey(&mut self, order: RefereeOrder, now: Timestamp) {
        let of = |team, yellow, blue| if team == TeamColor::Yellow { yellow } else { blue };
        let mut place = None;
        let prepared = matches!(
            self.command,
            Command::PrepareKickoffYellow
                | Command::PrepareKickoffBlue
                | Command::PreparePenaltyYellow
                | Command::PreparePenaltyBlue
        );
        let timed = match order {
            RefereeOrder::Kickoff(_)
            | RefereeOrder::Penalty(_)
            | RefereeOrder::FreeKick(_)
            | RefereeOrder::BallPlacement(..) => true,
            RefereeOrder::NormalStart => prepared,
            _ => false,
        };
        self.command = match order {
            RefereeOrder::Halt => Command::Halt,
            RefereeOrder::Stop => Command::Stop,
            RefereeOrder::ForceStart => Command::ForceStart,
            RefereeOrder::NormalStart => Command::NormalStart,
            RefereeOrder::Kickoff(team) => {
                of(team, Command::PrepareKickoffYellow, Command::PrepareKickoffBlue)
            }
            RefereeOrder::Penalty(team) => {
                of(team, Command::PreparePenaltyYellow, Command::PreparePenaltyBlue)
            }
            RefereeOrder::FreeKick(team) => of(team, Command::DirectFreeYellow, Command::DirectFreeBlue),
            RefereeOrder::Timeout(team) => of(team, Command::TimeoutYellow, Command::TimeoutBlue),
            RefereeOrder::BallPlacement(team, target) => {
                place = Some(target);
                of(team, Command::BallPlacementYellow, Command::BallPlacementBlue)
            }
            RefereeOrder::PositiveHalf(team) => {
                self.positive_half = team;
                return;
            }
            RefereeOrder::Keeper(team, id) => {
                self.setup.keeper[team.index()] = id;
                return;
            }
            RefereeOrder::Allowed(team, count) => {
                self.setup.allowed[team.index()] = count;
                return;
            }
            RefereeOrder::FreeKickNext(team) => {
                self.next_command = Some(of(team, Command::DirectFreeYellow, Command::DirectFreeBlue));
                return;
            }
            RefereeOrder::ActionTime(time) => {
                self.setup.action_time = time;
                return;
            }
        };
        if !matches!(order, RefereeOrder::Stop | RefereeOrder::BallPlacement(..)) {
            self.next_command = None;
        }
        self.place = place;
        self.counter += 1;
        self.command_time = now;
        self.action_end = self.setup.action_time.filter(|_| timed).map(|time| now + time);
    }
}

fn division_to_sim(division: Division) -> sim::field::Division {
    match division {
        Division::A => sim::field::Division::A,
        Division::B => sim::field::Division::B,
    }
}

/// The simulator's settings that are not at their defaults, but for the number of robots: the scenario
/// places them, whatever that one says.
fn settings(cfg: &SimConfig) -> Vec<Change> {
    let initial_robots_per_team = SimConfig::default().initial_robots_per_team;
    let cfg = SimConfig { initial_robots_per_team, ..cfg.clone() };
    let tree = config::toml::Item::Value(cfg.to_toml());
    let changed = |entry: config::Entry| {
        let value = entry.path.split('.').try_fold(&tree, |item, key| item.get(key))?;
        let new = value.to_string();
        (new != entry.default).then(|| Change {
            path: format!("sim.{}", entry.path),
            old: entry.default,
            new,
            source: config::Source::Edit,
            restart: entry.restart,
        })
    };
    config::schema::<SimConfig>().into_iter().filter_map(changed).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_was_changed_is_written_down() {
        assert_eq!(settings(&SimConfig::default()), []);
        let mut cfg = SimConfig { seed: 7, initial_robots_per_team: 3, ..SimConfig::default() };
        cfg.realism.vision_delay = 0.5;
        let changes = settings(&cfg);
        let texts: Vec<_> =
            changes.iter().map(|c| (c.path.as_str(), c.old.as_str(), c.new.as_str())).collect();
        assert_eq!(texts, [("sim.seed", "0", "7"), ("sim.realism.vision_delay", "0.022", "0.5")]);
    }

    /// What a game controller would do that has the counter and the times right, whatever the order in
    /// the script.
    #[test]
    fn the_referee_sends_every_order_once_and_repeats_itself() {
        let ms = Duration::from_millis;
        let place = Vec2::new(-1500.0, 250.0);
        let script = [
            (ms(60), RefereeOrder::NormalStart),
            (ms(10), RefereeOrder::PositiveHalf(TeamColor::Blue)),
            (ms(60), RefereeOrder::BallPlacement(TeamColor::Yellow, place)),
            (ms(10), RefereeOrder::Kickoff(TeamColor::Yellow)),
        ];
        let mut referee = Referee::new(&script, RefereeSetup::default());
        let mut sent = vec![];
        while referee.next() <= START + ms(90) {
            let (at, bytes) = referee.send();
            let packet = io::convert::referee(&proto::referee::decode(bytes).unwrap(), at).unwrap();
            let since = |time: base::msg::raw::SourceTime| (time.as_nanos() - START.as_nanos()) / 1_000_000;
            assert_eq!(since(packet.sent) * 1_000_000, (at - START).as_nanos());
            assert_eq!(packet.positive_half, Some(TeamColor::Blue));
            let place = packet.designated_position;
            sent.push((
                since(packet.sent),
                packet.command,
                packet.command_counter,
                since(packet.command_time),
                place,
            ));
        }
        use base::msg::raw::Command::{BallPlacement, Halt, NormalStart, PrepareKickoff};
        let team = TeamColor::Yellow;
        let expected = [
            (10, Halt, 0, 10, None),
            (10, PrepareKickoff { team }, 1, 10, None),
            (35, PrepareKickoff { team }, 1, 10, None),
            (60, NormalStart, 2, 60, None),
            (60, BallPlacement { team }, 3, 60, Some(place)),
            (85, BallPlacement { team }, 3, 60, Some(place)),
        ];
        assert_eq!(sent, expected);
        assert_eq!(Referee::new(&[], RefereeSetup::default()).next(), Timestamp::MAX);
    }

    #[test]
    fn a_free_kick_is_announced_until_it_is_given() {
        let (ms, team) = (Duration::from_millis, TeamColor::Blue);
        let script = [
            (ms(0), RefereeOrder::FreeKickNext(team)),
            (ms(0), RefereeOrder::Stop),
            (ms(10), RefereeOrder::BallPlacement(team, Vec2::ZERO)),
            (ms(20), RefereeOrder::Stop),
            (ms(30), RefereeOrder::FreeKick(team)),
        ];
        let mut referee = Referee::new(&script, RefereeSetup::default());
        let announced: Vec<_> = (0..script.len())
            .map(|_| {
                let (at, bytes) = referee.send();
                io::convert::referee(&proto::referee::decode(bytes).unwrap(), at).unwrap().next_command
            })
            .collect();
        let next = Some(base::msg::raw::Command::FreeKick { team });
        assert_eq!(announced, [next, next, next, next, None]);
    }
}
