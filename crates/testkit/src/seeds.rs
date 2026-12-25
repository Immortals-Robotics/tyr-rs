use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};

/// Runs `body` for the seeds `0..count`. If it panics, prints the seed and the command that
/// runs only that one. The environment variable `TESTKIT_SEED` pins the seed.
///
/// ```
/// testkit::for_seeds(100, |seed| assert_eq!(seed ^ seed, 0));
/// ```
///
/// # Panics
/// If `body` does, or if `TESTKIT_SEED` is set to something that is not a number.
#[allow(clippy::print_stderr)]
pub fn for_seeds(count: u64, mut body: impl FnMut(u64)) {
    let seeds = match std::env::var("TESTKIT_SEED") {
        Ok(text) => {
            let seed: u64 = text.parse().expect("TESTKIT_SEED is a number");
            seed..=seed
        }
        Err(_) if count == 0 => return,
        Err(_) => 0..=count - 1,
    };
    for seed in seeds {
        // The panic goes on below, so nobody sees state that `body` left half-written.
        if let Err(payload) = catch_unwind(AssertUnwindSafe(|| body(seed))) {
            // The test runner names each test's thread after the test.
            let thread = std::thread::current();
            let test = thread.name().unwrap_or("<test name>");
            eprintln!("failed with seed {seed}; to run only this one: TESTKIT_SEED={seed} cargo test {test}");
            resume_unwind(payload);
        }
    }
}
