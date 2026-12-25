//! The log lines of the session in time order, around the cursor.
//!
//! The view is the whole history: the line of the cursor is marked, and what comes after it
//! is dimmed, because at that moment it had not happened yet. Two switches narrow it down:
//! `at cursor` to the tick each module was in, `group` to one row per distinct line.
//!
//! Which lines pass the filter is worked out once per line and remembered ([`Lines`]), a few
//! milliseconds per frame, so the length of the session does not matter to the frame time.

use std::borrow::Cow;
use std::collections::HashMap;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash as _, Hasher as _};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use base::Timestamp;
use egui::{Align2, Color32, ComboBox, FontId, Popup, PopupAnchor, PopupKind, Pos2, TextStyle, Ui, vec2};
use record::item::{Body as ItemBody, Level, SiteKind};
use record::reader::{Body, Reader};
use toml_edit::{Item, Table, value};

use super::{Action, Cx, GONE, Pane, Session, filter};
use crate::index::{Index, LogRef, items, log_text};
use crate::settings;
use crate::sites::{SiteFilter, split_file, stream_name};
use crate::timefmt;
use crate::widgets::search::{self, Query};
use crate::widgets::table::{self, Column, Row, TableState};
use crate::widgets::{LEVELS, level_color, level_name};

/// Time per frame for filtering lines that were not looked at yet.
const BUDGET: Duration = Duration::from_millis(3);
/// Lines between two looks at the clock.
const CHUNK: usize = 64;
/// The most of a line that is laid out in its cell. No column is this wide.
const CELL_BYTES: usize = 400;

pub struct State {
    /// The least severe level shown.
    level: Level,
    search: String,
    follow: bool,
    at_cursor: bool,
    group: bool,
    history_table: TableState,
    group_table: TableState,

    /// The session that everything below was worked out for.
    dir: PathBuf,
    lines: Lines,
    /// The lines of the ticks at the cursor, while `at_cursor` is on.
    tick: Vec<LogRef>,
    /// What `tick` was worked out for: the cursor, the records there were, the filter.
    tick_for: Option<(Timestamp, u64, u64, Filter)>,
    /// The rows of the grouped view, and what they were worked out for.
    grouped: Vec<GroupRow>,
    grouped_for: Option<GroupKey>,
    /// When `grouped` was worked out, and how long that took.
    grouped_at: Option<(Instant, Duration)>,
    /// The line that was clicked. Several lines have the time of one tick; while the cursor
    /// is there, the clicked one is the marked one.
    picked: Option<LogRef>,
    /// What the view was last scrolled for: the cursor, the rows up to it, and the filter.
    scrolled_for: (Timestamp, usize, u64),
    /// The line whose context menu is open, and where. Not tied to a row, because the rows
    /// move under the pointer while a session is live.
    menu: Option<(LogRef, Pos2)>,
}

impl Default for State {
    fn default() -> Self {
        load(&Table::new())
    }
}

pub fn save(state: &State, out: &mut Table) {
    out["level"] = value(level_name(state.level));
    out["search"] = value(state.search.as_str());
    out["follow"] = value(state.follow);
    out["at_cursor"] = value(state.at_cursor);
    out["group"] = value(state.group);
    for (name, table) in [("history", &state.history_table), ("groups", &state.group_table)] {
        let mut saved = Table::new();
        table.save(&mut saved);
        out[name] = Item::Table(saved);
    }
}

pub fn load(table: &Table) -> State {
    let level = settings::get_str(table, "level");
    let part = |name: &str| table.get(name).and_then(Item::as_table).map(TableState::load);
    State {
        level: LEVELS.into_iter().find(|known| Some(level_name(*known)) == level).unwrap_or(Level::Info),
        search: settings::get_str(table, "search").unwrap_or_default().to_string(),
        follow: settings::get_bool(table, "follow").unwrap_or(true),
        at_cursor: settings::get_bool(table, "at_cursor").unwrap_or(false),
        group: settings::get_bool(table, "group").unwrap_or(false),
        history_table: part("history").unwrap_or_default(),
        group_table: part("groups").unwrap_or_default(),
        dir: PathBuf::new(),
        lines: Lines::default(),
        tick: Vec::new(),
        tick_for: None,
        grouped: Vec::new(),
        grouped_for: None,
        grouped_at: None,
        picked: None,
        scrolled_for: Default::default(),
        menu: None,
    }
}

/// What a line is judged by, besides itself.
struct Data<'a> {
    reader: &'a Reader,
    index: &'a Index,
    sites: &'a SiteFilter,
    /// The name of each of [`Index::streams`].
    streams: Vec<String>,
    /// More records can come: a line that cannot be read yet is waited for.
    live: bool,
}

impl<'a> Data<'a> {
    fn new(session: &Session<'a>, sites: &'a SiteFilter) -> Self {
        let streams = session.index.streams.iter().map(|stream| stream_name(stream.module, stream.team));
        Self {
            reader: session.reader,
            index: session.index,
            sites,
            streams: streams.collect(),
            live: session.is_live(),
        }
    }

