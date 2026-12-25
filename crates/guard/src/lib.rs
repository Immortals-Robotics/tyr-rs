//! Turning a panic in a tick into a value, so that one bad tick does not end the stack.
//!
//! The pipeline in `tyr` runs each tick through [`run`]. On an `Err`
//!
//! 1. it throws away the tick's output. After a panic of the AI the arbiter goes on with the last good
//!    commands until they are older than `safety.commands_timeout`, and then halts the robots: one bad
//!    tick should not jerk them. After one of perception the world simply gets older,
//! 2. it replaces the module's state and the debug buffers of its workers' jobs with fresh ones,
//!    since the panic may have left any of them half-written. The buffer that is installed around the
//!    tick stays: the sink never leaves half an item in it, and a fresh one would lose the
//!    descriptions of call sites that are not recorded yet,
//! 3. the driver counts the panic with `tyr::safety::SharedLatch::tick_panicked`, which latches the
//!    stop when it keeps happening.
//!
//! Field geometry and calibration must survive step 2. The AI has them in the world frame,
//! which it does not own. Perception gets the last packets that had them once more, as input of
//! its next step.
//!
//! A library loaded at run time has its own copy of std, and with it its own panic hook. It must
//! not let a panic out, so its entry function has a [`run`] of its own, after
//! [`remember_every_panic`], and the host goes on with [`resume`].
//!
//! What this cannot catch: a stack overflow, running out of memory, and a panic while
//! another one unwinds. Those end the process.

use std::any::Any;
use std::cell::Cell;
use std::fmt;
use std::panic::{AssertUnwindSafe, PanicHookInfo, catch_unwind, resume_unwind, set_hook, take_hook};
use std::sync::{Mutex, MutexGuard, Once, PoisonError};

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

struct Seen {
    /// Panics the hook has seen and no [`run`] has collected yet, oldest first. A worker panics
    /// on its own thread and `Jobs` resumes only one of the panics on the ticking thread, without
    /// a location, so they are matched up by message.
    panics: Vec<Panic>,
    /// How many threads are in a [`run`]. While there are none, nobody will collect what is
    /// left in `panics`.
    running: usize,
}

static SEEN: Mutex<Seen> = Mutex::new(Seen { panics: Vec::new(), running: 0 });

fn seen() -> MutexGuard<'static, Seen> {
    SEEN.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Room for every robot's job of both teams. More than that nobody collects.
const MAX_SEEN: usize = 32;

/// Replaces the process's panic hook. Panics under [`run`] and on workers marked with
/// [`guard_worker`] are remembered silently; the rest go to the hook that was there, which
/// prints them.
pub fn install_hook() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        // On macOS a std mutex allocates when it is first locked. Do that here, not in a tick.
        drop(SEEN.lock());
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

/// For a library that only runs inside ticks and planner jobs of a host: every panic is remembered,
/// on threads that the library cannot mark too.
pub fn remember_every_panic() {
    // See `install_hook`.
    drop(SEEN.lock());
    set_hook(Box::new(remember));
}

/// Goes on with a panic that somebody has caught already. [`run`] gives it back as it is, and
/// nothing prints it.
pub fn resume(panic: Panic) -> ! {
    resume_unwind(Box::new(panic))
}

fn remember(info: &PanicHookInfo<'_>) {
    let message = info.payload_as_str().unwrap_or(NO_MESSAGE).to_string();
    let location = info.location().map(ToString::to_string).unwrap_or_default();
    let panics = &mut seen().panics;
    if panics.len() == MAX_SEEN {
        panics.remove(0);
    }
    panics.push(Panic { message, location });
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
    {
        let mut seen = seen();
        if seen.running == 0 {
            // Left by earlier ticks in which several jobs panicked.
            seen.panics.clear();
        }
        seen.running += 1;
    }
    let outer = GUARDED.replace(true);
    let result = catch_unwind(AssertUnwindSafe(tick));
    GUARDED.set(outer);
    let mut seen = seen();
    seen.running -= 1;
    result.map_err(|payload| collect(&mut seen.panics, &*payload))
}

fn collect(panics: &mut Vec<Panic>, payload: &(dyn Any + Send)) -> Panic {
    if let Some(panic) = payload.downcast_ref::<Panic>() {
        return panic.clone();
    }
    let text = payload.downcast_ref::<&str>().copied();
    let message = text.or(payload.downcast_ref::<String>().map(String::as_str)).unwrap_or(NO_MESSAGE);
    match panics.iter().rposition(|panic| panic.message == message) {
        Some(index) => panics.remove(index),
        None => Panic { message: message.to_string(), location: String::new() },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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

    /// Prevents: the place of a panic in a library is lost on the way through the host.
    #[test]
    fn a_resumed_panic_is_the_same() {
        let panic = Panic { message: "no plan".into(), location: "nav.rs:5:9".into() };
        assert_eq!(run(|| resume(panic.clone())), Err::<(), _>(panic));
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
