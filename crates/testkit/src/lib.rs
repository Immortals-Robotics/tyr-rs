//! Test tools: allocation counter, float comparison, seeded loops, benchmark harness.
//!
//! # Proving that code does not use the heap
//!
//! Install the counting allocator once in a test binary (a file in `tests/`), then wrap the
//! code under test:
//!
//! ```
//! #[global_allocator]
//! static ALLOC: testkit::CountingAlloc = testkit::CountingAlloc;
//!
//! # fn main() {
//! let mut scratch = Vec::with_capacity(16);
//! testkit::assert_no_alloc(|| scratch.push(1));
//! # }
//! ```
//!
//! # Adding a benchmark
//!
//! Add `testkit` to `[dev-dependencies]`, declare the benchmark in the crate's `Cargo.toml`:
//!
//! ```toml
//! [[bench]]
//! name = "plan"
//! harness = false
//! ```
//!
//! and write `benches/plan.rs`:
//!
//! ```
//! # fn plan(x: f32) -> f32 { x.sqrt() }
//! fn main() {
//!     testkit::bench("plan", || plan(std::hint::black_box(2.0)));
//! }
//! ```
//!
//! Run it with `cargo bench -p <crate>`. We use a `[[bench]]` target and not an ignored test
//! because `cargo bench` always builds with optimisations, while a test needs `--release`,
//! which is easy to forget.

mod alloc;
mod bench;
mod close;
mod seeds;

pub use alloc::{CountingAlloc, HeapCalls, assert_no_alloc, count_allocs, heap_calls};
pub use bench::{Timing, bench};
pub use seeds::for_seeds;