    fn stream(&self, log: &LogRef) -> &str {
        self.streams.get(usize::from(log.stream)).map_or("", String::as_str)
    }
}

/// What decides which lines pass. A change of any of it means starting over.
#[derive(Clone, PartialEq)]
struct Filter {
    level: Level,
    query: Query,
    /// Whether the groups are wanted too.
    group: bool,
    /// [`SiteFilter::generation`].
    sites: u64,
    /// [`Index::logs_epoch`].
    epoch: u64,
}

enum Verdict<'a> {
    Pass(&'a str),
    Fail,
    /// It would be considered if its call site were not hidden.
    Hidden,
    /// Its text or call site has not reached this reader yet.
    Later,
}

/// A call site is described within this many records of its first use.
const DESCRIBED_WITHIN: u64 = 256;

fn judge<'a>(data: &Data<'a>, filter: &Filter, log: &LogRef) -> Verdict<'a> {
    if log.level > filter.level {
        return Verdict::Fail;
    }
    if !data.sites.is_visible(log.site) {
        return Verdict::Hidden;
    }
    let searching = !filter.query.is_empty();
    if !searching && !filter.group {
        return Verdict::Pass("");
    }
    let text = match log_text(data.reader, log) {
        Some(text) => text,
        None if data.live && log.record >= data.reader.records() => return Verdict::Later,
        None => "",
    };
    if searching {
        let site = data.reader.sites().get(log.site);
        if site.is_none() && data.live && log.record + DESCRIBED_WITHIN >= data.reader.records() {
            return Verdict::Later;
        }
        let file = site.map_or("", |site| site.file);
        if !filter.query.matches(&[text, data.stream(log), file]) {
            return Verdict::Fail;
        }
    }
    Verdict::Pass(text)
}

/// Lines that say the same thing: the same call site, stream and text. A group is a list of
/// all its lines, so its count and last line at any cursor are one binary search away and
/// moving the cursor back costs nothing extra.
#[derive(Default)]
struct Groups {
    /// By stream, site and a 64 bit hash of the text, which is taken to be unique.
    by_line: HashMap<(u16, u32, u64), usize>,
    /// Positions in the logs, ascending.
    lines: Vec<Vec<u32>>,
}

/// A group as it stands at the cursor.
#[derive(Clone, Copy, Debug, PartialEq)]
struct GroupRow {
    count: usize,
    last: LogRef,
}

impl Groups {
    fn add(&mut self, at: u32, log: &LogRef, text: &str) {
        let mut hasher = DefaultHasher::new();
        text.hash(&mut hasher);
        let next = self.lines.len();
        let group = *self.by_line.entry((log.stream, log.site, hasher.finish())).or_insert(next);
        if group == next {
            self.lines.push(Vec::new());
        }
        self.lines[group].push(at);
    }

    /// The groups that have a line at or before `cursor`, the most recent last.
    fn at(&self, logs: &[LogRef], cursor: Timestamp) -> Vec<GroupRow> {
        let upto = logs.partition_point(|log| log.time <= cursor);
        let mut rows: Vec<(u32, GroupRow)> = self
            .lines
            .iter()
            .filter_map(|lines| {
                let count = match lines.last() {
                    Some(last) if (*last as usize) < upto => lines.len(),
                    _ => lines.partition_point(|at| (*at as usize) < upto),
                };
                let last = lines[count.checked_sub(1)?];
                Some((last, GroupRow { count, last: *logs.get(last as usize)? }))
            })
            .collect();
        rows.sort_unstable_by_key(|(last, _)| *last);
        rows.into_iter().map(|(_, row)| row).collect()
    }
}

/// The lines that pass a filter, as far as they have been looked at.
#[derive(Default)]
struct Found {
    /// Positions in [`Index::logs`], ascending.
    rows: Vec<u32>,
    groups: Groups,
    /// Lines left out only because their call site is hidden.
    hidden: usize,
    /// How many of the logs were looked at.
    done: usize,
}

impl Found {
    /// Looks at more lines until all of `index.logs` is done, `go_on` says no, or a line
    /// cannot be read yet.
    fn extend(&mut self, data: &Data<'_>, filter: &Filter, go_on: &mut impl FnMut() -> bool) {
        while let Some(log) = data.index.logs.get(self.done) {
            if self.done.is_multiple_of(CHUNK) && !go_on() {
                return;
            }
            match judge(data, filter, log) {
                Verdict::Pass(text) => {
                    self.rows.push(self.done as u32);
                    if filter.group {
                        self.groups.add(self.done as u32, log, text);
                    }
                }
                Verdict::Hidden => self.hidden += 1,
                Verdict::Fail => {}
                Verdict::Later => return,
            }
            self.done += 1;
        }
    }
}

