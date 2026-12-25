//! The playback: when everything happens, as a bar for each runner, and the cursor in it.

use base::Duration;
use egui::{Align2, Color32, CursorIcon, FontId, Pos2, Rect, Sense, Stroke, StrokeKind, Ui, pos2, vec2};
use playbook::{Play, Point, Timing, letter};

use super::canvas::{KICK, runner_color};
use super::trial::Tried;

/// The height of the bar of one runner, in points.
const ROW: f32 = 13.0;
/// The room for the times above the bars.
const HEAD: f32 = 16.0;
/// The room for the letters beside them.
const NAMES: f32 = 18.0;
/// The drawn play goes on for this long after the ball is there, in seconds, and rests there for
/// [`REST`] before it starts again.
const AFTER: f32 = 0.4;
const REST: f32 = 0.6;
/// Before the free kick is given nothing happens in a try but the robots getting into place.
const BEFORE: f32 = 1.0;

/// What the playback is of.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Show {
    /// The play as it is drawn, with robots that do everything right.
    #[default]
    Drawn,
    /// What the simulator made of it.
    Tried,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Playback {
    pub show: Show,
    /// In seconds: of the drawn play since the first runner sets off, of a try since its first frame.
    pub time: f32,
    pub playing: bool,
    pub speed: f32,
}

impl Default for Playback {
    fn default() -> Self {
        Self { show: Show::Drawn, time: 0.0, playing: false, speed: 1.0 }
    }
}

impl Playback {
    /// Shows the other one from its start.
    pub fn show(&mut self, show: Show, range: (f32, f32), playing: bool) {
        *self = Self { show, time: range.0, playing, speed: self.speed };
    }

    /// Starts from the beginning when it is at the end.
    pub fn toggle(&mut self, range: (f32, f32)) {
        self.playing = !self.playing;
        if self.playing && self.time >= range.1 {
            self.time = range.0;
        }
    }

    /// Goes on by `seconds`. The drawn play is short, and starts again; a try is watched to its end.
    pub fn advance(&mut self, seconds: f32, range: (f32, f32)) {
        self.time = self.time.max(range.0);
        if !self.playing {
            self.time = self.time.min(range.1);
            return;
        }
        self.time += seconds * self.speed;
        match self.show {
            Show::Drawn if self.time > range.1 + REST * self.speed => self.time = range.0,
            Show::Tried if self.time >= range.1 => (self.time, self.playing) = (range.1, false),
            _ => {}
        }
    }
}

/// The times that the bar shows of the drawn play.
pub fn drawn_range(timing: &Timing, runners: usize) -> (f32, f32) {
    let ends = timing.runs[..runners].iter().map(|(_, end)| *end);
    let end = ends.fold(timing.arrival, Duration::max);
    (0.0, end.as_secs_f32() + AFTER)
}

pub fn tried_range(tried: &Tried) -> (f32, f32) {
    let start = tried.given.map_or(0.0, |given| (given - BEFORE).max(0.0));
    (start, tried.duration())
}

struct Bar {
    rect: Rect,
    range: (f32, f32),
}

impl Bar {
    fn x(&self, time: f32) -> f32 {
        let length = (self.range.1 - self.range.0).max(1e-3);
        self.rect.left() + (time - self.range.0) / length * self.rect.width()
    }

    fn time(&self, pos: Pos2) -> f32 {
        let part = (pos.x - self.rect.left()) / self.rect.width().max(1.0);
        self.range.0 + part.clamp(0.0, 1.0) * (self.range.1 - self.range.0)
    }

    /// A line across all rows with a name at its top.
    fn mark(&self, ui: &Ui, time: f32, name: &str, color: Color32) {
        let x = self.x(time);
        let (top, bottom) = (self.rect.top(), self.rect.bottom());
        ui.painter().line_segment([pos2(x, top - 2.0), pos2(x, bottom)], Stroke::new(1.5, color));
        let align = if x > self.rect.center().x { Align2::RIGHT_BOTTOM } else { Align2::LEFT_BOTTOM };
        ui.painter().text(pos2(x, top - 2.0), align, name, FontId::proportional(11.0), color);
    }
}

/// Lays out the bar and takes the pointer in: a press or a drag moves the cursor there.
fn begin(ui: &mut Ui, rows: usize, range: (f32, f32), zero: f32, playback: &mut Playback) -> Bar {
    let size = vec2(ui.available_width(), HEAD + ROW * rows as f32 + 4.0);
    let (whole, response) = ui.allocate_exact_size(size, Sense::click_and_drag());
    let rect = Rect::from_min_max(whole.min + vec2(NAMES, HEAD), whole.max - vec2(8.0, 4.0));
    let bar = Bar { rect, range };
    if let Some(pos) = response.interact_pointer_pos() {
        playback.time = bar.time(pos);
        playback.playing = false;
    }
    if response.hovered() {
        ui.set_cursor_icon(CursorIcon::ResizeHorizontal);
    }
    ui.painter().rect_filled(rect, 2.0, ui.visuals().extreme_bg_color);
    // A line for each half second, counted from what matters.
    let faint = Stroke::new(1.0, ui.visuals().weak_text_color().gamma_multiply(0.25));
    let first = ((range.0 - zero) * 2.0).ceil() as i32;
    let last = ((range.1 - zero) * 2.0).floor() as i32;
    for half in first..=last {
        let x = bar.x(zero + half as f32 / 2.0);
        ui.painter().line_segment([pos2(x, rect.top()), pos2(x, rect.bottom())], faint);
    }
    bar
}

