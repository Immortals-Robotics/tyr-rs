//! What a step of the in-process driver costs, and how much faster than real time that is.

#![allow(clippy::print_stdout)]

use base::field::Division;
use base::msg::{Facing, ManualOrder};
use base::{Duration, Vec2};
use jobs::Jobs;
use testkit::{CountingAlloc, count_allocs};
use tyr::simdrive::{RefereeOrder, Scenario, line_up, start, step};

#[global_allocator]
static ALLOC: CountingAlloc = CountingAlloc;

fn main() {
    for (division, count) in [(Division::B, 6), (Division::A, 11)] {
        let scenario = Scenario {
            division,
            robots: line_up(division, count),
            referee: vec![(Duration::ZERO, RefereeOrder::ForceStart)],
            // The benchmark decides when to stop.
            duration: Duration::from_secs(1_000_000),
            // So that the numbers are the driver's and the simulator's own.
            modules: tyr::modules::Modules::StandIn,
            ..Scenario::default()
        };
        let mut run = start(&scenario, Jobs::inline(), None);
        // Everybody drives to the opposite place and back.
        let mut steps = 0_u32;
        let mut turn = || {
            if steps.is_multiple_of(800) {
                let side = if (steps / 800).is_multiple_of(2) { -1.0 } else { 1.0 };
                for (manual, robots) in run.manual.iter_mut().zip(&scenario.robots) {
                    for (id, robot) in robots.iter() {
                        let target = robot.position * Vec2::new(side, 1.0);
                        let facing = Facing::Point { point: Vec2::ZERO };
                        manual.orders.insert(id, ManualOrder::GoTo { target, facing });
                    }
                }
            }
            steps += 1;
            assert!(step(&mut run));
        };
        for _ in 0..100 {
            turn();
        }
        let calls = count_allocs(|| (0..800).for_each(|_| turn()));
        let timing = testkit::bench(&format!("step, {count} v {count}"), &mut turn);
        // A step is 10 ms.
        println!(
            "{:32} {:.0} times faster than real time, {} allocations a step",
            "",
            1e7 / timing.mean,
            calls.allocs / 800
        );
    }
}
