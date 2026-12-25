//! When a camera took its frames, and the offset between the clock of its computer and ours.
//!
//! # The beat
//!
//! A camera takes its images at a fixed rate, but the capture time in a packet is when the
//! vision software got hold of the image. In the logs of RoboCup 2023 and 2026 that is within
//! half a millisecond of the camera's beat for most frames, and several times a second it is
//! about 9 ms late for one frame and less so for the next few, while the software catches
//! up. A ball at 4 m/s is 36 mm from where such a time puts it. Now and then an image is
//! left out altogether, and the frame numbers do not show it.
//!
//! So a capture time is never early and often on time, and [`Beat`] puts every frame on the
//! beat that the frames around it mark: each recent frame says "no later than my time plus
//! so many periods", and the earliest of those is taken. How many periods lie between two
//! frames follows from their times, rounded down, since a time is only ever late. The frame
//! numbers are not asked: they count packets, not images.
//!
//! A stamp that is a whole period late cannot be told from an image left out when it comes.
//! It is taken for the latter, and the frames after it
//! tell: when they come sooner than images can, the beat counted for nothing is taken out
//! again. The late frame has been given out a period late by then, and the frame that
//! tells is on the beat already given out, so it has no time of its own and is left out.
//!
//! The period is the slope of the line under the stamps of the last two seconds, through the
//! promptest of the oldest and of the newest. A camera has a beat when most of its stamps
//! are on that line and the rest later. One that takes its frames whenever it is ready has
//! stamps that wander off any line, and keeps the times it sends. So does a camera in its
//! first two seconds.
//!
//! The result is the beat, not the true time: it is early by a constant of up to the error
//! of the period times the frames looked at, some tens of microseconds, which moves nothing
//! between one frame and the next.
//!
//! A source without a fixed rate whose gaps vary by less than a millisecond passes for one
//! with a beat, and its times are moved by a fifth of a millisecond on average: a simulator
//! that steps by the wall clock turns [`ClockCfg::regular_frames`] off.
//!
//! # The offset
//!
//! A packet says when it was sent on the sender's clock, and we know when it arrived on
//! ours. The difference is the offset between the clocks plus the time the packet took. The
//! fastest packets take almost no time on a wired network, so the smallest difference seen
//! is the offset. It cannot be the smallest ever seen, because two clocks drift apart: the
//! estimate is allowed to rise slowly, and any packet that shows a smaller difference pulls
//! it down at once.

use base::msg::raw::SourceTime;
use base::{Duration, Ring, Timestamp};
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
    /// Put the capture times of a camera that takes its frames at a fixed rate back on that
    /// beat. Off, they are taken as sent, late frames included: for a simulator that steps
    /// by the wall clock, whose times are right as they are
    #[config(default = true)]
    pub regular_frames: bool,
}

/// The frames whose times bound the time of a new one. Long enough to span the frames in
/// which the vision software catches up, short enough that an error in the period adds up
/// to little.
const BEAT_WINDOW: usize = 16;
/// The frames that the period is measured over.
const BEAT_HISTORY: usize = 128;
/// The gaps between frames whose median is the first guess of the period.
const BEAT_GAPS: usize = 31;
/// So many gaps are needed for that.
const BEAT_MIN_GAPS: usize = 8;
/// A stamp within this share of the period of the line is a prompt one.
const BEAT_PROMPT: f64 = 1.0 / 16.0;
/// A camera has a beat when this share of the stamps in a full history is prompt. Gaps that
/// vary by a millisecond and a half at random leave less, a vision computer that stalls
/// every tenth frame more.
const BEAT_FOUND: f64 = 0.6;
/// It keeps the beat down to this share: a bad second of the vision computer, when the
/// beat is needed most, leaves more than that.
const BEAT_KEPT: f64 = 0.25;
/// A beat not found in this many frames is looked for anew, from the median gap of then:
/// the first guess was wrong, or the camera has changed its rate.
const BEAT_SEARCH: u32 = 2 * BEAT_HISTORY as u32;
/// A stamp may be this share of the period early for its beat.
const BEAT_EARLY: f64 = 1.0 / 16.0;
/// After a silence of this many times the usual gap between frames the beat is looked for
/// anew.
const BEAT_SILENCE: i64 = 64;

