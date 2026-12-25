//! The transport: the controls that move the time cursor, and the timeline strip under them.
//!
//! The strip shows the whole session until it is zoomed. From top to bottom it has the time
//! axis, the game states, the config changes, the warnings and errors, and one thin lane per
//! tick stream that turns red where the stream was silent. What it shows of logs and ticks is
//! worked out per column of the strip by binary search, so its cost follows the width of the
//! window and not the length of the session.

use std::path::Path;

use base::{Duration, TeamColor, Timestamp};
use egui::{
    Align2, Button, Color32, ComboBox, CursorIcon, FontId, Painter, PointerButton, Pos2, Rect, RectAlign,
    Response, RichText, Role, Sense, Shape, Stroke, StrokeKind, Tooltip, Ui, WidgetInfo, pos2, vec2,
};
use record::item::Level;

use crate::app::step_stream;
use crate::index::{Index, MarkerKind, TickStream, log_text};
use crate::panes::{Cx, STALE, Session};
use crate::transport::{Mode, SPEEDS, Transport};
use crate::widgets::{centred_note, level_color, team_color};
use crate::{replay, timefmt};

/// Heights of the two rows. The panel keeps them without a session too.
const CONTROLS: f32 = 28.0;
const GAP: f32 = 4.0;
const STRIP: f32 = 68.0;

/// The rows of the strip; the lanes get what is left.
const AXIS: f32 = 13.0;
const STATES: f32 = 16.0;
const CONFIG: f32 = 9.0;
const ALERTS: f32 = 8.0;

/// The closest the strip zooms in. Labels have milliseconds, so closer they would repeat.
const MIN_SPAN: Duration = Duration::from_millis(10);
/// The least distance between two labels of the axis.
const LABEL_SPACING: f32 = 84.0;
/// How near the pointer must be to a mark to mean it.
const REACH: f32 = 4.0;
/// Alerts sorted into warnings and errors per frame while catching up with a long session.
const ALERTS_PER_FRAME: usize = 100_000;

const CONFIG_COLOR: Color32 = Color32::from_rgb(0xc0, 0x84, 0xfc);
const MODULE_COLOR: Color32 = Color32::from_rgb(0x64, 0x74, 0x8b);

/// Nothing here outlives the open session and its replays, so nothing is saved.
#[derive(Default)]
pub struct State {
    /// The serial number of the session the rest is about, and what its times count from.
    session: u64,
    zero: Timestamp,
    /// The stretch of time in view. `None` shows the whole session.
    zoom: Option<View>,
    cut: Option<Cut>,
    /// The cursor, the mode and the newest time of the last frame.
    cursor: Timestamp,
    mode: Option<Mode>,
    newest: Timestamp,
    errors: Errors,
    columns: Columns,
}

/// A view that an original or its replay does not have all of.
#[derive(Clone, Copy)]
struct Cut {
    wanted: View,
    /// What came of it.
    shown: Option<View>,
    /// The cursor when the one with all of it was left.
    cursor: Timestamp,
}

/// `config` is the configuration file that a replay can use.
pub fn ui(ui: &mut Ui, cx: &mut Cx<'_>, state: &mut State, replay: &mut replay::State, config: &Path) {
    let Some(session) = cx.session else {
        let size = vec2(ui.available_width(), CONTROLS + GAP + STRIP);
        let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
        return centred_note(ui, rect, "No session open");
    };
    if state.session != session.serial {
        change_session(state, &session, cx.transport);
    } else {
        follow_time(state, cx.transport, session.range);
    }
    if !state.errors.update(session.index) {
        ui.ctx().request_repaint();
    }

    ui.spacing_mut().item_spacing.y = GAP;
    let size = vec2(ui.available_width(), CONTROLS);
    let (row, _) = ui.allocate_exact_size(size, Sense::hover());
    let layout = egui::Layout::right_to_left(egui::Align::Center);
    let mut right = ui.new_child(egui::UiBuilder::new().max_rect(row).layout(layout));
    replay::ui(&mut right, cx, replay, config);
    let free = row.with_max_x(right.min_rect().left() - GAP);
    let layout = egui::Layout::left_to_right(egui::Align::Center);
    let mut left = ui.new_child(egui::UiBuilder::new().max_rect(free).layout(layout));
    controls(&mut left, cx, state, &session, replay.is_shown());
    strip(ui, cx.transport, state, &session);
}

/// Another session is shown. An original and its replay count from the same moment and are looked at in
/// turn, so there the view stays, or comes back when the other one was too short for it.
fn change_session(state: &mut State, session: &Session<'_>, transport: &Transport) {
    let range = session.range;
    let whole = View { from: range.0, to: range.1 };
    let last = std::mem::take(state);
    (state.session, state.zero, state.newest) = (session.serial, session.zero, range.1);
    if last.zero == session.zero {
        let back = last.cut.filter(|cut| cut.shown == last.zoom);
        let wanted = back.map(|cut| cut.wanted).or(last.zoom);
        state.zoom = wanted.map(|view| view.panned(Duration::ZERO, range)).filter(|view| *view != whole);
        // A cursor that is back too did not jump, and may be out of view as it was.
        let is_back = back.is_some_and(|cut| cut.cursor == transport.cursor);
        state.cursor = if is_back { transport.cursor } else { last.cursor };
        state.mode = last.mode;
        follow_time(state, transport, range);
        let cut = wanted.filter(|_| state.zoom != wanted);
        state.cut = cut.map(|wanted| Cut { wanted, shown: state.zoom, cursor: last.cursor });
    }
}

/// Lets the view grow with a live session and keeps the cursor in it.
fn follow_time(state: &mut State, transport: &Transport, range: (Timestamp, Timestamp)) {
    let (cursor, mode) = (transport.cursor, transport.mode);
    if let Some(view) = &mut state.zoom {
        if view.to >= state.newest {
            view.to = view.to.max(range.1);
        }
        let started = state.mode != Some(mode) && mode != Mode::Paused;
        let sought = state.cursor != cursor && mode == Mode::Paused;
        // Someone who moved the view off the cursor on purpose is left alone until the
        // cursor is moved on purpose too.
        if !view.contains(cursor) && (view.contains(state.cursor) || started || sought) {
            // Playing on, what comes next matters; at a jump, what is on both sides.
            let place = if mode == Mode::Paused { 0.5 } else { 0.1 };
            *view = View::around(cursor, place, view.span(), range);
        }
    }
    (state.cursor, state.mode, state.newest) = (cursor, Some(mode), range.1);
}

// ---------------------------------------------------------------------------------------------
// The controls

#[derive(Clone, Copy, PartialEq)]
enum Icon {
    StepBack,
    Play,
    Pause,
    StepForward,
}

