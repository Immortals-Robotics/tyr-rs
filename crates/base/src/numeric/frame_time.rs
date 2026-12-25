//! The time between a camera's frames, from their numbers and capture times.

use crate::Record;
use crate::containers::Ring;
use crate::time::{Duration, Timestamp};

const HISTORY: usize = 100;
/// Once the history is full only every tenth frame received is taken, so that it spans ten seconds
/// at 100 Hz.
const STRIDE: u32 = 10;

#[derive(Clone, Copy, PartialEq, Default, Debug, Record)]
#[repr(C)]
struct Sample {
    time: Timestamp,
    frame: u32,
}

/// The recent frames of one camera. Start a new one when the camera restarts its numbering.
#[derive(Clone, Copy, PartialEq, Default, Debug, Record)]
#[repr(C)]
pub struct FrameTimes {
    samples: Ring<Sample, HISTORY>,
    /// Frames passed over since the newest sample.
    skipped: u32,
}

impl FrameTimes {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add(&mut self, frame: u32, time: Timestamp) {
        if self.samples.is_full() && self.skipped + 1 < STRIDE {
            self.skipped += 1;
            return;
        }
        self.skipped = 0;
        self.samples.push(Sample { time, frame });
    }

    /// The mean time per frame, missing frames accounted for: the slope of a straight line
    /// through capture time over frame number. `None` before two different frames.
    ///
    /// Goes through the whole history, so call it once per frame and keep the result.
    pub fn interval(&self) -> Option<Duration> {
        let origin = *self.samples.oldest()?;
        // Relative to one sample, so that a double holds the values exactly. The number is
        // signed: packets can arrive out of order, and the counter can wrap.
        let relative = self.samples.iter().map(|sample| {
            let frame = sample.frame.wrapping_sub(origin.frame) as i32;
            (frame as f64, (sample.time - origin.time).as_nanos() as f64)
        });
        let count = self.samples.len() as f64;
        let (sum_x, sum_y) = relative.clone().fold((0.0, 0.0), |sum, (x, y)| (sum.0 + x, sum.1 + y));
        let (mean_x, mean_y) = (sum_x / count, sum_y / count);
        let (mut xx, mut xy) = (0.0f64, 0.0f64);
        for (x, y) in relative {
            xx += (x - mean_x) * (x - mean_x);
            xy += (x - mean_x) * (y - mean_y);
        }
        (xx > 0.0).then(|| Duration::from_nanos((xy / xx).round() as i64))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rng::Rng;

    const START: Timestamp = Timestamp::from_nanos(1_700_000_000_000_000_000);
    const DT: Duration = Duration::from_micros(12_345);

    fn capture(frame: i64) -> Timestamp {
        START + DT * frame
    }

    #[test]
    fn needs_two_different_frames() {
        let mut times = FrameTimes::new();
        assert_eq!(times.interval(), None);
        times.add(7, capture(7));
        assert_eq!(times.interval(), None);
        times.add(7, capture(8));
        assert_eq!(times.interval(), None);
        times.add(8, capture(8));
        assert!(times.interval().is_some());
    }

    #[test]
    fn exact_with_missing_frames_and_a_wrapping_counter() {
        let mut times = FrameTimes::new();
        for frame in (0..3000).filter(|frame| frame % 7 != 3) {
            times.add((u32::MAX - 1500).wrapping_add(frame), capture(frame as i64));
        }
        assert_eq!(times.interval(), Some(DT));
    }

    #[test]
    fn averages_out_jitter() {
        let seed = 4;
        let mut rng = Rng::new(seed);
        let mut times = FrameTimes::new();
        for frame in 0..1100 {
            times.add(frame, capture(frame as i64) + Duration::from_nanos(rng.below(2_000_000) as i64));
        }
        let error = (times.interval().unwrap() - DT).abs();
        assert!(error < Duration::from_nanos(1_000), "seed {seed}: off by {error}");
    }

    #[test]
    fn a_late_frame_at_the_start_is_harmless() {
        // Frame 99 arrives after frame 100. TyrSharp subtracts the numbers unsigned, gets
        // 4294967295, and reports almost zero until that sample leaves the history.
        let mut times = FrameTimes::new();
        for frame in [100, 99, 101, 102, 103, 104] {
            times.add(frame, capture(frame as i64));
        }
        assert_eq!(times.interval(), Some(DT));
    }

    #[test]
    fn keeps_up_with_a_camera_that_never_sends_a_multiple_of_ten() {
        // Odd numbers only. TyrSharp keeps the first hundred samples for ever.
        let mut times = FrameTimes::new();
        for i in 0..100 {
            times.add(2 * i + 1, START + DT * i as i64);
        }
        let slower = START + DT * 100;
        for i in 100..1100 {
            times.add(2 * i + 1, slower + DT * 2 * (i as i64 - 100));
        }
        assert_eq!(times.interval(), Some(DT));
    }

    #[test]
    fn recovers_from_a_restarted_counter_within_a_history() {
        let mut times = FrameTimes::new();
        for frame in 0..5000 {
            times.add(frame, capture(frame as i64));
        }
        for frame in 0..1000 {
            times.add(frame, capture(5000 + frame as i64));
        }
        assert_eq!(times.interval(), Some(DT));
    }
}
