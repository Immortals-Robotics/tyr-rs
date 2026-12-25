#![allow(unsafe_code)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::hint::black_box;
use std::thread::LocalKey;

thread_local! {
    // Constant-initialised and without a destructor, so it needs no lazy set-up that could
    // allocate, and it stays valid while a thread starts and exits.
    static ALLOCS: Cell<usize> = const { Cell::new(0) };
    static FREES: Cell<usize> = const { Cell::new(0) };
}

fn bump(counter: &'static LocalKey<Cell<usize>>) {
    counter.set(counter.get().wrapping_add(1));
}

/// How often a thread called the allocator.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HeapCalls {
    /// Allocations and reallocations.
    pub allocs: usize,
    pub frees: usize,
}

/// The system allocator plus a count of allocations and frees per thread. Install it in a test binary
/// with `#[global_allocator]`.
pub struct CountingAlloc;

// SAFETY: every method passes its arguments to `System` unchanged and returns its result.
// Counting neither allocates nor unwinds.
unsafe impl GlobalAlloc for CountingAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        bump(&ALLOCS);
        // SAFETY: the caller upholds the contract of `alloc`.
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        bump(&ALLOCS);
        // SAFETY: the caller upholds the contract of `alloc_zeroed`.
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        bump(&ALLOCS);
        // SAFETY: the caller upholds the contract of `realloc`, and `ptr` came from `System`.
        unsafe { System.realloc(ptr, layout, new_size) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        bump(&FREES);
        // SAFETY: the caller upholds the contract of `dealloc`, and `ptr` came from `System`.
        unsafe { System.dealloc(ptr, layout) }
    }
}

/// The calls the current thread has made since it started. For a check that has to run
/// inside another thread's work; otherwise use [`count_allocs`].
///
/// # Panics
/// If [`CountingAlloc`] is not installed, since the counts would always be 0.
#[track_caller]
pub fn heap_calls() -> HeapCalls {
    let calls = HeapCalls { allocs: ALLOCS.get(), frees: FREES.get() };
    drop(black_box(Box::new(0_u8)));
    assert_ne!(
        ALLOCS.get(),
        calls.allocs,
        "CountingAlloc is not the #[global_allocator] of this test binary"
    );
    // The check itself must not show up in a count around this call.
    ALLOCS.set(calls.allocs);
    FREES.set(calls.frees);
    calls
}

/// The calls the current thread makes while `f` runs. What other threads do is not counted:
/// to check code that uses `jobs`, run it inline.
///
/// # Panics
/// If [`CountingAlloc`] is not installed.
#[track_caller]
pub fn count_allocs(f: impl FnOnce()) -> HeapCalls {
    let before = heap_calls();
    f();
    HeapCalls {
        allocs: ALLOCS.get().wrapping_sub(before.allocs),
        frees: FREES.get().wrapping_sub(before.frees),
    }
}

/// Runs `f` and panics if the current thread allocated or freed meanwhile. A free takes the
/// allocator's locks like an allocation does. See [`count_allocs`].
#[track_caller]
pub fn assert_no_alloc<R>(f: impl FnOnce() -> R) -> R {
    let mut result = None;
    let HeapCalls { allocs, frees } = count_allocs(|| result = Some(f()));
    assert!(
        allocs == 0 && frees == 0,
        "{allocs} heap allocations and {frees} frees in code that must not use the heap"
    );
    result.expect("count_allocs ran the closure")
}
