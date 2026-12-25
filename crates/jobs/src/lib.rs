//! A small parallel-for over a fixed worker pool.
//!
//! The host creates one [`Jobs`] per thread that needs one (an AI thread, for example) and
//! passes it by mutable reference into module code, which hands out one job per robot:
//!
//! ```
//! let mut jobs = jobs::Jobs::new(2, "planner-", None);
//! let mut plans = [0.0_f32; 16];
//! jobs.for_each(&mut plans, |robot, plan| *plan = robot as f32 * 90.0);
//! assert_eq!(plans[3], 270.0);
//! ```
//!
//! Each job writes only its own item, so the result does not depend on the number of
//! workers or on scheduling. Replay and tests use [`Jobs::inline`], which has no threads.

mod pool;

pub use pool::Jobs;
