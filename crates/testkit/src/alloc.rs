#![allow(unsafe_code)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::hint::black_box;

thread_local! {
    // Constant-initialised and without a destructor, so it needs no lazy set-up that could
    // allocate, and it stays valid while a thread starts and exits.
    static COUNT: Cell<usize> = const { Cell::new(0) };
}

fn bump() {
    COUNT.with(|count| count.set(count.get().wrapping_add(1)));
}

/// The system allocator plus a count of allocations per thread. Install it in a test binary
/// with `#[global_allocator]`.
pub struct CountingAlloc;

// SAFETY: every method passes its arguments to `System` unchanged and returns its result.
// Counting neither allocates nor unwinds.
unsafe impl GlobalAlloc for CountingAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        bump();
        // SAFETY: the caller upholds the contract of `alloc`.
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        bump();
        // SAFETY: the caller upholds the contract of `alloc_zeroed`.
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        bump();
        // SAFETY: the caller upholds the contract of `realloc`, and `ptr` came from `System`.
        unsafe { System.realloc(ptr, layout, new_size) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: the caller upholds the contract of `dealloc`, and `ptr` came from `System`.
        unsafe { System.dealloc(ptr, layout) }
    }
}

/// The number of allocations and reallocations the calling thread makes while `f` runs.
/// Frees are not counted, and neither is anything other threads do: to check code that uses
/// `jobs`, run it inline.
///
/// # Panics
/// If [`CountingAlloc`] is not installed, since the count would always be 0.
#[track_caller]
pub fn count_allocs(f: impl FnOnce()) -> usize {
    let before = COUNT.get();
    drop(black_box(Box::new(0_u8)));
    assert_ne!(COUNT.get(), before, "CountingAlloc is not the #[global_allocator] of this test binary");

    let before = COUNT.get();
    f();
    COUNT.get().wrapping_sub(before)
}

/// Runs `f` and panics if the calling thread allocated meanwhile. See [`count_allocs`].
#[track_caller]
pub fn assert_no_alloc<R>(f: impl FnOnce() -> R) -> R {
    let mut result = None;
    let count = count_allocs(|| result = Some(f()));
    assert_eq!(count, 0, "{count} heap allocations in code that must not allocate");
    result.expect("count_allocs ran the closure")
}
