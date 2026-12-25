//! `cargo bench -p nav --bench plan`: what one plan costs in typical and in bad scenes, and
//! how much of it dropping detours early saves.
//!
//! A plan is `warm` when it remembers the detour of the plan before, as in all but the first
//! tick in front of an obstacle, and `cold` when it does not.
#![allow(clippy::print_stdout)]

use base::Vec2;
use base::geom::{Circle, Rect};
use base::math::TAU;
use base::rng::Rng;
use nav::map::{Kind, Map, Shape, TraceCfg};
use nav::planner::{Memory, Plan, PlannerCfg, Query, Stats, plan, plan_unpruned};
use nav::traj::Profile;

const ROBOT: f32 = 90.0;
const PROFILE: Profile = Profile { speed: 3300.0, accel: 4000.0 };

struct Scene {
    name: &'static str,
    map: Map,
    start: Vec2,
    velocity: Vec2,
    target: Vec2,
}

fn v(x: f32, y: f32) -> Vec2 {
    Vec2::new(x, y)
}

fn robot(map: &mut Map, position: Vec2) {
    map.add(Shape::Circle(Circle::new(position, ROBOT)), Kind::Physical);
}

/// From (-2000, 0) at 1 m/s to (2000, 0), with `fill` putting in the obstacles.
fn scene(name: &'static str, fill: impl FnOnce(&mut Map)) -> Scene {
    let area = Rect { min: v(-6610.0, -5110.0), max: v(6610.0, 5110.0) };
    let mut map = Map::new(area, ROBOT, &TraceCfg::default());
    fill(&mut map);
    Scene { name, map, start: v(-2000.0, 0.0), velocity: v(1000.0, 0.0), target: v(2000.0, 0.0) }
}

/// `count` robots that do not overlap, some way from both ends of the way.
fn scatter(map: &mut Map, count: usize, seed: u64) {
    let mut rng = Rng::new(seed);
    // One on the way, so that it is never clear.
    let mut robots = vec![v(0.0, 50.0)];
    while robots.len() < count {
        let position = rng.in_rect(v(-1800.0, -1200.0), v(1800.0, 1200.0));
        let clear = |other: &Vec2| other.distance(position) > 2.0 * ROBOT;
        if robots.iter().all(clear)
            && [v(-2000.0, 0.0), v(2000.0, 0.0)].iter().all(|end| end.distance(position) > 300.0)
        {
            robots.push(position);
        }
    }
    for position in robots {
        robot(map, position);
    }
}

fn scenes() -> [Scene; 7] {
    [
        scene("clear way", |map| robot(map, v(0.0, 1500.0))),
        scene("one robot", |map| robot(map, v(0.0, 30.0))),
        scene("21 robots", |map| scatter(map, 21, 1)),
        scene("wall with a gap", |map| {
            // 340 mm apart no robot fits between two of them, but for the one left out.
            for i in (0..31).filter(|&i| i != 21) {
                robot(map, v(0.0, (i - 15) as f32 * 340.0));
            }
        }),
        scene("start in stop circle", |map| {
            map.add(Shape::Circle(Circle::new(v(-1800.0, 0.0), 640.0)), Kind::Virtual);
            for i in 0..12 {
                robot(map, v(-1800.0, 0.0) + Vec2::from_angle(i as f32 * TAU / 12.0) * 750.0);
            }
        }),
        scene("target enclosed", |map| {
            for i in 0..12 {
                robot(map, v(2000.0, 0.0) + Vec2::from_angle(i as f32 * TAU / 12.0) * 500.0);
            }
        }),
        scene("target in a closed area", |map| {
            map.add(Shape::Rect(Rect { min: v(1000.0, -1800.0), max: v(3000.0, 1800.0) }), Kind::Virtual);
            scatter(map, 10, 2);
        }),
    ]
}

type PlanFn = fn(&Map, &mut Memory, &Query, &PlannerCfg) -> Plan;

fn run(scene: &Scene, warm: bool, how: &str, plan: PlanFn) {
    let cfg = PlannerCfg::default();
    let new_memory = || Memory::new(Rng::new(1));
    let next = |memory: &mut Memory| {
        if !warm {
            *memory = Memory::new(memory.rng);
        }
        let query = Query {
            start: scene.start,
            velocity: scene.velocity,
            target: scene.target,
            profile: PROFILE,
            robot_radius: ROBOT,
        };
        plan(&scene.map, memory, &query, &cfg)
    };

    let mut memory = new_memory();
    let state = if warm { "warm" } else { "cold" };
    testkit::bench(&format!("{}, {state}, {how}", scene.name), || next(&mut memory));

    const PLANS: u32 = 500;
    let mut memory = new_memory();
    let (mut sum, mut max) = (Stats::default(), Stats::default());
    for _ in 0..PLANS {
        let stats = next(&mut memory).stats;
        for (sum, max, value) in [
            (&mut sum.trajectories, &mut max.trajectories, stats.trajectories),
            (&mut sum.traces, &mut max.traces, stats.traces),
            (&mut sum.candidates, &mut max.candidates, stats.candidates),
            (&mut sum.dropped, &mut max.dropped, stats.dropped),
        ] {
            *sum += value;
            *max = value.max(*max);
        }
    }
    let mean = |sum: u32| f64::from(sum) / f64::from(PLANS);
    println!(
        "    mean (max): trajectories {:.1} ({}), traces {:.1} ({}), detours {:.1} ({}), dropped {:.1} ({})",
        mean(sum.trajectories),
        max.trajectories,
        mean(sum.traces),
        max.traces,
        mean(sum.candidates),
        max.candidates,
        mean(sum.dropped),
        max.dropped,
    );
}

fn main() {
    for scene in scenes() {
        for warm in [true, false] {
            run(&scene, warm, "pruned", plan);
            run(&scene, warm, "unpruned", plan_unpruned);
        }
    }
}
