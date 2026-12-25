//! The real modules in the shell: a short game in virtual time, played by both teams.
//!
//! It asserts what the shell promises, that a recording comes out the same and that a tick does
//! not allocate. How well they play is for the tests of the modules.
// clippy.toml allows it inside `#[test]` functions, but not in the helpers beside them.
#![allow(clippy::unwrap_used, clippy::print_stderr)]

mod common;

use std::collections::BTreeSet;
use std::path::Path;
use std::time::Instant;

use base::ids::{Module, TeamColor};
use base::msg::shell::Operator;
use base::msg::{
    BallModel, BallState, Commands, Facing, Feedback, GameState, Kick, Manual, ManualOrder, RobotCommand,
    RobotFeedback,
};
use base::time::Duration;
use base::{Angle, Vec2};
use jobs::Jobs;
use proto::Message as _;
use proto::referee::{Command, Point, Stage};
use proto::vision::{GeometryData, GeometryFieldSize};
use record::reader::{Body, Reader, StreamId};
use record::schema::Value;
use tyr::headless::{Headless, referee_packet, vision_packet};
use tyr::modules::{Ai, Modules, Referee, Vision};
use tyr::pipeline::{
    Perception, Team, TeamInput, TeamOutput, World, perception_packet, perception_record, perception_step,
    team_record, team_step,
};
use tyr::replay::{self, Options};
use tyr::session;
use tyr::shell_cfg::Cfg;
use tyr::streams::{PERCEPTION_ROOM, Source, TEAM_ROOM};

use common::{BLUE, Dir, START, YELLOW, at, id, recording};

#[global_allocator]
static ALLOC: testkit::CountingAlloc = testkit::CountingAlloc;

/// When each command of the referee begins, in milliseconds. A free kick for one team, a
/// placement and a penalty each run other code of the AI.
const SCRIPT: [(i64, Command); 11] = [
    (0, Command::Halt),
    (300, Command::Stop),
    (1000, Command::PrepareKickoffYellow),
    (2000, Command::NormalStart),
    (4500, Command::Stop),
    (5000, Command::DirectFreeBlue),
    (6000, Command::ForceStart),
    (7000, Command::BallPlacementYellow),
    (8000, Command::PreparePenaltyBlue),
    (8800, Command::NormalStart),
    (9500, Command::TimeoutYellow),
];
const LENGTH: i64 = 10_000;
/// Of each team, as many as division A allows.
const ROBOTS: usize = 11;
/// The cameras and perception. The teams tick every second time.
const STEP: i64 = 5;
/// The teams change ends in the stop.
const ENDS_CHANGE: i64 = 4700;
/// Blue is switched off for a while in open play, when only a robot in a person's hands moves.
const BLUE_OFF: std::ops::Range<i64> = 6200..6400;

/// Robots do what they are told, and the ball rolls and is kicked. Nothing collides.
struct Game {
    /// By [`TeamColor::index`].
    robots: [[(Vec2, Angle); ROBOTS]; 2],
    ball: BallState,
    /// How far each team's robots have driven, mm.
    driven: [f32; 2],
    kicks: u32,
}

impl Game {
    fn new() -> Self {
        let place = |side: f32| {
            std::array::from_fn(|i| {
                let position = Vec2::new(side * (700.0 + 450.0 * i as f32), 600.0 * (i % 5) as f32 - 1200.0);
                (position, Angle::ZERO)
            })
        };
        Self { robots: [place(1.0), place(-1.0)], ball: BallState::default(), driven: [0.0; 2], kicks: 0 }
    }

