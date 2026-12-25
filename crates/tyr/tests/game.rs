//! The real vision, referee and AI of both teams against the simulator, in one process. These
//! check that the pieces fit: what the game should look like is for the tests of the rules.

#![allow(clippy::unwrap_used)]

mod common;

use base::Vec2;
use base::field::{Division, FieldGeometry};
use base::ids::TeamColor;
use base::msg::GameState;
use base::time::Duration;
use common::{BLUE, Dir, SIZE, YELLOW, id};
use jobs::Jobs;
use sim::{Realism, SimConfig};
use soccer::role::Role;
use tyr::modules::Modules;
use tyr::replay::{self, Options};
use tyr::simdrive::{
    CONFIG_VERSION, Event, RefereeOrder, Run, START, Scenario, events, hash, line_up, panics, start, step,
    truth,
};
use tyr::streams::HEADLESS_ROOM;
use tyr::{guard, session};

const fn ms(ms: i64) -> Duration {
    Duration::from_millis(ms)
}

const NORMAL_START: Duration = Duration::from_secs(6);

fn kickoff(seed: u32) -> Scenario {
    Scenario {
        division: Division::B,
        robots: line_up(Division::B, 6),
        referee: vec![
            (Duration::ZERO, RefereeOrder::Halt),
            (Duration::from_secs(1), RefereeOrder::Stop),
            (Duration::from_secs(3), RefereeOrder::Kickoff(YELLOW)),
            (NORMAL_START, RefereeOrder::NormalStart),
        ],
        duration: Duration::from_secs(20),
        ..Scenario::seeded(seed)
    }
}

/// Prevents: a test cannot ask what the robots are there for.
#[test]
fn a_run_shows_the_roles() {
    let scenario = Scenario { play: [true, false], duration: Duration::from_secs(5), ..kickoff(1) };
    let mut run = start(&scenario, Jobs::inline(), None);
    assert_eq!(run.roles, [None; 2]);
    while step(&mut run) {}
    let [Some(yellow), None] = run.roles else { panic!("{:?}", run.roles) };
    let of = |role: fn(&Role) -> bool| yellow.robots.iter().filter(|(_, it)| role(it)).count();
    assert_eq!((of(|it| matches!(it, Role::CircleBall { .. })), of(|it| *it == Role::Goalie)), (1, 1));

    // Without a tick of the AI there are none, also not the old ones.
    let mut run = start(&scenario, Jobs::inline(), None);
    while run.roles[0].is_none() {
        assert!(step(&mut run));
    }
    run.ai_on[0] = false;
    assert!(step(&mut run));
    assert_eq!(run.roles, [None; 2]);
}

/// What a run came to, for comparing two of them.
#[derive(Debug, PartialEq)]
struct Summary {
    hash: u64,
    kicks: [u32; 2],
    goals: u32,
    collisions: u32,
    /// How far all robots went together, mm.
    travelled: f32,
    /// When it was first kicked after the normal start, and when the game was running, since the start.
    kicked: Option<Duration>,
    ran: Option<Duration>,
}

fn play(scenario: &Scenario) -> (Run, Summary) {
    let mut run = start(scenario, Jobs::inline(), None);
    let mut summary =
        Summary { hash: 0, kicks: [0; 2], goals: 0, collisions: 0, travelled: 0.0, kicked: None, ran: None };
    let mut touched = [0_u16; 2];
    let mut before = truth(&run);
    while step(&mut run) {
        let now = truth(&run);
        for event in events(&run) {
            match event {
                Event::Touch { team, robot } => touched[team.index()] |= 1 << robot.index(),
                Event::Kick { team, robot, .. } => {
                    summary.kicks[team.index()] += 1;
                    if run.now - START > NORMAL_START {
                        summary.kicked.get_or_insert(run.now - START);
                    }
                    assert!(
                        touched[team.index()] & 1 << robot.index() != 0,
                        "{team} {robot} touched nothing"
                    );
                }
                Event::Goal { .. } => summary.goals += 1,
                Event::Collision { .. } => summary.collisions += 1,
                _ => {}
            }
        }
        for team in TeamColor::BOTH {
            for (id, robot) in now.robots[team.index()].iter() {
                if let Some(was) = before.robots[team.index()].get(id) {
                    summary.travelled += (robot.position - was.position).length();
                }
            }
        }
        if run.headless.world.frame.referee.game == GameState::Running {
            summary.ran.get_or_insert(run.now - START);
        }
        before = now;
    }
    summary.hash = hash(&run);
    (run, summary)
}