#[derive(base::Record, Clone, Copy, Debug, Default, PartialEq)]
#[repr(C)]
struct Beaten {
    /// As sent.
    captured: SourceTime,
    /// Which beat of the camera this frame is on, counted from some frame before.
    beat: u32,
}

/// The beat of one camera: see the [module documentation](self).
#[derive(base::Record, Clone, Copy, Debug, Default, PartialEq)]
#[repr(C)]
pub struct Beat {
    /// The newest frames, oldest first, with the beats they are on if there is one.
    history: Ring<Beaten, BEAT_HISTORY>,
    /// Between one frame and the next, as sent.
    gaps: Ring<Duration, BEAT_GAPS>,
    /// The time between two images. Zero until there are frames to tell.
    period: Duration,
    /// When the newest frame was captured, if the camera has a beat.
    time: SourceTime,
    /// Whether it has one.
    found: bool,
    /// Frames since the search for one began.
    searched: u32,
}

impl Beat {
    /// Takes the next frame of the camera, whose capture time is `captured` as sent. Returns
    /// when it was captured. Frames must come in the order they were taken.
    ///
    /// The time is not after that of the frame before when that one was put on the beat that
    /// was this frame's: such a frame is to be left out.
    pub fn on_frame(&mut self, captured: SourceTime) -> SourceTime {
        let Some(before) = self.history.newest().copied() else {
            return self.start(captured);
        };
        let gap = captured - before.captured;
        if gap <= Duration::ZERO {
            // The sender's clock was set back.
            *self = Self::default();
            return self.start(captured);
        }
        self.gaps.push(gap);
        let Some(typical) = self.typical_gap().filter(|typical| gap < *typical * BEAT_SILENCE) else {
            return self.start(captured);
        };
        if self.period == Duration::ZERO || self.searched > BEAT_SEARCH {
            self.start(before.captured);
            self.period = typical;
        }
        let period = self.period;

        // A time is late or on time, so the beats since the frame before are those that fit
        // in, with a little room for a time that is early after all.
        let since = captured - self.time + period * BEAT_EARLY;
        let fit = (since.as_nanos() / period.as_nanos().max(1)).clamp(0, i64::from(u32::MAX));
        let mut beat = before.beat.wrapping_add(fit.max(1) as u32);
        // The newest time given out, when this frame turns out to be on that beat itself.
        let mut taken = None;
        if fit == 0
            && let Some(frames) = self.frames_since_a_long_gap()
        {
            // Too soon for a beat of its own. A stamp a whole period late looks like an image
            // left out until the frames after it come sooner than images can: then the beat
            // that was counted for nothing is taken out again.
            for frame in self.history.iter_mut().rev().take(frames) {
                frame.beat = frame.beat.wrapping_sub(1);
            }
            beat = before.beat;
            taken = Some(self.time);
        }
        self.history.push(Beaten { captured, beat });
        if let Some(measured) = self.measured_period() {
            self.period = measured;
        }

        let period = self.period;
        let bound = |frame: &Beaten| {
            let beats = i64::from(beat.wrapping_sub(frame.beat));
            SourceTime::from_nanos(frame.captured.as_nanos().saturating_add((period * beats).as_nanos()))
        };
        // The frame itself is among them: its time is no later than its stamp.
        let time = self.history.iter().rev().take(BEAT_WINDOW + 1).map(bound).fold(captured, SourceTime::min);
        self.time = time;
        self.found = self.has_a_beat();
        self.searched = if self.found { 0 } else { self.searched + 1 };
        match (self.found, taken) {
            (false, _) => captured,
            (true, None) => time,
            // The same time again and not one a hair after it: two frames cannot share a
            // beat, and the one before has been given out.
            (true, Some(taken)) => time.min(taken),
        }
    }

