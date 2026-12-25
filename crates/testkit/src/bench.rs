use std::hint::black_box;
use std::io::Write;
use std::time::{Duration, Instant};

/// The warm-up runs chunks of doubling length until one takes this long.
const WARM_UP_CHUNK: Duration = Duration::from_millis(100);
const BATCHES: usize = 50;
const BATCH_TIME: Duration = Duration::from_millis(10);

/// Nanoseconds per iteration over the timed batches of a [`bench()`] run.
#[derive(Clone, Copy, Debug)]
pub struct Timing {
    pub min: f64,
    pub median: f64,
    pub mean: f64,
}

/// Times `f`, prints the result and returns it: a warm-up, then 50 batches of about 10 ms.
/// Takes 0.7 to 0.9 s, or a little over 50 calls of `f` if that is longer.
///
/// Trust the minimum first, since noise only adds time. If `TESTKIT_BENCH_CSV` names a file,
/// appends the row `"name",min,median,mean` to it.
///
/// # Panics
/// If the CSV file cannot be written.
#[allow(clippy::print_stdout)]
pub fn bench<R>(name: &str, mut f: impl FnMut() -> R) -> Timing {
    // One clock read per chunk, since reading takes longer than a short `f`. Only the last
    // chunk counts: it is the longest, and it runs warm.
    let mut calls = 1_u64;
    let chunk_time = loop {
        let start = Instant::now();
        for _ in 0..calls {
            black_box(f());
        }
        let elapsed = start.elapsed();
        if elapsed >= WARM_UP_CHUNK {
            break elapsed;
        }
        calls *= 2;
    };
    let per_batch = (BATCH_TIME.as_secs_f64() / chunk_time.as_secs_f64() * calls as f64).ceil();

    let mut batches = [0.0_f64; BATCHES];
    for batch in &mut batches {
        let start = Instant::now();
        for _ in 0..per_batch as u64 {
            black_box(f());
        }
        *batch = start.elapsed().as_nanos() as f64 / per_batch;
    }
    batches.sort_unstable_by(f64::total_cmp);
    let mean = batches.iter().sum::<f64>() / BATCHES as f64;
    let (min, median) = (batches[0], batches[BATCHES / 2]);

    println!("{name:32} min {min:>12.1} ns  median {median:>12.1} ns  mean {mean:>12.1} ns");
    if let Ok(path) = std::env::var("TESTKIT_BENCH_CSV") {
        let name = name.replace('"', "\"\"");
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .and_then(|mut file| writeln!(file, "\"{name}\",{min:.1},{median:.1},{mean:.1}"))
            .expect("the file in TESTKIT_BENCH_CSV can be written");
    }
    Timing { min, median, mean }
}
