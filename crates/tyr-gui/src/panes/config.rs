//! The configuration the session recorded, as it was at the cursor.
//!
//! Read-only: the pane shows what the recording says and has no way to reach the stack. An
//! editor for a kind of value goes into [`value_cell`].

use std::collections::BTreeSet;

use config::{Entry, Kind, Restart};
use egui::{Color32, FontId, TextStyle, Ui};
use toml_edit::{Array, Item, Table, Value, value};

use super::{Cx, Session};
use crate::cfg::{Change, Recorded, ValueChange};
use crate::widgets::search::{self, Query};
use crate::widgets::table::{self, Column, Row as TableRow, Spec, TableState};
use crate::widgets::tree_cell;
use crate::{settings, timefmt};

#[derive(Default)]
pub struct State {
    search: String,
    only_modified: bool,
    only_changed: bool,
    /// The list of changes is shown instead of the tree.
    show_changes: bool,
    /// Paths of the groups that are closed; every other one is open.
    closed: BTreeSet<String>,
    values_table: TableState,
    changes_table: TableState,

    recorded: Recorded,
    /// The rows below are out of date, whatever the generation says.
    stale: bool,
    /// [`Recorded::generation`] of the rows below.
    generation: u64,
    rows: Vec<Row>,
    /// Entries that pass the filters.
    passing: usize,
    modified: usize,
    changed: usize,
    /// Positions in [`Recorded::changes`], in the order shown.
    changes: Vec<usize>,
}

const VALUE_COLUMNS: [Column; 3] = [
    Column { title: "Name", width: 180.0 },
    Column { title: "Value", width: 150.0 },
    Column { title: "Notes", width: 200.0 },
];
const CHANGE_COLUMNS: [Column; 5] = [
    Column { title: "Time", width: 80.0 },
    Column { title: "Name", width: 210.0 },
    Column { title: "Old", width: 110.0 },
    Column { title: "New", width: 110.0 },
    Column { title: "From", width: 60.0 },
];

/// Differs from the default.
const MODIFIED: Color32 = Color32::from_rgb(0x60, 0xa5, 0xfa);
/// Changed while the session was recorded.
const CHANGED: Color32 = Color32::from_rgb(0x4a, 0xde, 0x80);
/// Changed, and not in effect.
const PENDING: Color32 = Color32::from_rgb(0xf5, 0x9e, 0x0b);

pub fn ui(ui: &mut Ui, cx: &mut Cx<'_>, state: &mut State) {
    let Some(session) = cx.session else { return super::no_session(ui) };
    if state.recorded.update(session.reader, session.serial, cx.transport.cursor) {
        ui.ctx().request_repaint();
    }
    if state.recorded.entries.is_empty() && state.recorded.changes.is_empty() {
        let problems: Vec<_> = state.recorded.problems().collect();
        if problems.is_empty() {
            ui.weak("This session has no configuration recorded.");
        } else {
            ui.colored_label(ui.visuals().error_fg_color, problems.join("\n"));
        }
        return;
    }

    heading(ui, cx, &session, state);
    controls(ui, state);
    let recorded = &state.recorded;
    if state.stale || state.generation != recorded.generation {
        rebuild(state);
    }
    if state.show_changes {
        changes_table(ui, cx, &session, state);
    } else {
        values_table(ui, &session, state);
    }
}

fn heading(ui: &mut Ui, cx: &Cx<'_>, session: &Session<'_>, state: &State) {
    let time = timefmt::session(cx.transport.cursor, session.range.0);
    ui.horizontal_wrapped(|ui| {
        ui.weak(match state.recorded.version {
            Some(version) => format!("Recorded configuration at {time}, version {version}. Read-only."),
            None => format!("No configuration recorded yet at {time}."),
        });
        let problems: Vec<_> = state.recorded.problems().collect();
        if !problems.is_empty() {
            let text = count(problems.len(), "problem");
            // A damaged record can yield thousands.
            let shown = problems[..problems.len().min(20)].join("\n");
            ui.colored_label(ui.visuals().error_fg_color, text).on_hover_text(shown);
        }
    });
}