    /// The time between two images, if the camera has a beat.
    pub fn period(&self) -> Option<Duration> {
        self.found.then_some(self.period)
    }

    /// Forgets the beat. The gaps stay: they are the camera's, beat or not.
    fn start(&mut self, captured: SourceTime) -> SourceTime {
        self.history.clear();
        self.history.push(Beaten { captured, beat: 0 });
        self.period = Duration::ZERO;
        self.time = captured;
        self.found = false;
        self.searched = 0;
        captured
    }

    /// How many of the newest frames there are from the last one that came more than a beat
    /// after the frame before it, if that is among the frames that bound a new one.
    fn frames_since_a_long_gap(&self) -> Option<usize> {
        let newer = self.history.iter().rev();
        let older = newer.clone().skip(1);
        let long = |(frame, older): (&Beaten, &Beaten)| frame.beat.wrapping_sub(older.beat) > 1;
        newer.zip(older).take(BEAT_WINDOW).position(long).map(|before| before + 1)
    }

    /// The median of the gaps between frames.
    fn typical_gap(&self) -> Option<Duration> {
        if self.gaps.len() < BEAT_MIN_GAPS {
            return None;
        }
        let mut sorted = [Duration::ZERO; BEAT_GAPS];
        let gaps = &mut sorted[..self.gaps.len()];
        for (slot, gap) in gaps.iter_mut().zip(self.gaps.iter()) {
            *slot = *gap;
        }
        gaps.sort_unstable();
        Some(gaps[gaps.len() / 2])
    }

    /// How late the stamp of `frame` is for its beat, against that of the newest frame.
    fn late(&self, frame: &Beaten) -> Duration {
        let newest = self.history.newest().copied().unwrap_or_default();
        let beats = i64::from(newest.beat.wrapping_sub(frame.beat));
        (frame.captured - newest.captured) + self.period * beats
    }

    /// The period from the frames of the history that were stamped most promptly: one of its
    /// oldest third and one of its newest. A stamp is late or on time, so the line under all
    /// of them is the beat, and those two are the nearest to it.
    fn measured_period(&self) -> Option<Duration> {
        let third = self.history.len() / 3;
        if third < 2 {
            return None;
        }
        let old = self.history.iter().take(third).min_by_key(|frame| self.late(frame))?;
        let new = self.history.iter().rev().take(third).min_by_key(|frame| self.late(frame))?;
        let beats = i64::from(new.beat.wrapping_sub(old.beat));
        (beats > 0).then(|| (new.captured - old.captured) / beats as f64)
    }

    /// Whether the stamps of the history are those of a camera with a fixed rate: many on
    /// one line, the rest later. Without a fixed rate they wander off any line.
    fn has_a_beat(&self) -> bool {
        let late = || self.history.iter().map(|frame| self.late(frame));
        let Some(earliest) = late().min().filter(|_| self.history.is_full()) else {
            return false;
        };
        let prompt = late().filter(|late| *late - earliest <= self.period * BEAT_PROMPT).count();
        let needed = if self.found { BEAT_KEPT } else { BEAT_FOUND };
        prompt as f64 >= BEAT_HISTORY as f64 * needed
    }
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

    /// A camera that takes an image every `PERIOD`, and vision software that stamps each
    /// image a little later, or much later while it catches up after a stall.
    const PERIOD: Duration = Duration::from_nanos(13_612_345);
    /// The stamp of an image that the software got at once is this late at most.
    const PROMPT: Duration = Duration::from_micros(400);

    struct Stream {
        rng: Rng,
        /// The image being taken, counted from the start.
        image: i64,
        /// How late the software is with it.
        behind: Duration,
    }

    impl Stream {
        fn new(seed: u64) -> Self {
            Self { rng: Rng::new(seed), image: 0, behind: Duration::ZERO }
        }

