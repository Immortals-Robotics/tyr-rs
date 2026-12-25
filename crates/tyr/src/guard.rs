//! Turning a panic in a tick into a value, so that one bad tick does not end the stack.
//!
//! The driver runs each tick through [`run`]. On an `Err` it
//!
//! 1. throws away the tick's output and sends halt instead,
//! 2. replaces the module's state, its scratch arena and its debug buffer with fresh ones,
//!    since the panic may have left any of them half-written,
//! 3. counts the panic with [`crate::safety::tick_panicked`], which latches the stop when it
//!    keeps happening.
//!
//! Field geometry and calibration must survive step 2. The AI has them in the world frame,
//! which it does not own. Perception has to copy them from the last frame it published into
//! its new state.
//!
//! What this cannot catch: a stack overflow, running out of memory, and a panic while
//! another one unwinds. Those end the process.

use std::any::Any;
use std::cell::Cell;
use std::fmt;
use std::panic::{AssertUnwindSafe, PanicHookInfo, catch_unwind, set_hook, take_hook};
use std::sync::{Mutex, Once, PoisonError};

#[derive(Clone, PartialEq, Debug)]
pub struct Panic {
    pub message: String,
    /// `file:line:column`, or empty when [`install_hook`] was not called.
    pub location: String,
}

impl fmt::Display for Panic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.location.as_str() {
            "" => write!(f, "{}", self.message),
            location => write!(f, "{} at {location}", self.message),
        }
    }
}

thread_local! {
    /// Panics on this thread end up in a [`run`], so the hook takes note instead of printing.
    static GUARDED: Cell<bool> = const { Cell::new(false) };
}

/// Panics the hook has seen and no [`run`] has collected yet, oldest first. A worker panics
/// on its own thread and `Jobs` resumes only one of the panics on the ticking thread, without
/// a location, so they are matched up by message.
static SEEN: Mutex<Vec<Panic>> = Mutex::new(Vec::new());

/// Room for every robot's job of both teams. More than that nobody collects.
const MAX_SEEN: usize = 32;

/// Replaces the process's panic hook. Panics under [`run`] and on workers marked with
/// [`guard_worker`] are remembered silently; the rest go to the hook that was there, which
/// prints them.
pub fn install_hook() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let previous = take_hook();
        set_hook(Box::new(move |info| {
            // The thread may be past the end of its thread-locals.
            if GUARDED.try_with(Cell::get).unwrap_or(false) {
                remember(info);
            } else {
                previous(info);
            }
        }));
    });
}

fn remember(info: &PanicHookInfo<'_>) {
    let message = info.payload_as_str().unwrap_or(NO_MESSAGE).to_string();
    let location = info.location().map(ToString::to_string).unwrap_or_default();
    let mut seen = SEEN.lock().unwrap_or_else(PoisonError::into_inner);
    if seen.len() == MAX_SEEN {
        seen.remove(0);
    }
    seen.push(Panic { message, location });
}

const NO_MESSAGE: &str = "a panic without a message";

/// Marks the calling thread as a worker whose panics are resumed inside a [`run`]. The
/// `init` of a `Jobs` pool calls it.
pub fn guard_worker() {
    GUARDED.set(true);
}

/// Runs one tick. A panic in it, or in a job it started, comes back as an `Err`.
///
/// The closure usually captures `&mut` state, which the compiler flags because a panic can
/// leave it half-written. The `AssertUnwindSafe` in here asserts that nobody will look at it
/// again: **after an `Err` the caller has to replace everything the closure could write to**,
/// as listed in the module's documentation.
pub fn run<R>(tick: impl FnOnce() -> R) -> Result<R, Panic> {
    let outer = GUARDED.replace(true);
    let result = catch_unwind(AssertUnwindSafe(tick));
    GUARDED.set(outer);
    result.map_err(|payload| collect(&*payload))
}

fn collect(payload: &(dyn Any + Send)) -> Panic {
    let text = payload.downcast_ref::<&str>().copied();
    let message = text.or(payload.downcast_ref::<String>().map(String::as_str)).unwrap_or(NO_MESSAGE);
    let mut seen = SEEN.lock().unwrap_or_else(PoisonError::into_inner);
    match seen.iter().rposition(|panic| panic.message == message) {
        Some(index) => seen.remove(index),
        None => Panic { message: message.to_string(), location: String::new() },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jobs::Jobs;

    #[test]
    fn a_clean_tick_returns_its_value() {
        assert_eq!(run(|| 5), Ok(5));
    }

    #[test]
    fn a_panic_becomes_a_value() {
        install_hook();
        install_hook();
        let line = line!() + 1;
        let panic = run(|| panic!("robot {} is lost", 3)).unwrap_err();
        assert_eq!(panic.message, "robot 3 is lost");
        assert!(panic.location.starts_with(&format!("{}:{line}:", file!())), "{}", panic.location);
        assert_eq!(panic.to_string(), format!("robot 3 is lost at {}", panic.location));

        let panic = run(|| panic!("a literal")).unwrap_err();
        assert_eq!(panic.message, "a literal");
        let index = std::hint::black_box(9);
        let panic = run(|| [1, 2][index]).unwrap_err();
        assert!(panic.message.contains("index is 9"), "{panic}");
        let panic = run(|| std::panic::panic_any(5)).unwrap_err();
        assert_eq!(panic.message, NO_MESSAGE);

        assert_eq!(run(|| 5), Ok(5), "the next tick is not affected");
    }

    #[test]
    fn a_panic_in_a_planner_job_keeps_its_location() {
        install_hook();
        let mut jobs = Jobs::new(2, "test-", Some(|_| guard_worker()));
        for _ in 0..20 {
            let line = line!() + 3;
            let result = run(|| {
                jobs.for_each(&mut [0; 16], |robot, _| {
                    assert!(robot < 4, "no plan for robot {robot}");
                });
            });
            let panic = result.unwrap_err();
            assert_eq!(panic.message, "no plan for robot 4");
            assert!(panic.location.starts_with(&format!("{}:{line}:", file!())), "{}", panic.location);
        }
    }

    #[test]
    fn the_debug_sink_is_uninstalled_by_a_panic() {
        install_hook();
        let mut buffer = record::buffer::Buffer::new(1024);
        let ctx = record::sink::Context {
            module: 4,
            team: None,
            tick: 1,
            time: base::Timestamp::ZERO,
            mirror: false,
        };
        let result = run(|| {
            let _sink = record::sink::install(&mut buffer, ctx);
            record::log::warn!("about to fail");
            panic!("in the middle of a tick");
        });
        assert!(result.is_err());
        assert!(!buffer.as_bytes().is_empty(), "what was logged before the panic can still be read");
        record::log::warn!("nobody has a buffer installed");
    }
}