    /// What arrives at `ms`: a camera, every second time another one with it, the field once a
    /// second, and the game controller. No camera sees all robots, though some are in both.
    fn packets(&self, ms: i64) -> Vec<(Source, Vec<u8>)> {
        let now = at(ms);
        let robots: Vec<_> = TeamColor::BOTH
            .into_iter()
            .flat_map(|team| self.robots[team.index()].iter().enumerate().map(move |robot| (team, robot)))
            .map(|(team, (i, &(position, angle)))| (team, id(i), position, angle))
            .collect();
        let ball = [self.ball.position.truncate()];
        let camera = |camera, number| {
            let sees = |id: usize| if camera == 0 { id < 7 } else { id >= 5 };
            let robots: Vec<_> = robots.iter().filter(|robot| sees(robot.1.index())).copied().collect();
            vision_packet(camera, number as u32, now, &ball, &robots)
        };
        let mut first = camera(0, ms / STEP);
        if ms % 1000 == 0 {
            let field = GeometryFieldSize {
                field_length: 12_000,
                field_width: 9000,
                goal_width: 1800,
                goal_depth: 180,
                boundary_width: 300,
                ..Default::default()
            };
            first.geometry = Some(GeometryData { field, ..Default::default() });
        }
        let mut packets = vec![(Source::Vision, first.encode_to_vec())];
        if ms % (2 * STEP) == 0 {
            packets.push((Source::Vision, camera(1, ms / (2 * STEP)).encode_to_vec()));
        }
        if ms % 25 == 0 {
            let newest = SCRIPT.iter().rposition(|(from, _)| *from <= ms).unwrap();
            let (since, command) = SCRIPT[newest];
            let mut packet =
                referee_packet(command, Stage::NormalFirstHalf, newest as u32 + 1, at(since), now);
            packet.blue_team_on_positive_half = Some(ms >= ENDS_CHANGE);
            packet.designated_position = Some(Point { x: -2000.0, y: 1500.0 });
            packets.push((Source::Referee, packet.encode_to_vec()));
        }
        packets
    }

    /// `team` does what it is told for `dt`.
    fn obey(&mut self, commands: &Commands, dt: Duration) {
        /// rad/s.
        const TURN_RATE: f32 = 10.0;
        let team = commands.team.index();
        let dt = dt.as_secs_f32();
        for (id, command) in commands.robots.iter().filter(|(_, command)| !command.halt) {
            let (position, angle) = &mut self.robots[team][id.index()];
            *position += command.velocity * dt;
            self.driven[team] += command.velocity.length() * dt;
            let turn = (command.target_angle - *angle).rad().clamp(-TURN_RATE * dt, TURN_RATE * dt);
            *angle += Angle::from_rad(turn);
            let front = *position + angle.to_vec() * 90.0;
            if command.kick != Kick::None && front.distance(self.ball.position.truncate()) < 40.0 {
                self.ball.velocity = (angle.to_vec() * 3000.0).extend(0.0);
                self.ball.spin = Vec2::ZERO;
                self.kicks += 1;
            }
        }
    }

    fn roll(&mut self, dt: Duration) {
        self.ball = base::ball::predict(&self.ball, &BallModel::default(), dt);
    }
}

/// A person holds robot 1 of blue for a second, and while the AI is switched off too.
fn operator(team: TeamColor, ms: i64) -> Operator {
    let mut operator = Operator::playing(team);
    if team == BLUE {
        operator.run = !BLUE_OFF.contains(&ms);
        if (5500..6500).contains(&ms) {
            operator.manual = Manual { team, time: at(ms), ..Manual::default() };
            let facing = Facing::Point { point: Vec2::ZERO };
            let order = ManualOrder::GoTo { target: Vec2::new(1000.0, -3000.0), facing };
            operator.manual.orders.insert(id(1), order);
        }
    }
    operator
}

/// Plays and records the game. Returns the session, the hash of its outputs and the game.
fn play(root: &Path, seed: u32) -> (std::path::PathBuf, u64, Game) {
    let (mut h, recorder, dir) = recording(root, Jobs::inline(), Modules::Real);
    if seed != h.cfg().shell.seed {
        let mut cfg = *h.cfg();
        cfg.shell.seed = seed;
        h.set_config(&cfg, START, &[]);
    }
    let mut game = Game::new();
    let mut states = BTreeSet::new();
    for ms in (0..LENGTH).step_by(STEP as usize) {
        let now = at(ms);
        for (source, bytes) in game.packets(ms) {
            h.feed(source, now, &bytes);
        }
        let world = h.perceive(now).unwrap();
        assert_eq!(world.frame.team(YELLOW).len(), ROBOTS, "at {ms} ms");
        states.insert(match world.frame.referee.game {
            GameState::Halt => "halt",
            GameState::Stop => "stop",
            GameState::Kickoff { ready: false, .. } => "kickoff",
            GameState::Kickoff { ready: true, .. } => "kickoff ready",
            GameState::FreeKick { .. } => "free kick",
            GameState::BallPlacement { .. } => "placement",
            GameState::Penalty { .. } => "penalty",
            GameState::Timeout { .. } => "timeout",
            GameState::Running => "running",
            GameState::Unknown | GameState::Lost => panic!("no referee at {ms} ms"),
        });
        if ms % (2 * STEP) == 0 {
            for team in TeamColor::BOTH {
                let feedback = Feedback { team, ..Feedback::default() };
                let out = h.tick_team(team, now, &operator(team, ms), &feedback);
                assert_eq!(out.panic, None, "at {ms} ms");
                game.obey(&out.arbitrated.commands, Duration::from_millis(2 * STEP));
            }
        }
        game.roll(Duration::from_millis(STEP));
    }
    assert_eq!(states.len(), 9, "{states:?}");
    let (stats, result) = recorder.stop();
    result.unwrap();
    assert_eq!((stats.records_dropped, stats.records_too_large, stats.debug_dropped), (0, 0, 0));
    (dir, h.hash(), game)
}

