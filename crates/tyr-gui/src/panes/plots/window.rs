//! The part of the session the plots show, and the range of values that fits it.

use base::Timestamp;

/// Where the cursor is in the window while the window follows it. What is to its right is
/// the future of a replay.
const CURSOR_AT: f64 = 0.8;
/// The narrowest window in seconds: a few ticks.
pub(super) const MIN_WIDTH: f64 = 0.05;
/// Wider than any session. A window of this width shows the whole session as it grows.
pub(super) const WHOLE: f64 = 1e6;

/// The time window that all plots share. Times are in seconds since [`crate::panes::Session::zero`].
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Window {
    /// How much time is shown, unless the session is shorter.
    pub(super) width: f64,
    /// Whether the window goes with the cursor.
    pub(super) follow: bool,
    /// Where it was put, which a shorter session may not have.
    left: f64,
    /// Where it was in the last frame.
    shown: f64,
    /// It was moved by hand since then.
    moved: bool,
    /// The cursor was put here by a click in a plot. The window stays where it is until the
    /// cursor moves on, or the plot would slide away under the pointer.
    held: Option<Timestamp>,
}

impl Window {
    pub(super) fn new(width: f64, follow: bool) -> Self {
        let width = if width.is_finite() { width.clamp(MIN_WIDTH, WHOLE) } else { 10.0 };
        Self { width, follow, left: 0.0, shown: 0.0, moved: false, held: None }
    }

    /// Moves the window for a cursor at `cursor` in a session that goes from `start` to `end`,
    /// and returns its left and right edge. It never shows more than the session.
    pub(super) fn place(
        &mut self,
        cursor: Timestamp,
        zero: Timestamp,
        (start, end): (f64, f64),
    ) -> (f64, f64) {
        let end = end.max(start + MIN_WIDTH);
        let width = self.width.min(end - start);
        if self.held != Some(cursor) {
            self.held = None;
        }
        if self.follow && self.held.is_none() {
            self.left = (cursor - zero).as_secs_f64() - CURSOR_AT * width;
        }
        // With a rounding error the last left edge can be before `start`.
        self.shown = self.left.clamp(start, (end - width).max(start));
        if std::mem::take(&mut self.moved) || (self.follow && self.held.is_none()) {
            // No further than there is something to see, or it would slide on when a live session grows.
            // At any other time it is another session that cuts the window, and the one before may come
            // back.
            self.left = self.shown;
        }
        (self.shown, self.shown + width)
    }

    /// Keeps the window in place although the cursor jumps to `cursor`.
    pub(super) fn hold(&mut self, cursor: Timestamp) {
        self.held = Some(cursor);
    }

    /// Follows the cursor again, from wherever the window was moved to.
    pub(super) fn resume(&mut self) {
        (self.follow, self.held) = (true, None);
    }

    /// Moves the window by hand, which takes it off the cursor.
    pub(super) fn pan(&mut self, seconds: f64) {
        // A zoom in the same frame goes on from here.
        self.shown += seconds;
        self.left = self.shown;
        (self.follow, self.moved) = (false, true);
    }

    /// Shows `factor` times less time. The moment `around` stays where it is, but for a
    /// window that goes with the cursor. The session is `length` seconds long.
    pub(super) fn zoom(&mut self, factor: f64, around: f64, length: f64) {
        let end = length.max(MIN_WIDTH);
        let before = self.width.min(end);
        let after = (before / factor).clamp(MIN_WIDTH, end);
        self.left = around - (around - self.shown) * after / before;
        self.moved = true;
        self.width = if after >= end { WHOLE } else { after };
    }
}

/// The range of values to show for data from `low` to `high`: a little more than the data,
/// however small it is. Only a flat line has no scale of its own, and gets one that puts it
/// in the middle.
pub(super) fn fit(low: f64, high: f64) -> (f64, f64) {
    let size = low.abs().max(high.abs());
    let height = high - low;
    // Differences this small are rounding.
    if height > size * 1e-9 {
        let margin = height * 0.08;
        (low - margin, high + margin)
    } else {
        let half = if size > 0.0 { size * 0.1 } else { 1.0 };
        (low - half, high + half)
    }
}