/// [`Found`], kept up to date with the index and the filter.
#[derive(Default)]
struct Lines {
    filter: Option<Filter>,
    shown: Found,
    /// What replaces `shown` after a change of the filter, once it has got as far as this
    /// many logs. Until then the old lines stay in view instead of a view that fills up.
    next: Option<(Found, usize)>,
    /// Counts the times `shown` was replaced.
    version: u64,
}

impl Lines {
    fn update(&mut self, data: &Data<'_>, filter: Filter, mut go_on: impl FnMut() -> bool) {
        if self.filter.as_ref() != Some(&filter) {
            self.next = Some((Found::default(), data.index.logs.len()));
            self.filter = Some(filter.clone());
            if self.shown.rows.is_empty() {
                self.take_next();
            }
        }
        if let Some((next, target)) = &mut self.next {
            next.extend(data, &filter, &mut go_on);
            if next.done >= *target {
                self.take_next();
            }
        }
        if self.next.is_none() {
            self.shown.extend(data, &filter, &mut go_on);
        }
    }

    fn take_next(&mut self) {
        if let Some((next, _)) = self.next.take() {
            self.shown = next;
            self.version += 1;
        }
    }

    /// How many logs have been looked at for the current filter.
    fn done(&self) -> usize {
        self.next.as_ref().map_or(self.shown.done, |(next, _)| next.done)
    }

    /// The passing lines up to and including `time`, as a count from the first.
    fn until(&self, logs: &[LogRef], time: Timestamp) -> usize {
        self.shown.rows.partition_point(|at| logs.get(*at as usize).is_some_and(|log| log.time <= time))
    }
}

/// The passing lines of the tick each stream was in at `cursor`, in time order.
///
/// They come from the recording and not from the index, which holds back the newest lines
/// until no other stream can get in front of them. A stream that has been silent for
/// [`GONE`] has no current tick, just as its drawings are no longer on the field.
fn lines_at(session: &Session<'_>, data: &Data<'_>, filter: &Filter, cursor: Timestamp) -> Vec<LogRef> {
    let mut lines = Vec::new();
    for (position, stream) in session.index.streams.iter().enumerate() {
        let Some(tick) = session.tick_at(stream.module, stream.team, cursor) else { continue };
        if cursor - tick.start > GONE {
            continue;
        }
        let Ok(entry) = session.reader.get(tick.record) else { continue };
        let Body::Tick(body) = entry.body else { continue };
        for (offset, item) in items(body.debug) {
            let ItemBody::Log { level, .. } = item.body else { continue };
            let (time, record, site) = (tick.start, tick.record, item.site);
            let log = LogRef { time, record, offset, site, stream: position as u16, level };
            if matches!(judge(data, filter, &log), Verdict::Pass(_)) {
                lines.push(log);
            }
        }
    }
    lines.sort_unstable_by_key(|log| (log.time, log.record, log.offset));
    lines
}

/// `soccer/plays/kickoff.rs:41`, or nothing while the call site is not described yet.
fn place(reader: &Reader, site: u32) -> String {
    let Some(site) = reader.sites().get(site) else { return String::new() };
    match split_file(site.file) {
        ("", file) => format!("{file}:{}", site.line),
        (name, file) => format!("{name}/{file}:{}", site.line),
    }
}

const HISTORY: [Column; 5] = [
    Column { title: "Time", width: 70.0 },
    Column { title: "Level", width: 46.0 },
    Column { title: "Source", width: 88.0 },
    Column { title: "Where", width: 126.0 },
    Column { title: "Text", width: 0.0 },
];

const GROUPS: [Column; 6] = [
    Column { title: "Last", width: 70.0 },
    Column { title: "Count", width: 56.0 },
    Column { title: "Level", width: 46.0 },
    Column { title: "Source", width: 88.0 },
    Column { title: "Where", width: 126.0 },
    Column { title: "Text", width: 0.0 },
];

/// Puts the groups, which come in the order of their last line, in the order asked for.
/// Equal ones stay in time order.
fn sort_groups(rows: &mut [GroupRow], sort: Option<(usize, bool)>, data: &Data<'_>) {
    let Some((column, descending)) = sort else { return };
    match column {
        1 => rows.sort_by_key(|row| row.count),
        // Ascending is from the least to the most severe.
        2 => rows.sort_by_key(|row| std::cmp::Reverse(row.last.level)),
        3 => rows.sort_by_key(|row| data.stream(&row.last)),
        4 => rows.sort_by_cached_key(|row| place(data.reader, row.last.site)),
        5 => rows.sort_by_key(|row| log_text(data.reader, &row.last).unwrap_or_default()),
        _ => {}
    }
    if descending {
        rows.reverse();
    }
}

/// What the rows of the grouped view depend on.
#[derive(Clone, Copy, PartialEq)]
struct GroupKey {
    cursor: Timestamp,
    /// [`Lines::version`], and how many logs were looked at.
    lines: (u64, usize),
    at_cursor: bool,
    sort: Option<(usize, bool)>,
}

