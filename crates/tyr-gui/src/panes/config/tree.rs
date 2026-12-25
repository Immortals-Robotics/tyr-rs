//! The tree of values: which rows it has, and how each is shown and edited.

use std::collections::BTreeSet;

use config::{Entry, Restart};
use egui::{Color32, FontId, TextStyle, Ui, UiBuilder};
use toml_edit::Value;

use base::msg::control::Request;

use super::echo::Echoes;
use super::editors::{self, Edited, Part, Place, Step};
use super::format::{count, display, kind_in_words, restart_name, scalar};
use super::{Back, CHANGED, MODIFIED, PENDING, Session, State, Trouble, UNSAVED, take_back};
use crate::cfg::{Recorded, Toml};
use crate::timefmt;
use crate::widgets::table::{self, Column, Row as TableRow, Spec};
use crate::widgets::{copy_item, tree_cell};

const COLUMNS: [Column; 3] = [
    Column { title: "Name", width: 180.0 },
    Column { title: "Value", width: 190.0 },
    Column { title: "Notes", width: 200.0 },
];

/// A line of the tree.
#[derive(Debug, PartialEq)]
pub(super) enum Row {
    Group {
        path: String,
        doc: String,
        depth: usize,
        open: bool,
        inside: Counts,
    },
    Entry {
        index: usize,
        depth: usize,
        /// Whether its parts are shown. `None` for a value without parts.
        open: Option<bool>,
    },
    /// A part of the value of an entry, to be edited by itself.
    Part {
        index: usize,
        depth: usize,
        open: Option<bool>,
        part: Box<Part>,
    },
}

/// Of the passing entries in a group: how many, how many differ from their default, and how
/// many are edits that are not saved.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Counts {
    pub(super) values: usize,
    pub(super) modified: usize,
    pub(super) unsaved: usize,
}

#[derive(Default)]
struct Group {
    path: String,
    doc: String,
    groups: Vec<Group>,
    values: Vec<usize>,
}

pub(super) fn last_step(path: &str) -> &str {
    path.rsplit('.').next().unwrap_or(path)
}

/// The tree of the `passing` entries. In a group its own values come first and the groups in
/// it after them, both in declaration order. `closed` are the groups whose content is left
/// out; `None` opens all. Edits that are not saved are counted when the stack is `live`.
pub(super) fn tree_rows(
    recorded: &Recorded,
    passing: &[usize],
    closed: Option<&BTreeSet<String>>,
    live: bool,
) -> Vec<Row> {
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

    fn emit(
        recorded: &Recorded,
        group: &Group,
        depth: usize,
        closed: Option<&BTreeSet<String>>,
        live: bool,
        out: &mut Vec<Row>,
    ) -> Counts {
        out.extend(group.values.iter().map(|&index| Row::Entry { index, depth, open: None }));
        let mut counts = Counts {
            values: group.values.len(),
            modified: group.values.iter().filter(|index| recorded.is_modified(**index)).count(),
            unsaved: group.values.iter().filter(|index| live && recorded.is_unsaved(**index)).count(),
        };
        for inner in &group.groups {
            let open = closed.is_none_or(|closed| !closed.contains(&inner.path));
            let at = out.len();
            let (path, doc) = (inner.path.clone(), inner.doc.clone());
            out.push(Row::Group { path, doc, depth, open, inside: Counts::default() });
            let below = emit(recorded, inner, depth + 1, closed, live, out);
            if !open {
                out.truncate(at + 1);
            }
            if let Row::Group { inside, .. } = &mut out[at] {
                *inside = below;
            }
            counts.values += below.values;
            counts.modified += below.modified;
            counts.unsaved += below.unsaved;
        }
        counts
    }
    let mut rows = Vec::new();
    emit(recorded, &root, 0, closed, live, &mut rows);
    rows
}

/// The name under which the parts of a value are remembered as open.
fn parts_key(path: &str, steps: &[Step]) -> String {
    steps.iter().fold(path.to_string(), |key, step| match step {
        Step::Item(index) => format!("{key}[{index}]"),
        Step::Key(step) => format!("{key}.{step}"),
    })
}

