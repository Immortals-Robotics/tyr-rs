//! The plots: a browser of everything that is plotted, and the plots that are open, one
//! above the other over the same stretch of time.
//!
//! - [`browser`] lists the series by stream, name and index.
//! - [`window`] is the time window that all plots share, and how it goes with the cursor.
//! - [`line`] turns the samples in the window into the few points worth drawing.
//! - [`chart`] shows one plot with the list of its lines.
//!
//! An open plot refers to its series by [`SeriesId`], which means the same series in every
//! session. A series the session does not have (yet) waits in its plot until it appears.

mod browser;
mod chart;
mod line;
mod window;

use std::path::PathBuf;
use std::time::{Duration, Instant};

use base::TeamColor;
use egui::{Rect, ScrollArea, Sense, Slider, Ui};
use toml_edit::{Array, InlineTable, Table, Value, value};

use self::browser::{Model, Picked};
use self::line::{Line, View};
use self::window::Window;
use super::{Cx, Session};
use crate::index::{Index, PlotKind, Samples, Series};
use crate::{settings, timefmt};

/// What tells a series apart from all others, in this session and in any other. A site id
/// is a hash of the file and name of the call site, so it survives edits to the code.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct SeriesId {
    module: u8,
    team: Option<TeamColor>,
    site: u32,
    index: Option<u16>,
    kind: PlotKind,
}

fn series_id(index: &Index, series: &Series) -> SeriesId {
    let stream = &index.streams[series.stream as usize];
    let kind = match series.samples {
        Samples::Number(_) => PlotKind::Number,
        Samples::Vec2(_) => PlotKind::Vec2,
        Samples::Vec3(_) => PlotKind::Vec3,
    };
    SeriesId { module: stream.module, team: stream.team, site: series.site, index: series.index, kind }
}

fn find(index: &Index, id: &SeriesId) -> Option<u32> {
    index.series.iter().position(|series| series_id(index, series) == *id).map(|at| at as u32)
}

/// The most lines a series has: the parts of a `Vec3` and its length.
const LINES: usize = 4;
/// In place of a number of a line colour: the colour of the team.
const TEAM_SLOT: u8 = u8::MAX;

/// A series in an open plot.
struct PlotSeries {
    id: SeriesId,
    /// `robot speed[3]`. Kept, so that a series that is waited for has a name.
    name: String,
    hidden: [bool; LINES],
    /// The number of the colour of each line, so that it stays when another line goes.
    slots: [u8; LINES],
    /// Position in [`Index::series`] of the open session.
    at: Option<u32>,
    lines: [Line; LINES],
}

struct Plot {
    /// Tells the plots apart for egui.
    key: u64,
    series: Vec<PlotSeries>,
    /// The range of values to show, or to fit them to what is in view.
    values: Option<(f64, f64)>,
    /// The range last shown.
    shown: (f64, f64),
    /// The series, and the component if it is a single one, under the pointer in the list.
    hot: Option<(usize, Option<usize>)>,
}

impl Plot {
    fn new(key: u64) -> Self {
        Self { key, series: Vec::new(), values: None, shown: (0.0, 1.0), hot: None }
    }

    fn has(&self, id: &SeriesId) -> bool {
        self.series.iter().any(|series| series.id == *id)
    }

    fn add(&mut self, id: SeriesId, name: String, at: Option<u32>) {
        if self.has(&id) {
            return;
        }
        let lines = if id.kind == PlotKind::Number { 1 } else { LINES };
        let mut used: Vec<u8> = self.series.iter().flat_map(PlotSeries::used_slots).copied().collect();
        // The first line of a team has the team's colour. More of them would look alike.
        let first_of_team = lines == 1
            && !self.series.iter().any(|other| other.id.team == id.team && other.slots[0] == TEAM_SLOT);
        let mut slots = [0; LINES];
        for slot in &mut slots[..lines] {
            *slot = if first_of_team && id.team.is_some() {
                TEAM_SLOT
            } else {
                (0..TEAM_SLOT).find(|free| !used.contains(free)).unwrap_or(0)
            };
            used.push(*slot);
        }
        self.series.push(PlotSeries {
            id,
            name,
            hidden: [false; LINES],
            slots,
            at,
            lines: Default::default(),
        });
    }
}

