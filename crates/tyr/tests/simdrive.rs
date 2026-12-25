//! The simulator and the stack in one loop: it is closed, it repeats itself, and it can be replayed.
#![allow(clippy::unwrap_used)]

mod common;

use base::field::Division;
use base::ids::{Module, RobotId, TeamColor};
use base::msg::shell::StopReason;
use base::msg::{Facing, GameState, ManualOrder, RefereeState};
use base::rng::Rng;
use base::{Angle, Duration, RobotArray, Vec2};
use common::{BLUE, Dir, SIZE, YELLOW, id};
use jobs::Jobs;
use record::reader::{Body, Reader, StreamId};
use record::store::{ConfigPart, TickRecord};
use sim::Realism;
use sim::params::VisionOutage;
use tyr::modules::Modules;
use tyr::replay::{self, Options};
use tyr::shell_cfg::Cfg;
use tyr::simdrive::{
    CONFIG_VERSION, Placed, RefereeOrder, RefereeSetup, Run, START, Scenario, Truth, hash, line_up, panics,
    start, step, truth,
};
use tyr::streams::HEADLESS_ROOM;
use tyr::{guard, session};

const fn ms(ms: i64) -> Duration {
    Duration::from_millis(ms)
}

/// With the stand-ins: these tests are about the driver, and need modules whose every answer is known.
fn begin(scenario: &Scenario) -> Run {
    start(&Scenario { modules: Modules::StandIn, ..scenario.clone() }, Jobs::inline(), None)
}

/// Steps until `time` after the start.
fn run_to(run: &mut Run, time: Duration) {
    while run.now < START + time {
        assert!(step(run), "the scenario is over at {}", run.now);
    }
}

fn go_to(target: Vec2, angle: Angle) -> ManualOrder {
    ManualOrder::GoTo { target, facing: Facing::Angle { angle } }
}

fn somewhere(rng: &mut Rng, half: Vec2) -> Vec2 {
    Vec2::new(rng.range(-half.x, half.x), rng.range(-half.y, half.y))
}

/// Six a side with every kind of noise, a referee, and a person who sends all robots about.
fn a_game(seed: u64) -> Scenario {
    Scenario {
        seed,
        division: Division::B,
        robots: line_up(Division::B, 6),
        referee: vec![
            (ms(100), RefereeOrder::Stop),
            (ms(600), RefereeOrder::Kickoff(YELLOW)),
            (ms(700), RefereeOrder::NormalStart),
            (ms(1500), RefereeOrder::PositiveHalf(BLUE)),
            (ms(2000), RefereeOrder::BallPlacement(BLUE, Vec2::new(500.0, -500.0))),
            (ms(2300), RefereeOrder::ForceStart),
        ],
        duration: Duration::from_secs(3),
        ..Scenario::default()
    }
}

/// Plays all of [`a_game`], with something of everything that a test can do in the middle.
fn play(run: &mut Run, seed: u64) -> Truth {
    let mut rng = Rng::new(seed);
    for tick in 0.. {
        if tick % 50 == 20 {
            for team in &mut run.manual {
                for i in 0..6 {
                    let order =
                        go_to(somewhere(&mut rng, Vec2::new(4000.0, 2500.0)), Angle::from_rad(i as f32));
                    team.orders.insert(id(i), order);
                }
            }
        }
        match tick {
            150 => run.sim.place_ball(Vec2::new(1000.0, 1000.0), Vec2::new(-3000.0, 500.0)),
            180 => run.sim.remove_robot(BLUE, id(4)),
            200 => {
                let mut cfg = *run.headless.cfg();
                cfg.link.max_speed = 700.0;
                run.headless.set_config(&cfg, run.now, &[]);
            }
            210 => run.ai_on[0] = false,
            _ => {}
        }
        if !step(run) {
            break;
        }
    }
    assert_eq!((run.now, panics(run)), (START + ms(3000), 0));
    assert_eq!(run.roles, [None; 2], "a stand-in has none");
    truth(run)
}

#[test]
fn the_same_scenario_gives_the_same_run() {
    let mut hashes = vec![];
    testkit::for_seeds(4, |seed| {
        let [first, second] = [(); 2].map(|()| {
            let mut run = begin(&a_game(seed));
            let truth = play(&mut run, 1);
            (hash(&run), base::schema::to_bytes(&truth.robots), truth, run.sim.world.state_hash())
        });
        assert_eq!(first, second);
        assert!(!hashes.contains(&first.0), "another seed gives another run");
        hashes.push(first.0);
    });
}