/// Puts the parts of the values in `opened` below them. `value` gives what an entry shows.
pub(super) fn with_parts<'a>(
    rows: Vec<Row>,
    recorded: &Recorded,
    opened: &BTreeSet<String>,
    value: impl Fn(usize) -> Option<&'a Toml>,
) -> Vec<Row> {
    /// The rows for the parts of the value at `steps` of an entry.
    fn below(
        index: usize,
        (path, steps): (&str, &[Step]),
        entry: &Entry,
        value: &mut Value,
        depth: usize,
        opened: &BTreeSet<String>,
        out: &mut Vec<Row>,
    ) {
        for mut part in editors::parts(entry, value) {
            let Some(inner) = editors::part_mut(value, &part.steps) else { continue };
            part.steps = [steps, &part.steps].concat();
            let has_parts = editors::has_parts(&part.entry.kind);
            let open = has_parts.then(|| opened.contains(&parts_key(path, &part.steps)));
            let (steps, entry) = (part.steps.clone(), part.entry.clone());
            out.push(Row::Part { index, depth, open, part: Box::new(part) });
            if open == Some(true) {
                below(index, (path, &steps), &entry, inner, depth + 1, opened, out);
            }
        }
    }
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let Row::Entry { index, depth, .. } = row else {
            out.push(row);
            continue;
        };
        let entry = &recorded.entries[index];
        let value = value(index).filter(|_| editors::has_parts(&entry.kind));
        let open = value.map(|_| opened.contains(&entry.path));
        out.push(Row::Entry { index, depth, open });
        if let Some(value) = value.filter(|_| open == Some(true)) {
            below(index, (&entry.path, &[]), entry, &mut value.value.clone(), depth + 1, opened, &mut out);
        }
    }
    out
}

/// The same with and without widgets in the rows, so that nothing jumps when editing is
/// switched off by a pause.
pub(super) fn row_height(ui: &Ui) -> f32 {
    ui.spacing().interact_size.y + 1.0
}

/// What was clicked in the tree. Done after it is drawn.
enum Click {
    Group(String),
    Parts(String),
}

/// What the rows need beside themselves, and what they leave behind.
struct Editing<'a> {
    live: bool,
    /// Edits wait for a save, known or not.
    pending: bool,
    now: f64,
    echoes: &'a mut Echoes,
    trouble: &'a mut Option<Trouble>,
    requests: &'a mut Vec<Request>,
    /// An edit may have given the value other parts.
    edited: bool,
}

pub(super) fn show(
    ui: &mut Ui,
    session: &Session<'_>,
    state: &mut State,
    recorded: &Recorded,
    requests: &mut Vec<Request>,
) {
    let State { rows, closed, opened, values_table, echoes, trouble, .. } = state;
    if rows.is_empty() {
        ui.weak("No value passes the search and the filters.");
        return;
    }
    let searching = !state.search.trim().is_empty();
    let mut click = None;
    let now = ui.input(|input| input.time);
    let mut editing = Editing {
        live: state.live,
        pending: state.pending > 0,
        now,
        echoes,
        trouble,
        requests,
        edited: false,
    };
    let id = ui.scope_id().with("values");
    // The order is the tree's.
    let spec = Spec {
        id,
        columns: &COLUMNS,
        rows: rows.len(),
        row_height: row_height(ui),
        sortable: false,
        scroll_to: None,
    };
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        table::show(ui, spec, values_table, |row, at| {
            let font = TextStyle::Body.resolve(row.response.ctx.global_style().as_ref());
            match &rows[at] {
                Row::Group { path, doc, depth, open, inside } => {
                    group_row(row, &mut editing, (path, doc), (*depth, *open), *inside, &font);
                    if !searching && row.response.clicked() {
                        click = Some(Click::Group(path.clone()));
                    }
                }
                Row::Entry { index, depth, open } => {
                    entry_row(row, session, recorded, &mut editing, *index, (*depth, *open), &font);
                    if open.is_some() && row.response.clicked() {
                        click = Some(Click::Parts(recorded.entries[*index].path.clone()));
                    }
                }
                Row::Part { index, depth, open, part } => {
                    part_row(row, recorded, &mut editing, *index, part, (*depth, *open), &font);
                    if open.is_some() && row.response.clicked() {
                        let path = &recorded.entries[*index].path;
                        click = Some(Click::Parts(parts_key(path, &part.steps)));
                    }
                }
            }
        });
    });
    let mut toggled = |set: &mut BTreeSet<String>, key: String| {
        if !set.remove(&key) {
            set.insert(key);
        }
        editing.edited = true;
    };
    match click {
        None => {}
        Some(Click::Group(path)) => toggled(closed, path),
        Some(Click::Parts(key)) => toggled(opened, key),
    }
    if editing.edited {
        state.stale = true;
        ui.ctx().request_repaint();
    }
}