fn controls(ui: &mut Ui, cx: &mut Cx<'_>, state: &mut State, session: &Session<'_>, is_replay: bool) {
    let range = session.range;
    let stream = step_stream(session, *cx.step_by);
    let starts = stream.map_or(&[][..], |stream| &stream.starts);
    let stepped = stream.map_or("module", |stream| &stream.name);

    if icon_button(ui, Icon::StepBack, &format!("One {stepped} tick back (left arrow)")).clicked() {
        cx.transport.step(starts, false);
    }
    let (icon, hint) = match cx.transport.mode {
        Mode::Paused => (Icon::Play, "Play (space)"),
        Mode::Follow | Mode::Playing => (Icon::Pause, "Pause (space)"),
    };
    if icon_button(ui, icon, hint).clicked() {
        cx.transport.toggle(range);
    }
    if icon_button(ui, Icon::StepForward, &format!("One {stepped} tick forwards (right arrow)")).clicked() {
        cx.transport.step(starts, true);
    }
    step_by(ui, cx, session, stream, stepped);
    ui.separator();

    let live = Button::selectable(cx.transport.mode == Mode::Follow, "Live").frame_when_inactive(true);
    let live = ui
        .add_enabled(session.is_live(), live)
        .on_hover_text("Follow the newest data (L)")
        .on_disabled_hover_text(if is_replay {
            "This is a replay. Go back to the original to follow it (R)"
        } else {
            "This session has ended, there is nothing live to follow"
        });
    if live.clicked() {
        cx.transport.follow();
    }
    ComboBox::from_id_salt("speed")
        .width(56.0)
        .selected_text(format!("{}x", cx.transport.speed))
        .show_ui(ui, |ui| {
            for speed in SPEEDS {
                ui.selectable_value(&mut cx.transport.speed, speed, format!("{speed}x"));
            }
        })
        .response
        .on_hover_text("Playing speed ([ slower, ] faster)");
    shuttle(ui, cx.transport, range);
    ui.separator();

    let cursor = cx.transport.cursor;
    ui.label(RichText::new(timefmt::session(cursor, session.zero)).monospace().size(20.0).strong())
        .on_hover_text(
            "Time of the cursor since the session began, for a replay the original (Shift + arrow keys: one \
             second)",
        );
    // What can be done without gives way in a narrow window.
    if ui.available_width() > 90.0 {
        let end = format!("/ {}", timefmt::session(range.1, session.zero));
        ui.label(RichText::new(end).monospace().weak())
            .on_hover_text("The end of the session (Home: its start, End: its end)");
    }
    if let Some(view) = state.zoom
        && ui.available_width() > 120.0
    {
        ui.separator();
        let whole = ui.button("Whole session").on_hover_text(format!(
            "The timeline shows {}. Show all of the session (double-click the timeline)",
            timefmt::span(view.span())
        ));
        if whole.clicked() {
            state.zoom = None;
        }
    }
    if ui.available_width() > 160.0 {
        ui.separator();
        ui.label(RichText::new(format!("{} UTC", timefmt::clock(cursor))).monospace().weak())
            .on_hover_text(format!("{} UTC, on the clock of the stack", timefmt::date(cursor)));
    }
}

fn step_by(ui: &mut Ui, cx: &mut Cx<'_>, session: &Session<'_>, stream: Option<&TickStream>, name: &str) {
    let combo = ComboBox::from_id_salt("step by").width(118.0).selected_text(if stream.is_some() {
        name
    } else {
        "no ticks yet"
    });
    let response = combo
        .show_ui(ui, |ui| {
            for choice in &session.index.streams {
                let chosen = stream.is_some_and(|s| (s.module, s.team) == (choice.module, choice.team));
                if ui.selectable_label(chosen, &choice.name).clicked() {
                    *cx.step_by = Some((choice.module, choice.team));
                }
            }
        })
        .response;
    response.on_hover_text("The module whose ticks the step buttons and the arrow keys go by");
}

fn icon_button(ui: &mut Ui, icon: Icon, hint: &str) -> Response {
    let (rect, response) = ui.allocate_exact_size(vec2(28.0, 22.0), Sense::click());
    response.widget_info(|| WidgetInfo::labeled(Role::Button, ui.is_enabled(), hint));
    let visuals = ui.style().interact(&response);
    let painter = ui.painter();
    painter.rect(rect, visuals.corner_radius, visuals.weak_bg_fill, visuals.bg_stroke, StrokeKind::Inside);
    let (center, color) = (rect.center(), visuals.fg_stroke.color);
    let bar = |x: f32, width: f32| {
        painter.rect_filled(Rect::from_center_size(center + vec2(x, 0.0), vec2(width, 11.0)), 0.0, color);
    };
    let triangle = |x: f32, half_width: f32| {
        let points = [vec2(-half_width, -6.0), vec2(half_width, 0.0), vec2(-half_width, 6.0)];
        let points = points.map(|point| center + point + vec2(x, 0.0));
        painter.add(Shape::convex_polygon(points.to_vec(), color, Stroke::NONE));
    };
    match icon {
        Icon::Play => triangle(1.0, 5.0),
        Icon::Pause => [-3.0, 3.0].into_iter().for_each(|x| bar(x, 3.0)),
        Icon::StepForward => {
            bar(-5.0, 2.0);
            triangle(2.0, 4.0);
        }
        Icon::StepBack => {
            bar(5.0, 2.0);
            triangle(-2.0, -4.0);
        }
    }
    response.on_hover_text(hint)
}

/// The fastest the shuttle moves, in session seconds per second.
const SHUTTLE_MAX: f64 = 10.0;

/// How fast the shuttle moves at a deflection from -1 to 1: slowly near the middle, where
/// one looks for a moment, and not at all at the middle itself.
fn shuttle_rate(deflection: f32) -> f64 {
    const DEAD: f64 = 0.06;
    let deflection = f64::from(deflection).clamp(-1.0, 1.0);
    let beyond = ((deflection.abs() - DEAD) / (1.0 - DEAD)).max(0.0);
    beyond * beyond * SHUTTLE_MAX * deflection.signum()
}