#[test]
fn a_recorded_run_replays_without_a_mismatch() {
    testkit::for_seeds(3, |seed| {
        let root = Dir::new(&format!("simdrive-replay-{seed}"));
        let scenario = Scenario { play: [seed != 1, seed != 2], modules: Modules::StandIn, ..a_game(seed) };
        let session =
            session::begin(&root.0, &scenario.cfg, CONFIG_VERSION, START, START, [HEADLESS_ROOM], SIZE)
                .unwrap();
        let [rec] = session.producers;
        let mut run = start(&scenario, Jobs::inline(), Some(rec));
        let end = play(&mut run, seed);
        let hash = hash(&run);
        drop(run);
        let (stats, result) = session.recorder.stop();
        result.unwrap();
        assert_eq!((stats.records_dropped, stats.records_too_large, stats.debug_dropped), (0, 0, 0));

        let mut unrecorded = begin(&scenario);
        assert_eq!((play(&mut unrecorded, seed), tyr::simdrive::hash(&unrecorded)), (end, hash));

        let options =
            Options { cfg: None, teams: None, record: None, created: START, modules: Modules::StandIn };
        let report = replay::run(&session.dir, &options, Jobs::inline()).unwrap();
        assert!(report.passed(), "{report}");
        assert_eq!((report.hash, report.panics), (hash, 0));
        assert_eq!(report.team_ticks, scenario.play.map(|play| if play { 300 } else { 0 }));
        assert_eq!(report.packets, Default::default(), "every packet is good");
        assert_eq!(report.config_problems, Vec::<String>::new());

        // The simulator's settings are there for whoever wants to know.
        let reader = Reader::open(&session.dir).unwrap();
        let changes = reader.stream(StreamId::config(ConfigPart::Change));
        let entry = reader.get(changes[0]).unwrap();
        let Body::Config(_, bytes) = entry.body else { panic!() };
        let changes = config::parse_changes(std::str::from_utf8(bytes).unwrap()).unwrap();
        let of_seed = changes.iter().find(|change| change.path == "sim.seed");
        assert_eq!(of_seed.map(|change| change.new.clone()), (seed != 0).then(|| seed.to_string()));
        assert_eq!(entry.key, CONFIG_VERSION);

        // Nothing was newer than what a team played on.
        let worlds: Vec<_> = ticks(&reader, Module::Vision, None)
            .iter()
            .map(|tick| (tick.time, tick.world.expect("perception did not panic")))
            .collect();
        for team in TeamColor::BOTH {
            for tick in ticks(&reader, Module::Soccer, Some(team)) {
                let made = worlds.partition_point(|&(time, _)| time <= tick.time);
                let newest = made.checked_sub(1).map(|last| worlds[last].1);
                assert_eq!(tick.world, newest, "{team} at {}", tick.time);
            }
        }
    });
}

fn ticks(reader: &Reader, module: Module, team: Option<TeamColor>) -> Vec<TickRecord> {
    let rows = reader.stream(StreamId::tick(module as u8, team)).iter();
    rows.map(|&row| match reader.get(row).unwrap().body {
        Body::Tick(tick) => tick.record,
        _ => panic!("no tick"),
    })
    .collect()
}