fn group_row(
    row: &mut TableRow<'_>,
    editing: &mut Editing<'_>,
    (path, doc): (&str, &str),
    (depth, open): (usize, bool),
    inside: Counts,
    font: &FontId,
) {
    row.cell(|ui| {
        let color = ui.visuals().strong_text_color();
        tree_cell(ui, depth, Some(open), last_step(path), font, color);
    });
    row.cell(|_| {});
    row.cell(|ui| {
        let mut notes = Notes::new(ui, font);
        if inside.unsaved > 0 {
            notes.add(&format!("{} unsaved", inside.unsaved), UNSAVED);
        }
        if !open {
            notes.add(&count(inside.values, "value"), ui.visuals().weak_text_color());
            if inside.modified > 0 {
                notes.add(&format!("{} modified", inside.modified), MODIFIED);
            }
        }
    });
    row.response.clone().on_hover_ui_at_pointer(|ui| {
        ui.strong(path);
        if !doc.is_empty() {
            ui.label(doc);
        }
        ui.weak(count(inside.values, "value"));
    });
    row.response.context_menu(|ui| {
        copy_item(ui, "Copy path", || path.to_string());
        take_back_items(ui, editing, path, "everything below");
    });
}

/// The items of a context menu that take the values at or below `path` back.
fn take_back_items(ui: &mut Ui, editing: &mut Editing<'_>, path: &str, what: &str) {
    if !editing.live {
        return;
    }
    ui.separator();
    for (back, label, hint) in [
        (Back::Drop, format!("Drop the edits of {what}"), "Back to what the files say"),
        (Back::ToProject, format!("Reset {what} to the project file"), RESET_PROJECT),
        (Back::ToDefault, format!("Reset {what} to the default"), RESET_DEFAULT),
    ] {
        let enabled = back != Back::Drop || editing.pending;
        let item = ui.add_enabled(enabled, egui::Button::new(label)).on_hover_text(hint);
        if item.on_disabled_hover_text("No edit waits for a save").clicked() {
            editing.requests.extend(take_back(path, back));
            ui.close();
        }
    }
}

const RESET_PROJECT: &str = "Live at once: what the file of this machine overrides no longer counts. \
     A save then removes it from that file.";
const RESET_DEFAULT: &str = "Live at once. A save then removes the value from both files.";

fn entry_row(
    row: &mut TableRow<'_>,
    session: &Session<'_>,
    recorded: &Recorded,
    editing: &mut Editing<'_>,
    index: usize,
    (depth, open): (usize, Option<bool>),
    font: &FontId,
) {
    let entry = &recorded.entries[index];
    let value = recorded.values[index].as_ref();
    let modified = recorded.is_modified(index);
    let unsaved = editing.live && recorded.is_unsaved(index);
    row.cell(|ui| {
        let color = ui.visuals().text_color();
        tree_cell(ui, depth, open, last_step(&entry.path), font, color);
    });
    row.cell(|ui| match value {
        None => paint(ui, "not recorded", font, ui.visuals().weak_text_color()),
        Some(_) if editing.live => edit_cell(ui, recorded, editing, index, &[], entry),
        Some(value) => {
            let color = if modified { MODIFIED } else { ui.visuals().text_color() };
            paint(ui, &display(entry, value), font, color);
        }
    });
    row.cell(|ui| {
        let weak = ui.visuals().weak_text_color();
        if unsaved && ui.small_button("drop").on_hover_text("Drop the edit").clicked() {
            editing.requests.extend(take_back(&entry.path, Back::Drop));
        }
        let mut notes = Notes::new(ui, font);
        if let Some(trouble) = editing.trouble.as_ref().filter(|trouble| trouble.path == entry.path) {
            notes.add(&format!("not sent: {}", trouble.why), ui.visuals().error_fg_color);
        }
        if unsaved {
            notes.add("unsaved", UNSAVED);
        }
        if let Some(running) = recorded.running[index].as_ref().filter(|_| recorded.is_pending(index)) {
            let (running, what) = (display(entry, running), restart_name(entry.restart));
            notes.add(&format!("still {running}, until the {what} restarts"), PENDING);
        }
        // Of an edit that waits for a save it is plain that something was changed, and the room
        // is short. The tooltip has the time.
        if let Some(text) = changed_note(recorded, index, session).filter(|_| !unsaved) {
            notes.add(&text, CHANGED);
        }
        if modified {
            notes.add(&format!("default {}", display(entry, &recorded.defaults[index])), MODIFIED);
        }
        if entry.user {
            notes.add("per machine", weak);
        }
        if entry.restart != Restart::Live && !recorded.is_pending(index) {
            notes.add(&format!("needs a restart of the {}", restart_name(entry.restart)), weak);
        }
    });
    let trouble = editing.trouble.as_ref().filter(|trouble| trouble.path == entry.path);
    row.response.clone().on_hover_ui_at_pointer(|ui| {
        entry_tooltip(ui, session, recorded, index);
        if let Some(trouble) = trouble {
            ui.colored_label(ui.visuals().error_fg_color, format!("Not sent: {}", trouble.why));
        }
    });
    row.response.context_menu(|ui| {
        if let Some(value) = value {
            copy_item(ui, "Copy value", || value.text.clone());
        }
        copy_item(ui, "Copy path", || entry.path.clone());
        copy_item(ui, "Copy as a line of a config file", || {
            format!("{} = {}", entry.path, value.map_or("", |value| &value.text))
        });
        take_back_items(ui, editing, &entry.path, "this value");
    });
}