impl PlotSeries {
    fn used_slots(&self) -> &[u8] {
        if self.id.kind == PlotKind::Number { &self.slots[..1] } else { &self.slots }
    }
}

pub struct State {
    browser_shown: bool,
    browser_width: f32,
    browser: browser::State,
    window: Window,
    plots: Vec<Plot>,
    /// The plot that a click in the browser adds to.
    selected: usize,
    next_key: u64,
    seen: Seen,
}

/// The state of the session that the browser and the open plots were last matched with.
#[derive(Default, PartialEq)]
struct Seen {
    dir: PathBuf,
    series: usize,
    index_generation: u64,
    sites_generation: u64,
}

impl Default for State {
    fn default() -> Self {
        load(&Table::new())
    }
}

/// Time to spend on the points of the lines in one frame. A long window over many lines
/// takes more when it is first shown, and is then filled in over a few frames.
const BUDGET: Duration = Duration::from_millis(5);
/// Below this height the plots scroll instead of shrinking further.
const MIN_HEIGHT: f32 = 62.0;
const PLOT_GAP: f32 = 4.0;
const BROWSER_MIN: f32 = 140.0;

pub fn ui(ui: &mut Ui, cx: &mut Cx<'_>, state: &mut State) {
    let Some(session) = cx.session else {
        return super::no_session(ui);
    };
    match_session(state, cx, &session);
    let mut rect = ui.available_rect_before_wrap();
    ui.advance_cursor_after_rect(rect);
    if state.browser_shown {
        let list = split(ui, &mut rect, &mut state.browser_width);
        let mut list = ui.new_child(egui::UiBuilder::new().max_rect(list).id_salt("browser"));
        list.shrink_clip_rect(list.max_rect());
        let selected = state.plots.get(state.selected);
        let is_plotted = |id: &SeriesId| selected.is_some_and(|plot| plot.has(id));
        if let Some(picked) = browser::ui(&mut list, cx, &mut state.browser, is_plotted) {
            pick(state, picked);
        }
    }
    let mut rest = ui.new_child(egui::UiBuilder::new().max_rect(rect).id_salt("open"));
    toolbar(&mut rest, state, &session);
    plots(&mut rest, cx, state, &session);
}

/// Cuts the browser off the left of `rect`, with a line between them that can be dragged.
///
/// `egui::Panel` is no use here: it keeps the width itself and lets a pane that is narrow
/// for one frame, as at the start, change it for good.
fn split(ui: &Ui, rect: &mut Rect, width: &mut f32) -> Rect {
    let widest = (rect.width() * 0.6).max(BROWSER_MIN);
    let edge = rect.left() + width.min(widest);
    let handle = Rect::from_x_y_ranges(edge..=edge + 6.0, rect.y_range());
    let drag = ui.interact(handle, ui.scope_id().with("split"), Sense::drag());
    let stroke = if drag.hovered() || drag.dragged() {
        ui.set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
        ui.visuals().widgets.hovered.fg_stroke
    } else {
        ui.visuals().widgets.noninteractive.bg_stroke
    };
    ui.painter().vline(handle.center().x, rect.y_range(), stroke);
    if let Some(pointer) = drag.interact_pointer_pos().filter(|_| drag.dragged()) {
        *width = (pointer.x - 3.0 - rect.left()).clamp(BROWSER_MIN, widest);
    }
    let list = rect.with_max_x(edge);
    *rect = rect.with_min_x(handle.right());
    list
}

