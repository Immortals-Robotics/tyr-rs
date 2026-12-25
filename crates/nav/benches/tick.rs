//! `cargo bench -p nav --bench tick`: what a whole tick costs for a full team in a crowded
//! game. The slow ticks are what matters: the AI has 10 ms for everything. The slowest one
//! of all is often the machine's doing, so the 99.9th percentile is the number to watch.
#![allow(clippy::print_stdout)]
// A benchmark is where the clock is read.
#![allow(clippy::disallowed_methods, clippy::disallowed_types)]

use std::time::Instant;

use base::msg::{BallState, GameState, RobotState, TickInfo, WorldFrame};
use base::rng::Rng;
use base::{Duration, RobotArray, RobotId, TeamColor, Timestamp, Vec2};
use jobs::Jobs;
use nav::traj::Profile;
use nav::{Config, Input, Move, Output, Request, State, tick};

const US: TeamColor = TeamColor::Blue;
const THEM: TeamColor = TeamColor::Yellow;
const DT: Duration = Duration::from_millis(10);
const PROFILE: Profile = Profile { speed: 3300.0, accel: 4000.0 };
const LOW: Vec2 = Vec2::new(-5500.0, -4000.0);
const HIGH: Vec2 = Vec2::new(5500.0, 4000.0);

/// Eleven robots a side that drive from one random point to the next for `ticks` ticks, the
/// opponents in straight lines. Adds what each tick took, in microseconds, to `times`.
fn game(seed: u64, state: GameState, ticks: u64, jobs: &mut Jobs, times: &mut Vec<f64>) {
    let mut rng = Rng::new(seed);
    let mut world = WorldFrame::default();
    world.referee.game = state;
    world.ball = Some(BallState::default());
    let mut requests = RobotArray::new();
    for robot in 0..11 {
        let id = RobotId::from_index(robot);
        world.robots[US.index()]
            .insert(id, RobotState { position: rng.in_rect(LOW, HIGH), ..Default::default() });
        let velocity = rng.in_circle(Vec2::ZERO, 1500.0);
        world.robots[THEM.index()]
            .insert(id, RobotState { position: rng.in_rect(LOW, HIGH), velocity, ..Default::default() });
        requests.insert(id, Request::Move(Move::to(rng.in_rect(LOW, HIGH), PROFILE)));
    }

    let cfg = Config::default();
    let mut nav = State::new(seed);
    let mut out = Output::default();
    for index in 0..ticks {
        let tick_info = TickInfo { index, time: Timestamp::ZERO + DT * index as i64, dt: DT };
        let input = Input { tick: tick_info, world: &world, team: US, requests: &requests };
        let start = Instant::now();
        tick(&mut nav, &input, &cfg, jobs, &mut out);
        times.push(start.elapsed().as_secs_f64() * 1e6);

        let dt = DT.as_secs_f32();
        for (id, motion) in out.robots.iter() {
            let robot = world.robots[US.index()].get_mut(id).expect("only robots in the world are moved");
            robot.velocity = motion.velocity;
            robot.position += motion.velocity * dt;
            if let Some(Request::Move(order)) = requests.get_mut(id)
                && robot.position.distance(order.target) < 50.0
            {
                order.target = rng.in_rect(LOW, HIGH);
            }
        }
        for (_, robot) in world.robots[THEM.index()].iter_mut() {
            robot.position += robot.velocity * dt;
            // Back in at the wall.
            if robot.position.x.abs() > HIGH.x {
                robot.velocity.x = -robot.velocity.x;
            }
            if robot.position.y.abs() > HIGH.y {
                robot.velocity.y = -robot.velocity.y;
            }
        }
    }
}

fn main() {
    let mut pool = Jobs::new(4, "nav-bench-", None);
    for (name, state) in [("running", GameState::Running), ("stopped", GameState::Stop)] {
        for (threads, jobs) in [("1 thread", &mut Jobs::inline()), ("4 workers", &mut pool)] {
            let mut times = Vec::new();
            for seed in 0..10 {
                game(seed, state, 3000, jobs, &mut times);
            }
            times.sort_unstable_by(f64::total_cmp);
            let mean = times.iter().sum::<f64>() / times.len() as f64;
            let at = |part: f64| times[((times.len() - 1) as f64 * part) as usize];
            println!(
                "{name}, 11 robots, {threads}: mean {mean:7.1} µs  99% {:7.1} µs  99.9% {:7.1} µs  longest {:7.1} µs",
                at(0.99),
                at(0.999),
                at(1.0),
            );
        }
    }
}
