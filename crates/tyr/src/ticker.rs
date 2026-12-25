//! When a fixed-rate thread ticks.

use base::time::{Duration, Timestamp};

use crate::clock::Clock;
use crate::os;

/// A schedule of one tick per period, on a fixed grid.
///
/// A tick that takes longer than the period costs the ticks it covers: the next one runs at
/// the next whole period, and there is never a burst to catch up. The grid itself does not
/// move, so late wake-ups do not add up.
///
/// It only does the arithmetic; [`wait`] joins it to the clock.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Ticker {
    period: Duration,
    deadline: Timestamp,
    overruns: u64,
    skipped: u64,
}

impl Ticker {
    /// The first tick is due one period after `now`. `period` must be positive.
    pub fn new(period: Duration, now: Timestamp) -> Self {
        assert!(period > Duration::ZERO, "a tick period of {period}");
        Self { period, deadline: now + period, overruns: 0, skipped: 0 }
    }

    /// When the next tick is due, if the previous one ended `now`. Counts an overrun when
    /// that is later than it should have been.
    pub fn schedule(&mut self, now: Timestamp) -> Timestamp {
        let behind = (now - self.deadline).as_nanos();
        if behind > 0 {
            let period = self.period.as_nanos();
            let missed = (behind - 1) / period + 1;
            self.deadline += self.period * missed;
            self.overruns += 1;
            self.skipped += missed as u64;
        }
        self.deadline
    }

    /// Begins the tick that was due, and returns how late it is `now`.
    pub fn begin(&mut self, now: Timestamp) -> Duration {
        let late = now - self.deadline;
        self.deadline += self.period;
        late
    }

    /// How often a tick was still running when the next one was due.
    pub fn overruns(&self) -> u64 {
        self.overruns
    }

    /// How many ticks that cost.
    pub fn skipped(&self) -> u64 {
        self.skipped
    }
}

/// Sleeps until the next tick is due. Returns the time it starts and how late that is.
pub fn wait(ticker: &mut Ticker, clock: &Clock) -> (Timestamp, Duration) {
    let deadline = ticker.schedule(clock.now());
    os::sleep_until(clock, deadline);
    let now = clock.now();
    (now, ticker.begin(now))
}

#[cfg(test)]
mod tests {
    use super::*;
    use base::rng::Rng;

    const PERIOD: Duration = Duration::from_millis(10);

    fn at(micros: i64) -> Timestamp {
        Timestamp::from_nanos(1_700_000_000_000_000_000) + Duration::from_micros(micros)
    }

    #[test]
    fn lateness_does_not_add_up() {
        let mut ticker = Ticker::new(PERIOD, at(0) - PERIOD);
        for tick in 0..1000 {
            let due = at(10_000 * tick);
            assert_eq!(ticker.schedule(due - Duration::from_millis(3).min(PERIOD * tick)), due);
            // TyrSharp counted the period from the late wake-up, which moves every later tick.
            assert_eq!(ticker.begin(due + Duration::from_micros(300)), Duration::from_micros(300));
        }
        assert_eq!((ticker.overruns(), ticker.skipped()), (0, 0));
    }

    #[test]
    fn starting_is_no_overrun() {
        let mut ticker = Ticker::new(PERIOD, at(0));
        assert_eq!(ticker.schedule(at(50)), at(10_000), "the clock moved on since `new`");
        assert_eq!(ticker.overruns(), 0);
    }

    #[test]
    fn an_overrun_skips_to_the_next_whole_period() {
        // The end of the tick that began at 0, the next deadline, and what was skipped.
        for (end, due, overruns, skipped) in [
            (10_000, 10_000, 0, 0), // just in time
            (10_001, 20_000, 1, 1),
            (19_999, 20_000, 1, 1),
            (20_000, 20_000, 1, 1),
            (20_001, 30_000, 1, 2),
            (35_000, 40_000, 1, 3),
            (3_600_000_000, 3_600_000_000, 1, 359_999), // the machine slept for an hour
        ] {
            let mut ticker = Ticker::new(PERIOD, at(0) - PERIOD);
            ticker.schedule(at(0));
            ticker.begin(at(0));
            assert_eq!(ticker.schedule(at(end)), at(due), "tick ended at {end}");
            assert_eq!((ticker.overruns(), ticker.skipped()), (overruns, skipped), "tick ended at {end}");
            // Asking again does not count again.
            assert_eq!(ticker.schedule(at(end)), at(due));
            assert_eq!(ticker.overruns(), overruns);
        }
    }

    #[test]
    fn never_a_burst_and_never_off_the_grid() {
        testkit::for_seeds(50, |seed| {
            let mut rng = Rng::new(seed);
            let mut now = at(0);
            let mut ticker = Ticker::new(PERIOD, now - PERIOD);
            let mut last_due = None;
            let mut ticks = 0;
            for _ in 0..500 {
                let due = ticker.schedule(now);
                assert!(due >= now, "a deadline in the past would run at once");
                assert_eq!((due - at(0)).as_nanos() % PERIOD.as_nanos(), 0);
                if let Some(last) = last_due {
                    assert!(due - last >= PERIOD);
                }
                last_due = Some(due);
                let start = due + Duration::from_micros((rng.f32() * 500.0) as i64);
                assert_eq!(ticker.begin(start), start - due);
                now = start + Duration::from_micros((rng.f32() * 25_000.0) as i64);
                ticks += 1;
            }
            // Every period of the grid either had a tick or was counted as skipped.
            let periods = (last_due.unwrap() - at(0)).as_nanos() / PERIOD.as_nanos() + 1;
            assert_eq!(periods as u64, ticks + ticker.skipped());
        });
    }

    #[test]
    fn waits_on_the_real_clock() {
        let clock = Clock::start();
        let mut ticker = Ticker::new(Duration::from_millis(1), clock.now());
        let mut last = Timestamp::ZERO;
        for _ in 0..5 {
            let (start, late) = wait(&mut ticker, &clock);
            assert!(start > last && late >= Duration::ZERO);
            last = start;
        }
    }
}