/// Steps in seconds that a clock divides time in, each a multiple of the one before.
const TIME_STEPS: [f64; 16] = [
    0.001, 0.005, 0.01, 0.05, 0.1, 0.5, 1.0, 5.0, 10.0, 60.0, 300.0, 600.0, 3600.0, 21_600.0, 86_400.0,
    864_000.0,
];

/// The three step sizes of the time grid when lines may be `closest` seconds apart.
pub(super) fn time_grid(closest: f64) -> [f64; 3] {
    let at = TIME_STEPS.partition_point(|step| *step < closest).min(TIME_STEPS.len() - 3);
    [TIME_STEPS[at], TIME_STEPS[at + 1], TIME_STEPS[at + 2]]
}

/// The three step sizes of the grid of values when lines may be `closest` apart: 1, 2 or 5
/// times a power of ten, and two multiples of it.
pub(super) fn value_grid(closest: f64) -> [f64; 3] {
    let power = 10f64.powf(closest.max(1e-300).log10().floor());
    match closest / power {
        ..=1.0 => [power, 5.0 * power, 10.0 * power],
        ..=2.0 => [2.0 * power, 10.0 * power, 20.0 * power],
        ..=5.0 => [5.0 * power, 10.0 * power, 50.0 * power],
        _ => [10.0 * power, 50.0 * power, 100.0 * power],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(seconds: f64) -> Timestamp {
        Timestamp::from_secs_f64(seconds)
    }

    fn close(a: (f64, f64), b: (f64, f64)) {
        assert!((a.0 - b.0).abs() < 1e-6 && (a.1 - b.1).abs() < 1e-6, "{a:?} is not {b:?}");
    }

    #[test]
    fn the_cursor_is_at_80_percent_but_for_the_ends() {
        let start = at(100.0);
        let mut window = Window::new(10.0, true);
        close(window.place(at(150.0), start, (0.0, 60.0)), (42.0, 52.0));
        close(window.place(at(103.0), start, (0.0, 60.0)), (0.0, 10.0));
        close(window.place(at(159.0), start, (0.0, 60.0)), (50.0, 60.0));
        close(window.place(at(102.0), start, (0.0, 4.0)), (0.0, 4.0));
        close(window.place(at(100.0), start, (0.0, 0.0)), (0.0, MIN_WIDTH));
    }

    #[test]
    fn panning_takes_the_window_off_the_cursor() {
        let mut window = Window::new(10.0, true);
        window.place(at(50.0), at(0.0), (0.0, 60.0));
        window.pan(-5.0);
        close(window.place(at(55.0), at(0.0), (0.0, 60.0)), (37.0, 47.0));
        window.pan(-500.0);
        close(window.place(at(55.0), at(0.0), (0.0, 60.0)), (0.0, 10.0));
        window.resume();
        close(window.place(at(50.0), at(0.0), (0.0, 60.0)), (42.0, 52.0));
    }

    #[test]
    fn a_window_as_long_as_a_replay_shows_all_of_it() {
        // Lengths that lose their last bit when they are subtracted.
        let mut rand = base::rng::Rng::new(33);
        for _ in 0..10_000 {
            let start = f64::from(rand.f32()) * 5.0 + 1e-9;
            let ends = (start, start + f64::from(rand.f32()) * 10.0 + 0.1);
            for (width, follow) in [(WHOLE, true), (10.2, false)] {
                close(Window::new(width, follow).place(at(3.0), at(0.0), ends), ends);
            }
        }
        close(Window::new(1.0, true).place(at(102.0), at(100.0), (1.9, 6.0)), (1.9, 2.9));
    }

    #[test]
    fn a_window_comes_back_with_the_session_it_was_put_in() {
        let mut window = Window::new(2.0, false);
        window.pan(3.0);
        let (original, replay) = ((0.0, 60.0), (10.0, 15.0));
        close(window.place(at(3.0), at(0.0), original), (3.0, 5.0));
        close(window.place(at(10.0), at(0.0), replay), (10.0, 12.0));
        close(window.place(at(3.0), at(0.0), original), (3.0, 5.0));
        window.place(at(10.0), at(0.0), replay);
        window.pan(1.0);
        window.place(at(10.0), at(0.0), replay);
        close(window.place(at(3.0), at(0.0), original), (11.0, 13.0));
    }

    #[test]
    fn a_window_at_the_live_end_stays_when_it_is_let_go() {
        let live = |end: f64| (0.0, end);
        for unfollow in [false, true] {
            let mut window = Window::new(10.0, true);
            close(window.place(at(60.0), at(0.0), live(60.0)), (50.0, 60.0));
            if unfollow {
                window.follow = false;
            } else {
                window.hold(at(55.0));
            }
            close(window.place(at(55.0), at(0.0), live(61.0)), (50.0, 60.0));
            close(window.place(at(55.0), at(0.0), live(70.0)), (50.0, 60.0));
        }
    }

    #[test]
    fn a_pan_and_a_zoom_in_one_frame_both_count() {
        let mut window = Window::new(10.0, false);
        window.pan(20.0);
        window.place(at(0.0), at(0.0), (0.0, 60.0));
        window.pan(4.0);
        window.zoom(2.0, 24.0, 60.0);
        close(window.place(at(0.0), at(0.0), (0.0, 60.0)), (24.0, 29.0));
    }

    #[test]
    fn a_click_in_a_plot_does_not_move_it() {
        let mut window = Window::new(10.0, true);
        window.place(at(50.0), at(0.0), (0.0, 60.0));
        window.hold(at(43.0));
        close(window.place(at(43.0), at(0.0), (0.0, 60.0)), (42.0, 52.0));
        close(window.place(at(43.1), at(0.0), (0.0, 60.0)), (35.1, 45.1));
        close(window.place(at(43.0), at(0.0), (0.0, 60.0)), (35.0, 45.0));
    }

    #[test]
    fn zooming_keeps_the_moment_under_the_pointer() {
        let mut window = Window::new(10.0, false);
        window.pan(20.0);
        window.place(at(0.0), at(0.0), (0.0, 60.0));
        window.zoom(2.0, 22.0, 60.0);
        close(window.place(at(0.0), at(0.0), (0.0, 60.0)), (21.0, 26.0));
        window.zoom(1e-9, 22.0, 60.0);
        assert_eq!(window.width, WHOLE);
        close(window.place(at(0.0), at(0.0), (0.0, 70.0)), (0.0, 70.0));
        window.zoom(f64::INFINITY, 30.0, 70.0);
        assert_eq!(window.width, MIN_WIDTH);
        assert_eq!(Window::new(f64::NAN, true).width, 10.0);
    }

    #[test]
    fn small_values_fill_the_plot() {
        assert_eq!(fit(0.0, 1.0), (-0.08, 1.08));
        let (low, high) = fit(0.001, 0.002);
        assert!(high - low < 0.0012);
        assert_eq!(fit(0.0, 0.0), (-1.0, 1.0));
        assert_eq!(fit(-50.0, -50.0), (-55.0, -45.0));
    }

    #[test]
    fn grid_lines_are_at_clock_steps() {
        assert_eq!(time_grid(0.4), [0.5, 1.0, 5.0]);
        assert_eq!(time_grid(30.0), [60.0, 300.0, 600.0]);
        assert_eq!(time_grid(1e9)[2], 864_000.0);
        assert_eq!(value_grid(30.0), [50.0, 100.0, 500.0]);
        assert_eq!(value_grid(1.5), [2.0, 10.0, 20.0]);
        assert_eq!(value_grid(700.0), [1000.0, 5000.0, 10_000.0]);
        for steps in TIME_STEPS.windows(2) {
            assert!(
                (steps[1] / steps[0]).fract().min(1.0 - (steps[1] / steps[0]).fract()) < 1e-9,
                "{steps:?}"
            );
        }
    }
}