pub fn ui(ui: &mut Ui, cx: &mut Cx<'_>, state: &mut State) {
    let Some(session) = cx.session else { return super::no_session(ui) };
    if state.dir != session.dir || state.lines.done().max(state.lines.shown.done) > session.index.logs.len() {
        state.dir = session.dir.to_path_buf();
        state.lines = Lines::default();
        (state.tick_for, state.grouped_for) = (None, None);
        (state.picked, state.menu) = (None, None);
    }

    controls(ui, cx, state, &session);

    let cursor = cx.transport.cursor;
    let moving = cx.transport.is_moving(session.is_live());
    let data = Data::new(&session, cx.sites);
    let filter = Filter {
        level: state.level,
        query: Query::parse(&state.search),
        group: state.group,
        sites: cx.sites.generation,
        epoch: session.index.logs_epoch,
    };
    let began = Instant::now();
    state.lines.update(&data, filter.clone(), || began.elapsed() < BUDGET);
    if state.lines.done() < session.index.logs.len() {
        ui.ctx().request_repaint();
    }
    if state.at_cursor {
        let key = (cursor, session.reader.records(), session.index.generation, filter);
        if state.tick_for.as_ref() != Some(&key) {
            state.tick = lines_at(&session, &data, &key.3, cursor);
            state.tick_for = Some(key);
            // Its groups are of these lines.
            state.grouped_for = None;
        }
    }
    if state.group {
        regroup(ui, state, &data, cursor);
    }

    let logs = session.index.logs.as_slice();
    let upto = state.lines.until(logs, cursor);
    let rows = match (state.group, state.at_cursor) {
        (true, _) => state.grouped.len(),
        (false, true) => state.tick.len(),
        (false, false) => state.lines.shown.rows.len(),
    };

    // While the view follows a moving cursor every frame scrolls it. Scrolling up is asking
    // for that to stop, and rows must not slip away under a pressed button.
    let area = ui.available_rect_before_wrap();
    let (scrolled_up, pressed) =
        ui.input(|input| (input.smooth_scroll_delta.y > 0.0, input.pointer.any_down()));
    let over = ui.rect_contains_pointer(area);
    if moving && over && scrolled_up {
        state.follow = false;
    }
    let scroll_for = (cursor, upto, state.lines.version);
    let mut scroll_to = None;
    if state.follow && scroll_for != state.scrolled_for && !(over && pressed) {
        scroll_to = match (state.group, state.at_cursor) {
            (true, _) if state.group_table.sort.is_none() => rows.checked_sub(1),
            (false, false) => upto.checked_sub(1),
            _ => None,
        };
        state.scrolled_for = scroll_for;
    }

    let picked = state.picked.filter(|picked| picked.time == cursor);
    let history = !state.group && !state.at_cursor;
    // The clicked line can have been filtered out since.
    let at_cursor = state.lines.shown.rows[..upto].iter().rev().map_while(|at| logs.get(*at as usize));
    let last = at_cursor.take_while(|log| log.time == cursor).position(|log| Some(*log) == picked);
    let cursor_row = upto.checked_sub(1 + last.unwrap_or(0));
    let marked = |row: usize, log: &LogRef| {
        if history { Some(row) == cursor_row } else { picked == Some(*log) }
    };
    let columns: &[Column] = if state.group { &GROUPS } else { &HISTORY };
    let table_state = if state.group { &mut state.group_table } else { &mut state.history_table };
    let widths = table_state.widths.clone();
    let id = ui.scope_id().with((state.group, state.at_cursor));
    let mut clicked = None;
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        let style = LineStyle {
            mono: TextStyle::Monospace.resolve(ui.style()),
            small: FontId::proportional(TextStyle::Monospace.resolve(ui.style()).size),
            mark: ui.visuals().selection.bg_fill.gamma_multiply(0.6),
            weak: ui.visuals().weak_text_color(),
            text: ui.visuals().text_color(),
            start: session.range.0,
        };
        let row_height = ui.text_style_height(&TextStyle::Monospace) + 4.0;
        table::show(ui, id, columns, table_state, rows, row_height, scroll_to, false, |row, number| {
            let (log, count) = if state.group {
                let group = &state.grouped[number];
                (group.last, Some(group.count))
            } else if state.at_cursor {
                (state.tick[number], None)
            } else {
                match logs.get(state.lines.shown.rows[number] as usize) {
                    Some(log) => (*log, None),
                    None => return,
                }
            };
            let future = history && number >= upto;
            line(row, &data, &style, &widths, &log, count, marked(number, &log), future);
            if row.response.clicked() {
                clicked = Some(log);
            }
            if row.response.secondary_clicked() {
                state.menu = row.response.interact_pointer_pos().map(|at| (log, at));
            }
        });
    });
    // The history is in time order, and only in time order.
    state.history_table.sort = None;
    if rows == 0 {
        let text = if state.at_cursor {
            "No line passes in the ticks at the cursor."
        } else if state.lines.done() < logs.len() {
            "Searching..."
        } else {
            "No line passes."
        };
        ui.painter().text(area.center(), Align2::CENTER_CENTER, text, FontId::proportional(13.0), {
            ui.visuals().weak_text_color()
        });
    }
    if let Some(log) = clicked {
        state.picked = Some(log);
        // The line is in view already, where it was clicked.
        state.scrolled_for = (log.time, state.lines.until(logs, log.time), state.lines.version);
        cx.transport.seek(log.time);
        ui.ctx().request_repaint();
    }
    menu(ui, cx, state, &session);
}

