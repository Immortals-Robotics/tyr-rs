//! What the standard library does not offer: thread priorities, a precise sleep, and a
//! clean stop on Ctrl+C.

#[cfg_attr(unix, path = "os/unix.rs")]
#[cfg_attr(windows, path = "os/windows.rs")]
mod sys;

use std::io;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::thread::{self, JoinHandle};

use base::time::{Duration, Timestamp};

use crate::clock::Clock;
use crate::logging::Log;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Priority {
    /// For threads that robots wait for. See [`set_priority`].
    Realtime,
    Normal,
    /// For the recorder and other work that must not disturb the rest.
    Low,
}

/// Sets the priority of the calling thread.
///
/// `Realtime` is, by system:
/// - Linux: `SCHED_FIFO`, ahead of every normal thread of the machine. It needs `CAP_SYS_NICE`
///   or an `rtprio` limit of 10 or more (`/etc/security/limits.conf`); without either this
///   fails and the thread stays as it was. Threads started from this one are normal again.
/// - macOS: the highest quality-of-service class, which is not real-time but is not
///   throttled either.
/// - Windows: the highest priority within the class that [`prepare_process`] sets.
pub fn set_priority(priority: Priority) -> io::Result<()> {
    sys::set_priority(priority)
}

/// Starts a thread with a name and a priority. When the system refuses the priority, the
/// thread runs all the same and `log` gets a warning.
///
/// Linux shows only the first 15 bytes of the name.
pub fn spawn<T: Send + 'static>(
    name: &str,
    priority: Priority,
    log: Log,
    body: impl FnOnce() -> T + Send + 'static,
) -> io::Result<JoinHandle<T>> {
    let thread = thread::Builder::new().name(name.to_string());
    let name = name.to_string();
    thread.spawn(move || {
        if let Err(error) = set_priority(priority) {
            log.warn(format_args!("thread {name} runs without {priority:?} priority: {error}"));
        }
        drop(log);
        body()
    })
}

/// Settings of the whole process, made once at the start and kept for its life.
///
/// On Windows: timers that fire to the millisecond, no slowing down while in the background,
/// and an above-normal priority class. Each is tried whether or not the others worked, and the
/// first error is returned. Other systems need nothing.
pub fn prepare_process() -> io::Result<()> {
    sys::prepare_process()
}

/// How long before a deadline to stop sleeping and spin. It has to cover how late the system
/// wakes a sleeping thread: below 0.1 ms on Linux, and up to about 1 ms on Windows. The
/// macOS value is a guess that nobody has measured.
const SPIN: Duration = Duration::from_micros(if cfg!(windows) {
    1000
} else if cfg!(target_os = "macos") {
    500
} else {
    200
});

/// Returns as soon after `deadline` as possible, or at once when it has passed. Sleeps for
/// most of the time and spins for the rest.
pub fn sleep_until(clock: &Clock, deadline: Timestamp) {
    let sleep = deadline - clock.now() - SPIN;
    if sleep > Duration::ZERO {
        thread::sleep(std::time::Duration::from_nanos(sleep.as_nanos() as u64));
    }
    while clock.now() < deadline {
        std::hint::spin_loop();
    }
}

static STOP: AtomicBool = AtomicBool::new(false);

/// Makes Ctrl+C, a request to terminate and a closed terminal window set the flag behind
/// [`stop_requested`] instead of ending the process, so that the robots get their final halt.
///
/// The first two do nothing else, so an impatient user does not cut the final halt short. The
/// third ends the process at once, without a halt, for when it hangs. Windows allows about 5
/// seconds after its window is closed.
///
/// On Unix a closed terminal is left ignored if it was ignored at the start, as under `nohup`.
pub fn catch_stop_signals() -> io::Result<()> {
    sys::catch_stop_signals()
}

/// Counts a stop signal and sets the flag. Returns whether the process has to end now. Only two
/// atomic operations, so a signal handler can call it.
fn stop_signal() -> bool {
    static COUNT: AtomicU32 = AtomicU32::new(0);
    request_stop();
    COUNT.fetch_add(1, Ordering::Relaxed) >= 2
}

/// Whether the process should end. Every thread polls this.
///
/// **Every blocking call in a driver needs a timeout** (a socket's `recv`, a queue's `pop`, a
/// slot's `wait`). A signal does not interrupt them, so a thread that blocks without one never
/// sees the flag and never ends.
pub fn stop_requested() -> bool {
    STOP.load(Ordering::Relaxed)
}

/// What Ctrl+C does, for a thread that decides to end the process.
pub fn request_stop() {
    STOP.store(true, Ordering::Relaxed);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sleeps_past_the_deadline_and_not_before() {
        let clock = Clock::start();
        for millis in [0, 1, 5] {
            let deadline = clock.now() + Duration::from_millis(millis);
            sleep_until(&clock, deadline);
            assert!(clock.now() >= deadline);
        }
        // Long past, as after a tick that overran, and as far as a time can be.
        let start = clock.now();
        sleep_until(&clock, Timestamp::ZERO);
        sleep_until(&clock, Timestamp::from_nanos(i64::MIN));
        assert!(clock.now() - start < Duration::from_secs(1));
    }

    #[test]
    fn low_priority_is_always_allowed() {
        thread::spawn(|| set_priority(Priority::Low).unwrap()).join().unwrap();
        thread::spawn(|| set_priority(Priority::Normal).unwrap()).join().unwrap();
    }

    /// The nice level, the real-time priority and the policy of the calling thread.
    #[cfg(target_os = "linux")]
    fn scheduling() -> [i32; 3] {
        let stat = std::fs::read_to_string("/proc/thread-self/stat").unwrap();
        // Field 3 follows the name, which is in brackets and may contain anything.
        let fields: Vec<_> = stat.rsplit_once(") ").unwrap().1.split(' ').collect();
        [19, 40, 41].map(|field| fields[field - 3].parse().unwrap())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_really_changes_the_thread() {
        let low = thread::spawn(|| set_priority(Priority::Low).map(|()| scheduling()));
        assert_eq!(low.join().unwrap().unwrap(), [10, 0, libc::SCHED_OTHER]);
        let realtime = thread::spawn(|| {
            set_priority(Priority::Realtime).ok()?;
            Some((scheduling(), thread::spawn(scheduling).join().unwrap()))
        });
        // `None` on a machine that does not allow it.
        if let Some((own, child)) = realtime.join().unwrap() {
            assert_eq!(own, [0, 10, libc::SCHED_FIFO]);
            assert_eq!(child, [0, 0, libc::SCHED_OTHER], "threads started from it are normal");
        }
    }

    #[test]
    fn a_refused_priority_does_not_stop_the_thread() {
        let (log, printer) =
            crate::logging::start_to(Clock::start(), record::log::Level::Info, io::sink()).unwrap();
        let name = |priority| {
            let body = || thread::current().name().map(str::to_string);
            spawn("worker", priority, log.clone(), body).unwrap().join().unwrap()
        };
        for priority in [Priority::Realtime, Priority::Normal, Priority::Low] {
            assert_eq!(name(priority).as_deref(), Some("worker"));
        }
        printer.finish();
    }

    #[test]
    fn the_process_can_be_prepared() {
        prepare_process().unwrap();
    }
}