#[test]
fn both_teams_play_a_kickoff_against_the_simulator() {
    let (run, summary) = play(&kickoff(1));
    assert_eq!(panics(&run), 0, "{summary:?}");
    assert!(summary.kicks[YELLOW.index()] > 0, "yellow never took its kickoff: {summary:?}");
    // The real referee sees the ball move and the real vision the field, which is not the one that both
    // start with.
    let (Some(kicked), Some(ran)) = (summary.kicked, summary.ran) else { panic!("{summary:?}") };
    assert!(ran > kicked && ran - kicked < Duration::from_millis(200), "{summary:?}");
    assert_eq!(run.headless.world.frame.field.length, FieldGeometry::DIVISION_B.length);
    assert!(summary.travelled > 10_000.0, "{summary:?}");
}

#[test]
fn the_same_game_comes_out_the_same() {
    let (_, first) = play(&kickoff(2));
    let (_, again) = play(&kickoff(2));
    assert_eq!(first, again);
    let (_, other) = play(&kickoff(3));
    assert_ne!(first.hash, other.hash);
}

/// Prevents: a test that plays many seeds without noise plays one game many times.
#[test]
fn the_planners_have_a_seed_of_their_own() {
    let game = |scenario: Scenario| {
        let sim = SimConfig { realism: Realism::none(), ..SimConfig::default() };
        play(&Scenario { sim, duration: Duration::from_secs(8), ..scenario }).1
    };
    let first = game(kickoff(1));
    // The same simulator, which draws a little also without noise.
    let other = game(Scenario { seed: 1, ..kickoff(2) });
    assert_ne!(other.travelled, first.travelled);
}

fn fastest(run: &Run) -> f32 {
    let robots = truth(run).robots;
    let speeds = robots.iter().flat_map(|team| team.iter().map(|(_, robot)| robot.velocity.length()));
    speeds.fold(0.0, f32::max)
}

/// The rules give the robots two seconds to stop.
#[test]
fn the_robots_stop_when_the_referee_says_halt() {
    let halt = ms(3000);
    let scenario = Scenario {
        referee: vec![(Duration::ZERO, RefereeOrder::ForceStart), (halt, RefereeOrder::Halt)],
        duration: ms(7000),
        ..kickoff(1)
    };
    let mut run = start(&scenario, Jobs::inline(), None);
    while step(&mut run) {
        let since = run.now - START - halt;
        if since == Duration::ZERO {
            assert!(fastest(&run) > 1000.0, "nobody was at speed: {} mm/s", fastest(&run));
        } else if since >= ms(2000) {
            assert!(fastest(&run) < 50.0, "{} mm/s {since} after the halt", fastest(&run));
        }
    }
    assert_eq!(panics(&run), 0);
}

/// Prevents: a team that has its goal on the +x side sees the field the wrong way round. Both teams start
/// with yellow there, so half of these are after a change of ends.
#[test]
fn each_keeper_is_at_its_own_goal() {
    for positive in TeamColor::BOTH {
        let scenario = Scenario {
            referee: vec![
                (Duration::ZERO, RefereeOrder::PositiveHalf(positive)),
                (Duration::ZERO, RefereeOrder::Stop),
            ],
            duration: Duration::from_secs(12),
            ..kickoff(5)
        };
        let mut run = start(&scenario, Jobs::inline(), None);
        while step(&mut run) {}
        assert_eq!(panics(&run), 0);
        let robots = truth(&run).robots;
        for team in TeamColor::BOTH {
            let keeper = robots[team.index()].get(id(0)).unwrap().position;
            let side = if team == positive { 1.0 } else { -1.0 };
            let goal = Vec2::new(side * FieldGeometry::DIVISION_B.half_length(), 0.0);
            assert!(keeper.distance(goal) < 1000.0, "{positive} on +x, the keeper of {team} is at {keeper}");
        }
    }
}