fn controls(ui: &mut Ui, cx: &mut Cx<'_>, state: &mut State, session: &Session<'_>) {
    let total = session.index.logs.len();
    let toggles = |ui: &mut Ui, state: &mut State| {
        ComboBox::from_id_salt("level")
            .width(64.0)
            .selected_text(level_name(state.level))
            .show_ui(ui, |ui| {
                for level in LEVELS {
                    let text = egui::RichText::new(level_name(level)).color(level_color(level));
                    ui.selectable_value(&mut state.level, level, text);
                }
            })
            .response
            .on_hover_text("Show lines of this level and the more severe ones");
        let follow = ui.toggle_value(&mut state.follow, "follow").on_hover_text(
            "Keep the line of the cursor in view while the cursor moves. Scrolling up while it moves \
             switches this off.",
        );
        if follow.changed() {
            state.scrolled_for = Default::default();
        }
        ui.toggle_value(&mut state.at_cursor, "at cursor")
            .on_hover_text("Only the lines of the tick that each module was in at the cursor");
        ui.toggle_value(&mut state.group, "group")
            .on_hover_text("One row per distinct line, with its count and last time up to the cursor");
    };
    let bar = |ui: &mut Ui, state: &mut State| {
        let passing = if state.at_cursor { state.tick.len() } else { state.lines.shown.rows.len() };
        search::bar(ui, &mut state.search, "Search, -word to exclude", Some((passing, total)))
            .on_hover_text("Words that must occur in the text, the source or the file of a line");
    };
    // The toggles, the shortest useful search box and its counter.
    if ui.available_width() < 500.0 {
        ui.horizontal(|ui| toggles(ui, state));
        bar(ui, state);
    } else {
        ui.horizontal(|ui| {
            toggles(ui, state);
            bar(ui, state);
        });
    }

    let done = state.lines.done();
    let hidden = state.lines.shown.hidden;
    // Being a few lines behind a live session is not worth a flickering notice.
    let searching = total - done.min(total) > 1000;
    if hidden > 0 || searching {
        ui.horizontal(|ui| {
            if hidden > 0 {
                ui.weak(format!("{hidden} lines are of hidden call sites"));
                if ui.small_button("show them").clicked() {
                    filter::set_kind(cx.sites, session.reader, filter::Kind::Log, true);
                }
                if ui.small_button("open Filter").clicked() {
                    cx.actions.push(Action::Focus(Pane::Filter));
                }
            }
            if searching {
                ui.weak(format!("searching {}%", 100 * done / total));
            }
        });
    }
}

/// Brings `state.grouped` up to date. With very many groups that takes a while; it is then
/// done less often, so that it takes a small part of the time however fast the cursor moves.
fn regroup(ui: &Ui, state: &mut State, data: &Data<'_>, cursor: Timestamp) {
    let key = GroupKey {
        cursor,
        lines: (state.lines.version, state.lines.shown.done),
        at_cursor: state.at_cursor,
        sort: state.group_table.sort,
    };
    if state.grouped_for == Some(key) {
        return;
    }
    let by_hand = state.grouped_for.is_none_or(|old| old.sort != key.sort || old.at_cursor != key.at_cursor);
    if let Some((at, took)) = state.grouped_at
        && !by_hand
        && took > Duration::from_millis(1)
        && at.elapsed() < took * 8
    {
        ui.ctx().request_repaint();
        return;
    }
    let began = Instant::now();
    state.grouped = if state.at_cursor {
        let mut groups = Groups::default();
        for (at, log) in state.tick.iter().enumerate() {
            groups.add(at as u32, log, log_text(data.reader, log).unwrap_or_default());
        }
        groups.at(&state.tick, cursor)
    } else {
        state.lines.shown.groups.at(&data.index.logs, cursor)
    };
    sort_groups(&mut state.grouped, state.group_table.sort, data);
    state.grouped_for = Some(key);
    state.grouped_at = Some((began, began.elapsed()));
}

struct LineStyle {
    mono: FontId,
    small: FontId,
    mark: Color32,
    weak: Color32,
    text: Color32,
    /// Of the session.
    start: Timestamp,
}