#[test]
fn a_game_of_the_real_modules_comes_out_the_same() {
    let root = Dir::new("real-same");
    let seed = Cfg::default().shell.seed;
    let (dir, hash, game) = play(&root.0, seed);
    assert!(game.driven.iter().all(|&driven| driven > 10_000.0), "{:?}", game.driven);
    eprintln!("hash {hash:016x}, driven {:?} mm, {} kicks", game.driven, game.kicks);

    let options = Options {
        cfg: None,
        teams: None,
        from: None,
        to: None,
        record: None,
        created: START,
        modules: Modules::Real,
    };
    let workers = Jobs::new(2, "worker", Some(|_| guard::guard_worker()));
    for jobs in [Jobs::inline(), workers] {
        let report = replay::run(&dir, &options, jobs).unwrap();
        assert!(report.passed(), "{report}");
        assert_eq!((report.hash, report.panics), (hash, 0));
        let ticks = (LENGTH / (2 * STEP)) as u64;
        assert_eq!((report.perception_ticks, report.team_ticks), (2 * ticks, [ticks; 2]));
        // The worlds, and in every tick of a team its commands, its roles and what was sent.
        assert_eq!(report.compared, 2 * ticks + 2 * 3 * ticks);
    }
    // From the middle too: in play, in the kick before the penalty and right after it.
    for (ms, began) in [(3000, 2000), (7990, 6000), (8000, 8000)] {
        let from = Options { from: Some(Duration::from_millis(ms)), ..options.clone() };
        let report = replay::run(&dir, &from, Jobs::inline()).unwrap();
        assert!(report.passed(), "{ms}: {report}");
        assert_eq!((report.began, report.afresh.len()), (Some(Duration::from_millis(began)), 0));
        assert_eq!(report.perception_ticks as i64, (LENGTH - began) / STEP - 1);
    }
    assert_eq!(play(&root.0, seed).1, hash, "the same game from scratch");

    // The largest seed there is, so that a recording can hold them all.
    let (other, other_hash, _) = play(&root.0, u32::MAX);
    assert_ne!(other_hash, hash, "the seed reaches the planner");
    let report = replay::run(&other, &options, Jobs::inline()).unwrap();
    assert_eq!(report.config_problems, Vec::<String>::new());
    assert!(report.passed() && report.hash == other_hash, "{report}");
    let stand_ins = Options { modules: Modules::StandIn, ..options };
    assert!(!replay::run(&dir, &stand_ins, Jobs::inline()).unwrap().passed());
}