        /// When the next image was taken, and its stamp. One image in `stall` is held up
        /// by 9 ms, and the software works that off over the next few.
        fn next(&mut self, period: Duration, stall: u32) -> (SourceTime, SourceTime) {
            self.image += 1;
            self.behind = (self.behind - Duration::from_millis(4)).max(Duration::ZERO);
            if self.rng.below(stall) == 0 {
                self.behind = self.behind.max(Duration::from_millis(9));
            }
            let taken = sender(START + period * self.image, 0.0);
            let prompt = Duration::from_micros(100 + i64::from(self.rng.below(300)));
            (taken, SourceTime::from_nanos(taken.as_nanos() + (self.behind + prompt).as_nanos()))
        }
    }

    /// Once the period is known from many frames, a time is on the beat: a little early
    /// because the period is not exact, and no later than the promptest stamp.
    const ON_THE_BEAT: core::ops::RangeInclusive<Duration> = Duration::from_micros(-100)..=PROMPT;

    /// Gives `beat` the frame and returns how far its time is from when the image was taken.
    /// That is never later than the stamp nor more than `early` before the image, and on the
    /// beat when that is `settled`. `run` names the seed and the frame for a failure.
    fn beat_error(
        beat: &mut Beat,
        (taken, stamp): (SourceTime, SourceTime),
        settled: bool,
        early: Duration,
        run: (u64, u32),
    ) -> Duration {
        let time = beat.on_frame(stamp);
        let error = time - taken;
        assert!(time <= stamp && error > -early, "seed {} frame {}: {error}", run.0, run.1);
        assert!(!settled || ON_THE_BEAT.contains(&error), "seed {} frame {}: {error}", run.0, run.1);
        assert!(!settled || beat.period().is_some(), "seed {} frame {}: no beat", run.0, run.1);
        error
    }

    /// A wrong first guess of the period puts the first frames this early at most.
    const EARLY: Duration = Duration::from_millis(2);
    /// The frames after which a beat is found and settled, also when the first guess of the
    /// period was wrong.
    const SETTLED: u32 = 600;

    #[test]
    fn late_frames_are_put_back_on_the_beat() {
        for seed in 0..20 {
            let (mut stream, mut beat) = (Stream::new(seed), Beat::default());
            let mut late = 0;
            for number in 0..3000 {
                let frame = stream.next(PERIOD, 12);
                late += u32::from(frame.1 - frame.0 > Duration::from_millis(3));
                let error = beat_error(&mut beat, frame, number > SETTLED, EARLY, (seed, number));
                if number + 2 < BEAT_HISTORY as u32 {
                    // Too few frames to tell a beat from chance.
                    assert_eq!(
                        (beat.period(), error),
                        (None, frame.1 - frame.0),
                        "seed {seed} frame {number}"
                    );
                }
            }
            assert!(late > 300, "seed {seed}: the test needs late frames, {late}");
            let period = beat.period().expect("checked with every frame");
            assert!((period - PERIOD).abs() < Duration::from_micros(5), "seed {seed}: {period}");
        }
    }

    #[test]
    fn an_image_left_out_is_not_a_late_frame() {
        for seed in 0..20 {
            let (mut stream, mut beat) = (Stream::new(seed), Beat::default());
            for number in 0..3000 {
                let mut frame = stream.next(PERIOD, 12);
                if stream.rng.below(20) == 0 {
                    // The camera left an image out, or its packet was lost.
                    frame = stream.next(PERIOD, 12);
                }
                beat_error(&mut beat, frame, number > SETTLED, EARLY, (seed, number));
            }
        }
    }

