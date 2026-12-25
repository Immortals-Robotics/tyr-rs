//! `cargo bench -p soccer --bench tick`: what a whole tick of the AI costs for a full team,
//! navigation included. The AI has 10 ms for everything, so the slow ticks are what
//! matters; the slowest of all is often the machine's doing, so watch the 99.9th percentile.
#![allow(clippy::print_stdout)]
// A benchmark is where the clock is read.
#![allow(clippy::disallowed_methods, clippy::disallowed_types)]
#![allow(dead_code, reason = "the sim is shared with the tests, which use more of it")]

#[path = "../tests/sim/mod.rs"]
mod sim;

use std::time::Instant;

use base::Vec2;
use base::msg::GameState;
use jobs::Jobs;
use sim::{Sim, THEM, US};
use soccer::Output;

fn main() {
    let target = Vec2::new(-2000.0, 1500.0);
    let games = [
        ("running", GameState::Running),
        ("stopped", GameState::Stop),
        ("their free kick", GameState::FreeKick { team: THEM }),
        ("our placement", GameState::BallPlacement { team: US, target }),
    ];
    let mut pool = Jobs::new(4, "soccer-bench-", None);
    for (name, game) in games {
        for (threads, jobs) in [("1 thread", &mut Jobs::inline()), ("4 workers", &mut pool)] {
            let mut times = Vec::new();
            for seed in 0..10 {
                let mut sim = Sim::new(seed, 11, 11);
                sim.game(GameState::Stop);
                sim.play(2.0, |_, _, _| {});
                sim.game(game);
                let mut out = Output::default();
                for _ in 0..2000 {
                    let start = Instant::now();
                    sim.run(jobs, &mut out);
                    times.push(start.elapsed().as_secs_f64() * 1e6);
                    // The same tick again moves the world; only the first is timed.
                    sim.step(jobs);
                }
            }
            times.sort_unstable_by(f64::total_cmp);
            let mean = times.iter().sum::<f64>() / times.len() as f64;
            let at = |part: f64| times[((times.len() - 1) as f64 * part) as usize];
            println!(
                "{name:16} 11 robots, {threads}: mean {mean:7.1} µs  99% {:7.1} µs  99.9% {:7.1} µs  longest {:7.1} µs",
                at(0.99),
                at(0.999),
                at(1.0),
            );
        }
    }
}