/// A handle that scrubs while it is held off its middle and springs back when let go.
fn shuttle(ui: &mut Ui, transport: &mut Transport, range: (Timestamp, Timestamp)) {
    let (rect, response) = ui.allocate_exact_size(vec2(120.0, 20.0), Sense::drag());
    let track = rect.shrink2(vec2(6.0, 0.0));
    let held = response.is_pointer_button_down_on().then(|| response.interact_pointer_pos()).flatten();
    let deflection =
        held.map_or(0.0, |at| ((at.x - track.center().x) / (track.width() / 2.0)).clamp(-1.0, 1.0));
    let rate = shuttle_rate(deflection);
    if held.is_some() {
        // A frame that took long, such as the first after a pause, is no reason to jump.
        let wall = f64::from(ui.input(|input| input.stable_dt)).min(0.1);
        let target = transport.cursor + Duration::from_secs_f64(wall * rate);
        transport.seek(target.clamp(range.0, range.1));
        ui.ctx().request_repaint();
    }

    let visuals = ui.style().interact(&response);
    let painter = ui.painter();
    let groove = Rect::from_center_size(track.center(), vec2(track.width() + 10.0, 6.0));
    painter.rect_filled(groove, 3.0, ui.visuals().extreme_bg_color);
    painter.rect_stroke(groove, 3.0, ui.visuals().widgets.noninteractive.bg_stroke, StrokeKind::Inside);
    painter.vline(track.center().x, groove.y_range().expand(3.0), (1.0, ui.visuals().weak_text_color()));
    let x = track.center().x + deflection * track.width() / 2.0;
    let knob = Rect::from_center_size(pos2(x, track.center().y), vec2(12.0, 16.0));
    painter.rect(knob, 3.0, visuals.bg_fill, visuals.fg_stroke, StrokeKind::Inside);
    if held.is_some() {
        response.show_tooltip_text(format!("{rate:+.1}x"));
    } else {
        response.on_hover_text("Drag to scrub: the further, the faster, up to 10x. Springs back when let go");
    }
}

// ---------------------------------------------------------------------------------------------
// Time and place

/// A stretch of the session as the strip shows it.
#[derive(Clone, Copy, PartialEq, Debug, Default)]
struct View {
    from: Timestamp,
    to: Timestamp,
}

impl View {
    fn span(self) -> Duration {
        self.to - self.from
    }

    fn contains(self, time: Timestamp) -> bool {
        self.from <= time && time <= self.to
    }

    /// Where `time` is: 0 at the left end of the view, 1 at the right.
    fn fraction(self, time: Timestamp) -> f64 {
        // A session with a single record has no length.
        (time - self.from) / self.span().max(Duration::from_nanos(1))
    }

    fn time_at(self, fraction: f64) -> Timestamp {
        self.from + self.span() * fraction
    }

    fn x(self, rect: Rect, time: Timestamp) -> f32 {
        rect.left() + (self.fraction(time) * f64::from(rect.width())) as f32
    }

    fn time(self, rect: Rect, x: f32) -> Timestamp {
        self.time_at(f64::from((x - rect.left()) / rect.width().max(1.0)).clamp(0.0, 1.0))
    }

    /// The view of this length that has `time` at the fraction `place`, moved and shortened
    /// as far as needed to lie within `range`.
    fn around(time: Timestamp, place: f64, span: Duration, range: (Timestamp, Timestamp)) -> Self {
        let whole = range.1 - range.0;
        let span = span.max(MIN_SPAN).min(whole);
        let from = (time - span * place).clamp(range.0, range.1 - span);
        Self { from, to: from + span }
    }

    /// Zoomed in by `factor` (out if it is below 1) with `about` staying where it is.
    fn zoomed(self, about: Timestamp, factor: f64, range: (Timestamp, Timestamp)) -> Self {
        Self::around(about, self.fraction(about), self.span() / factor, range)
    }

    fn panned(self, by: Duration, range: (Timestamp, Timestamp)) -> Self {
        Self::around(self.from + by, 0.0, self.span(), range)
    }
}

/// The distance between two labels of the axis: the shortest of 1, 2, 5, 10, 20, ... that is
/// at least `least`, in milliseconds, seconds, minutes or hours.
fn axis_step(least: Duration) -> Duration {
    const MS: [i64; 9] = [1, 2, 5, 10, 20, 50, 100, 200, 500];
    const SIXTIETHS: [i64; 5] = [1, 2, 5, 10, 20];
    let seconds = SIXTIETHS.map(|n| n * 1000);
    let minutes = SIXTIETHS.map(|n| n * 60_000);
    let short = MS.into_iter().chain(seconds).chain(minutes).map(Duration::from_millis);
    let mut decade = Duration::from_secs(3600);
    if let Some(step) = short.into_iter().find(|step| *step >= least) {
        return step;
    }
    loop {
        // The multiplication saturates, so this ends at the longest duration there is.
        for step in [decade, decade * 2_i64, decade * 5_i64] {
            if step >= least {
                return step;
            }
        }
        decade = decade * 10_i64;
    }
}

// ---------------------------------------------------------------------------------------------
// What each column of the strip shows

/// The errors among the alerts, as positions in `alerts`. Only new alerts are looked at.
#[derive(Default)]
struct Errors {
    positions: Vec<u32>,
    /// Alerts looked at so far, and the epoch of the logs they were in.
    seen: usize,
    epoch: u64,
}

impl Errors {
    /// Returns whether all alerts are taken in; otherwise it goes on at the next call.
    fn update(&mut self, index: &Index) -> bool {
        if self.epoch != index.logs_epoch {
            *self = Self { epoch: index.logs_epoch, ..Self::default() };
        }
        let end = index.alerts.len().min(self.seen + ALERTS_PER_FRAME);
        for at in self.seen..end {
            if index.logs[index.alerts[at] as usize].level == Level::Error {
                self.positions.push(at as u32);
            }
        }
        self.seen = end;
        end == index.alerts.len()
    }
}