/// Finds the series again after the index has got new ones or another session was opened.
fn match_session(state: &mut State, cx: &Cx<'_>, session: &Session<'_>) {
    let index = session.index;
    let seen = &state.seen;
    let same_session = seen.dir == session.dir && index.generation >= seen.index_generation;
    let grown = !same_session || seen.series != index.series.len();
    let named = state.browser.model.unnamed && seen.index_generation != index.generation;
    let sites = session.reader.sites();
    if grown || named || seen.sites_generation != cx.sites.generation {
        state.browser.model = Model::build(index, sites, cx.sites);
        state.browser.stale = true;
    }
    if grown || named {
        for series in state.plots.iter_mut().flat_map(|plot| &mut plot.series) {
            series.at = find(index, &series.id);
            if let Some((name, _)) = browser::site_name(sites, series.id.site) {
                series.name = browser::label(&name, series.id.index);
            }
            if !same_session {
                series.lines.iter_mut().for_each(Line::reset);
            }
        }
    }
    if !same_session {
        state.seen.dir = session.dir.to_path_buf();
    }
    state.seen.series = index.series.len();
    state.seen.index_generation = index.generation;
    state.seen.sites_generation = cx.sites.generation;
}

fn new_plot(state: &mut State) {
    state.plots.push(Plot::new(state.next_key));
    state.next_key += 1;
    state.selected = state.plots.len() - 1;
}

/// Adds the series to the selected plot, or takes them out if it has them all.
fn pick(state: &mut State, picked: Picked) {
    if picked.new_plot || state.plots.is_empty() {
        new_plot(state);
    }
    state.selected = state.selected.min(state.plots.len() - 1);
    let plot = &mut state.plots[state.selected];
    plot.hot = None;
    if picked.series.iter().all(|(_, id, _)| plot.has(id)) {
        plot.series.retain(|series| !picked.series.iter().any(|(_, id, _)| series.id == *id));
    } else {
        for (at, id, name) in picked.series {
            plot.add(id, name, Some(at));
        }
    }
}

fn toolbar(ui: &mut Ui, state: &mut State, session: &Session<'_>) {
    let end = (session.range.1 - session.range.0).as_secs_f64().max(window::MIN_WIDTH);
    ui.horizontal(|ui| {
        ui.toggle_value(&mut state.browser_shown, "Series").on_hover_text("Show the list of all series");
        if ui.button("New plot").on_hover_text("Series are added to the selected plot").clicked() {
            new_plot(state);
        }
        ui.separator();
        ui.label("Window");
        ui.spacing_mut().slider_width = 90.0;
        let mut width = state.window.width.min(end);
        let slider = Slider::new(&mut width, window::MIN_WIDTH..=end)
            .logarithmic(true)
            .custom_formatter(|seconds, _| timefmt::span(base::Duration::from_secs_f64(seconds)));
        let help = "How much time the plots show.\nWheel over a plot: zoom. Drag: move. Click: go there.";
        if ui.add(slider).on_hover_text(help).changed() {
            state.window.width = if width >= end { window::WHOLE } else { width };
        }
        let whole = state.window.width >= end;
        if ui.selectable_label(whole, "All").on_hover_text("Show the whole session").clicked() {
            state.window.width = window::WHOLE;
        }
        let mut follow = state.window.follow;
        let help = "Move the plots along with the time cursor.\nDragging a plot switches this off.";
        if ui.checkbox(&mut follow, "Follow the cursor").on_hover_text(help).changed() {
            if follow { state.window.resume() } else { state.window.follow = false }
        }
    });
}

