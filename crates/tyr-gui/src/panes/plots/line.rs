//! From the samples of a series to the few points a plot draws.
//!
//! A line with more samples than the screen can show is cut into columns no wider than a
//! pixel, and of each column its lowest and highest sample are kept, so a spike of a single
//! sample stays visible however long the time window is. The columns lie on a fixed grid in
//! session time. A window that moves therefore keeps the points it has, which saves work and
//! keeps the line from flickering, and only adds what comes in at its end.

use std::ops::Range;

use base::{Duration, Timestamp};
use egui_plot::PlotPoint;

use crate::index::{Index, Series};
use crate::panes::STALE;

/// One sample as [`reduce`] takes it.
#[derive(Clone, Copy, Debug)]
pub(super) struct Sample {
    /// Nanoseconds since [`crate::panes::Session::zero`].
    pub(super) time: i64,
    pub(super) value: f64,
    /// Nothing was measured between the sample before and this one.
    pub(super) gap: bool,
}

/// The points of a line, in the order of time.
#[derive(Default)]
pub(super) struct Points {
    pub(super) at: Vec<PlotPoint>,
    /// The time of each point in nanoseconds, which `at` has only as seconds.
    times: Vec<i64>,
    /// Which unbroken stretch of the line each point belongs to.
    stretches: Vec<u32>,
}

impl Points {
    fn push(&mut self, kept: Kept) {
        self.at.push(PlotPoint::new(kept.time as f64 * 1e-9, kept.value));
        self.times.push(kept.time);
        self.stretches.push(kept.stretch);
    }

    /// Keeps the points from `from` on and before `to`.
    fn keep(&mut self, from: i64, to: i64) {
        let end = self.times.partition_point(|time| *time < to);
        let start = self.times.partition_point(|time| *time < from).min(end);
        self.at.truncate(end);
        self.times.truncate(end);
        self.stretches.truncate(end);
        self.at.drain(..start);
        self.times.drain(..start);
        self.stretches.drain(..start);
    }

    fn clear(&mut self) {
        self.keep(i64::MAX, i64::MIN);
    }

    /// The unbroken stretches, each a slice of points to connect.
    pub(super) fn stretches(&self) -> impl Iterator<Item = &[PlotPoint]> {
        let mut at = 0;
        self.stretches.chunk_by(|a, b| a == b).map(move |stretch| {
            at += stretch.len();
            &self.at[at - stretch.len()..at]
        })
    }

    /// The lowest and highest value from `from` to `to`, in session seconds.
    pub(super) fn extent(&self, from: f64, to: f64) -> Option<(f64, f64)> {
        let inside = self.at.iter().filter(|point| (from..=to).contains(&point.x));
        inside.fold(None, |extent, point| {
            let (low, high) = extent.unwrap_or((point.y, point.y));
            Some((low.min(point.y), high.max(point.y)))
        })
    }
}

/// A sample that may become a point. `ordinal` tells samples of the same time apart.
#[derive(Clone, Copy, PartialEq)]
struct Kept {
    ordinal: usize,
    time: i64,
    value: f64,
    stretch: u32,
}

/// Larger values are left out like infinite ones: on their way to the screen they would
/// overflow an `f32`.
const LARGEST: f64 = 1e30;

/// Adds the lowest and the highest sample of every `column` nanoseconds to `out`, in the
/// order they occur, and the very first and last sample. A column of one or two samples
/// keeps them all. A value that is not finite is left out and breaks the line, as a gap does.
///
/// `stretch` numbers the stretch of line that `samples` starts in. Returns the number at the
/// start of the last column, from which the line can be continued when that column has grown.
pub(super) fn reduce(
    samples: impl Iterator<Item = Sample>,
    column: i64,
    mut stretch: u32,
    out: &mut Points,
) -> u32 {
    let mut resume = stretch;
    let mut current = None;
    // A line that is continued has its first sample already.
    let fresh = out.at.is_empty();
    let (mut first, mut last) = (None, None);
    let mut extremes: Option<(Kept, Kept)> = None;
    let mut flush = |extremes: Option<(Kept, Kept)>, first: Option<Kept>, last: Option<Kept>| {
        let Some((low, high)) = extremes else { return };
        let mut kept = [first.unwrap_or(low), low, high, last.unwrap_or(high)];
        kept.sort_unstable_by_key(|kept| kept.ordinal);
        for (at, sample) in kept.iter().enumerate() {
            if at == 0 || kept[at - 1].ordinal != sample.ordinal {
                out.push(*sample);
            }
        }
    };
    for (ordinal, sample) in samples.enumerate() {
        let at = sample.time.div_euclid(column);
        if current != Some(at) {
            flush(extremes.take(), first.take(), None);
            (current, resume) = (Some(at), stretch);
        }
        let drawable = sample.value.abs() <= LARGEST;
        stretch = stretch.wrapping_add(u32::from(sample.gap || !drawable));
        if !drawable {
            continue;
        }
        let kept = Kept { ordinal, time: sample.time, value: sample.value, stretch };
        if fresh && last.is_none() {
            first = Some(kept);
        }
        last = Some(kept);
        extremes = Some(match extremes {
            None => (kept, kept),
            // Of equal values the first counts as the lowest and the last as the highest,
            // so that a flat stretch keeps both its ends.
            Some((low, high)) => (
                if kept.value < low.value { kept } else { low },
                if kept.value >= high.value { kept } else { high },
            ),
        });
    }
    flush(extremes, first, last);
    resume
}