#[expect(clippy::too_many_arguments, reason = "a line has this many independent things")]
fn line(
    row: &mut Row<'_>,
    data: &Data<'_>,
    style: &LineStyle,
    widths: &[f32],
    log: &LogRef,
    count: Option<usize>,
    marked: bool,
    future: bool,
) {
    let response = row.response.clone();
    if marked {
        let painter = response.ctx.layer_painter(response.layer_id);
        painter.with_clip_rect(response.interact_rect).rect_filled(response.rect, 0.0, style.mark);
    }
    let dim = |color: Color32| if future { color.gamma_multiply(0.45) } else { color };
    let level = level_color(log.level);
    let text = log_text(data.reader, log).unwrap_or_default();
    let place = place(data.reader, log.site);
    let shown = one_line(text);

    let time = if marked { style.text } else { style.weak };
    row.text(&timefmt::session(log.time, style.start), style.mono.clone(), dim(time));
    if let Some(count) = count {
        row.text(&count.to_string(), style.mono.clone(), dim(style.text));
    }
    row.text(level_name(log.level), style.small.clone(), dim(level));
    row.text(data.stream(log), style.small.clone(), dim(style.text));
    row.text(&place, style.small.clone(), dim(style.weak));
    row.text(&shown, style.mono.clone(), dim(level));

    // The full text of what the pointer is on, when the cell does not show all of it.
    let Some(pointer) = response.hover_pos() else { return };
    let mut left = response.rect.left();
    let mut column = 0;
    while column + 1 < widths.len() && pointer.x >= left + widths[column] {
        left += widths[column];
        column += 1;
    }
    let last = column + 1 >= widths.len();
    let (full, font, cut) = match widths.len() - column.min(widths.len()) {
        0 | 1 => (text, &style.mono, shown.as_ref() != text),
        2 => (place.as_str(), &style.small, false),
        _ => return,
    };
    let room = if last { response.rect.right() - left } else { widths[column] };
    let fits = |full: &str| {
        let galley =
            response.ctx.fonts_mut(|fonts| fonts.layout_no_wrap(full.to_string(), font.clone(), style.text));
        galley.size().x <= room - 8.0
    };
    if cut || !fits(full) {
        response.on_hover_ui_at_pointer(|ui| {
            ui.set_max_width(600.0);
            ui.label(egui::RichText::new(full).font(font.clone()));
        });
    }
}

/// The text as one line of a length worth laying out.
fn one_line(text: &str) -> Cow<'_, str> {
    let cut = &text[..text.floor_char_boundary(CELL_BYTES)];
    if cut.contains(['\n', '\r']) { Cow::Owned(cut.replace(['\n', '\r'], " ")) } else { Cow::Borrowed(cut) }
}

