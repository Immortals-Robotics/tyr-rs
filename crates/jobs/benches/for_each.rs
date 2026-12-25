//! `cargo bench -p jobs`: the cost of an empty batch, how 16 planner-sized jobs scale, and
//! how long a sleeping worker takes to start its first job.
#![allow(clippy::print_stdout)]

use std::hint::black_box;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use jobs::Jobs;

/// A fixed amount of arithmetic. Not a timed spin: that would seem to scale even when the
/// threads share one core.
fn busy_work(steps: u64) -> f32 {
    let mut x = 1.0_f32;
    for _ in 0..steps {
        x = black_box(x * 0.999 + 0.5);
    }
    x
}

/// The number of `busy_work` steps that take about 0.4 ms on this machine.
fn steps_per_job() -> u64 {
    const STEPS: u64 = 200_000;
    let best = (0..50)
        .map(|_| {
            let start = Instant::now();
            black_box(busy_work(STEPS));
            start.elapsed()
        })
        .min()
        .expect("the range is not empty");
    (STEPS as f64 * 0.0004 / best.as_secs_f64()) as u64
}

/// Time from the call until a worker runs its first job, with the pool idle for the rest of
/// a 10 ms tick. Each of the two jobs waits for the other, so one of them needs the worker.
fn wake_up() {
    let mut jobs = Jobs::new(1, "bench-", None);
    let mut samples: Vec<Duration> = (0..500)
        .map(|_| {
            std::thread::sleep(Duration::from_millis(9));
            let started = AtomicUsize::new(0);
            let start = Instant::now();
            jobs.for_each(&mut [(); 2], |_, ()| {
                started.fetch_add(1, Ordering::Relaxed);
                while started.load(Ordering::Relaxed) < 2 {
                    std::hint::spin_loop();
                }
            });
            start.elapsed()
        })
        .collect();
    samples.sort_unstable();
    let at = |percent: usize| samples[samples.len() * percent / 100];
    println!("worker wake-up after idle: median {:?}, p90 {:?}, p99 {:?}", at(50), at(90), at(99));
}

fn main() {
    let steps = steps_per_job();
    for workers in [0, 1, 3] {
        let mut jobs = Jobs::new(workers, "bench-", None);
        let mut items = [0.0_f32; 16];
        testkit::bench(&format!("empty on {workers} workers"), || {
            jobs.for_each(&mut items, |i, item| *item = i as f32);
        });
        testkit::bench(&format!("16 x 0.4 ms on {workers} workers"), || {
            jobs.for_each(&mut items, |_, item| *item = busy_work(steps));
        });
    }
    wake_up();
}