/// Prevents: commands reach the simulator in the frame of a team that sees the field turned, and its
/// robots drive away from where they should go.
#[test]
fn a_robot_that_is_sent_somewhere_gets_there() {
    testkit::for_seeds(6, |seed| {
        let mut rng = Rng::new(seed);
        // Each team has a strip of the field for itself.
        let place = |rng: &mut Rng, team: TeamColor| {
            let side = if team == YELLOW { 1500.0 } else { -1500.0 };
            somewhere(rng, Vec2::new(4000.0, 1000.0)) + Vec2::new(0.0, side)
        };
        for positive in TeamColor::BOTH {
            let mut from = [Vec2::ZERO; 2];
            let mut scenario = Scenario {
                seed,
                ball: None,
                referee: vec![
                    (Duration::ZERO, RefereeOrder::PositiveHalf(positive)),
                    (Duration::ZERO, RefereeOrder::ForceStart),
                ],
                ..Scenario::default()
            };
            for team in TeamColor::BOTH {
                let i = team.index();
                from[i] = place(&mut rng, team);
                let angle = Angle::from_rad(rng.range(-3.0, 3.0));
                scenario.robots[i].insert(id(3), Placed { position: from[i], angle });
            }
            let mut run = begin(&scenario);
            // Only the person plays.
            run.ai_on = [false; 2];
            run_to(&mut run, ms(200));
            assert_eq!(run.headless.world.frame.referee.positive_half, positive);
            let goals = TeamColor::BOTH.map(|team| {
                let (target, angle) = (place(&mut rng, team), Angle::from_rad(rng.range(-3.0, 3.0)));
                run.manual[team.index()].orders.insert(id(3), go_to(target, angle));
                (target, angle)
            });
            let robot = |run: &Run, i: usize| *truth(run).robots[i].get(id(3)).unwrap();
            run_to(&mut run, ms(600));
            for (i, (target, _)) in goals.iter().enumerate() {
                let way = *target - from[i];
                let moved = robot(&run, i).position - from[i];
                let along = moved.dot(way.normalize());
                // A robot drives in its own frame, so it does the same for a command that is turned as a
                // whole. That one has to be looked at itself.
                let command = run.commands[i].robots.get(id(3)).unwrap();
                assert!(command.velocity.dot(*target - robot(&run, i).position) > 0.0, "{command:?}");
                assert!((command.angle - robot(&run, i).angle).rad().abs() < 0.5, "{command:?}");
                assert!(
                    way.length() < 400.0 || along > 50.0 && along > 0.8 * moved.length(),
                    "{moved}, {way}"
                );
            }
            run_to(&mut run, ms(10_000));
            for (i, (target, angle)) in goals.iter().enumerate() {
                let robot = robot(&run, i);
                let context = format!("team {i}, {positive} on +x");
                // The cameras are off by some centimetres and degrees.
                assert!(robot.position.distance(*target) < 80.0, "{context}: {} {target}", robot.position);
                assert!((robot.angle - *angle).rad().abs() < 0.15, "{context}: {} {angle}", robot.angle);
            }
            assert_eq!(panics(&run), 0);
        }
    });
}

#[test]
fn a_stop_stops_every_robot() {
    /// Robots at 1 m/s or so, and the way the stop has to go.
    const BRAKING: Duration = ms(600);
    testkit::for_seeds(4, |seed| {
        let mut scenario = a_game(seed);
        scenario.referee = vec![(Duration::ZERO, RefereeOrder::ForceStart)];
        scenario.duration = Duration::from_secs(5);
        let mut run = begin(&scenario);
        for (manual, robots) in run.manual.iter_mut().zip(&scenario.robots) {
            for (id, robot) in robots.iter() {
                manual.orders.insert(id, go_to(-robot.position, Angle::ZERO));
            }
        }
        run_to(&mut run, ms(800));
        let speeds = |run: &Run| -> Vec<f32> {
            let robots = truth(run).robots;
            robots.iter().flat_map(|team| team.iter().map(|(_, robot)| robot.velocity.length())).collect()
        };
        assert!(speeds(&run).iter().filter(|&&speed| speed > 500.0).count() >= 8, "{:?}", speeds(&run));

        let pressed = run.now;
        run.latch.trip(StopReason::Operator, pressed);
        while run.now < START + ms(4000) {
            assert!(step(&mut run));
            for commands in &run.commands {
                assert!(
                    commands.robots.iter().all(|(_, command)| command.halt && command.velocity == Vec2::ZERO)
                );
            }
            if run.now - pressed >= BRAKING {
                assert!(speeds(&run).iter().all(|&speed| speed < 5.0), "{}: {:?}", run.now, speeds(&run));
            }
        }
        assert!(run.latch.rearm(pressed));
        run_to(&mut run, ms(4500));
        assert!(speeds(&run).iter().any(|&speed| speed > 300.0), "they go on");
    });
}