/// The width of a column in nanoseconds for `count` samples in a window of `span` nanoseconds
/// that is `pixels` wide. One nanosecond, which keeps every sample, while there are few.
///
/// Otherwise it is a power of two: zooming then keeps the grid for a while, and the grids
/// of two zoom levels fit each other.
fn column_width(count: usize, span: i64, pixels: usize) -> i64 {
    let pixels = pixels.max(1);
    if count <= 2 * pixels {
        return 1;
    }
    let widest = (span / pixels as i64).max(1);
    1 << widest.ilog2()
}

/// What part of the session a plot shows.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) struct View {
    /// The first timestamp of the session.
    pub(super) start: Timestamp,
    pub(super) from: Timestamp,
    pub(super) to: Timestamp,
    pub(super) pixels: usize,
}

/// One line of a plot: the points of the window it was last drawn for.
#[derive(Default)]
pub(super) struct Line {
    pub(super) points: Points,
    column: i64,
    /// The samples the points stand for.
    samples: Range<usize>,
    /// Where the last column starts, and the stretch of the line there. It may still grow.
    resume: (i64, u32),
}

impl Line {
    /// Forgets the points, for a line that will show other data.
    pub(super) fn reset(&mut self) {
        self.points.clear();
        self.samples = 0..0;
    }

