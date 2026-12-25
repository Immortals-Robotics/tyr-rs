//! The stack's clock.

use std::time::{Instant, SystemTime, UNIX_EPOCH};

use base::time::Timestamp;

/// A monotonic clock that reads as Unix time. One is started per process and copied into
/// every thread; all copies agree.
///
/// - It never steps back, whatever happens to the system's clock, so the difference of two
///   readings is always a real span of time.
/// - A reading is a date: the system's clock was read once, at the start.
/// - After the start it is not corrected any more. It drifts from the system's clock by the
///   error of the machine's oscillator and by every adjustment made since (NTP, a person).
///   Comparing it with another machine's time needs an estimate of the offset.
/// - It may or may not count the time a machine is asleep, depending on the system.
#[derive(Clone, Copy, Debug)]
pub struct Clock {
    origin: Instant,
    /// Unix time at `origin`.
    anchor: Timestamp,
}

impl Clock {
    pub fn start() -> Self {
        let origin = Instant::now();
        // A machine that believes it is before 1970 gets timestamps from 0, which still order.
        let unix = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
        Self { origin, anchor: Timestamp::from_nanos(unix.as_nanos() as i64) }
    }

    pub fn now(&self) -> Timestamp {
        Timestamp::from_nanos(self.anchor.as_nanos() + self.origin.elapsed().as_nanos() as i64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use base::time::Duration;

    #[test]
    fn reads_as_a_date_and_never_steps_back() {
        let clock = Clock::start();
        let unix = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos() as i64;
        assert!((clock.now() - Timestamp::from_nanos(unix)).abs() < Duration::from_secs(5));

        let copy = clock;
        let mut last = clock.now();
        for _ in 0..10_000 {
            let now = copy.now();
            assert!(now >= last);
            last = now;
        }
    }

    #[test]
    fn copies_agree_across_threads() {
        let clock = Clock::start();
        let before = clock.now();
        let there = std::thread::spawn(move || clock.now()).join().unwrap();
        assert!(before <= there && there <= clock.now());
    }
}