/// Prevents: a viewer, which does not have the type, cannot tell what the robots were there for, or
/// shows the places in the roles of a team that saw the field turned on the wrong side.
#[test]
fn the_roles_can_be_read_without_their_type() {
    let root = Dir::new("real-roles");
    let (dir, ..) = play(&root.0, Cfg::default().shell.seed);
    let reader = Reader::open(&dir).unwrap();
    let ty = reader.types().iter().find(|ty| ty.schema.name == "Roles").unwrap().number;
    let mut seen = BTreeSet::new();
    let mut waiting = 0;
    for team in TeamColor::BOTH {
        let ticks = reader.stream(StreamId::message(Module::Soccer as u8, Some(team), ty));
        assert_eq!(ticks.len() as i64, LENGTH / (2 * STEP));
        for &number in ticks {
            let Body::Message(message) = reader.get(number).unwrap().body else { panic!() };
            let value = message.decode().unwrap();
            let Some(Value::Robots(robots)) = value.field("robots") else { panic!("{value:?}") };
            for (_, role) in robots {
                let Value::Enum { variant, .. } = role else { panic!("{role:?}") };
                seen.insert(variant.to_string());
                // At its kickoff yellow waits in its own half, which is +x.
                if team == YELLOW && *variant == "Waiter" {
                    let Some(&Value::F32(x)) = role.field("target").and_then(|at| at.field("x")) else {
                        panic!("{role:?}")
                    };
                    assert!(x > 0.0, "{role:?}");
                    waiting += 1;
                }
            }
        }
    }
    for role in ["Goalie", "Defender", "Attacker", "CircleBall", "BallPlacer", "PenaltyKicker"] {
        assert!(seen.contains(role), "no {role} in {seen:?}");
    }
    assert!(waiting > 100, "{waiting}");
}

/// The AI of yellow is off while the game runs, and a person has robot 1 take the ball, which is a metre
/// ahead of it. Returns what the AI says in the end, not the arbiter, who halts everybody else anyway.
/// `contact` is whether the robot reports that it has the ball already.
fn capture_with_the_ai_off(contact: bool) -> [RobotCommand; 3] {
    let mut h = Headless::new(&Cfg::default(), 1, Jobs::inline(), None, Modules::Real);
    let robots: Vec<_> =
        (0..3).map(|i| (YELLOW, id(i), Vec2::new(0.0, 1000.0 * i as f32), Angle::ZERO)).collect();
    let mut operator = Operator { run: false, ..Operator::playing(YELLOW) };
    operator.manual.orders.insert(id(1), ManualOrder::Capture);
    let mut feedback = Feedback { team: YELLOW, ..Feedback::default() };
    let mut last = None;
    for ms in (0..200).step_by(10) {
        let now = at(ms);
        let frame = vision_packet(0, ms as u32 / 10, now, &[Vec2::new(1000.0, 1000.0)], &robots);
        let referee = referee_packet(Command::ForceStart, Stage::NormalFirstHalf, 1, at(0), now);
        h.feed(Source::Vision, now, &frame.encode_to_vec());
        h.feed(Source::Referee, now, &referee.encode_to_vec());
        h.perceive(now).unwrap();
        operator.manual.time = now;
        let report = RobotFeedback { time: now, ball_contact: contact, ..RobotFeedback::default() };
        feedback.robots.insert(id(1), report);
        let out = h.tick_team(YELLOW, now, &operator, &feedback);
        assert_eq!(out.panic, None);
        assert!(out.roles.is_some_and(|roles| roles.robots.is_empty()), "nobody plays: {:?}", out.roles);
        last = out.commands;
    }
    let commands = last.unwrap().robots;
    [0, 1, 2].map(|i| *commands.get(id(i)).unwrap())
}

/// Prevents: an AI that is switched off plays with the robots that nobody holds, and only the arbiter
/// keeps them still.
#[test]
fn the_real_ai_that_is_off_moves_only_the_robots_that_are_held() {
    let [before, held, after] = capture_with_the_ai_off(false);
    assert!(held.velocity.x > 100.0, "{held:?}");
    assert!(before.halt && after.halt, "{before:?} {after:?}");
}

/// Prevents: the real AI does not hear what the robots report.
#[test]
fn the_real_ai_knows_which_robot_has_the_ball() {
    let [_, held, _] = capture_with_the_ai_off(true);
    assert!(held.velocity.length() < 1.0, "it has the ball already: {held:?}");
}

/// How long the steps of perception and the ticks of the teams took, and then how long it took to record
/// each.
type Times = [Vec<std::time::Duration>; 4];

