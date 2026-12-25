//! What needs a process without the counting allocator, or a process of its own.

use std::process::{Command, Output};

/// Runs one of the ignored tests below in a new process with one environment variable set.
fn run(test: &str, variable: &str, value: &str) -> Output {
    Command::new(std::env::current_exe().expect("a running test has a path"))
        .args(["--exact", test, "--ignored", "--nocapture"])
        .env_remove("TESTKIT_SEED")
        .env(variable, value)
        .output()
        .expect("the test binary can be started")
}

#[test]
#[should_panic(expected = "not the #[global_allocator]")]
fn counting_without_the_allocator_is_an_error() {
    testkit::count_allocs(|| ());
}

#[test]
fn seeds_run_in_order_and_zero_seeds_run_nothing() {
    if std::env::var_os("TESTKIT_SEED").is_some() {
        return;
    }
    let mut seen = Vec::new();
    testkit::for_seeds(4, |seed| seen.push(seed));
    assert_eq!(seen, [0, 1, 2, 3]);
    testkit::for_seeds(0, |_| panic!("no seeds to run"));
}

#[test]
#[ignore = "run by failing_seed_is_reported_and_can_be_pinned"]
fn fails_from_seed_3() {
    testkit::for_seeds(10, |seed| {
        println!("body {seed}");
        assert!(seed < 3);
    });
}

#[test]
fn failing_seed_is_reported_and_can_be_pinned() {
    let output = run("fails_from_seed_3", "UNUSED", "");
    let text = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success());
    assert!(text.contains("TESTKIT_SEED=3 cargo test fails_from_seed_3"), "{text}");

    let output = run("fails_from_seed_3", "TESTKIT_SEED", "2");
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{text}");
    assert!(text.contains("body 2"), "{text}");
    assert_eq!(text.matches("body ").count(), 1, "{text}");

    assert!(!run("fails_from_seed_3", "TESTKIT_SEED", "7").status.success());
    assert!(!run("fails_from_seed_3", "TESTKIT_SEED", "x").status.success());
}

#[test]
#[ignore = "run by bench_reports_and_appends_csv"]
fn bench_a_sleep() {
    let sleep = || std::thread::sleep(std::time::Duration::from_millis(2));
    let timing = testkit::bench("sleep, \"2 ms\"", sleep);
    assert!(timing.min >= 2e6, "{timing:?}");
    assert!(timing.min <= timing.median && timing.min <= timing.mean, "{timing:?}");
}

#[test]
fn bench_reports_and_appends_csv() {
    let path = std::env::temp_dir().join(format!("testkit-bench-{}.csv", std::process::id()));
    for _ in 0..2 {
        let output = run("bench_a_sleep", "TESTKIT_BENCH_CSV", path.to_str().unwrap());
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stdout));
    }
    let csv = std::fs::read_to_string(&path).unwrap();
    std::fs::remove_file(&path).unwrap();
    assert_eq!(csv.lines().count(), 2, "{csv}");
    for line in csv.lines() {
        let numbers = line.strip_prefix("\"sleep, \"\"2 ms\"\"\",").expect("the quoted name comes first");
        let numbers: Vec<&str> = numbers.split(',').collect();
        assert_eq!(numbers.len(), 3);
        assert!(numbers.iter().all(|f| f.parse::<f64>().unwrap() >= 2e6), "{line}");
    }
}

/// Reading the clock takes longer than this function, and must not count as part of it.
#[test]
fn a_very_short_function_gets_full_batches() {
    let start = std::time::Instant::now();
    let mut x = 1.0_f32;
    testkit::bench("tiny", || x = std::hint::black_box(x + 0.5));
    let elapsed = start.elapsed();
    assert!(elapsed.as_millis() >= 450, "50 batches of 10 ms and the warm-up took only {elapsed:?}");
}