fn controls(ui: &mut Ui, state: &mut State) {
    let mut stale = false;
    ui.horizontal_wrapped(|ui| {
        ui.selectable_value(&mut state.show_changes, false, "Values");
        let changes = format!("Changes ({})", state.recorded.changes.len());
        ui.selectable_value(&mut state.show_changes, true, changes);
        if state.show_changes {
            return;
        }
        ui.separator();
        let modified = format!("modified ({})", state.modified);
        stale |= ui
            .checkbox(&mut state.only_modified, modified)
            .on_hover_text("Only values that differ from their default at the cursor")
            .changed();
        let changed = format!("changed ({})", state.changed);
        stale |= ui
            .checkbox(&mut state.only_changed, changed)
            .on_hover_text("Only values that were changed while this session was recorded")
            .changed();
        ui.separator();
        if ui.small_button("Open all").clicked() {
            state.closed.clear();
            stale = true;
        }
        if ui.small_button("Close all").clicked() {
            for entry in &state.recorded.entries {
                let groups = entry.path.match_indices('.').map(|(end, _)| entry.path[..end].to_string());
                state.closed.extend(groups);
            }
            stale = true;
        }
    });
    let shown = if state.show_changes {
        (state.changes.len(), state.recorded.changes.len())
    } else {
        (state.passing, state.recorded.entries.len())
    };
    let hint = "Search names, descriptions, values";
    stale |= search::bar(ui, &mut state.search, hint, Some(shown)).changed();
    state.stale |= stale;
}

fn rebuild(state: &mut State) {
    let recorded = &state.recorded;
    let query = Query::parse(&state.search);
    let all = 0..recorded.entries.len();
    state.modified = all.clone().filter(|index| recorded.is_modified(*index)).count();
    state.changed = recorded.history.iter().filter(|history| !history.is_empty()).count();
    let passing: Vec<usize> = all
        .filter(|&index| {
            (!state.only_modified || recorded.is_modified(index))
                && (!state.only_changed || !recorded.history[index].is_empty())
                && entry_matches(recorded, index, &query)
        })
        .collect();
    state.passing = passing.len();
    let closed = if query.is_empty() { Some(&state.closed) } else { None };
    state.rows = tree_rows(recorded, &passing, closed);
    state.changes = change_rows(recorded, &query, state.changes_table.sort);
    state.generation = recorded.generation;
    state.stale = false;
}

fn entry_matches(recorded: &Recorded, index: usize, query: &Query) -> bool {
    let entry = &recorded.entries[index];
    let raw = recorded.values[index].as_deref().unwrap_or("");
    let shown = display(entry, raw);
    let mut texts = vec![entry.path.as_str(), &entry.doc, raw, &shown];
    texts.extend(entry.groups.iter().map(String::as_str));
    query.matches(&texts)
}

/// A line of the tree.
#[derive(Debug, PartialEq)]
enum Row {
    Group {
        path: String,
        doc: String,
        depth: usize,
        open: bool,
        /// Of the passing entries in it: how many, and how many differ from their default.
        values: usize,
        modified: usize,
    },
    Entry {
        index: usize,
        depth: usize,
    },
}

#[derive(Default)]
struct Group {
    path: String,
    doc: String,
    groups: Vec<Group>,
    values: Vec<usize>,
}

fn last_step(path: &str) -> &str {
    path.rsplit('.').next().unwrap_or(path)
}

/// The tree of the `passing` entries. In a group its own values come first and the groups in
/// it after them, both in declaration order. `closed` are the groups whose content is left
/// out; `None` opens all.
fn tree_rows(recorded: &Recorded, passing: &[usize], closed: Option<&BTreeSet<String>>) -> Vec<Row> {
    let mut root = Group::default();
    for &index in passing {
        let entry = &recorded.entries[index];
        let mut group = &mut root;
        for (step, (end, _)) in entry.path.match_indices('.').enumerate() {
            let path = &entry.path[..end];
            let position = group.groups.iter().position(|inner| inner.path == path).unwrap_or_else(|| {
                let doc = entry.groups.get(step).cloned().unwrap_or_default();
                group.groups.push(Group { path: path.to_string(), doc, ..Group::default() });
                group.groups.len() - 1
            });
            group = &mut group.groups[position];
        }
        group.values.push(index);
    }

    /// Returns how many values the group has in it, and how many of them are modified.
    fn emit(
        recorded: &Recorded,
        group: &Group,
        depth: usize,
        closed: Option<&BTreeSet<String>>,
        out: &mut Vec<Row>,
    ) -> (usize, usize) {
        out.extend(group.values.iter().map(|&index| Row::Entry { index, depth }));
        let modified = group.values.iter().filter(|index| recorded.is_modified(**index)).count();
        let mut counts = (group.values.len(), modified);
        for inner in &group.groups {
            let open = closed.is_none_or(|closed| !closed.contains(&inner.path));
            let at = out.len();
            let (path, doc) = (inner.path.clone(), inner.doc.clone());
            out.push(Row::Group { path, doc, depth, open, values: 0, modified: 0 });
            let inside = emit(recorded, inner, depth + 1, closed, out);
            if !open {
                out.truncate(at + 1);
            }
            if let Row::Group { values, modified, .. } = &mut out[at] {
                (*values, *modified) = inside;
            }
            counts = (counts.0 + inside.0, counts.1 + inside.1);
        }
        counts
    }
    let mut rows = Vec::new();
    emit(recorded, &root, 0, closed, &mut rows);
    rows
}