#[test]
fn either_team_takes_its_kickoff_from_either_side() {
    for (kicker, positive) in [(YELLOW, YELLOW), (YELLOW, BLUE), (BLUE, YELLOW), (BLUE, BLUE)] {
        let context = format!("kickoff of {kicker}, {positive} on +x");
        let (kickoff_at, start_at) = (ms(5000), ms(8000));
        let scenario = Scenario {
            referee: vec![
                (Duration::ZERO, RefereeOrder::PositiveHalf(positive)),
                (Duration::ZERO, RefereeOrder::Stop),
                (kickoff_at, RefereeOrder::Kickoff(kicker)),
                (start_at, RefereeOrder::NormalStart),
            ],
            duration: Duration::from_secs(20),
            ..kickoff(1)
        };
        let mut run = start(&scenario, Jobs::inline(), None);
        let mut kicked = None;
        loop {
            assert!(step(&mut run), "{context}: over, and the kick was {kicked:?}");
            let kick = events(&run).iter().find_map(|event| match event {
                Event::Kick { team, .. } => Some((run.now, *team)),
                _ => None,
            });
            kicked = kicked.or(kick);
            if run.headless.world.frame.referee.game == GameState::Running {
                break;
            }
        }
        let (at, team) = kicked.unwrap_or_else(|| panic!("{context}: it runs without a kick"));
        assert_eq!(team, kicker, "{context}");
        assert!(at > START + start_at && run.now - at < ms(200), "{context}: at {at}, running {}", run.now);
        assert_eq!(panics(&run), 0);
    }
}

/// Prevents: something that the simulator's driver gives the real modules is not in the recording.
#[test]
fn a_recorded_game_replays_without_a_mismatch() {
    let root = Dir::new("game-replay");
    let scenario = Scenario {
        referee: vec![
            (Duration::ZERO, RefereeOrder::Stop),
            (ms(1500), RefereeOrder::Kickoff(BLUE)),
            (ms(3000), RefereeOrder::NormalStart),
            (ms(6000), RefereeOrder::PositiveHalf(BLUE)),
        ],
        duration: ms(7500),
        ..kickoff(7)
    };
    let session =
        session::begin(&root.0, &scenario.cfg, CONFIG_VERSION, START, START, [HEADLESS_ROOM], SIZE).unwrap();
    let [rec] = session.producers;
    let mut run = start(&scenario, Jobs::inline(), Some(rec));
    while step(&mut run) {
        if run.now == START + ms(5000) {
            let mut cfg = *run.headless.cfg();
            cfg.shell.seed += 1;
            cfg.soccer.prediction = cfg.soccer.prediction + ms(20);
            run.headless.set_config(&cfg, run.now, &[]);
        }
    }
    let (hash, panicked) = (hash(&run), panics(&run));
    drop(run);
    let (stats, result) = session.recorder.stop();
    result.unwrap();
    assert_eq!(panicked, 0);
    assert_eq!((stats.records_dropped, stats.records_too_large, stats.debug_dropped), (0, 0, 0));

    let options = Options { cfg: None, teams: None, record: None, created: START, modules: Modules::Real };
    for jobs in [Jobs::inline(), Jobs::new(3, "worker", Some(|_| guard::guard_worker()))] {
        let report = replay::run(&session.dir, &options, jobs).unwrap();
        assert!(report.passed(), "{report}");
        assert_eq!((report.hash, report.panics, report.team_ticks), (hash, 0, [750; 2]));
    }
}