fn plots(ui: &mut Ui, cx: &mut Cx<'_>, state: &mut State, session: &Session<'_>) {
    if state.plots.is_empty() {
        ui.centered_and_justified(|ui| ui.weak("Click a series in the list to plot it."));
        return;
    }
    let (start, end) = session.range;
    let cursor = cx.transport.cursor;
    let window = state.window.place(cursor, start, (end - start).as_secs_f64());
    let at = |seconds| start + base::Duration::from_secs_f64(seconds);
    let view = View {
        start,
        from: at(window.0),
        to: at(window.1),
        pixels: chart::chart_pixels(ui.available_width()),
    };
    let deadline = Instant::now() + BUDGET;
    let mut done = true;
    for plot in &mut state.plots {
        done &= chart::refresh(plot, session.index, view, deadline);
    }
    if !done {
        ui.ctx().request_repaint();
    }

    let count = state.plots.len();
    let gaps = PLOT_GAP * (count - 1) as f32;
    let height = (ui.available_height() - gaps - chart::TIME_AXIS_HEIGHT) / count as f32;
    let height = height.floor().max(MIN_HEIGHT);
    let frame = chart::Frame { session: *session, sites: cx.sites, cursor, window };
    let mut closed = None;
    let mut seek = None;
    ScrollArea::vertical().id_salt("plots").auto_shrink(false).show(ui, |ui| {
        ui.spacing_mut().item_spacing.y = PLOT_GAP;
        for (at, plot) in state.plots.iter_mut().enumerate() {
            let last = at + 1 == count;
            let height = height + if last { chart::TIME_AXIS_HEIGHT } else { 0.0 };
            let outcome = ui
                .push_id(plot.key, |ui| {
                    chart::ui(ui, &frame, plot, height, at == state.selected && count > 1, last)
                })
                .inner;
            seek = chart::apply(&outcome, &mut state.window, session).or(seek);
            if outcome.select {
                state.selected = at;
            }
            if outcome.close {
                closed = Some(at);
            }
            if outcome.pan != 0.0 || outcome.zoom.is_some() || outcome.seek.is_some() || outcome.close {
                ui.ctx().request_repaint();
            }
        }
    });
    if let Some(closed) = closed {
        state.plots.remove(closed);
        if state.selected > closed {
            state.selected -= 1;
        }
        state.selected = state.selected.min(state.plots.len().saturating_sub(1));
    }
    if let Some(time) = seek {
        cx.transport.seek(time);
    }
}

fn kind_key(kind: PlotKind) -> &'static str {
    match kind {
        PlotKind::Number => "number",
        PlotKind::Vec2 => "vec2",
        PlotKind::Vec3 => "vec3",
    }
}

pub fn save(state: &State, out: &mut Table) {
    out["browser"] = value(state.browser_shown);
    out["browser_width"] = value(f64::from(state.browser_width));
    out["search"] = value(state.browser.search.as_str());
    let mut closed: Vec<&str> = state.browser.closed.iter().map(String::as_str).collect();
    closed.sort_unstable();
    out["closed"] = value(Array::from_iter(closed));
    out["window"] = value(state.window.width);
    out["follow"] = value(state.window.follow);
    out["selected"] = value(state.selected as i64);
    out["plots"] = value(state.plots.iter().map(plot_value).collect::<Array>());
}

fn plot_value(plot: &Plot) -> Value {
    let mut table = InlineTable::new();
    // Without a range the values are fitted.
    if let Some((low, high)) = plot.values {
        table.insert("range", Array::from_iter([low, high]).into());
    }
    let series = plot.series.iter().map(|series| {
        let mut table = InlineTable::new();
        table.insert("name", series.name.as_str().into());
        table.insert("module", i64::from(series.id.module).into());
        if let Some(team) = series.id.team {
            table.insert("team", team.to_string().into());
        }
        table.insert("site", i64::from(series.id.site).into());
        if let Some(index) = series.id.index {
            table.insert("index", i64::from(index).into());
        }
        table.insert("kind", kind_key(series.id.kind).into());
        table.insert(
            "colors",
            Array::from_iter(series.used_slots().iter().map(|slot| i64::from(*slot))).into(),
        );
        let hidden = series.hidden.iter().enumerate().filter(|(_, hidden)| **hidden);
        table.insert("hidden", Array::from_iter(hidden.map(|(line, _)| line as i64)).into());
        Value::from(table)
    });
    table.insert("series", series.collect::<Array>().into());
    table.into()
}