#[test]
fn the_game_follows_the_script() {
    testkit::for_seeds(5, |seed| {
        let mut rng = Rng::new(seed);
        let mut script = vec![];
        let (mut time, mut last) = (rng.range(0.0, 200.0) as i64, 3);
        while time < 4000 {
            let kinds = [
                (RefereeOrder::Halt, GameState::Halt),
                (RefereeOrder::Stop, GameState::Stop),
                (RefereeOrder::ForceStart, GameState::Running),
            ];
            let kind = (0..3).cycle().skip(rng.below(3) as usize).find(|&kind| kind != last).unwrap();
            last = kind;
            script.push((ms(time), kinds[kind].0, kinds[kind].1));
            time += rng.range(30.0, 800.0) as i64;
        }
        let mut referee: Vec<_> = script.iter().map(|&(time, order, _)| (time, order)).collect();
        referee.reverse();
        let mut run = begin(&Scenario { seed, referee, duration: ms(4000), ..Scenario::default() });
        while step(&mut run) {
            let due = script.iter().rev().find(|(time, ..)| START + *time <= run.now);
            let expected = due.map_or(GameState::Unknown, |&(_, _, state)| state);
            let referee = &run.headless.world.frame.referee;
            assert_eq!(referee.game, expected, "at {}", run.now);
            if let Some(&(time, ..)) = due {
                assert_eq!(referee.since, START + time);
            }
        }
        assert_eq!(run.now, START + ms(4000), "to the end and not beyond");
    });
}

/// Runs to the end of a script with an order every 100 ms. Returns the referee's state as the stack saw
/// it 30 ms after each, in which time another packet came.
fn referee_after_each(orders: &[RefereeOrder], setup: RefereeSetup, modules: Modules) -> Vec<RefereeState> {
    let script = orders.iter().enumerate().map(|(i, &order)| (ms(100 * i as i64), order));
    let scenario = Scenario {
        referee: script.collect(),
        referee_setup: setup,
        modules,
        robots: line_up(Division::B, 3),
        ..Scenario::default()
    };
    let mut run = start(&scenario, Jobs::inline(), None);
    let mut seen = vec![];
    for i in 0..orders.len() as i64 {
        run_to(&mut run, ms(100 * i + 30));
        seen.push(run.headless.world.frame.referee);
    }
    assert_eq!(panics(&run), 0);
    seen
}

#[test]
fn the_referee_names_keepers_and_how_many_may_play() {
    for modules in [Modules::StandIn, Modules::Real] {
        // Nobody on the field has the number 9.
        let setup = RefereeSetup { keeper: [id(2), id(9)], allowed: [6, 8], ..RefereeSetup::default() };
        let orders = [
            RefereeOrder::Stop,
            RefereeOrder::Keeper(YELLOW, id(15)),
            RefereeOrder::Allowed(BLUE, 7),
            RefereeOrder::Halt,
            RefereeOrder::Keeper(BLUE, id(0)),
            RefereeOrder::Allowed(YELLOW, 0),
        ];
        let seen = referee_after_each(&orders, setup, modules);
        let said = |state: &RefereeState| {
            (state.goalkeepers.map(|keeper| keeper.unwrap().get()), state.max_robots.map(|n| n.unwrap()))
        };
        let expected = [
            ([2, 9], [6, 8]),
            ([15, 9], [6, 8]),
            ([15, 9], [6, 7]),
            ([15, 9], [6, 7]),
            ([15, 0], [6, 7]),
            ([15, 0], [0, 7]),
        ];
        assert_eq!(seen.iter().map(said).collect::<Vec<_>>(), expected, "{modules:?}");
        // These orders are no commands.
        assert_eq!([seen[1].since, seen[2].since], [seen[0].since; 2]);
        assert_eq!(seen[5].since, seen[3].since);

        let seen = referee_after_each(&[RefereeOrder::Stop], RefereeSetup::default(), modules);
        assert_eq!(said(&seen[0]), ([0, 0], [11, 11]), "unless told otherwise");
    }
}