/// How many of `items`, which are in time order, fall into each of `columns` equal parts of
/// the view.
fn count_per_column<T>(items: &[T], time: impl Fn(&T) -> Timestamp, view: View, columns: usize) -> Vec<u32> {
    let mut rest = &items[items.partition_point(|item| time(item) < view.from)..];
    let mut counts = Vec::with_capacity(columns);
    for column in 1..=columns {
        let end = view.time_at(column as f64 / columns as f64);
        // The right end of the view belongs to the last column.
        let last = column == columns;
        let count = rest.partition_point(|item| time(item) < end || last && time(item) == end);
        counts.push(count as u32);
        rest = &rest[count..];
    }
    counts
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Activity {
    Ticking,
    /// Part of a gap between two ticks that is longer than [`STALE`].
    Silent,
    /// Not indexed yet.
    Unknown,
}

/// What a stream did in each of `columns` equal parts of the view. `known` is the stretch of
/// time in which its ticks are known; without ticks there, the stream was silent.
fn activity(
    starts: &[Timestamp],
    view: View,
    known: (Timestamp, Timestamp),
    columns: usize,
) -> Vec<Activity> {
    /// Looking for a gap inside a column goes in hops of [`STALE`]. A column that is wider
    /// than this many hops, in a session of hours, is judged by its first part.
    const HOPS: usize = 16;
    let mut result = Vec::with_capacity(columns);
    let mut at = starts.partition_point(|start| *start < view.from);
    for column in 0..columns {
        let from = view.time_at(column as f64 / columns as f64);
        let to = view.time_at((column + 1) as f64 / columns as f64);
        let end = at + starts[at..].partition_point(|start| *start < to);
        if from >= known.1 && column > 0 {
            result.push(Activity::Unknown);
            at = end;
            continue;
        }
        let mut last = at.checked_sub(1).map_or(known.0, |before| starts[before]);
        let mut found = Activity::Ticking;
        for _ in 0..HOPS {
            let next = starts.get(at).copied().unwrap_or(known.1);
            // A gap that ends where the column begins is not in it.
            if next - last > STALE && next > from {
                found = Activity::Silent;
                break;
            }
            if at >= end {
                break;
            }
            let reach = starts[at] + STALE;
            // At least one: the tick at `at` is within its own reach.
            let hop = starts[at..end].partition_point(|start| *start <= reach).max(1);
            at += hop;
            last = starts[at - 1];
        }
        at = end;
        result.push(found);
    }
    result
}

/// Up to when the index knows the session. Beyond it, no data does not mean silence.
fn indexed_until(index: &Index, range: (Timestamp, Timestamp)) -> Timestamp {
    if index.complete || (index.records_done > 0 && index.records_done >= index.records_seen) {
        return range.1;
    }
    let newest = index.streams.iter().filter_map(|stream| stream.starts.last()).max();
    newest.map_or(range.0, |newest| (*newest).clamp(range.0, range.1))
}

/// What the columns were worked out for.
#[derive(Clone, Copy, PartialEq, Default)]
struct Key {
    view: View,
    columns: usize,
    generation: u64,
    known_until: Timestamp,
    alerts_seen: usize,
}

impl Key {
    /// Whether the lanes of `other` look the same: nothing moved by as much as half a column.
    /// An hour into a live session that saves nearly all of the work.
    fn same_lanes(&self, other: &Self) -> bool {
        let half = self.view.span() / self.columns.max(1) as f64 * 0.5;
        let near = |a: Timestamp, b: Timestamp| a == b || (a - b).abs() < half;
        self.columns == other.columns
            && near(self.view.from, other.view.from)
            && near(self.view.to, other.view.to)
            && near(self.known_until, other.known_until)
    }
}

#[derive(Default)]
struct Columns {
    key: Key,
    alerts: Vec<u32>,
    errors: Vec<u32>,
    /// Per stream.
    lanes: Vec<Vec<Activity>>,
    lanes_key: Key,
}

impl Columns {
    fn update(&mut self, key: Key, errors: &Errors, session: &Session<'_>) {
        if self.key == key {
            return;
        }
        self.key = key;
        let index = session.index;
        let alert_time = |at: &u32| index.logs[*at as usize].time;
        let seen = &index.alerts[..errors.seen.min(index.alerts.len())];
        self.alerts = count_per_column(seen, alert_time, key.view, key.columns);
        let error_time = |at: &u32| alert_time(&index.alerts[*at as usize]);
        self.errors = count_per_column(&errors.positions, error_time, key.view, key.columns);
        if self.lanes.len() != index.streams.len() || !key.same_lanes(&self.lanes_key) {
            let known = (session.range.0, key.known_until);
            let lanes = index.streams.iter();
            self.lanes = lanes.map(|s| activity(&s.starts, key.view, known, key.columns)).collect();
            self.lanes_key = key;
        }
    }
}

/// The stretches of equal neighbours, as ranges of positions.
fn runs<T: Copy + PartialEq>(cells: &[T]) -> impl Iterator<Item = (std::ops::Range<usize>, T)> + '_ {
    let mut at = 0;
    cells.chunk_by(|a, b| a == b).map(move |run| {
        let range = at..at + run.len();
        at = range.end;
        (range, run[0])
    })
}

// ---------------------------------------------------------------------------------------------
// The strip

struct Rows {
    all: Rect,
    states: Rect,
    config: Rect,
    alerts: Rect,
    lanes: Rect,
}

impl Rows {
    fn new(all: Rect) -> Self {
        let mut y = all.top() + AXIS;
        let mut row = |height: f32| {
            let rect = Rect::from_x_y_ranges(all.x_range(), y..=y + height);
            y += height;
            rect
        };
        let (states, config, alerts) = (row(STATES), row(CONFIG), row(ALERTS));
        let lanes = row(all.bottom() - alerts.bottom() - 1.0);
        Self { all, states, config, alerts, lanes }
    }

    fn lane(&self, lane: usize, of: usize) -> Rect {
        let height = self.lanes.height() / of.max(1) as f32;
        let top = self.lanes.top() + lane as f32 * height;
        // A gap between lanes, unless there are too many to afford one.
        let gap = if height > 3.0 { 1.0 } else { 0.0 };
        Rect::from_x_y_ranges(self.lanes.x_range(), top..=top + height - gap)
    }
}

/// What is under the pointer.
struct Hit {
    /// What the tooltip says about it.
    text: String,
    /// Where a click goes, if not to the place clicked.
    snap: Option<Timestamp>,
}