/// The changes that pass, sorted by a column of the table or, without one, by time.
fn change_rows(recorded: &Recorded, query: &Query, sort: Option<(usize, bool)>) -> Vec<usize> {
    let changes = &recorded.changes;
    let passes = |change: &Change| {
        let ValueChange { path, old, new, source } = &change.value;
        let doc = recorded.find(path).map_or("", |entry| &entry.doc);
        query.matches(&[path, old, new, source, doc])
    };
    let mut rows: Vec<usize> = (0..changes.len()).filter(|index| passes(&changes[*index])).collect();
    if let Some((column, descending)) = sort {
        let text = |index: usize| {
            let change = &changes[index].value;
            match column {
                1 => &change.path,
                2 => &change.old,
                3 => &change.new,
                _ => &change.source,
            }
        };
        if column != 0 {
            rows.sort_by(|a, b| text(*a).cmp(text(*b)));
        }
        if descending {
            rows.reverse();
        }
    }
    rows
}

fn row_height(ui: &Ui) -> f32 {
    ui.text_style_height(&TextStyle::Body) + 2.0
}

fn values_table(ui: &mut Ui, session: &Session<'_>, state: &mut State) {
    let State { rows, recorded, closed, values_table, .. } = state;
    if rows.is_empty() {
        ui.weak("No value passes the search and the filters.");
        return;
    }
    let searching = !state.search.trim().is_empty();
    let mut toggled = None;
    let height = row_height(ui);
    let id = ui.scope_id().with("values");
    // The order is the tree's.
    let spec = Spec {
        id,
        columns: &VALUE_COLUMNS,
        rows: rows.len(),
        row_height: height,
        sortable: false,
        scroll_to: None,
    };
    table::show(ui, spec, values_table, |row, at| {
        let font = TextStyle::Body.resolve(row.response.ctx.global_style().as_ref());
        match &rows[at] {
            Row::Group { path, doc, depth, open, values, modified } => {
                row.cell(|ui| {
                    let color = ui.visuals().strong_text_color();
                    tree_cell(ui, *depth, Some(*open), last_step(path), &font, color);
                });
                row.cell(|_| {});
                row.cell(|ui| {
                    if !open {
                        let mut notes = Notes::new(ui, &font);
                        notes.add(&count(*values, "value"), ui.visuals().weak_text_color());
                        if *modified > 0 {
                            notes.add(&format!("{modified} modified"), MODIFIED);
                        }
                    }
                });
                if !searching && row.response.clicked() {
                    toggled = Some(path.clone());
                }
                row.response.clone().on_hover_ui_at_pointer(|ui| {
                    ui.strong(path);
                    if !doc.is_empty() {
                        ui.label(doc);
                    }
                    ui.weak(count(*values, "value"));
                });
                row.response.context_menu(|ui| copy_button(ui, "Copy path", path));
            }
            Row::Entry { index, depth } => entry_row(row, session, recorded, *index, *depth, &font),
        }
    });
    if let Some(path) = toggled {
        if !closed.remove(&path) {
            closed.insert(path);
        }
        state.stale = true;
        ui.ctx().request_repaint();
    }
}

