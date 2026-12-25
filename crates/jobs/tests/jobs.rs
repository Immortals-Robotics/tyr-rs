//! Behaviour of the pool: same results for any worker count, panics, drop, no allocation.

use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Barrier, Mutex};
use std::thread::ThreadId;

use jobs::Jobs;

#[global_allocator]
static ALLOC: testkit::CountingAlloc = testkit::CountingAlloc;

fn pool(workers: usize) -> Jobs {
    Jobs::new(workers, "test-", None)
}

/// A job whose result depends on its index and on what the item held before.
fn mix(index: usize, item: &mut u64) {
    let mut x = *item ^ (index as u64 + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    for _ in 0..50 {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
    }
    *item = x;
}

/// Runs `f`, which must panic with a `String` or `&str`, and returns the message.
fn panic_message(f: impl FnOnce()) -> String {
    let payload = catch_unwind(AssertUnwindSafe(f)).expect_err("the call should panic");
    match payload.downcast::<String>() {
        Ok(message) => *message,
        Err(payload) => payload.downcast_ref::<&str>().expect("a text payload").to_string(),
    }
}

#[test]
fn every_length_and_worker_count_matches_a_plain_loop() {
    for workers in 0..=4 {
        let mut jobs = pool(workers);
        for len in 0..=40 {
            let mut expected: Vec<u64> = (0..len).collect();
            let mut actual = expected.clone();
            expected.iter_mut().enumerate().for_each(|(i, item)| mix(i, item));
            jobs.for_each(&mut actual, mix);
            assert_eq!(actual, expected, "{workers} workers, {len} items");
        }
    }
}

/// Each round feeds on the last, so one lost, repeated or late job shows up at the end.
#[test]
fn many_calls_in_a_row() {
    const ROUNDS: usize = 20_000;
    let mut expected = [7_u64; 16];
    for _ in 0..ROUNDS {
        Jobs::inline().for_each(&mut expected, mix);
    }
    for workers in 1..=4 {
        let mut jobs = pool(workers);
        let mut actual = [7_u64; 16];
        for _ in 0..ROUNDS {
            jobs.for_each(&mut actual, mix);
        }
        assert_eq!(actual, expected, "{workers} workers");
    }
}

#[test]
fn jobs_can_borrow_from_the_caller_and_own_heap_data() {
    let mut jobs = pool(3);
    let names: Vec<String> = (0..16).map(|i| format!("robot {i}")).collect();
    let mut copies = vec![String::new(); 16];
    jobs.for_each(&mut copies, |i, copy| copy.push_str(&names[i]));
    assert_eq!(copies, names);
}

/// The barrier opens only when all four jobs run at the same time.
#[test]
fn the_caller_and_all_workers_take_jobs() {
    let mut jobs = pool(3);
    let barrier = Barrier::new(4);
    let mut threads: [Option<ThreadId>; 4] = [None; 4];
    jobs.for_each(&mut threads, |_, thread| {
        barrier.wait();
        *thread = Some(std::thread::current().id());
    });
    assert!(threads.contains(&Some(std::thread::current().id())), "the caller took no job");
    for (i, thread) in threads.iter().enumerate() {
        assert!(!threads[..i].contains(thread), "one thread ran two jobs");
    }
}

#[test]
fn a_panic_reaches_the_caller_after_the_other_jobs_ran() {
    for workers in 0..=4 {
        let mut jobs = pool(workers);
        for round in 0..50 {
            let mut items = [0; 16];
            let message = panic_message(|| {
                jobs.for_each(&mut items, |i, item| {
                    if i == 5 || i == 11 {
                        panic!("job {i} failed");
                    }
                    *item = i + 1;
                });
            });
            assert_eq!(message, "job 5 failed", "{workers} workers, round {round}");
            for (i, &item) in items.iter().enumerate() {
                let expected = if i == 5 || i == 11 { 0 } else { i + 1 };
                assert_eq!(item, expected, "{workers} workers, round {round}, item {i}");
            }
            jobs.for_each(&mut items, |i, item| *item = i * 2);
            assert_eq!(items, std::array::from_fn(|i| i * 2), "{workers} workers, round {round}");
        }
    }
}

/// No worker may be lost to a panic: afterwards all of them must still meet at the barrier.
#[test]
fn workers_survive_when_every_job_panics() {
    let mut jobs = pool(3);
    let barrier = Barrier::new(4);
    let message = panic_message(|| {
        jobs.for_each(&mut [(); 4], |i, ()| {
            barrier.wait();
            panic!("job {i}");
        });
    });
    assert_eq!(message, "job 0");
    jobs.for_each(&mut [(); 4], |_, ()| {
        barrier.wait();
    });
}

#[test]
fn no_panic_payload_is_leaked() {
    static DROPPED: AtomicUsize = AtomicUsize::new(0);
    struct Payload;
    impl Drop for Payload {
        fn drop(&mut self) {
            DROPPED.fetch_add(1, Ordering::Relaxed);
        }
    }
    for workers in 0..=4 {
        let mut jobs = pool(workers);
        DROPPED.store(0, Ordering::Relaxed);
        let result = catch_unwind(AssertUnwindSafe(|| {
            jobs.for_each(&mut [(); 16], |_, ()| resume_unwind(Box::new(Payload)));
        }));
        // All but the one that is reported are gone when the call returns.
        assert_eq!(DROPPED.load(Ordering::Relaxed), 15, "{workers} workers");
        drop(result);
        assert_eq!(DROPPED.load(Ordering::Relaxed), 16, "{workers} workers");
    }
}

/// Payloads that lose to a lower index are dropped while the batch is still in use, so a
/// panic in there must not unwind out of the pool.
#[test]
fn a_payload_that_panics_on_drop_does_no_harm() {
    struct Bomb(usize);
    impl Drop for Bomb {
        fn drop(&mut self) {
            panic!("payload {} dropped", self.0);
        }
    }
    for workers in 0..=4 {
        let mut jobs = pool(workers);
        let mut items = [0; 16];
        let result = catch_unwind(AssertUnwindSafe(|| {
            jobs.for_each(&mut items, |i, item| {
                *item = i;
                resume_unwind(Box::new(Bomb(i)));
            });
        }));
        let payload = result.expect_err("the call should panic").downcast::<Bomb>().expect("a Bomb");
        assert_eq!(payload.0, 0);
        std::mem::forget(payload);
        assert_eq!(items, std::array::from_fn(|i| i));
    }
}

/// Each worker must get its own scratch, and the caller the first one.
#[test]
fn every_worker_has_its_own_scratch() {
    for workers in 0..=4 {
        let mut jobs = pool(workers);
        let mut owners: [Option<ThreadId>; 5] = [None; 5];
        let mut runs = [0; 5];
        for _ in 0..200 {
            let mut scratch: Vec<_> = owners.iter_mut().zip(&mut runs).collect();
            jobs.for_each_with(&mut scratch, &mut [(); 16], |(owner, runs), _, ()| {
                let thread = std::thread::current().id();
                assert_eq!(*owner.get_or_insert(thread), thread);
                **runs += 1;
            });
        }
        assert_eq!(runs.iter().sum::<usize>(), 200 * 16);
        assert!(owners[0].is_none_or(|owner| owner == std::thread::current().id()));
        assert!(owners[workers + 1..].iter().all(Option::is_none));
    }
}

/// Also when the batch would run inline, so that the mistake shows up on the first call.
#[test]
fn too_little_scratch_is_an_error() {
    let message = panic_message(|| pool(2).for_each_with(&mut [0; 2], &mut [0; 1], |_, _, _| ()));
    assert!(message.contains("one scratch element per worker"), "{message}");
}

/// Overflowing the stack ends the test process.
#[test]
fn workers_have_room_for_large_stack_frames() {
    #[inline(never)]
    fn use_stack() -> u8 {
        std::hint::black_box([1_u8; 6 << 20])[4321]
    }
    let caller = std::thread::current().id();
    let barrier = Barrier::new(2);
    let mut results = [0; 2];
    pool(1).for_each(&mut results, |_, result| {
        barrier.wait();
        // The test's own thread has a smaller stack.
        *result = if std::thread::current().id() == caller { 0 } else { use_stack() };
    });
    results.sort();
    assert_eq!(results, [0, 1]);
}

#[test]
fn init_runs_on_each_named_worker_and_drop_joins_them() {
    static LOG: Mutex<Vec<(usize, String)>> = Mutex::new(Vec::new());
    static EXITED: AtomicUsize = AtomicUsize::new(0);

    struct OnExit;
    impl Drop for OnExit {
        fn drop(&mut self) {
            std::thread::sleep(std::time::Duration::from_millis(20));
            EXITED.fetch_add(1, Ordering::SeqCst);
        }
    }
    thread_local! {
        static ON_EXIT: OnExit = const { OnExit };
    }

    let init = |index| {
        ON_EXIT.with(|_| ());
        let name = std::thread::current().name().expect("workers are named").to_string();
        LOG.lock().unwrap().push((index, name));
    };
    // Dropped at once, so workers may see `quit` before they have waited for the first time.
    drop(Jobs::new(4, "planner-", Some(init)));

    assert_eq!(EXITED.load(Ordering::SeqCst), 4, "drop returned before the workers exited");
    let mut log = LOG.lock().unwrap().clone();
    log.sort();
    let expected: Vec<_> = (0..4).map(|i| (i, format!("planner-{i}"))).collect();
    assert_eq!(log, expected);
}

/// Covers the workers too: each records its heap calls in its first and in its last job.
#[test]
fn a_call_does_not_allocate_on_any_thread() {
    for workers in 0..=4 {
        let mut jobs = pool(workers);
        let mut first = [testkit::HeapCalls::default(); 5];
        let mut last = first;
        // As many jobs as threads, and each waits for the others: every thread gets one.
        let record = |jobs: &mut Jobs, calls: &mut [testkit::HeapCalls]| {
            let started = AtomicUsize::new(0);
            jobs.for_each_with(calls, &mut [(); 5][..=workers], |calls, _, ()| {
                *calls = testkit::heap_calls();
                started.fetch_add(1, Ordering::Relaxed);
                while started.load(Ordering::Relaxed) <= workers {
                    std::thread::yield_now();
                }
            });
        };
        testkit::assert_no_alloc(|| {
            record(&mut jobs, &mut first);
            let mut items = [1_u64; 16];
            for _ in 0..1_000 {
                jobs.for_each(&mut items, mix);
            }
            record(&mut jobs, &mut last);
        });
        assert_eq!(first, last, "{workers} workers");
    }
}