fn strip(ui: &mut Ui, transport: &mut Transport, state: &mut State, session: &Session<'_>) {
    let (range, index) = (session.range, session.index);
    let size = vec2(ui.available_width(), STRIP);
    let (rect, response) = ui.allocate_exact_size(size, Sense::click_and_drag());
    response.widget_info(|| WidgetInfo::labeled(Role::Slider, ui.is_enabled(), "Timeline of the session"));
    let whole = View { from: range.0, to: range.1 };
    let mut view = state.zoom.unwrap_or(whole);

    let pointer = response.hover_pos().or_else(|| response.interact_pointer_pos());
    if let Some(pointer) = response.hover_pos() {
        let (scroll, pinch) = ui.input(|input| (input.smooth_scroll_delta(), input.zoom_delta()));
        let factor = (f64::from(scroll.y) * 0.006).exp() * f64::from(pinch);
        if factor != 1.0 {
            // At the right end the end itself is meant, so that a live view keeps growing.
            let near_end = rect.right() - pointer.x < 12.0;
            let about = if near_end { view.to } else { view.time(rect, pointer.x) };
            view = view.zoomed(about, factor, range);
        }
        if scroll.x != 0.0 {
            view = view.panned(pixels(view, rect, -scroll.x), range);
        }
    }
    if response.dragged_by(PointerButton::Secondary) || response.dragged_by(PointerButton::Middle) {
        view = view.panned(pixels(view, rect, -response.drag_delta().x), range);
        ui.set_cursor_icon(CursorIcon::Grabbing);
    }
    if response.double_clicked() {
        view = whole;
    }
    state.zoom = (view != whole).then_some(view);

    let known_until = indexed_until(index, range);
    let key = Key {
        view,
        columns: (rect.width().round() as usize).clamp(1, 8192),
        generation: index.generation,
        known_until,
        alerts_seen: state.errors.seen,
    };
    state.columns.update(key, &state.errors, session);

    let rows = Rows::new(rect);
    let hit = pointer.map(|pointer| hit(pointer, view, &rows, &state.errors, session, known_until));
    if let (Some(pointer), false) = (pointer, response.double_clicked()) {
        let snap = hit.as_ref().and_then(|hit| hit.snap);
        let primary = ui.input(|input| input.pointer.primary_down());
        let pressed = primary && response.is_pointer_button_down_on() && snap.is_none();
        if response.clicked() {
            transport.seek(snap.unwrap_or_else(|| view.time(rect, pointer.x)));
        } else if pressed || response.dragged_by(PointerButton::Primary) {
            transport.seek(view.time(rect, pointer.x));
        }
    }

    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 2.0, ui.visuals().extreme_bg_color);
    paint_axis(ui, &painter, view, rect, session.zero);
    paint_markers(&painter, view, &rows, index, known_until);
    paint_alerts(&painter, &rows, &state.columns);
    paint_lanes(&painter, view, &rows, &state.columns, index);
    // A live session is indexed a moment after it is written; only a real backlog is worth
    // telling.
    if range.1 - known_until > Duration::from_secs(1) {
        paint_backlog(ui, &painter, view, rect, index, known_until);
    }
    if let Some(pointer) = response.hover_pos() {
        painter.vline(pointer.x, rect.y_range(), Stroke::new(1.0, Color32::from_white_alpha(60)));
    }
    paint_cursor(ui, &painter, view, rect, transport.cursor);

    if let (Some(hit), Some(pointer)) = (hit, response.hover_pos()) {
        let time = timefmt::session(view.time(rect, pointer.x), session.zero);
        // Above both rows, where it covers neither the strip nor the time of the cursor.
        let above = pos2(pointer.x, rect.top() - GAP - CONTROLS);
        let mut tooltip = Tooltip::for_enabled(&response).gap(8.0);
        tooltip.popup = tooltip.popup.at_position(above).align(RectAlign::TOP_START);
        tooltip.show(|ui| {
            // Or it would keep the width of what was under the pointer before.
            ui.set_max_width(ui.spacing().tooltip_width);
            ui.label(RichText::new(time).monospace().strong());
            if !hit.text.is_empty() {
                ui.label(hit.text);
            }
        });
    }
}

/// The time that `points` on the strip stand for.
fn pixels(view: View, rect: Rect, points: f32) -> Duration {
    view.span() * f64::from(points / rect.width().max(1.0))
}

fn hit(
    pointer: Pos2,
    view: View,
    rows: &Rows,
    errors: &Errors,
    session: &Session<'_>,
    known_until: Timestamp,
) -> Hit {
    let (index, start) = (session.index, session.zero);
    let time = view.time(rows.all, pointer.x);
    let nothing = Hit { text: String::new(), snap: None };
    let near = (view.time(rows.all, pointer.x - REACH), view.time(rows.all, pointer.x + REACH));
    let says = |time: Timestamp, text: &str| format!("{} {text}", timefmt::session(time, start));

    if rows.states.y_range().contains(pointer.y) {
        let Some((marker, end)) = state_at(index, time) else { return nothing };
        let lasted = end.unwrap_or(known_until) - marker.time;
        let text = format!("{}, for {}\nClick for its start", marker.label, timefmt::span(lasted));
        return Hit { text: says(marker.time, &text), snap: Some(marker.time) };
    }
    if rows.config.y_range().contains(pointer.y) {
        let from = index.markers.partition_point(|marker| marker.time < near.0);
        let markers = index.markers[from..].iter().take_while(|marker| marker.time <= near.1);
        let marker = markers
            .filter(|marker| marker.kind == MarkerKind::Config)
            .min_by_key(|marker| (marker.time - time).abs());
        let Some(marker) = marker else { return nothing };
        return Hit { text: says(marker.time, &marker.label), snap: Some(marker.time) };
    }
    if rows.alerts.y_range().contains(pointer.y) {
        let alert_time = |at: u32| index.logs[index.alerts[at as usize] as usize].time;
        let time_of = |at: &u32| index.logs[*at as usize].time;
        let from = index.alerts.partition_point(|at| time_of(at) < near.0);
        let to = index.alerts.partition_point(|at| time_of(at) <= near.1);
        let first_error = errors.positions.partition_point(|at| alert_time(*at) < near.0);
        let end_error = errors.positions.partition_point(|at| alert_time(*at) <= near.1);
        if from >= to {
            return nothing;
        }
        // The one to show and to go to: an error before any warning.
        let shown = if first_error < end_error { errors.positions[first_error] as usize } else { from };
        let log = &index.logs[index.alerts[shown] as usize];
        let mut text = says(log.time, log_text(session.reader, log).unwrap_or_default());
        if to - from > 1 {
            let failed = end_error - first_error;
            text += &format!("\nErrors here: {failed}, warnings: {}", to - from - failed);
        }
        return Hit { text, snap: Some(log.time) };
    }
    if rows.lanes.y_range().contains(pointer.y) && !index.streams.is_empty() {
        let count = index.streams.len();
        let lane = (pointer.y - rows.lanes.top()) / rows.lanes.height() * count as f32;
        let stream = &index.streams[(lane as usize).min(count - 1)];
        let name = &stream.name;
        if time > known_until {
            return nothing;
        }
        let at = stream.starts.partition_point(|start| *start <= time);
        let last = at.checked_sub(1).map_or(start, |last| stream.starts[last]);
        let next = stream.starts.get(at).copied().unwrap_or(known_until);
        let text = if next - last > STALE {
            format!(
                "{name}: silent for {}, from {} to {}",
                timefmt::span(next - last),
                timefmt::session(last, start),
                timefmt::session(next, start)
            )
        } else {
            format!("{name}: {} ticks in the last second", stream.ticks_in_last_second(time))
        };
        return Hit { text, snap: None };
    }
    nothing
}

/// The game state at `time`, and when the next one began.
fn state_at(index: &Index, time: Timestamp) -> Option<(&crate::index::Marker, Option<Timestamp>)> {
    let is_state = |marker: &&crate::index::Marker| marker.kind == MarkerKind::Referee;
    let after = index.markers.partition_point(|marker| marker.time <= time);
    let marker = index.markers[..after].iter().rev().find(is_state)?;
    Some((marker, index.markers[after..].iter().find(is_state).map(|next| next.time)))
}

fn paint_axis(ui: &Ui, painter: &Painter, view: View, rect: Rect, start: Timestamp) {
    let step = axis_step(pixels(view, rect, LABEL_SPACING));
    let line = Stroke::new(1.0, ui.visuals().weak_text_color().gamma_multiply(0.35));
    let first = (view.from - start).as_nanos().div_euclid(step.as_nanos());
    // The labels are at least `LABEL_SPACING` apart, which bounds how many there are; one
    // more on the left may reach into the view.
    let most = (rect.width() / LABEL_SPACING) as i64 + 2;
    for number in first..=first.saturating_add(most) {
        let time = start + step * number;
        if time > view.to {
            break;
        }
        let x = view.x(rect, time);
        painter.vline(x, rect.y_range(), line);
        let at = pos2(x + 3.0, rect.top() + AXIS / 2.0);
        let text = timefmt::session(time, start);
        let color = ui.visuals().text_color();
        painter.text(at, Align2::LEFT_CENTER, text, FontId::monospace(10.0), color);
    }
}