fn menu(ui: &Ui, cx: &mut Cx<'_>, state: &mut State, session: &Session<'_>) {
    let Some((log, at)) = state.menu else { return };
    let mut open = true;
    let popup =
        Popup::new(ui.scope_id().with("menu"), ui.ctx().clone(), PopupAnchor::Position(at), ui.layer_id());
    let site = session.reader.sites().get(log.site);
    let popup = popup
        .kind(PopupKind::Menu)
        .layout(egui::Layout::top_down_justified(egui::Align::Min))
        .style(egui::containers::menu::menu_style)
        .gap(0.0)
        .open_bool(&mut open);
    popup.show(|ui| {
        ui.set_min_size(vec2(170.0, 0.0));
        let text = log_text(session.reader, &log).unwrap_or_default();
        if ui.button("Copy the line").clicked() {
            let data = Data::new(session, cx.sites);
            ui.copy_text(format!(
                "{} {} {} {} {text}",
                timefmt::session(log.time, session.range.0),
                level_name(log.level),
                data.stream(&log),
                place(session.reader, log.site),
            ));
        }
        if ui.button("Copy the text").clicked() {
            ui.copy_text(text.to_string());
        }
        ui.separator();
        if ui.button("Hide this call site").clicked() {
            cx.sites.set_visible(log.site, false);
        }
        if ui.button("Show only this call site").clicked() {
            let all = session.reader.sites().iter().map(|(id, site)| (id, site.kind));
            filter::solo(cx.sites, &[(log.site, SiteKind::Log(log.level))], all);
        }
        if ui.add_enabled(site.is_some(), egui::Button::new("Find in Filter")).clicked() {
            cx.actions.push(Action::RevealSite(log.site));
        }
    });
    if !open {
        state.menu = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::demo;
    use crate::index::Ingest;
    use record::reader::State as SessionState;

    const START: Timestamp = Timestamp::from_nanos(1_000_000_000_000);

    struct Demo {
        reader: Reader,
        index: Index,
        ingest: Ingest,
        dir: PathBuf,
    }

    impl Demo {
        /// A demo session of `seconds` seconds, opened but not indexed yet.
        fn new(name: &str, seconds: f64) -> Self {
            let dir = std::env::temp_dir().join(format!("tyr-gui-logs-{}-{name}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            demo::write(&dir, START, seconds).unwrap();
            let reader = Reader::open(&dir).unwrap();
            Self { reader, index: Index::default(), ingest: Ingest::default(), dir }
        }

        fn grow(&mut self, records: u64) {
            self.index.apply(self.ingest.run(&self.reader, records, true));
        }

        fn whole(name: &str, seconds: f64) -> Self {
            let mut demo = Self::new(name, seconds);
            while !demo.index.complete {
                demo.grow(4096);
            }
            demo
        }

        fn session(&self) -> Session<'_> {
            Session {
                reader: &self.reader,
                index: &self.index,
                name: "demo",
                dir: &self.dir,
                state: SessionState::Closed,
                range: self.reader.time_range(),
            }
        }
    }

    impl Drop for Demo {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn filter(level: Level, search: &str, sites: &SiteFilter, index: &Index) -> Filter {
        let query = Query::parse(search);
        Filter { level, query, group: true, sites: sites.generation, epoch: index.logs_epoch }
    }

    /// The filter written the plain way.
    fn expected(
        demo: &Demo,
        sites: &SiteFilter,
        level: Level,
        passes: impl Fn(&str, &str) -> bool,
    ) -> Vec<u32> {
        let index = &demo.index;
        let stream = |log: &LogRef| {
            let stream = &index.streams[log.stream as usize];
            stream_name(stream.module, stream.team)
        };
        let numbered = index.logs.iter().enumerate();
        let passing = numbered.filter(|(_, log)| {
            let text = log_text(&demo.reader, log).unwrap();
            log.level <= level && sites.is_visible(log.site) && passes(text, &stream(log))
        });
        passing.map(|(at, _)| at as u32).collect()
    }

    #[test]
    fn filtering_as_the_session_grows_gives_the_same_as_filtering_all_of_it() {
        let mut demo = Demo::new("grow", 6.0);
        let sites = SiteFilter::default();
        let mut lines = Lines::default();
        while !demo.index.complete {
            demo.grow(97);
            let data = Data::new(&demo.session(), &sites);
            let mut chunks = 3;
            lines.update(&data, filter(Level::Debug, "ROBOT -blue -goalie", &sites, &demo.index), || {
                chunks -= 1;
                chunks > 0
            });
        }
        let data = Data::new(&demo.session(), &sites);
        lines.update(&data, filter(Level::Debug, "robot -blue -goalie", &sites, &demo.index), || true);
        let passes = |text: &str, stream: &str| {
            text.contains("robot") && !text.contains("goalie") && !stream.contains("blue")
        };
        let expected = expected(&demo, &sites, Level::Debug, passes);
        assert!(expected.len() > 1000);
        assert_eq!(lines.shown.rows, expected);
        assert_eq!(lines.version, 1, "growing never starts over");
        assert_eq!(lines.shown.groups.lines.iter().map(Vec::len).sum::<usize>(), expected.len());
    }

    #[test]
    fn a_new_filter_replaces_the_lines_once_it_is_through() {
        let demo = Demo::whole("change", 6.0);
        let mut sites = SiteFilter::default();
        let mut lines = Lines::default();
        lines.update(
            &Data::new(&demo.session(), &sites),
            filter(Level::Info, "", &sites, &demo.index),
            || true,
        );
        let before = lines.shown.rows.clone();
        assert_eq!(before, expected(&demo, &sites, Level::Info, |_, _| true));

        let noisy = demo.index.logs.iter().find(|log| log.level == Level::Debug).unwrap().site;
        let other = filter(Level::Debug, "", &sites, &demo.index);
        let mut chunks = 2;
        lines.update(&Data::new(&demo.session(), &sites), other.clone(), || {
            chunks -= 1;
            chunks > 0
        });
        assert_eq!(lines.shown.rows, before, "the old lines stay while the new ones are looked for");
        assert_eq!(lines.done(), CHUNK);
        lines.update(&Data::new(&demo.session(), &sites), other, || true);
        assert_eq!(lines.shown.rows.len(), demo.index.logs.len());

        sites.set_visible(noisy, false);
        let hiding = filter(Level::Debug, "", &sites, &demo.index);
        lines.update(&Data::new(&demo.session(), &sites), hiding, || true);
        assert_eq!(lines.shown.rows, expected(&demo, &sites, Level::Debug, |_, _| true));
        assert_eq!(lines.shown.rows.len() + lines.shown.hidden, demo.index.logs.len());
    }

    #[test]
    fn the_cursor_row_is_the_last_line_at_or_before_it() {
        let demo = Demo::whole("cursor", 6.0);
        let sites = SiteFilter::default();
        let mut lines = Lines::default();
        let warnings = filter(Level::Warn, "", &sites, &demo.index);
        lines.update(&Data::new(&demo.session(), &sites), warnings, || true);
        let logs = &demo.index.logs;
        let times: Vec<Timestamp> = lines.shown.rows.iter().map(|at| logs[*at as usize].time).collect();
        assert!(times.len() > 3);
        assert_eq!(lines.until(logs, times[0] - base::Duration::from_nanos(1)), 0, "none yet");
        for time in &times {
            assert_eq!(lines.until(logs, *time), times.iter().filter(|other| *other <= time).count());
        }
        assert_eq!(lines.until(logs, Timestamp::MAX), times.len());
    }

    #[test]
    fn groups_count_up_to_the_cursor_wherever_it_comes_from() {
        let demo = Demo::whole("groups", 7.0);
        let sites = SiteFilter::default();
        let mut lines = Lines::default();
        let all = filter(Level::Debug, "", &sites, &demo.index);
        lines.update(&Data::new(&demo.session(), &sites), all, || true);
        let logs = &demo.index.logs;
        // There and back again.
        for tenth in [0, 3, 20, 55, 70, 31, 5, 0] {
            let cursor = START + base::Duration::from_millis(100 * tenth);
            let mut expected: HashMap<(u16, u32, &str), GroupRow> = HashMap::new();
            for log in logs.iter().filter(|log| log.time <= cursor) {
                let key = (log.stream, log.site, log_text(&demo.reader, log).unwrap());
                let row = expected.entry(key).or_insert(GroupRow { count: 0, last: *log });
                (row.count, row.last) = (row.count + 1, *log);
            }
            let rows = lines.shown.groups.at(logs, cursor);
            assert_eq!(rows.len(), expected.len());
            assert!(rows.is_sorted_by_key(|row| (row.last.time, row.last.record, row.last.offset)));
            for row in rows {
                let key = (row.last.stream, row.last.site, log_text(&demo.reader, &row.last).unwrap());
                assert_eq!(expected[&key], row);
            }
        }
    }

    #[test]
    fn groups_sort_by_count_and_level() {
        let demo = Demo::whole("sort", 7.0);
        let sites = SiteFilter::default();
        let data = Data::new(&demo.session(), &sites);
        let mut lines = Lines::default();
        lines.update(&data, filter(Level::Debug, "", &sites, &demo.index), || true);
        let mut rows = lines.shown.groups.at(&demo.index.logs, Timestamp::MAX);
        sort_groups(&mut rows, Some((1, true)), &data);
        assert!(rows.is_sorted_by_key(|row| std::cmp::Reverse(row.count)));
        sort_groups(&mut rows, Some((2, true)), &data);
        assert!(rows.is_sorted_by_key(|row| row.last.level), "the most severe first");
        sort_groups(&mut rows, Some((40, false)), &data);
    }

    #[test]
    fn at_the_cursor_are_the_lines_of_the_tick_each_stream_was_in() {
        let demo = Demo::whole("tick", 15.0);
        let sites = SiteFilter::default();
        let session = demo.session();
        let data = Data::new(&session, &sites);
        let all = filter(Level::Debug, "", &sites, &demo.index);
        let mut found = 0;
        // The referee is silent from 12 s on, and has no tick at the cursor 2 s later.
        for (ms, referee) in [(3, true), (2005, true), (5000, true), (11_999, true), (14_500, false)] {
            let cursor = START + base::Duration::from_millis(ms);
            let mut expected = Vec::new();
            for (at, stream) in demo.index.streams.iter().enumerate() {
                let last = stream.starts.iter().rfind(|start| **start <= cursor).unwrap();
                let of_tick = |log: &&LogRef| usize::from(log.stream) == at && log.time == *last;
                if stream.module != 2 || referee {
                    expected.extend(demo.index.logs.iter().filter(of_tick).copied());
                }
            }
            expected.sort_by_key(|log| (log.time, log.record, log.offset));
            assert_eq!(lines_at(&session, &data, &all, cursor), expected);
            found += expected.len();
        }
        assert!(found >= 24, "six robots log in nearly every tick: {found}");
    }

    #[test]
    fn a_line_of_the_table_is_one_line() {
        assert_eq!(one_line("a\nb"), "a b");
        assert_eq!(one_line(&"\u{e9}".repeat(CELL_BYTES)).len(), CELL_BYTES);
        assert!(one_line(&format!("x{}", "\u{e9}".repeat(CELL_BYTES))).len() < CELL_BYTES);
    }

    #[test]
    fn the_settings_survive_a_restart() {
        let default = load(&Table::new());
        assert!(default.level == Level::Info && default.follow && !default.at_cursor && !default.group);
        let state = State {
            level: Level::Trace,
            search: "goalie -box".into(),
            follow: false,
            group: true,
            group_table: TableState { widths: vec![50.0; 6], sort: Some((1, true)) },
            ..State::default()
        };
        let mut table = Table::new();
        save(&state, &mut table);
        // Within a document, as the app keeps it: a table that stands alone loses its tables.
        let mut doc = toml_edit::DocumentMut::new();
        doc["logs"] = Item::Table(table);
        let doc: toml_edit::DocumentMut = doc.to_string().parse().unwrap();
        let loaded = load(&settings::table(&doc, "logs"));
        assert_eq!((loaded.level, loaded.search.as_str()), (Level::Trace, "goalie -box"));
        assert_eq!((loaded.follow, loaded.at_cursor, loaded.group), (false, false, true));
        assert_eq!(loaded.group_table, state.group_table);
    }
}