    /// Brings the points up to date with the window. Cheap when nothing changed or the
    /// window only moved on.
    pub(super) fn refresh(&mut self, index: &Index, series: &Series, component: usize, view: View) {
        let within = index.sample_range(series, view.from, view.to);
        // One more on either side, so that the line runs to the edges of the plot.
        let mut lo = within.start.saturating_sub(1);
        let mut hi = (within.end + 1).min(series.samples.len());
        if hi <= lo {
            return self.reset();
        }
        let time = |i: usize| (index.sample_time(series, i) - view.start).as_nanos();
        let span = (view.to - view.from).as_nanos();
        let column = column_width(hi - lo, span, view.pixels);
        if column > 1 {
            let grid = |time: i64| time.div_euclid(column) * column;
            let first = view.start + Duration::from_nanos(grid(time(lo)));
            let last = view.start + Duration::from_nanos(grid(time(hi - 1)) + column - 1);
            let whole = index.sample_range(series, first, last);
            (lo, hi) = (lo.min(whole.start), hi.max(whole.end));
        }
        if column == self.column && self.samples == (lo..hi) {
            return;
        }
        let moved_on = column == self.column
            && (self.samples.start..self.samples.end).contains(&lo)
            && hi >= self.samples.end;
        let (from, stretch) = if moved_on {
            let (resume, stretch) = self.resume;
            self.points.keep(time(lo), resume);
            let at = view.start + Duration::from_nanos(resume);
            (index.sample_range(series, at, Timestamp::MAX).start.clamp(lo, hi), stretch)
        } else {
            self.points.clear();
            (lo, 0)
        };
        let starts = &index.streams[series.stream as usize].starts;
        let gap = |i: usize| {
            let Some(before) = i.checked_sub(1).map(|before| series.ticks[before] as usize) else {
                return false;
            };
            // The module was silent, as opposed to busy with other things than this plot.
            starts.get(before + 1).is_some_and(|next| *next - starts[before] > STALE)
        };
        let samples = (from..hi).map(|i| Sample {
            time: time(i),
            value: series.samples.get(i, component),
            gap: gap(i),
        });
        let stretch = reduce(samples, column, stretch, &mut self.points);
        self.resume = (time(hi - 1).div_euclid(column) * column, stretch);
        self.column = column;
        self.samples = lo..hi;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::{Samples, TickStream};

    fn reduced(values: &[f64], column: i64) -> Points {
        let mut points = Points::default();
        let samples = values.iter().enumerate();
        reduce(
            samples.map(|(i, v)| Sample { time: i as i64, value: *v, gap: false }),
            column,
            0,
            &mut points,
        );
        points
    }

    fn values(points: &Points) -> Vec<f64> {
        points.at.iter().map(|point| point.y).collect()
    }

    #[test]
    fn a_spike_of_one_sample_survives() {
        let mut wave: Vec<f64> = (0..10_000).map(|i| (f64::from(i) * 0.01).sin()).collect();
        wave[4321] = 50.0;
        wave[7777] = -50.0;
        let points = reduced(&wave, 128);
        assert!(points.at.len() < 200, "{}", points.at.len());
        assert!(points.times.is_sorted());
        assert_eq!(points.at[points.times.binary_search(&4321).unwrap()].y, 50.0);
        assert_eq!(points.at[points.times.binary_search(&7777).unwrap()].y, -50.0);
        assert_eq!((points.times[0], *points.times.last().unwrap()), (0, 9999), "the ends");
    }

    #[test]
    fn few_samples_are_all_kept() {
        let few = [3.0, 1.0, 1.0, 1.0, 2.0];
        assert_eq!(values(&reduced(&few, 1)), few);
        assert_eq!(column_width(1000, 10_000_000_000, 500), 1);
        // 20 ms a pixel, rounded down to a power of two.
        assert_eq!(column_width(1001, 10_000_000_000, 500), 1 << 24);
        assert_eq!(column_width(5, 0, 0), 1);
    }

    #[test]
    fn extremes_come_in_the_order_they_occurred() {
        assert_eq!(
            values(&reduced(&[0.0, 5.0, 1.0, -5.0, 0.0, 0.0, -2.0, 0.0, 3.0, 1.0], 5)),
            [0.0, 5.0, -5.0, -2.0, 3.0, 1.0]
        );
        assert_eq!(values(&reduced(&[7.0; 9], 9)), [7.0, 7.0], "a flat stretch keeps its ends");
    }

    #[test]
    fn values_that_are_not_finite_break_the_line() {
        let points = reduced(&[f64::NAN, 1.0, 2.0, f64::INFINITY, 3.0, 1e300, f64::NEG_INFINITY], 1);
        let stretches: Vec<Vec<f64>> =
            points.stretches().map(|points| points.iter().map(|point| point.y).collect()).collect();
        assert_eq!(stretches, [vec![1.0, 2.0], vec![3.0]]);
        assert_eq!(reduced(&[f64::NAN; 4], 2).stretches().count(), 0);
        // Also when the broken value is in the middle of a column.
        assert_eq!(reduced(&[1.0, 2.0, f64::NAN, 3.0, 1.0, 1.0], 6).stretches().count(), 2);
    }

    /// An index with one stream that ticks every 10 ms, but for a silence of a second after
    /// tick 3000, and one series sampled each tick.
    fn index(samples: usize) -> Index {
        let starts = (0..samples as i64)
            .map(|i| {
                Timestamp::from_nanos(5_000_000_000 + i * 10_000_000 + i64::from(i > 3000) * 1_000_000_000)
            })
            .collect();
        let value = |i: usize| if i.is_multiple_of(997) { 100.0 } else { (i as f64 * 0.37).sin() };
        Index {
            streams: vec![TickStream {
                module: 1,
                team: None,
                name: "vision".into(),
                starts,
                lost: 0,
                cut: 0,
            }],
            series: vec![Series {
                stream: 0,
                site: 1,
                index: None,
                ticks: (0..samples as u32).collect(),
                samples: Samples::Number((0..samples).map(value).collect()),
            }],
            ..Default::default()
        }
    }

    fn view(from: f64, to: f64, pixels: usize) -> View {
        let start = Timestamp::from_nanos(5_000_000_000);
        let at = |seconds| start + Duration::from_secs_f64(seconds);
        View { start, from: at(from), to: at(to), pixels }
    }

    /// Continuing a line must give what drawing it afresh gives, whether the window slides
    /// over a finished session or the session grows under it.
    #[test]
    fn a_window_that_moves_on_shows_what_a_fresh_one_does() {
        for pixels in [100, 5000] {
            let (mut moving, mut growing) = (Line::default(), Line::default());
            let whole = index(6000);
            for step in 0..200 {
                let from = f64::from(step) * 0.137;
                let view = view(from, from + 20.0, pixels);
                let grown = index((((from + 16.0) * 100.0) as usize).min(6000));
                for (line, index) in [(&mut moving, &whole), (&mut growing, &grown)] {
                    line.refresh(index, &index.series[0], 0, view);
                    let mut fresh = Line::default();
                    fresh.refresh(index, &index.series[0], 0, view);
                    let count = |line: &Line| line.points.stretches().count();
                    assert_eq!(count(line), count(&fresh), "step {step}");
                    assert_eq!(line.points.extent(from, from + 20.0), fresh.points.extent(from, from + 20.0));
                    assert_eq!(line.points.times.last(), fresh.points.times.last());
                    // The first point kept of a fresh line is not always an extreme.
                    let missing =
                        fresh.points.times[1..].iter().find(|time| !line.points.times.contains(time));
                    assert_eq!(missing, None, "step {step} of {pixels}");
                    assert!(line.points.times.is_sorted());
                    assert!(line.points.at.len() <= 4 * pixels + 6, "{}", line.points.at.len());
                }
            }
        }
    }

    #[test]
    fn a_silent_module_leaves_a_gap() {
        let index = index(6000);
        let mut line = Line::default();
        for pixels in [100, 5000] {
            line.refresh(&index, &index.series[0], 0, view(25.0, 35.0, pixels));
            assert_eq!(line.points.stretches().count(), 2);
        }
        line.refresh(&index, &index.series[0], 0, view(0.0, 25.0, 100));
        assert_eq!(line.points.stretches().count(), 1);
        line.refresh(&index, &index.series[0], 0, view(500.0, 600.0, 100));
        assert_eq!(line.points.extent(500.0, 600.0), None, "nothing there");
        line.refresh(&index, &index.series[0], 0, view(1.0, 0.0, 0));
    }
}