    #[test]
    fn a_stamp_a_period_late_is_not_an_image_left_out() {
        const STALLED: u32 = 1000;
        // The software is behind by more than the time between two images, and works it off
        // as it does a short stall. Its first stamp is as late as one after an image left
        // out, and what tells them apart is that the next ones come sooner than images do.
        for stall in [0.95, 1.05, 1.5, 2.0, 2.6] {
            let caught_up = (PERIOD * stall / Duration::from_millis(4)).ceil() as u32;
            for seed in 0..20 {
                let (mut stream, mut beat) = (Stream::new(seed), Beat::default());
                let (mut off, mut again) = (0, 0);
                let mut before = sender(START, 0.0);
                for number in 0..2 * STALLED {
                    if number == STALLED {
                        stream.behind = PERIOD * stall + Duration::from_millis(4);
                    }
                    let frame = stream.next(PERIOD, 12);
                    let settled = number > SETTLED && !(STALLED..=STALLED + caught_up).contains(&number);
                    let error = beat_error(&mut beat, frame, settled, EARLY, (seed, number));
                    if number < SETTLED {
                        continue;
                    }
                    let run = format!("stall {stall} seed {seed} frame {number}");
                    assert!(beat.period().is_some(), "{run}");
                    off += u32::from(number >= STALLED && !ON_THE_BEAT.contains(&error));
                    // Until the two are told apart the frame is where an image left out would
                    // put it, on the beat of the frame after it. That one then has no time of
                    // its own, and says so: it is not a hair later, which would be a ball
                    // that crossed the field in no time.
                    let time = SourceTime::from_nanos(frame.0.as_nanos() + error.as_nanos());
                    again += u32::from(time <= before);
                    assert!(time <= before || time - before > PERIOD * 0.9, "{run}: {}", time - before);
                    before = before.max(time);
                }
                let counted = stall.ceil() as u32;
                assert!(
                    off <= 2 * counted && again <= counted,
                    "stall {stall} seed {seed}: {off} off, {again} again"
                );
                assert!(
                    stall < 1.0 || again > 0,
                    "stall {stall} seed {seed}: the test needs a stamp taken for an image left out"
                );
            }
        }
    }

    #[test]
    fn the_count_of_beats_wraps() {
        for seed in 0..5 {
            let (mut stream, mut beat) = (Stream::new(seed), Beat::default());
            for _ in 0..SETTLED {
                beat.on_frame(stream.next(PERIOD, 12).1);
            }
            let mut wrapping = beat;
            let newest = beat.history.newest().expect("frames were taken").beat;
            for frame in wrapping.history.iter_mut() {
                frame.beat = frame.beat.wrapping_add(u32::MAX - newest - 100);
            }
            for number in 0..SETTLED {
                let mut frame = stream.next(PERIOD, 12);
                if stream.rng.below(20) == 0 {
                    frame = stream.next(PERIOD, 12);
                }
                assert_eq!(wrapping.on_frame(frame.1), beat.on_frame(frame.1), "seed {seed} frame {number}");
            }
        }
    }

    #[test]
    fn a_beat_found_again_is_right_from_its_first_frame() {
        for seed in 0..20 {
            let mut rng = Rng::new(seed);
            let mut beat = Beat::default();
            let mut taken = sender(START, 0.0);
            let mut found = 0;
            for number in 0..2400_u32 {
                // For a while the camera takes a frame whenever it is ready.
                let regular = !(800..1200).contains(&number);
                let gap =
                    if regular { PERIOD.as_nanos() } else { 11_000_000 + i64::from(rng.below(4_000_000)) };
                taken = SourceTime::from_nanos(taken.as_nanos() + gap);
                let stamp =
                    SourceTime::from_nanos(taken.as_nanos() + 100_000 + i64::from(rng.below(300_000)));
                let time = beat.on_frame(stamp);
                if regular && beat.period().is_some() {
                    found += 1;
                    let error = time - taken;
                    assert!(ON_THE_BEAT.contains(&error), "seed {seed} frame {number}: {error}");
                }
            }
            assert!(found > 1500, "seed {seed}: on the beat in {found} frames");
        }
    }

    #[test]
    fn a_camera_without_a_beat_keeps_its_times() {
        // A frame whenever the camera is ready: 13 ms after the one before, give or take.
        for spread in [1_500_000, 2_000_000, 4_000_000, 20_000_000] {
            for seed in 0..20 {
                let mut rng = Rng::new(seed);
                let mut beat = Beat::default();
                let mut stamp = sender(START, 0.0);
                for frame in 0..3000 {
                    let gap = 13_000_000 - spread / 2 + i64::from(rng.below(spread as u32));
                    stamp = SourceTime::from_nanos(stamp.as_nanos() + gap);
                    assert_eq!(beat.on_frame(stamp), stamp, "spread {spread} seed {seed} frame {frame}");
                    assert_eq!(beat.period(), None, "spread {spread} seed {seed} frame {frame}");
                }
            }
        }
    }

