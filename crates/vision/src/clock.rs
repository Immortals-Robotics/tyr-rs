//! The offset between the clock of a camera computer and ours.
//!
//! A packet says when it was sent on the sender's clock, and we know when it arrived on
//! ours. The difference is the offset between the clocks plus the time the packet took. The
//! fastest packets take almost no time on a wired network, so the smallest difference seen
//! is the offset. It cannot be the smallest ever seen, because two clocks drift apart: the
//! estimate is allowed to rise slowly, and any packet that shows a smaller difference pulls
//! it down at once.

use base::msg::raw::SourceTime;
use base::{Duration, Timestamp};
use config::Config;

#[derive(Config, Clone, Copy, Debug, PartialEq)]
pub struct ClockCfg {
    /// How fast the clock of a camera computer may run away from ours, in seconds per second.
    /// The estimated offset rises no faster than this
    #[config(default = 500e-6, range = 0.0..=0.01)]
    pub max_drift: f64,
    /// A packet that seems to have taken longer than this was not delayed: the sender's clock
    /// was set back
    #[config(default = Duration::from_millis(100), range = Duration::from_millis(1)..=Duration::from_secs(10))]
    pub max_delay: Duration,
    /// When every packet has seemed that late for this long, the offset is estimated anew
    #[config(default = Duration::from_millis(500), range = Duration::ZERO..=Duration::from_secs(10))]
    pub resync_after: Duration,
}

/// The estimate for one sender.
#[derive(base::Record, Clone, Copy, Debug, Default, PartialEq)]
#[repr(C)]
pub struct ClockOffset {
    /// What to add to a time of the sender to get ours.
    offset: Duration,
    /// Arrival of the newest packet.
    updated: Timestamp,
    /// Since when every packet has been later than `max_delay`.
    late_since: Option<Timestamp>,
}

impl ClockOffset {
    /// Starts from one packet.
    pub fn new(sent: SourceTime, arrival: Timestamp) -> Self {
        Self { offset: sent.offset_to(arrival), updated: arrival, late_since: None }
    }

    /// Takes in a packet sent at `sent` on the sender's clock that arrived at `arrival` on
    /// ours.
    pub fn update(&mut self, sent: SourceTime, arrival: Timestamp, cfg: &ClockCfg) {
        let seen = sent.offset_to(arrival);
        let elapsed = (arrival - self.updated).max(Duration::ZERO);
        self.updated = arrival;
        if seen - self.offset > cfg.max_delay {
            let since = *self.late_since.get_or_insert(arrival);
            if arrival - since >= cfg.resync_after {
                self.offset = seen;
                self.late_since = None;
            }
            return;
        }
        self.late_since = None;
        self.offset = seen.min(self.offset + elapsed * cfg.max_drift);
    }

    /// A time of the sender on our clock.
    pub fn to_stack(&self, time: SourceTime) -> Timestamp {
        time.on_stack_clock(self.offset)
    }

    pub fn offset(&self) -> Duration {
        self.offset
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use base::rng::Rng;

    const START: Timestamp = Timestamp::from_nanos(50_000_000_000);
    /// The sender's clock reads this much less than ours.
    const OFFSET: Duration = Duration::from_millis(48_750);

    fn cfg() -> ClockCfg {
        ClockCfg::default()
    }

    /// The sender's reading of the moment `at`, with a clock that is fast by `drift`.
    fn sender(at: Timestamp, drift: f64) -> SourceTime {
        SourceTime::from_nanos((at - OFFSET + (at - START) * drift).as_nanos())
    }

    #[test]
    fn finds_the_offset_under_the_delays() {
        let seed = 3;
        let mut rng = Rng::new(seed);
        // The first packet waited in the socket while the stack started.
        let mut clock = ClockOffset::new(sender(START, 0.0), START + Duration::from_millis(80));
        for frame in 1..2000 {
            let sent = START + Duration::from_millis(10) * frame;
            let delay = Duration::from_micros(100 + i64::from(rng.below(900)));
            clock.update(sender(sent, 0.0), sent + delay, &cfg());
            if frame > 20 {
                let error = clock.offset() - OFFSET;
                let range = Duration::from_micros(100)..=Duration::from_micros(400);
                assert!(range.contains(&error), "seed {seed} frame {frame}: {error}");
            }
        }
        let captured = START + Duration::from_secs(30);
        let error = clock.to_stack(sender(captured, 0.0)) - captured;
        assert!(error.abs() < Duration::from_micros(400), "{error}");
    }

    #[test]
    fn follows_a_clock_that_drifts_either_way() {
        for drift in [-100e-6, 100e-6] {
            let mut clock = ClockOffset::new(sender(START, drift), START);
            // Ten minutes: the clocks end 60 ms apart from where they began.
            for frame in 1..60_000 {
                let sent = START + Duration::from_millis(10) * frame;
                clock.update(sender(sent, drift), sent + Duration::from_micros(150), &cfg());
                let error = clock.to_stack(sender(sent, drift)) - sent;
                assert!(error.abs() < Duration::from_micros(200), "drift {drift} frame {frame}: {error}");
            }
        }
    }

    #[test]
    fn a_burst_of_late_packets_moves_nothing() {
        let mut clock = ClockOffset::new(sender(START, 0.0), START);
        for frame in 1..300 {
            let sent = START + Duration::from_millis(10) * frame;
            // For a second, our receiving thread is held up by 30 ms.
            let delay = if (100..200).contains(&frame) { 30_000 } else { 100 };
            clock.update(sender(sent, 0.0), sent + Duration::from_micros(delay), &cfg());
            // The estimate may rise by the drift it allows for: half a millisecond in the
            // second that the delay lasts.
            let error = clock.offset() - OFFSET;
            assert!(error <= Duration::from_micros(650), "frame {frame}: {error}");
        }
    }

    #[test]
    fn a_clock_that_is_set_is_followed() {
        let step = Duration::from_secs(3);
        for back in [false, true] {
            let mut clock = ClockOffset::new(sender(START, 0.0), START);
            let mut wrong = Duration::ZERO;
            for frame in 1..200 {
                let sent = START + Duration::from_millis(10) * frame;
                let mut reading = sender(sent, 0.0);
                if frame >= 100 {
                    let stepped = if back { -step } else { step };
                    reading = SourceTime::from_nanos(reading.as_nanos() + stepped.as_nanos());
                }
                clock.update(reading, sent, &cfg());
                if clock.to_stack(reading) != sent {
                    wrong += Duration::from_millis(10);
                }
            }
            // Forwards is seen at once. Backwards looks like delay until it has lasted.
            let limit = if back { cfg().resync_after + Duration::from_millis(10) } else { Duration::ZERO };
            assert!(wrong <= limit, "back {back}: wrong for {wrong}");
        }
    }
}