fn entry_row(
    row: &mut TableRow<'_>,
    session: &Session<'_>,
    recorded: &Recorded,
    index: usize,
    depth: usize,
    font: &FontId,
) {
    let entry = &recorded.entries[index];
    let raw = recorded.values[index].as_deref();
    let modified = recorded.is_modified(index);
    row.cell(|ui| {
        let color = ui.visuals().text_color();
        tree_cell(ui, depth, None, last_step(&entry.path), font, color);
    });
    row.cell(|ui| value_cell(ui, entry, raw, modified, font));
    row.cell(|ui| {
        let weak = ui.visuals().weak_text_color();
        let mut notes = Notes::new(ui, font);
        if recorded.is_pending(index) {
            notes.add(&format!("needs a {} restart", restart_name(entry.restart)), PENDING);
        }
        if let Some(text) = changed_note(recorded, index, session) {
            notes.add(&text, CHANGED);
        }
        if modified {
            notes.add(&format!("default {}", display(entry, &entry.default)), MODIFIED);
        }
        if entry.user {
            notes.add("per machine", weak);
        }
        if entry.restart != Restart::Live && !recorded.is_pending(index) {
            notes.add(&format!("restart: {}", restart_name(entry.restart)), weak);
        }
    });
    row.response.clone().on_hover_ui_at_pointer(|ui| entry_tooltip(ui, session, recorded, index));
    row.response.context_menu(|ui| {
        if let Some(raw) = raw {
            copy_button(ui, "Copy value", raw);
        }
        copy_button(ui, "Copy path", &entry.path);
        copy_button(
            ui,
            "Copy as a line of a config file",
            &format!("{} = {}", entry.path, raw.unwrap_or("")),
        );
    });
}

/// The value of an entry. This is where an editor for a kind goes; for now every kind is text.
fn value_cell(ui: &mut Ui, entry: &Entry, raw: Option<&str>, modified: bool, font: &FontId) {
    let color = if modified { MODIFIED } else { ui.visuals().text_color() };
    let Some(raw) = raw else {
        return paint(ui, "not recorded", font, ui.visuals().weak_text_color());
    };
    match &entry.kind {
        Kind::Bool
        | Kind::Int { .. }
        | Kind::Float
        | Kind::Duration
        | Kind::Angle
        | Kind::Vec2
        | Kind::Address
        | Kind::Text { .. }
        | Kind::Enum(_)
        | Kind::Array { .. }
        | Kind::List { .. }
        | Kind::PerRobot(_)
        | Kind::Optional(_)
        | Kind::Struct(_) => paint(ui, &display(entry, raw), font, color),
    }
}

fn paint(ui: &Ui, text: &str, font: &FontId, color: Color32) {
    let at = ui.max_rect().left_center();
    ui.painter().text(at, egui::Align2::LEFT_CENTER, text, font.clone(), color);
}

/// Short texts in several colours, one after the other in a cell.
struct Notes<'a> {
    ui: &'a Ui,
    font: &'a FontId,
    x: f32,
}

impl<'a> Notes<'a> {
    fn new(ui: &'a Ui, font: &'a FontId) -> Self {
        Self { ui, font, x: ui.max_rect().left() }
    }

    fn add(&mut self, text: &str, color: Color32) {
        let at = egui::pos2(self.x, self.ui.max_rect().center().y);
        let painter = self.ui.painter();
        let drawn = painter.text(at, egui::Align2::LEFT_CENTER, text, self.font.clone(), color);
        self.x = drawn.right() + 12.0;
    }
}

/// When the entry was last changed before the cursor, or that it will be.
fn changed_note(recorded: &Recorded, index: usize, session: &Session<'_>) -> Option<String> {
    let history = &recorded.history[index];
    let passed = history.iter().rfind(|change| recorded.is_applied(**change));
    let time = |change: usize| timefmt::session(recorded.changes[change].time, session.range.0);
    match passed {
        Some(change) => Some(format!("changed at {}", time(*change))),
        None => history.first().map(|change| format!("will change at {}", time(*change))),
    }
}