#[test]
fn the_referee_counts_the_action_time_down() {
    for modules in [Modules::StandIn, Modules::Real] {
        let orders = [
            RefereeOrder::FreeKick(YELLOW),
            RefereeOrder::Stop,
            RefereeOrder::Kickoff(BLUE),
            // It starts again.
            RefereeOrder::NormalStart,
            // For the next command, and not for this one.
            RefereeOrder::ActionTime(Some(ms(5000))),
            RefereeOrder::BallPlacement(BLUE, Vec2::ZERO),
            RefereeOrder::PositiveHalf(BLUE),
            RefereeOrder::ForceStart,
            RefereeOrder::Penalty(BLUE),
            // Nothing was prepared when the last of these comes.
            RefereeOrder::Stop,
            RefereeOrder::NormalStart,
            RefereeOrder::ActionTime(None),
            RefereeOrder::FreeKick(BLUE),
        ];
        let setup = RefereeSetup { action_time: Some(ms(110)), ..RefereeSetup::default() };
        let seen = referee_after_each(&orders, setup, modules);
        let left: Vec<_> = seen.iter().map(|state| state.action_time_left).collect();
        // The newest packet is 25 ms old when the order came 30 ms ago.
        let expected = [
            Some(110 - 25),
            None,
            Some(110 - 25),
            Some(110 - 25),
            Some(110 - 125),
            Some(5000 - 25),
            Some(5000 - 125),
            None,
            Some(5000 - 25),
            None,
            None,
            None,
            None,
        ];
        assert_eq!(left, expected.map(|time| time.map(ms)), "{modules:?}");

        let seen = referee_after_each(&orders[..1], RefereeSetup::default(), modules);
        assert_eq!(seen[0].action_time_left, None, "unless told otherwise");
    }
}

/// Prevents: the time left is a number in the packets that nobody acts on.
#[test]
fn a_free_kick_is_over_when_its_time_is_up() {
    let scenario = Scenario {
        referee: vec![(ms(100), RefereeOrder::FreeKick(YELLOW))],
        referee_setup: RefereeSetup { action_time: Some(ms(1000)), ..RefereeSetup::default() },
        ..Scenario::default()
    };
    let mut run = start(&scenario, Jobs::inline(), None);
    let game = |run: &Run| run.headless.world.frame.referee.game;
    run_to(&mut run, ms(1000));
    assert_eq!(game(&run), GameState::FreeKick { team: YELLOW });
    run_to(&mut run, ms(1200));
    assert_eq!(game(&run), GameState::Running);
}

#[test]
fn the_stack_sees_what_is_on_the_field() {
    testkit::for_seeds(5, |seed| {
        let mut rng = Rng::new(seed);
        let ball = somewhere(&mut rng, Vec2::new(300.0, 300.0)) + Vec2::new(0.0, 2700.0);
        let robots = line_up(Division::A, 11);
        let mut run = begin(&Scenario { seed, robots, ball: Some(ball), ..Scenario::default() });
        run_to(&mut run, ms(300));
        let world = run.headless.world.frame;
        assert_eq!((world.field.length, world.field.width), (12000.0, 9000.0));
        assert!(run.now - world.time < ms(40), "{}", run.now - world.time);
        let seen = world.ball.unwrap().position.truncate();
        assert!(seen.distance(truth(&run).ball.position.truncate()) < 80.0, "{seen} {ball}");
        for (seen, real) in world.robots.iter().zip(&truth(&run).robots) {
            assert_eq!((seen.mask(), real.mask()), (0x7ff, 0x7ff));
            for (id, robot) in seen.iter() {
                let real = real.get(id).unwrap();
                assert!(
                    robot.position.distance(real.position) < 80.0,
                    "{} {}",
                    robot.position,
                    real.position
                );
                assert!((robot.angle - real.angle).rad().abs() < 0.12);
            }
        }

        let gone = RobotId::from_index(rng.below(11) as usize);
        run.sim.remove_robot(BLUE, gone);
        let removed = run.now;
        run_to(&mut run, ms(2300));
        let world = &run.headless.world.frame;
        for (id, robot) in world.robots.iter().flat_map(RobotArray::iter) {
            assert!(run.now - robot.last_seen < ms(100) || id == gone);
        }
        // The stand-in for vision forgets nobody, but it learns nothing new of a robot that is gone.
        // Frames that were taken before are still on their way for a moment.
        let robot = world.robots[BLUE.index()].get(gone);
        assert!(robot.is_none_or(|robot| robot.last_seen <= removed + ms(30)), "{robot:?}");
        assert!(!truth(&run).robots[BLUE.index()].contains(gone));
    });
}