pub fn load(table: &Table) -> State {
    let closed = settings::get_strs(table, "closed").map(String::from).collect();
    let search = settings::get_str(table, "search").unwrap_or_default().to_string();
    let entries = table.get("plots").and_then(|plots| plots.as_array());
    let entries = entries.into_iter().flatten().filter_map(Value::as_inline_table);
    let plots: Vec<Plot> = entries.enumerate().map(|(key, entry)| load_plot(key as u64, entry)).collect();
    let selected = settings::get_i64(table, "selected").and_then(|at| usize::try_from(at).ok()).unwrap_or(0);
    let width = table.get("window").and_then(|width| number(width.as_value()?));
    State {
        browser_shown: settings::get_bool(table, "browser").unwrap_or(true),
        browser_width: settings::get_f32(table, "browser_width")
            .filter(|width| width.is_finite())
            .map_or(250.0, |width| width.clamp(BROWSER_MIN, 1000.0)),
        browser: browser::State { search, closed, stale: true, ..Default::default() },
        window: Window::new(width.unwrap_or(10.0), settings::get_bool(table, "follow").unwrap_or(true)),
        selected: selected.min(plots.len().saturating_sub(1)),
        next_key: plots.len() as u64,
        plots,
        seen: Seen::default(),
    }
}

fn number(value: &Value) -> Option<f64> {
    value.as_float().or_else(|| value.as_integer().map(|integer| integer as f64))
}

fn load_plot(key: u64, entry: &InlineTable) -> Plot {
    let mut plot = Plot::new(key);
    let range = entry.get("range").and_then(Value::as_array);
    let range: Vec<f64> = range.into_iter().flatten().filter_map(number).collect();
    if let [low, high] = range[..]
        && low < high
        && high - low < 1e32
    {
        plot.values = Some((low, high));
    }
    let series = entry.get("series").and_then(Value::as_array);
    for entry in series.into_iter().flatten().filter_map(Value::as_inline_table) {
        let Some(id) = load_id(entry) else { continue };
        let name = entry.get("name").and_then(Value::as_str).unwrap_or("?");
        plot.add(id, name.to_string(), None);
        let Some(series) = plot.series.last_mut() else { continue };
        for (slot, saved) in series.slots.iter_mut().zip(numbers(entry, "colors")) {
            *slot = saved as u8;
        }
        for line in numbers(entry, "hidden") {
            if let Some(hidden) = series.hidden.get_mut(line) {
                *hidden = true;
            }
        }
    }
    plot
}

/// The small numbers of an array; anything else in it is left out.
fn numbers<'a>(entry: &'a InlineTable, key: &str) -> impl Iterator<Item = usize> + use<'a> {
    let array = entry.get(key).and_then(Value::as_array);
    array.into_iter().flatten().filter_map(|number| u8::try_from(number.as_integer()?).ok().map(usize::from))
}

fn load_id(entry: &InlineTable) -> Option<SeriesId> {
    let team = match entry.get("team").and_then(Value::as_str) {
        None => None,
        Some(name) => Some(TeamColor::BOTH.into_iter().find(|team| team.to_string() == name)?),
    };
    let index = match entry.get("index") {
        None => None,
        Some(index) => Some(u16::try_from(index.as_integer()?).ok()?),
    };
    let kind = entry.get("kind")?.as_str()?;
    let kind =
        [PlotKind::Number, PlotKind::Vec2, PlotKind::Vec3].into_iter().find(|k| kind_key(*k) == kind)?;
    Some(SeriesId {
        module: u8::try_from(entry.get("module")?.as_integer()?).ok()?,
        team,
        site: u32::try_from(entry.get("site")?.as_integer()?).ok()?,
        index,
        kind,
    })
}

#[cfg(test)]
mod tests;
