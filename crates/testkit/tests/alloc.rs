//! The counting allocator, installed the way other crates install it.

use std::cell::RefCell;
use std::panic::catch_unwind;

use testkit::{assert_no_alloc, count_allocs};

#[global_allocator]
static ALLOC: testkit::CountingAlloc = testkit::CountingAlloc;

#[test]
fn counts_allocations_and_reallocations_but_not_frees() {
    assert_eq!(count_allocs(|| ()), 0);
    let mut v: Vec<u8> = Vec::new();
    assert_eq!(count_allocs(|| v.reserve_exact(8)), 1);
    assert_eq!(count_allocs(|| v.reserve_exact(1024)), 1);
    assert_eq!(count_allocs(|| drop(v)), 0);
    assert_eq!(count_allocs(|| drop(std::hint::black_box(vec![0_u64; 100]))), 1);
}

#[test]
fn ignores_other_threads() {
    // Two rendezvous points, so the other thread allocates inside the counted section.
    let barrier = std::sync::Barrier::new(2);
    std::thread::scope(|scope| {
        let other = scope.spawn(|| {
            barrier.wait();
            let count = count_allocs(|| drop(std::hint::black_box(Box::new(1_u32))));
            barrier.wait();
            count
        });
        // Whether the barrier itself allocates at first use depends on the platform.
        let count = count_allocs(|| {
            barrier.wait();
            barrier.wait();
        });
        assert_eq!(other.join().unwrap(), 1);
        if cfg!(target_os = "linux") {
            assert_eq!(count, 0);
        }
    });
}

#[test]
fn assert_no_alloc_returns_the_result_or_panics() {
    assert_eq!(assert_no_alloc(|| 3), 3);
    let payload = catch_unwind(|| assert_no_alloc(|| Box::new([0_u8; 64]))).unwrap_err();
    let message = payload.downcast_ref::<String>().unwrap();
    assert!(message.contains("1 heap allocations"), "{message}");
}

/// A thread-local's destructor runs while the thread is being torn down.
#[test]
fn works_during_thread_exit() {
    struct AllocatesOnDrop;
    impl Drop for AllocatesOnDrop {
        fn drop(&mut self) {
            assert_eq!(count_allocs(|| drop(std::hint::black_box(vec![1_u8; 32]))), 1);
        }
    }
    thread_local! {
        static LATE: RefCell<Option<AllocatesOnDrop>> = const { RefCell::new(None) };
    }
    for _ in 0..100 {
        // A failed assertion in the destructor aborts the test binary.
        std::thread::spawn(|| LATE.set(Some(AllocatesOnDrop))).join().unwrap();
    }
}