/// Stopped states are red and amber, play is green. A state that belongs to a team is grey
/// with the colour of the team at its start.
fn state_color(label: &str) -> (Color32, Option<TeamColor>) {
    let team = match label.rsplit(' ').next() {
        Some("Yellow") => Some(TeamColor::Yellow),
        Some("Blue") => Some(TeamColor::Blue),
        _ => None,
    };
    let color = match label {
        "Unknown" => Color32::from_rgb(0x37, 0x3b, 0x42),
        "Halt" | "Lost" => Color32::from_rgb(0x7f, 0x1d, 0x1d),
        "Stop" => Color32::from_rgb(0x7c, 0x45, 0x0c),
        "Running" => Color32::from_rgb(0x16, 0x5a, 0x35),
        _ => Color32::from_rgb(0x3f, 0x4a, 0x5c),
    };
    (color, team)
}

fn paint_markers(painter: &Painter, view: View, rows: &Rows, index: &Index, known_until: Timestamp) {
    let first = index.markers.partition_point(|marker| marker.time <= view.from);
    let in_view = index.markers[first..].iter().take_while(|marker| marker.time <= view.to);

    let states = in_view.clone().filter(|marker| marker.kind == MarkerKind::Referee);
    let mut current = state_at(index, view.from).map(|(marker, _)| marker);
    let mut left = rows.all.left();
    let band = rows.states.shrink2(vec2(0.0, 1.0));
    let paint = |label: &str, left: f32, right: f32| {
        // Two states within a pixel: the later one is painted over the earlier.
        let span = Rect::from_x_y_ranges(left..=right.max(left + 1.0), band.y_range());
        let (color, team) = state_color(label);
        painter.rect_filled(span, 0.0, color);
        // Only where it began, not where the view cuts it off, and never most of it.
        if left > rows.all.left() {
            let flag = team.map_or_else(|| Color32::from_white_alpha(120), team_color);
            painter.rect_filled(span.with_max_x(left + (span.width() / 4.0).min(3.0)), 0.0, flag);
        }
        // Without the team where that does not fit: the flag has its colour.
        for text in [label, label.split(' ').next().unwrap_or(label)] {
            if span.width() < 24.0 {
                break;
            }
            let galley = painter.layout_no_wrap(text.to_string(), FontId::proportional(11.0), Color32::WHITE);
            if galley.size().x + 7.0 <= span.width() {
                let at = pos2(left + 5.0, span.center().y - galley.size().y / 2.0);
                painter.galley(at, galley, Color32::WHITE);
                break;
            }
        }
    };
    for marker in states {
        let x = view.x(rows.all, marker.time);
        if let Some(current) = current {
            paint(&current.label, left, x);
        }
        (current, left) = (Some(marker), x);
    }
    if let Some(current) = current {
        // Not `clamp`: rounding can put `left` a hair right of the edge, and `clamp` panics then.
        paint(&current.label, left, view.x(rows.all, known_until).min(rows.all.right()).max(left));
    }

    let mut last_x = f32::NEG_INFINITY;
    for marker in in_view.filter(|marker| marker.kind == MarkerKind::Config) {
        let x = view.x(rows.all, marker.time);
        if x - last_x < 1.0 {
            continue;
        }
        last_x = x;
        let (center, r) = (pos2(x, rows.config.center().y), 4.0);
        let points = [vec2(0.0, -r), vec2(r, 0.0), vec2(0.0, r), vec2(-r, 0.0)].map(|corner| center + corner);
        painter.add(Shape::convex_polygon(points.to_vec(), CONFIG_COLOR, Stroke::NONE));
    }
}

/// The left end of a column in points.
fn column_x(rect: Rect, columns: usize, column: usize) -> f32 {
    rect.left() + rect.width() * column as f32 / columns as f32
}

fn paint_alerts(painter: &Painter, rows: &Rows, columns: &Columns) {
    let count = columns.key.columns;
    // Errors go over warnings, so that a lone one is not hidden by its neighbours.
    for (counts, level) in [(&columns.alerts, Level::Warn), (&columns.errors, Level::Error)] {
        let marked: Vec<bool> = counts.iter().map(|count| *count > 0).collect();
        for (run, _) in runs(&marked).filter(|(_, marked)| *marked) {
            // A single column is hard to see.
            let x = column_x(rows.all, count, run.start)..=column_x(rows.all, count, run.end) + 1.0;
            let mark = Rect::from_x_y_ranges(x, rows.alerts.y_range().shrink(0.5));
            painter.rect_filled(mark, 0.0, level_color(level));
        }
    }
}

fn paint_lanes(painter: &Painter, view: View, rows: &Rows, columns: &Columns, index: &Index) {
    let count = columns.key.columns;
    for (lane, (stream, cells)) in index.streams.iter().zip(&columns.lanes).enumerate() {
        let rect = rows.lane(lane, index.streams.len());
        let color = stream.team.map_or(MODULE_COLOR, |team| team_color(team).gamma_multiply(0.75));
        let from = stream.starts.partition_point(|start| *start < view.from);
        let ticks = stream.starts[from..].partition_point(|start| *start <= view.to);
        // Far enough in, each tick is a mark of its own.
        let apart = ticks * 4 < count;
        for (run, activity) in runs(cells) {
            let color = match activity {
                Activity::Ticking if apart => color.gamma_multiply(0.35),
                Activity::Ticking => color,
                Activity::Silent => level_color(Level::Error),
                Activity::Unknown => continue,
            };
            let x = column_x(rect, count, run.start)..=column_x(rect, count, run.end);
            painter.rect_filled(Rect::from_x_y_ranges(x, rect.y_range()), 0.0, color);
        }
        if apart {
            for start in &stream.starts[from..from + ticks] {
                painter.vline(view.x(rect, *start), rect.y_range(), Stroke::new(1.5, color));
            }
        }
    }
}