fn entry_tooltip(ui: &mut Ui, session: &Session<'_>, recorded: &Recorded, index: usize) {
    let entry = &recorded.entries[index];
    ui.set_max_width(460.0);
    ui.strong(&entry.path);
    ui.label(&entry.doc);
    egui::Grid::new("entry").num_columns(2).show(ui, |ui| {
        let mut line = |name: &str, text: &str| {
            ui.weak(name);
            ui.label(text);
            ui.end_row();
        };
        if let Some(raw) = &recorded.values[index] {
            line("Value", &display(entry, raw));
        }
        if let Some(running) = recorded.initial[index].as_ref().filter(|_| recorded.is_pending(index)) {
            line("In effect", &format!("{}, until a restart", display(entry, running)));
        }
        line("Default", &display(entry, &entry.default));
        line("Type", &kind_in_words(&entry.kind));
        if let Some((min, max)) = &entry.range {
            line("Range", &format!("{} to {}", scalar(entry, min), scalar(entry, max)));
        }
        if let Some(step) = &entry.step {
            line("Step", &scalar(entry, step));
        }
        line("Saved in", if entry.user { "the per-machine file" } else { "the project file" });
        line(
            "A change",
            match entry.restart {
                Restart::Live => "takes effect at once",
                Restart::Module => "takes effect when the module restarts",
                Restart::Process => "takes effect when the stack restarts",
            },
        );
    });
    let history = &recorded.history[index];
    // The last few: a value dragged in an editor changes many times a second.
    const SHOWN: usize = 8;
    if history.len() > SHOWN {
        ui.weak(format!("{} changes in this session, the last {SHOWN}:", history.len()));
    } else if !history.is_empty() {
        ui.weak(format!("{} in this session:", count(history.len(), "change")));
    }
    for &position in &history[history.len().saturating_sub(SHOWN)..] {
        let change = &recorded.changes[position];
        let time = timefmt::session(change.time, session.range.0);
        let (old, new) = (display(entry, &change.value.old), display(entry, &change.value.new));
        ui.label(format!("{time}  {old} to {new}"));
    }
}

fn changes_table(ui: &mut Ui, cx: &mut Cx<'_>, session: &Session<'_>, state: &mut State) {
    let State { changes, recorded, changes_table, .. } = state;
    if recorded.changes.is_empty() {
        ui.weak("Nothing was changed while this session was recorded.");
        return;
    }
    let height = row_height(ui);
    let id = ui.scope_id().with("changes");
    let mut seek = None;
    let spec = Spec {
        id,
        columns: &CHANGE_COLUMNS,
        rows: changes.len(),
        row_height: height,
        sortable: true,
        scroll_to: None,
    };
    let shown = table::show(ui, spec, changes_table, |row, at| {
        let position = changes[at];
        let Change { time, version, value, .. } = &recorded.changes[position];
        let entry = recorded.find(&value.path);
        let ctx = row.response.ctx.clone();
        let style = ctx.global_style();
        let font = TextStyle::Body.resolve(&style);
        let (color, new_color) = if recorded.is_applied(position) {
            (style.visuals.text_color(), CHANGED)
        } else {
            (style.visuals.weak_text_color(), style.visuals.weak_text_color())
        };
        let show = |raw: &str| entry.map_or_else(|| raw.to_string(), |entry| display(entry, raw));
        row.text(&timefmt::session(*time, session.range.0), font.clone(), color);
        row.text(&value.path, font.clone(), color);
        row.text(&show(&value.old), font.clone(), color);
        row.text(&show(&value.new), font.clone(), new_color);
        row.text(&value.source, font, color);
        if row.response.clicked() {
            seek = Some(*time);
        }
        row.response.clone().on_hover_ui_at_pointer(|ui| {
            ui.strong(&value.path);
            if let Some(entry) = entry {
                ui.label(&entry.doc);
            }
            ui.label(format!("{} to {}", show(&value.old), show(&value.new)));
            ui.weak(format!("Led to version {version}. Click to go there."));
        });
        row.response.context_menu(|ui| {
            copy_button(ui, "Copy new value", &value.new);
            copy_button(ui, "Copy old value", &value.old);
            copy_button(ui, "Copy path", &value.path);
        });
    });
    state.stale |= shown.sort_changed;
    if let Some(time) = seek {
        cx.transport.seek(time);
        ui.ctx().request_repaint();
    }
}

fn copy_button(ui: &mut Ui, label: &str, text: &str) {
    if ui.button(label).clicked() {
        ui.ctx().copy_text(text.to_string());
        ui.close();
    }
}

/// `1 value`, `3 values`.
fn count(n: usize, what: &str) -> String {
    if n == 1 { format!("1 {what}") } else { format!("{n} {what}s") }
}

