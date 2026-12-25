//! `Shared` across threads, and what a reader allocates.

// The counting allocator is the one place that needs it.
#![allow(unsafe_code)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::sync::atomic::{AtomicBool, Ordering};

use config::{Config, Shared};

struct Counting;

thread_local! {
    static ALLOCATIONS: Cell<u32> = const { Cell::new(0) };
}

// SAFETY: every call goes to `System` unchanged; the counter does not allocate.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ALLOCATIONS.set(ALLOCATIONS.get() + 1);
        // SAFETY: the caller upholds the contract of `alloc`.
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: `ptr` came from `System.alloc` with this layout.
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

#[derive(Config, Clone, Copy, Debug)]
struct Cfg {
    /// Many copies of one number, so that a torn read shows
    #[config(default = [0; 256])]
    numbers: [u32; 256],
}

#[test]
fn readers_see_whole_values_in_order() {
    const LAST: u32 = 20_000;
    let shared = Shared::new(Cfg::default());
    let done = AtomicBool::new(false);
    std::thread::scope(|scope| {
        for _ in 0..3 {
            scope.spawn(|| {
                let mut snapshot = shared.snapshot();
                loop {
                    // Read before the refresh, so the last refresh comes after the last publish.
                    let finished = done.load(Ordering::Acquire);
                    let before = (snapshot.version, snapshot.value.numbers[0]);
                    let changed = shared.refresh(&mut snapshot);
                    let first = snapshot.value.numbers[0];
                    assert!(snapshot.value.numbers.iter().all(|n| *n == first), "torn value");
                    assert_eq!(snapshot.version, first as u64 + 1);
                    assert_eq!(changed, snapshot.version > before.0);
                    assert!(first >= before.1);
                    if finished && first == LAST {
                        break;
                    }
                }
            });
        }
        for n in 1..=LAST {
            shared.publish(Cfg { numbers: [n; 256] });
        }
        done.store(true, Ordering::Release);
    });
}

#[test]
fn a_reader_does_not_allocate() {
    let shared = Shared::new(Cfg::default());
    let mut snapshot = shared.snapshot();
    let start = ALLOCATIONS.get();
    for _ in 0..100 {
        assert!(!shared.refresh(&mut snapshot));
    }
    assert_eq!(shared.publish(Cfg { numbers: [7; 256] }), 2);
    assert!(shared.refresh(&mut snapshot));
    assert_eq!((snapshot.version, snapshot.value.numbers[255]), (2, 7));
    assert_eq!(ALLOCATIONS.get(), start, "neither an idle nor a real refresh allocates");
    // The counter does count.
    drop(std::hint::black_box(Box::new(1)));
    assert_eq!(ALLOCATIONS.get(), start + 1);
}
