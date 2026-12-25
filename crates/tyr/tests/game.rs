//! The real vision, referee and AI of both teams against the simulator, in one process. These
//! check that the pieces fit: what the game should look like is for the tests of the rules.

#![allow(clippy::unwrap_used)]

use base::field::{Division, FieldGeometry};
use base::ids::TeamColor;
use base::msg::GameState;
use base::time::Duration;
use jobs::Jobs;
use sim::{Realism, SimConfig};
use soccer::role::Role;
use tyr::simdrive::{
    Event, RefereeOrder, Run, START, Scenario, events, hash, line_up, panics, start, step, truth,
};

const YELLOW: TeamColor = TeamColor::Yellow;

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
    /// The fastest any robot went while the referee said halt, mm/s, after a second to brake.
    fastest_in_halt: f32,
    /// How far all robots went together, mm.
    travelled: f32,
    /// When it was first kicked after the normal start, and when the game was running, since the start.
    kicked: Option<Duration>,
    ran: Option<Duration>,
}

fn play(scenario: &Scenario) -> (Run, Summary) {
    let mut run = start(scenario, Jobs::inline(), None);
    let mut summary = Summary {
        hash: 0,
        kicks: [0; 2],
        goals: 0,
        collisions: 0,
        fastest_in_halt: 0.0,
        travelled: 0.0,
        kicked: None,
        ran: None,
    };
    let mut touched = [0_u16; 2];
    let mut before = truth(&run);
    let began = before.time;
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
                let halted = now.time - began < Duration::from_secs(1);
                if halted && now.time - began > Duration::from_millis(500) {
                    summary.fastest_in_halt = summary.fastest_in_halt.max(robot.velocity.length());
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
    assert!(summary.fastest_in_halt < 50.0, "{summary:?}");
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