fn restart_name(restart: Restart) -> &'static str {
    match restart {
        Restart::Live => "live",
        Restart::Module => "module",
        Restart::Process => "process",
    }
}

/// A value of `entry` for a person: with its unit, and without the quotes and brackets that
/// only TOML needs.
fn display(entry: &Entry, raw: &str) -> String {
    raw.parse::<Value>().map_or_else(|_| raw.to_string(), |value| format(&entry.kind, &entry.unit, &value))
}

/// An end of the range or the step of an entry, which are single numbers also where the value
/// is a list of them.
fn scalar(entry: &Entry, raw: &str) -> String {
    fn innermost(kind: &Kind) -> &Kind {
        match kind {
            Kind::Array { item, .. } | Kind::List { item, .. } => innermost(item),
            Kind::PerRobot(item) | Kind::Optional(item) => innermost(item),
            Kind::Vec2 => &Kind::Float,
            other => other,
        }
    }
    raw.parse::<Value>()
        .map_or_else(|_| raw.to_string(), |value| format(innermost(&entry.kind), &entry.unit, &value))
}

fn format(kind: &Kind, unit: &str, value: &Value) -> String {
    let raw = || value.clone().decorated("", "").to_string();
    let with_unit = |text: String, unit: &str| {
        if unit.is_empty() { text } else { format!("{text} {unit}") }
    };
    let list = |item: &Kind, items: &Array| {
        if items.is_empty() {
            return "empty".to_string();
        }
        let items: Vec<_> = items.iter().map(|value| format(item, "", value)).collect();
        with_unit(items.join(", "), unit)
    };
    match (kind, value) {
        // Any optional without a value, before its own kind is looked at.
        (Kind::Optional(_), Value::String(text)) if text.value() == "none" => "none".into(),
        (Kind::Optional(item), _) => format(item, unit, value),
        (Kind::Int { .. } | Kind::Float, Value::Integer(_) | Value::Float(_)) => {
            with_unit(plain_number(value), unit)
        }
        (Kind::Angle, Value::Integer(_) | Value::Float(_)) => {
            with_unit(plain_number(value), if unit.is_empty() { "deg" } else { unit })
        }
        (Kind::Vec2, Value::Array(xy)) => {
            let xy: Vec<_> = xy.iter().map(plain_number).collect();
            with_unit(format!("({})", xy.join(", ")), unit)
        }
        (Kind::Duration | Kind::Address | Kind::Enum(_), Value::String(text)) => text.value().clone(),
        (Kind::Array { item, .. } | Kind::List { item, .. }, Value::Array(items)) => list(item, items),
        (Kind::PerRobot(_), Value::InlineTable(robots)) if robots.is_empty() => "no robot".into(),
        (Kind::PerRobot(item), Value::InlineTable(robots)) => {
            let robots: Vec<_> = robots
                .iter()
                .map(|(id, value)| format!("robot {id}: {}", format(item, unit, value)))
                .collect();
            robots.join(", ")
        }
        (Kind::Struct(entries), Value::InlineTable(_)) => {
            let fields = entries.iter().filter_map(|entry| {
                let start = value.as_inline_table()?.get(entry.path.split('.').next()?)?;
                let inner = entry.path.split('.').skip(1);
                let value =
                    inner.into_iter().try_fold(start, |value, step| value.as_inline_table()?.get(step))?;
                Some(format!("{} {}", entry.path, format(&entry.kind, &entry.unit, value)))
            });
            format!("({})", fields.collect::<Vec<_>>().join(", "))
        }
        // Bools, texts, which keep their quotes so that a space can be seen, and a value
        // that is not of its kind.
        _ => raw(),
    }
}

/// `600` for `600.0`.
fn plain_number(value: &Value) -> String {
    match value {
        Value::Float(number) => number.value().to_string(),
        other => other.clone().decorated("", "").to_string(),
    }
}