fn cursor(ui: &Ui, bar: &Bar, playback: &Playback) {
    let x = bar.x(playback.time.clamp(bar.range.0, bar.range.1));
    let stroke = Stroke::new(2.0, Color32::WHITE);
    ui.painter().line_segment([pos2(x, bar.rect.top() - 4.0), pos2(x, bar.rect.bottom())], stroke);
}

/// The drawn play. A click on a bar also selects its runner.
pub fn drawn(
    ui: &mut Ui,
    play: &Play,
    timing: &Timing,
    selected: &mut Option<Point>,
    playback: &mut Playback,
) {
    let runners = play.runners.len();
    let bar = begin(ui, runners.max(1), drawn_range(timing, runners), 0.0, playback);
    let row = |slot: usize| {
        let top = bar.rect.top() + ROW * slot as f32;
        Rect::from_min_max(pos2(bar.rect.left(), top), pos2(bar.rect.right(), top + ROW))
    };
    for (slot, (start, end)) in timing.runs[..runners].iter().enumerate() {
        let (row, color) = (row(slot), runner_color(slot));
        let is_selected = selected.is_some_and(|point| usize::from(point.runner) == slot);
        let name = Rect::from_min_max(pos2(row.left() - NAMES, row.top()), pos2(row.left(), row.bottom()));
        let font = FontId::proportional(11.0);
        ui.painter().text(name.center(), Align2::CENTER_CENTER, letter(slot as u8), font, color);
        let id = ui.scope_id().with(("runner", slot));
        if ui.interact(name, id, Sense::click()).on_hover_text("Select this runner").clicked() {
            *selected = Some(Point { runner: slot as u8, index: 0 });
        }
        let ends = [start, end].map(|time| bar.x(time.as_secs_f32()));
        let run = Rect::from_x_y_ranges(
            ends[0]..=ends[1].max(ends[0] + 2.0),
            row.shrink2(vec2(0.0, 2.5)).y_range(),
        );
        ui.painter().rect_filled(run, 2.0, color.gamma_multiply(if is_selected { 0.9 } else { 0.6 }));
        if is_selected {
            ui.painter().rect_stroke(run, 2.0, Stroke::new(1.0, Color32::WHITE), StrokeKind::Outside);
        }
    }
    let (kick, arrival) = (timing.kick.as_secs_f32(), timing.arrival.as_secs_f32());
    bar.mark(ui, kick, &format!("kick {kick:.1} s"), KICK);
    bar.mark(ui, arrival, &format!("ball there {arrival:.1} s"), KICK);
    cursor(ui, &bar, playback);
}

pub fn tried(ui: &mut Ui, tried: &Tried, playback: &mut Playback) {
    let given = tried.given.unwrap_or(0.0);
    let bar = begin(ui, 2, tried_range(tried), given, playback);
    let color = ui.visuals().text_color();
    if let Some(given) = tried.given {
        bar.mark(ui, given, "free kick", color);
    }
    if let Some(in_play) = tried.in_play {
        bar.mark(ui, in_play, &format!("in play {:.1} s", in_play - given), KICK);
    }
    cursor(ui, &bar, playback);
}

#[cfg(test)]
mod tests {
    use super::*;

    const RANGE: (f32, f32) = (2.0, 5.0);

    #[test]
    fn the_drawn_play_starts_again_and_a_try_stops() {
        let mut playback = Playback::default();
        playback.show(Show::Drawn, RANGE, true);
        playback.advance(2.0, RANGE);
        assert_eq!((playback.time, playback.playing), (4.0, true));
        playback.advance(1.2, RANGE);
        assert!(playback.time > RANGE.1, "it rests at the end");
        playback.advance(1.0, RANGE);
        assert_eq!((playback.time, playback.playing), (2.0, true));

        playback.show(Show::Tried, RANGE, true);
        playback.speed = 0.5;
        playback.advance(7.0, RANGE);
        assert_eq!((playback.time, playback.playing), (5.0, false));
        playback.toggle(RANGE);
        assert_eq!((playback.time, playback.playing), (2.0, true));
        playback.toggle(RANGE);
        assert!(!playback.playing);
    }

    #[test]
    fn a_shorter_play_keeps_the_cursor_in_it() {
        let mut playback = Playback { time: 4.5, ..Playback::default() };
        playback.advance(0.1, (0.0, 3.0));
        assert_eq!(playback.time, 3.0);
    }
}