/// Plays the game with the pipeline's own functions, as the threads of the live driver do. After
/// the first ticks `tick` runs each step, to check it.
fn step_through(name: &str, workers: usize, mut check: impl FnMut(&mut dyn FnMut())) -> Times {
    guard::install_hook();
    let dir = Dir::new(name);
    let (cfg, size) = (Cfg::default(), record::store::SegmentSize { bytes: 32 << 20, rows: 4096 });
    let rooms = [PERCEPTION_ROOM, TEAM_ROOM, TEAM_ROOM];
    let started = session::begin(&dir.0, &cfg, 1, START, START, rooms, size).unwrap();
    let [mut for_perception, for_yellow, for_blue] = started.producers;
    let mut perception = Perception::new(Some(&for_perception), Modules::Real);
    let mut world = World::default();
    let mut teams = [(YELLOW, for_yellow), (BLUE, for_blue)].map(|(color, rec)| {
        let team = Team::new(color, Some(&rec), Modules::Real);
        (team, TeamOutput::default(), rec)
    });
    let mut jobs = Jobs::new(workers, "worker", Some(|_| guard::guard_worker()));
    let mut game = Game::new();
    let mut times = Times::default();
    for ms in (0..LENGTH).step_by(STEP as usize) {
        let now = at(ms);
        for (source, bytes) in game.packets(ms) {
            for_perception.wait_for_room();
            perception_packet(&mut perception, source, now, &bytes, Some(&mut for_perception));
        }
        for_perception.wait_for_room();
        let mut step = || {
            let start = Instant::now();
            perception_step(&mut perception, now, now, &cfg, 1, &mut world).unwrap();
            let took = start.elapsed();
            perception_record(&mut perception, now, Some(&mut for_perception));
            [took, start.elapsed() - took]
        };
        let mut took = <[std::time::Duration; 2]>::default();
        // Some systems set up locks and thread-locals at their first use.
        if ms == 0 {
            took = step()
        } else {
            check(&mut || took = step())
        }
        times[0].push(took[0]);
        times[2].push(took[1]);

        if ms % (2 * STEP) == 0 {
            for (team, out, rec) in &mut teams {
                let color = team.color;
                let (operator, feedback) =
                    (operator(color, ms), Feedback { team: color, ..Feedback::default() });
                let input = TeamInput {
                    start: now,
                    now,
                    world: world.seen(),
                    operator: &operator,
                    feedback: &feedback,
                    cfg: &cfg,
                    config_version: 1,
                };
                rec.wait_for_room();
                let mut step = || {
                    let start = Instant::now();
                    team_step(team, &input, &mut jobs, out);
                    let took = start.elapsed();
                    team_record(team, &input, out, now, Some(now), Some(rec));
                    [took, start.elapsed() - took]
                };
                let mut took = <[std::time::Duration; 2]>::default();
                if ms == 0 {
                    took = step()
                } else {
                    check(&mut || took = step())
                }
                times[1].push(took[0]);
                times[3].push(took[1]);
                assert_eq!(out.panic, None);
                game.obey(&out.arbitrated.commands, Duration::from_millis(2 * STEP));
            }
        }
        game.roll(Duration::from_millis(STEP));
    }
    let (stats, result) = started.recorder.stop();
    result.unwrap();
    assert_eq!((stats.records_dropped, stats.debug_dropped), (0, 0));
    times
}

/// Also not when an AI starts afresh, as it does when it is switched and when the teams change
/// ends. Only the calling thread is counted, so everything runs on it.
#[test]
fn a_tick_of_the_real_modules_does_not_allocate() {
    step_through("real-alloc", 0, |step| testkit::assert_no_alloc(step));
}

/// `cargo test --release -p tyr --test real timing -- --ignored --nocapture`
#[test]
#[ignore = "a measurement"]
fn timing() {
    let boxed = [size_of::<vision::State>(), size_of::<referee::State>(), size_of::<soccer::State>()];
    eprintln!("states of vision, the referee and soccer: {boxed:?} bytes");
    eprintln!("enums: {:?}", [size_of::<Vision>(), size_of::<Referee>(), size_of::<Ai>()]);
    eprintln!("configuration: {} bytes", size_of::<Cfg>());
    for workers in [0, 2] {
        let times = step_through("real-timing", workers, |step| step());
        let what = ["perception", "team", "perception's recording", "a team's recording"];
        for (what, mut times) in what.into_iter().zip(times) {
            times.sort();
            let at = |share: f64| times[((times.len() - 1) as f64 * share) as usize].as_nanos() as f64 / 1e3;
            let [median, high, most] = [0.5, 0.99, 1.0].map(at);
            eprintln!("{workers} workers, {what:22} median {median:7.1}  99% {high:7.1}  max {most:7.1} us");
        }
    }
}