fn kind_in_words(kind: &Kind) -> String {
    match kind {
        Kind::Bool => "true or false".into(),
        Kind::Int { .. } => "whole number".into(),
        Kind::Float => "number".into(),
        Kind::Duration => "duration".into(),
        Kind::Angle => "angle in degrees".into(),
        Kind::Vec2 => "point (x, y)".into(),
        Kind::Address => "address and port".into(),
        Kind::Text { max: None } => "text".into(),
        Kind::Text { max: Some(max) } => format!("text of at most {max} bytes"),
        Kind::Enum(names) => format!("one of {}", names.join(", ")),
        Kind::Array { len, item } => format!("{len} times: {}", kind_in_words(item)),
        Kind::List { max, item } => format!("up to {max} times: {}", kind_in_words(item)),
        Kind::PerRobot(item) => format!("for each robot, or none: {}", kind_in_words(item)),
        Kind::Optional(item) => format!("none, or {}", kind_in_words(item)),
        Kind::Struct(entries) => {
            let fields: Vec<_> = entries
                .iter()
                .map(|entry| format!("{} ({})", entry.path, kind_in_words(&entry.kind)))
                .collect();
            fields.join(", ")
        }
    }
}

pub fn save(state: &State, out: &mut Table) {
    out["search"] = value(state.search.as_str());
    out["only_modified"] = value(state.only_modified);
    out["only_changed"] = value(state.only_changed);
    out["show_changes"] = value(state.show_changes);
    out["closed"] = value(Array::from_iter(state.closed.iter().map(String::as_str)));
    for (name, table) in [("values", &state.values_table), ("changes", &state.changes_table)] {
        let mut out_table = Table::new();
        table.save(&mut out_table);
        out[name] = Item::Table(out_table);
    }
}