fn part_row(
    row: &mut TableRow<'_>,
    recorded: &Recorded,
    editing: &mut Editing<'_>,
    index: usize,
    part: &Part,
    (depth, open): (usize, Option<bool>),
    font: &FontId,
) {
    let whole = &recorded.entries[index];
    row.cell(|ui| {
        let color = ui.visuals().weak_text_color();
        tree_cell(ui, depth, open, &part.name, font, color);
    });
    row.cell(|ui| edit_cell(ui, recorded, editing, index, &part.steps, &part.entry));
    row.cell(|ui| {
        let Some((step, above)) = part.steps.split_last() else { return };
        let Some(mut value) = shown(recorded, editing.echoes, index).map(|toml| toml.value.clone()) else {
            return;
        };
        let Some(container) = editors::part_mut(&mut value, above) else { return };
        let mut changed = false;
        if let Place::InList(at, len) = part.place {
            if ui.add_enabled(at > 0, egui::Button::new("up").small()).clicked() {
                editors::swap(container, at - 1, at);
                changed = true;
            }
            if ui.add_enabled(at + 1 < len, egui::Button::new("down").small()).clicked() {
                editors::swap(container, at, at + 1);
                changed = true;
            }
        }
        if part.place != Place::Fixed && ui.small_button("remove").clicked() {
            editors::remove(container, step);
            changed = true;
        }
        if changed {
            editing.take(whole, &value, Edited { changed, ..Edited::default() });
        }
    });
    let doc = &part.entry.doc;
    row.response.clone().on_hover_ui_at_pointer(|ui| {
        ui.set_max_width(460.0);
        ui.strong(parts_key(&whole.path, &part.steps));
        ui.label(doc);
        ui.weak(kind_in_words(&part.entry.kind));
    });
}

/// What an entry shows: the edit that is on its way, or what is recorded.
pub(super) fn shown<'a>(recorded: &'a Recorded, echoes: &'a Echoes, index: usize) -> Option<&'a Toml> {
    echoes.value(&recorded.entries[index].path).or(recorded.values[index].as_ref())
}

/// The editor of the part at `steps` of an entry's value, which `entry` describes.
fn edit_cell(
    ui: &mut Ui,
    recorded: &Recorded,
    editing: &mut Editing<'_>,
    index: usize,
    steps: &[Step],
    entry: &Entry,
) {
    let whole = &recorded.entries[index];
    let Some(mut value) = shown(recorded, editing.echoes, index).map(|toml| toml.value.clone()) else {
        return;
    };
    // The rows can be a frame older than the value.
    let Some(part) = editors::part_mut(&mut value, steps) else { return };
    let last_set = || {
        let history = recorded.history[index].iter().rev();
        let mut before = history.map(|change| recorded.changes[*change].value.old.value.clone());
        let mut old = before.find(|old| old.as_str() != Some("none"))?;
        editors::part_mut(&mut old, steps).cloned()
    };
    // An id that does not depend on which rows are in view, so that scrolling does not hand
    // the text that is being typed to another value.
    let id = ui.scope_id().with(("edit", &whole.path, steps));
    let edited = ui
        .scope_builder(UiBuilder::new().scope_id(id), |ui| editors::editor(ui, entry, part, &last_set))
        .inner;
    editing.take(whole, &value, edited);
}

impl Editing<'_> {
    /// Notes what a widget did to the value of an entry, of which `value` is all.
    fn take(&mut self, entry: &Entry, value: &Value, edited: Edited) {
        if edited.changed {
            *self.trouble = None;
        }
        let mut trouble = edited.problem;
        let changed = edited.changed.then(|| Toml::new(&editors::tidy(value)));
        if let Some(changed) = &changed {
            trouble = super::set(&entry.path, &changed.text).err();
        }
        if let Some(why) = trouble {
            *self.trouble = Some(Trouble { path: entry.path.clone(), why, since: self.now });
            return;
        }
        if changed.is_some() || edited.held {
            self.edited |= changed.is_some();
            self.echoes.edit(&entry.path, changed, edited.held, self.now);
        }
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
        Self { ui, font, x: ui.available_rect_before_wrap().left() }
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
        if let Some(value) = &recorded.values[index] {
            line("Value", &display(entry, value));
        }
        if let Some(running) = recorded.running[index].as_ref().filter(|_| recorded.is_pending(index)) {
            line("In effect", &format!("{}, until a restart", display(entry, running)));
        }
        line("Default", &display(entry, &recorded.defaults[index]));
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