    #[test]
    fn a_new_rate_is_followed() {
        // To 100 Hz and back, and a twentieth slower and faster.
        let fast = Duration::from_nanos(9_987_654);
        let slow = PERIOD * 1.05;
        const TURN: u32 = 2000;
        let turns = [(PERIOD, fast), (fast, PERIOD), (PERIOD, slow), (slow, PERIOD)];
        for (seed, (first, second)) in (0..10).flat_map(|seed| turns.map(|turn| (seed, turn))) {
            let (mut stream, mut beat) = (Stream::new(seed), Beat::default());
            let mut early = 0;
            for number in 0..2 * TURN {
                let frame = if number < TURN {
                    stream.next(first, 12)
                } else {
                    if number == TURN {
                        stream.image = 0;
                    }
                    // The new rate starts where the old one ended.
                    let (taken, stamp) = stream.next(second, 12);
                    let later = |time: SourceTime| {
                        SourceTime::from_nanos(time.as_nanos() + (first * i64::from(TURN)).as_nanos())
                    };
                    (later(taken), later(stamp))
                };
                // The old beat is given up, and the new one is looked for from the start.
                let settled = (SETTLED..TURN).contains(&number) || number >= TURN + SETTLED + BEAT_SEARCH;
                let error = beat_error(&mut beat, frame, settled, first.max(second), (seed, number));
                early += u32::from(error < *ON_THE_BEAT.start());
            }
            // A slower camera is early for the old beat, by less than a period, until the
            // frames of the new rate show that the old beat is gone.
            assert!(early <= BEAT_HISTORY as u32, "seed {seed}: {early} frames were put too early");
        }
    }

    #[test]
    fn a_silence_starts_the_beat_anew() {
        const SILENT: u32 = 1000;
        // Ten minutes: an error in the period too small to matter over the frames looked at
        // is milliseconds by now. Half a second is a camera unplugged for a moment, and its
        // beat goes on.
        for (images, anew) in [(44_000, true), (40, false)] {
            for seed in 0..20 {
                let (mut stream, mut beat) = (Stream::new(seed), Beat::default());
                for number in 0..2 * SILENT {
                    if number == SILENT {
                        stream.image += images;
                    }
                    let searching = anew && (SILENT..SILENT + SETTLED).contains(&number);
                    let settled = number >= SETTLED && !searching;
                    let frame = stream.next(PERIOD, 12);
                    beat_error(&mut beat, frame, settled, Duration::from_micros(100), (seed, number));
                }
            }
        }
    }

    #[test]
    fn a_sender_clock_set_back_starts_the_beat_anew() {
        let back = Duration::from_secs(3).as_nanos();
        const SET: u32 = 1000;
        for seed in 0..20 {
            let (mut stream, mut beat) = (Stream::new(seed), Beat::default());
            // A camera whose first frame is the first of the new clock.
            let mut new = Beat::default();
            for number in 0..2 * SET {
                let (mut taken, mut stamp) = stream.next(PERIOD, 12);
                if number < SET {
                    beat_error(&mut beat, (taken, stamp), number >= SETTLED, EARLY, (seed, number));
                    continue;
                }
                taken = SourceTime::from_nanos(taken.as_nanos() - back);
                stamp = SourceTime::from_nanos(stamp.as_nanos() - back);
                // Nothing of the old clock is left to tell the new beat by.
                let error =
                    beat_error(&mut beat, (taken, stamp), number >= SET + SETTLED, EARLY, (seed, number));
                let as_new = (new.on_frame(stamp) - taken, new.period());
                assert_eq!((error, beat.period()), as_new, "seed {seed} frame {number}");
            }
        }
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