pub fn load(table: &Table) -> State {
    let flag = |key| settings::get_bool(table, key).unwrap_or(false);
    let columns =
        |key: &str| table.get(key).and_then(Item::as_table).map(TableState::load).unwrap_or_default();
    State {
        search: settings::get_str(table, "search").unwrap_or_default().to_string(),
        only_modified: flag("only_modified"),
        only_changed: flag("only_changed"),
        show_changes: flag("show_changes"),
        closed: settings::get_strs(table, "closed").map(str::to_string).collect(),
        values_table: columns("values"),
        changes_table: columns("changes"),
        ..State::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cfg::tests::demo_session;
    use base::{Duration, Timestamp};

    fn at(seconds: f64) -> Timestamp {
        Timestamp::from_nanos(1_000_000_000_000) + Duration::from_secs_f64(seconds)
    }

    /// The state of the pane over a demo session, `seconds` into it.
    fn demo(name: &str, seconds: f64) -> State {
        let (reader, dir) = demo_session(name, 30.0);
        let mut state = State::default();
        state.recorded.update(&reader, 1, at(seconds));
        drop(reader);
        std::fs::remove_dir_all(dir).unwrap();
        rebuild(&mut state);
        state
    }

    fn names(state: &State) -> Vec<String> {
        let name = |row: &Row| match row {
            Row::Group { path, depth, open, .. } => {
                format!("{}{} {}", "  ".repeat(*depth), if *open { "-" } else { "+" }, last_step(path))
            }
            Row::Entry { index, depth } => {
                format!("{}{}", "  ".repeat(*depth), last_step(&state.recorded.entries[*index].path))
            }
        };
        state.rows.iter().map(name).collect()
    }

    #[test]
    fn the_tree_puts_the_values_of_a_group_before_its_groups() {
        let mut state = demo("config-tree", 1.0);
        let rows = names(&state);
        assert_eq!(rows[..5], ["- shell", "  tick_rate", "  teams", "  - network", "    vision"]);
        assert_eq!(rows[5..7], ["- soccer", "  name"], "declared after the groups of soccer");
        assert_eq!(rows.len(), 12 + 9);

        state.closed.extend(["soccer".to_string(), "vision.ball".to_string()]);
        rebuild(&mut state);
        let rows = names(&state);
        assert_eq!(rows[5..], ["+ soccer", "- vision", "  merge_distance", "  + ball"]);
        assert!(matches!(state.rows[5], Row::Group { values: 7, modified: 0, .. }), "{:?}", state.rows[5]);
        assert!(matches!(state.rows[6], Row::Group { values: 2, modified: 1, .. }));
    }

    #[test]
    fn filters_leave_what_was_asked_for() {
        let mut state = demo("config-filter", 10.0);
        assert_eq!((state.passing, state.modified, state.changed), (12, 2, 3));
        state.only_modified = true;
        rebuild(&mut state);
        assert_eq!(
            names(&state),
            ["- soccer", "  - goalie", "    box_notch", "- vision", "  merge_distance"]
        );
        (state.only_modified, state.only_changed) = (false, true);
        rebuild(&mut state);
        assert_eq!(state.passing, 3, "also those that change after the cursor");
        state.only_changed = false;

        // A closed group does not hide what a search finds.
        state.closed.insert("soccer".to_string());
        for (search, found) in [
            ("goalie box", vec!["- soccer", "  - goalie", "    box_notch"]),
            ("900", vec!["- soccer", "  - goalie", "    box_notch"]),
            ("multicast", vec!["- shell", "  - network", "    vision"]),
        ] {
            state.search = search.to_string();
            rebuild(&mut state);
            assert_eq!(names(&state), found, "{search}");
        }
    }

    #[test]
    fn changes_can_be_searched_and_sorted() {
        let mut state = demo("config-changes", 10.0);
        assert_eq!(state.changes, [0, 1, 2]);
        state.changes_table.sort = Some((1, false));
        rebuild(&mut state);
        assert_eq!(state.changes, [1, 2, 0], "by path");
        state.changes_table.sort = Some((0, true));
        rebuild(&mut state);
        assert_eq!(state.changes, [2, 1, 0]);
        state.search = "cone".into();
        rebuild(&mut state);
        assert_eq!(state.changes, [2]);
    }

    #[test]
    fn values_are_written_for_a_person() {
        let show = |kind: Kind, unit: &str, raw: &str| format(&kind, unit, &raw.parse().unwrap());
        let boxed = |kind: Kind| Box::new(kind);
        assert_eq!(show(Kind::Float, "mm", "600.0"), "600 mm");
        assert_eq!(show(Kind::Angle, "", "22.5"), "22.5 deg");
        assert_eq!(show(Kind::Angle, "deg", "25.0"), "25 deg");
        assert_eq!(show(Kind::Duration, "", "\"300ms\""), "300ms");
        assert_eq!(show(Kind::Text { max: None }, "", "\" a\""), "\" a\"");
        assert_eq!(show(Kind::Vec2, "mm", "[-200.0, 0.5]"), "(-200, 0.5) mm");
        let points = Kind::List { max: 8, item: boxed(Kind::Vec2) };
        assert_eq!(show(points.clone(), "mm", "[[-200.0, 0.0], [1.0, 2.0]]"), "(-200, 0), (1, 2) mm");
        assert_eq!(show(points, "mm", "[]"), "empty");
        let optional = Kind::Optional(boxed(Kind::Float));
        assert_eq!(show(optional.clone(), "mm/s", "\"none\""), "none");
        assert_eq!(show(optional, "mm/s", "8000.0"), "8000 mm/s");
        let robots = Kind::PerRobot(boxed(Kind::Float));
        assert_eq!(show(robots.clone(), "", "{ 3 = 1.05, 11 = 0.98 }"), "robot 3: 1.05, robot 11: 0.98");
        assert_eq!(show(robots, "", "{}"), "no robot");
        assert_eq!(show(Kind::Float, "mm", "\"not a number\""), "\"not a number\"", "shown as it is");
        let field = |path: &str| Entry {
            path: path.into(),
            doc: String::new(),
            groups: vec![],
            kind: Kind::Float,
            unit: "mm".into(),
            range: None,
            step: None,
            default: "0.0".into(),
            user: false,
            restart: Restart::Live,
        };
        let nested = Kind::Struct(vec![field("x"), field("in.y")]);
        assert_eq!(show(nested, "", "{ x = 1.0, in = { y = 2.0 } }"), "(x 1 mm, in.y 2 mm)");
    }

    #[test]
    fn what_was_set_up_survives_a_restart() {
        let state = State {
            search: "box".into(),
            only_modified: true,
            show_changes: true,
            closed: ["soccer".to_string()].into(),
            values_table: TableState { widths: vec![10.0, 20.0, 30.0], sort: None },
            ..State::default()
        };
        let mut table = Table::new();
        save(&state, &mut table);
        let loaded = load(&table);
        assert_eq!((loaded.search.as_str(), loaded.only_modified, loaded.only_changed), ("box", true, false));
        assert!(loaded.show_changes && loaded.closed == state.closed);
        assert_eq!(loaded.values_table, state.values_table);
        assert!(load(&Table::new()).closed.is_empty());
    }
}