/// Covers what is not indexed yet and says how far the index has got.
fn paint_backlog(ui: &Ui, painter: &Painter, view: View, rect: Rect, index: &Index, known_until: Timestamp) {
    let left = view.x(rect, known_until).clamp(rect.left(), rect.right());
    let rest = rect.with_min_x(left).with_min_y(rect.top() + AXIS);
    painter.rect_filled(rest, 0.0, ui.visuals().widgets.noninteractive.weak_bg_fill);
    let text = format!("indexing {}%", index.percent_done());
    let color = ui.visuals().strong_text_color();
    let galley = painter.layout_no_wrap(text, FontId::proportional(12.0), color);
    // Beside the boundary while there is room, and never off the strip.
    let x = (left + 8.0).min(rect.right() - galley.size().x - 8.0);
    let at = pos2(x, rest.center().y - galley.size().y / 2.0);
    let behind = Rect::from_min_size(at, galley.size()).expand2(vec2(4.0, 1.0));
    painter.rect_filled(behind, 2.0, ui.visuals().panel_fill);
    painter.galley(at, galley, color);
}

fn paint_cursor(ui: &Ui, painter: &Painter, view: View, rect: Rect, cursor: Timestamp) {
    if !view.contains(cursor) {
        return;
    }
    // Half its width inside, so that it is whole at both ends of the session.
    let x = view.x(rect, cursor).clamp(rect.left() + 1.0, rect.right() - 1.0);
    let color = ui.visuals().strong_text_color();
    painter.vline(x, rect.y_range(), Stroke::new(2.0, color));
    let handle = [vec2(-6.0, 0.0), vec2(6.0, 0.0), vec2(0.0, 8.0)].map(|at| pos2(x, rect.top()) + at);
    painter.add(Shape::convex_polygon(handle.to_vec(), color, Stroke::NONE));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::{Batch, LogRef};

    fn ms(ms: i64) -> Timestamp {
        Timestamp::from_nanos(ms * 1_000_000)
    }

    fn view(from: i64, to: i64) -> View {
        View { from: ms(from), to: ms(to) }
    }

    const RANGE: (Timestamp, Timestamp) =
        (Timestamp::from_nanos(1_000_000_000), Timestamp::from_nanos(11_000_000_000));

    #[test]
    fn time_and_place_map_back_and_forth() {
        let rect = Rect::from_min_size(pos2(10.0, 0.0), vec2(1000.0, 50.0));
        let view = view(1000, 11_000);
        assert_eq!(view.x(rect, ms(1000)), 10.0);
        assert_eq!(view.x(rect, ms(6000)), 510.0);
        assert_eq!(view.time(rect, 510.0), ms(6000));
        assert_eq!(view.time(rect, -50.0), ms(1000), "beside the strip is its end");
        assert_eq!(view.time(rect, 5000.0), ms(11_000));
    }

    #[test]
    fn a_session_of_one_moment_has_a_place_for_it() {
        let rect = Rect::from_min_size(pos2(0.0, 0.0), vec2(0.0, 0.0));
        let point = View { from: ms(5), to: ms(5) };
        assert_eq!(point.fraction(ms(5)), 0.0);
        assert_eq!(point.time(rect, 3.0), ms(5));
        assert_eq!(point.zoomed(ms(5), 2.0, (ms(5), ms(5))), point);
        assert_eq!(activity(&[ms(5)], point, (ms(5), ms(5)), 3).len(), 3);
        assert_eq!(count_per_column(&[ms(5)], |time| *time, point, 3).iter().sum::<u32>(), 1);
    }

    #[test]
    fn zooming_keeps_the_time_under_the_pointer() {
        let zoomed = view(1000, 11_000).zoomed(ms(3500), 4.0, RANGE);
        assert_eq!(zoomed.span(), Duration::from_millis(2500));
        assert!((zoomed.fraction(ms(3500)) - 0.25).abs() < 1e-9);
    }

    #[test]
    fn the_view_stays_within_the_session() {
        let whole = view(1000, 11_000);
        assert_eq!(whole.zoomed(ms(3000), 0.1, RANGE), whole);
        assert_eq!(whole.panned(Duration::from_secs(5), RANGE), whole);
        let part = view(4000, 6000);
        assert_eq!(part.panned(Duration::from_secs(1), RANGE), view(5000, 7000));
        assert_eq!(part.panned(Duration::from_secs(99), RANGE), view(9000, 11_000));
        assert_eq!(part.panned(-Duration::from_secs(99), RANGE), view(1000, 3000));
        // Out near the end: the view slides back inside instead of being cut.
        assert_eq!(view(9000, 11_000).zoomed(ms(11_000), 0.5, RANGE), view(7000, 11_000));
        assert_eq!(part.zoomed(ms(5000), 1e12, RANGE).span(), MIN_SPAN);
        let extreme = (Timestamp::from_nanos(i64::MIN), Timestamp::MAX);
        let _ = part.zoomed(ms(5000), 1e-300, extreme).panned(Duration::MAX, extreme);
    }

    #[test]
    fn a_view_at_the_live_end_grows_and_another_does_not() {
        let transport = |cursor, mode| Transport { cursor, mode, speed: 1.0 };
        let mut state = State { zoom: Some(view(9000, 11_000)), newest: ms(11_000), ..State::default() };
        state.cursor = ms(11_000);
        state.mode = Some(Mode::Follow);
        follow_time(&mut state, &transport(ms(11_500), Mode::Follow), (ms(1000), ms(11_500)));
        assert_eq!(state.zoom, Some(view(9000, 11_500)));

        // Moved off the cursor by the user, it stays there while following goes on.
        state.zoom = Some(view(2000, 3000));
        follow_time(&mut state, &transport(ms(12_000), Mode::Follow), (ms(1000), ms(12_000)));
        assert_eq!(state.zoom, Some(view(2000, 3000)));
    }

    #[test]
    fn the_view_goes_along_with_the_cursor() {
        let transport = |cursor, mode| Transport { cursor, mode, speed: 1.0 };
        let mut state = State { zoom: Some(view(2000, 3000)), newest: ms(11_000), ..State::default() };
        (state.cursor, state.mode) = (ms(2990), Some(Mode::Playing));
        follow_time(&mut state, &transport(ms(3010), Mode::Playing), RANGE);
        assert_eq!(state.zoom, Some(view(2910, 3910)), "playing turns the page");
        follow_time(&mut state, &transport(ms(8000), Mode::Paused), RANGE);
        assert_eq!(state.zoom, Some(view(7500, 8500)), "a jump is centred");
        // Off the cursor, then live again.
        state.zoom = Some(view(2000, 3000));
        follow_time(&mut state, &transport(ms(11_000), Mode::Follow), RANGE);
        assert_eq!(state.zoom, Some(view(10_000, 11_000)));
    }

    #[test]
    fn the_view_stays_between_an_original_and_its_replay() {
        let recording = crate::testing::Recording::demo("timeline-switch", 0.1);
        let index = recording.index();
        let session = |serial, zero, range| Session { serial, zero, range, ..recording.session(&index) };
        let original = session(1, ms(1000), RANGE);
        let replay = session(2, ms(1000), (ms(5000), ms(9000)));
        let paused = |cursor| Transport { cursor, mode: Mode::Paused, speed: 1.0 };
        let frame = |state: &mut State, shown: &Session<'_>, cursor: i64| {
            if state.session == shown.serial {
                follow_time(state, &paused(ms(cursor)), shown.range);
            } else {
                change_session(state, shown, &paused(ms(cursor)));
            }
            state.zoom
        };

        let mut state = State::default();
        assert_eq!(frame(&mut state, &original, 6000), None);
        // In the replay's range, longer than the replay, around its start, and off the cursor.
        for (from, to, there) in [
            (5500, 6500, Some(view(5500, 6500))),
            (4000, 10_500, None),
            (4000, 7000, Some(view(5000, 8000))),
            (2000, 3000, Some(view(5000, 6000))),
            (7000, 8000, Some(view(7000, 8000))),
        ] {
            let here = Some(view(from, to));
            state.zoom = here;
            for _ in 0..2 {
                assert_eq!(frame(&mut state, &replay, 6000), there);
                assert_eq!(frame(&mut state, &replay, 6000), there);
                assert_eq!(frame(&mut state, &original, 6000), here);
                assert_eq!(frame(&mut state, &original, 6000), here);
            }
        }

        // The replay has neither the cursor nor the view, which is off the cursor.
        frame(&mut state, &original, 2000);
        state.zoom = Some(view(7000, 8000));
        for _ in 0..2 {
            assert_eq!(frame(&mut state, &replay, 5000), Some(view(5000, 6000)));
            assert_eq!(frame(&mut state, &original, 2000), Some(view(7000, 8000)));
        }
        frame(&mut state, &original, 6000);

        // What was changed in the replay stays.
        state.zoom = Some(view(2000, 3000));
        frame(&mut state, &replay, 6000);
        state.zoom = Some(view(8000, 8500));
        assert_eq!(frame(&mut state, &original, 6000), Some(view(8000, 8500)));
        // A cursor that had to move is in view.
        assert_eq!(frame(&mut state, &replay, 5000), Some(view(5000, 5500)));
        assert_eq!(frame(&mut state, &session(3, ms(1001), RANGE), 6000), None, "another session");
    }

    #[test]
    fn axis_steps_are_round_and_never_too_close() {
        for (least, step) in [
            (0, 1),
            (3, 5),
            (10, 10),
            (201, 500),
            (501, 1000),
            (11_000, 20_000),
            (21_000, 60_000),
            (1_300_000, 3_600_000),
            (3_700_000, 7_200_000),
            (19_000_000, 36_000_000),
        ] {
            assert_eq!(axis_step(Duration::from_millis(least)), Duration::from_millis(step), "{least} ms");
        }
        assert!(axis_step(Duration::MAX) == Duration::MAX, "ends at the longest there is");
    }

    #[test]
    fn items_are_counted_in_the_column_they_fall_into() {
        let times = [0, 10, 11, 19, 20, 35, 40, 41].map(ms);
        assert_eq!(count_per_column(&times, |time| *time, view(10, 40), 3), [3, 1, 2]);
        assert_eq!(count_per_column(&[], |time| *time, view(10, 40), 3), [0, 0, 0]);
    }

    #[test]
    fn a_silence_is_shown_where_it_was() {
        use Activity::{Silent, Ticking, Unknown};
        // Ticks every 10 ms, none between 1000 and 2000 ms, the last at 2990.
        let starts: Vec<_> = (0..=100).chain(200..300).map(|tick| ms(tick * 10)).collect();
        let whole = (ms(0), ms(4000));
        let cells = activity(&starts, view(0, 4000), whole, 8);
        assert_eq!(cells, [Ticking, Ticking, Silent, Silent, Ticking, Silent, Silent, Silent]);
        // The same while only the first three seconds are indexed.
        let cells = activity(&starts, view(0, 4000), (ms(0), ms(3000)), 8);
        assert_eq!(cells, [Ticking, Ticking, Silent, Silent, Ticking, Ticking, Unknown, Unknown]);
        // Zoomed in between two ticks nothing is silent.
        assert_eq!(activity(&starts, view(501, 509), whole, 2), [Ticking, Ticking]);
        // A stream that never ticked was silent all along.
        assert_eq!(activity(&[], view(0, 4000), whole, 2), [Silent, Silent]);
    }

    /// Seen from far away a silence is narrower than a column, and still has to show.
    #[test]
    fn a_silence_shorter_than_a_column_is_found() {
        let starts: Vec<_> =
            (0..1000).filter(|tick| !(612..642).contains(tick)).map(|n| ms(n * 10)).collect();
        let cells = activity(&starts, view(0, 10_000), (ms(0), ms(10_000)), 4);
        assert_eq!(
            cells.iter().map(|cell| *cell == Activity::Silent).collect::<Vec<_>>(),
            [false, false, true, false]
        );
    }

    #[test]
    fn lanes_are_worked_out_again_when_they_would_look_different() {
        // Columns of a second, so half of one is 500 ms.
        let key = |to: i64| Key { view: view(0, to), columns: 100, known_until: ms(to), ..Key::default() };
        assert!(key(100_000).same_lanes(&key(100_400)));
        assert!(!key(100_000).same_lanes(&key(100_600)));
        let indexed_less = Key { known_until: ms(50_000), ..key(100_000) };
        assert!(!key(100_000).same_lanes(&indexed_less));
    }

    #[test]
    fn errors_are_kept_apart_from_warnings() {
        let log =
            |at: i64, level| LogRef { time: ms(at), record: at as u64, offset: 0, site: 1, stream: 0, level };
        let (mut index, mut errors) = (Index::default(), Errors::default());
        let logs = vec![log(1, Level::Warn), log(2, Level::Info), log(3, Level::Error)];
        index.apply(Batch { logs, ..Default::default() });
        assert!(errors.update(&index));
        assert_eq!((errors.positions.as_slice(), errors.seen), (&[1][..], 2));
        // A late error moves the others.
        index.apply(Batch { logs: vec![log(0, Level::Error)], ..Default::default() });
        assert!(errors.update(&index));
        assert_eq!((errors.positions.as_slice(), errors.seen), (&[0, 2][..], 3));
    }

    #[test]
    fn the_shuttle_rests_in_the_middle_and_is_fast_at_the_ends() {
        assert_eq!(shuttle_rate(0.0), 0.0);
        assert_eq!(shuttle_rate(0.05), 0.0);
        assert_eq!(shuttle_rate(1.0), 10.0);
        assert_eq!(shuttle_rate(-3.0), -10.0);
        assert!(shuttle_rate(0.3) > 0.0 && shuttle_rate(0.3) < 1.0);
    }

    #[test]
    fn equal_neighbours_form_a_run() {
        let found: Vec<_> = runs(&[1, 1, 2, 1]).collect();
        assert_eq!(found, [(0..2, 1), (2..3, 2), (3..4, 1)]);
        assert_eq!(runs::<u8>(&[]).count(), 0);
    }
}