#[test]
fn a_field_can_be_without_a_ball() {
    let mut scenario = Scenario { ball: None, duration: ms(1000), ..Scenario::default() };
    // One that sees as far as it gets.
    scenario.sim.vision.fov_radius = 0.0;
    let mut run = begin(&scenario);
    while step(&mut run) {
        assert_eq!(run.headless.world.frame.ball, None);
    }
    assert!(run.headless.world.frame.id > 60, "it does see the field");
}

#[test]
fn feedback_does_not_outlast_the_robot_or_the_radio() {
    testkit::for_seeds(3, |seed| {
        let robots = line_up(Division::A, 4);
        let mut run = begin(&Scenario { seed, robots, ..Scenario::default() });
        let heard = |run: &Run| run.feedback.each_ref().map(|feedback| feedback.robots.mask());
        run_to(&mut run, ms(500));
        assert_eq!(heard(&run), [0b1111; 2]);

        run.sim.remove_robot(YELLOW, id(2));
        run_to(&mut run, ms(800));
        assert_eq!(heard(&run), [0b1011, 0b1111]);

        // The simulator goes on giving out the last replies that came through.
        let lossy = Realism { robot_response_loss: 1.0, ..Realism::default() };
        run.sim.world.set_realism(lossy);
        run_to(&mut run, ms(1000));
        assert_eq!(heard(&run), [0b1011, 0b1111], "not yet");
        run_to(&mut run, ms(1200));
        assert_eq!(heard(&run), [0; 2]);
    });
}

#[test]
fn a_team_that_is_not_played_stands_still() {
    for play in [[true, false], [false, true], [false, false]] {
        let mut run = begin(&Scenario { play, ..a_game(3) });
        run_to(&mut run, ms(1000));
        let before = truth(&run).robots;
        for manual in &mut run.manual {
            manual.orders.insert(id(1), go_to(Vec2::new(0.0, 2000.0), Angle::ZERO));
        }
        run_to(&mut run, ms(2000));
        for (i, play) in play.into_iter().enumerate() {
            let [before, after] = [&before, &truth(&run).robots].map(|robots| *robots[i].get(id(1)).unwrap());
            assert_eq!(before.position.distance(after.position) > 300.0, play, "team {i}");
            assert_eq!(run.feedback[i].robots.is_empty(), !play);
        }
    }
}

/// Prevents: without a packet nothing runs, so the stack never notices that nothing comes.
#[test]
fn silence_is_news_too() {
    let mut scenario = Scenario { robots: line_up(Division::A, 1), ..Scenario::default() };
    let outage = VisionOutage { start: 0.5, duration: 0.5 };
    assert!(scenario.sim.vision.outages.push(outage));
    let mut run = begin(&scenario);
    run.manual[0].orders.insert(id(0), go_to(Vec2::ZERO, Angle::ZERO));
    let moves = |run: &Run| !run.commands[0].robots.get(id(0)).unwrap().halt;
    run_to(&mut run, ms(500));
    assert!(moves(&run));
    run_to(&mut run, ms(600));
    let before = run.headless.world.frame.id;
    run_to(&mut run, ms(800));
    assert_eq!(run.headless.world.frame.id - before, 10, "a step of perception every 20 ms");
    assert!(!moves(&run), "nobody drives blind");
    run_to(&mut run, ms(1200));
    assert!(moves(&run));
}

/// The stand-in for the AI panics on such an order. The stop counts at once: also for the commands of the
/// very tick that set it, which the arbiter made before.
#[test]
fn ticks_that_panic_are_counted_and_set_the_stop() {
    guard::install_hook();
    let mut run = begin(&Scenario { robots: line_up(Division::A, 2), ..Scenario::default() });
    run.manual[1].orders.insert(id(1), go_to(Vec2::ZERO, Angle::ZERO));
    run_to(&mut run, ms(200));
    let moves = |run: &Run| !run.commands[1].robots.get(id(1)).unwrap().halt;
    let limit = Cfg::default().shell.safety.panic_limit;
    run.manual[1].orders.insert(id(0), go_to(Vec2::INFINITY, Angle::ZERO));
    for panicked in 1..=limit {
        assert!(!run.latch.get().is_set() && moves(&run));
        assert!(step(&mut run));
        assert_eq!(panics(&run), panicked);
    }
    assert_eq!(run.latch.get().stop.map(|stop| stop.reason), Some(StopReason::Panics));
    assert!(!moves(&run));
}
