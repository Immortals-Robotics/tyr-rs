//! The configuration: what the session recorded, as it was at the cursor, and the means to
//! edit it in the running stack.
//!
//! The pane shows what the recording says. While that is what the stack runs with
//! (`cx.stack.live`), the values can be edited: an edit goes to the stack at once and comes
//! back as a change in the recording, and only `save_dialog` has anything written to a
//! file. At any other time the pane is a viewer and sends nothing.
//!
//! `tree` has the rows of the values, `editors` the widgets for each kind, `echo` what a cell
//! shows while an edit is on its way, and `changes` the list of changes.

use std::collections::BTreeSet;

use base::containers::FixedStr;
use base::msg::control::{PATH, Request, VALUE};
use egui::{Color32, Ui};
use toml_edit::{Array, Item, Table, value};

use super::{Cx, Session};
use crate::cfg::Recorded;
use crate::widgets::search::{self, Query};
use crate::widgets::table::TableState;
use crate::{settings, timefmt};
use echo::Echoes;
use format::{count, display};
use tree::Row;

mod changes;
pub(super) mod echo;
mod editors;
mod format;
mod save_dialog;
mod tree;

#[derive(Default)]
pub struct State {
    search: String,
    only_modified: bool,
    only_changed: bool,
    /// Counts only while the stack is live.
    only_unsaved: bool,
    /// The list of changes is shown instead of the tree.
    show_changes: bool,
    /// Paths of the groups that are closed; every other one is open.
    closed: BTreeSet<String>,
    /// The values whose parts are shown to be edited, by path.
    opened: BTreeSet<String>,
    values_table: TableState,
    changes_table: TableState,

    /// What is shown is what the stack runs with, so it can be edited.
    live: bool,
    /// How many edits wait for a save, as the stack says.
    pending: u32,
    echoes: Echoes,
    trouble: Option<Trouble>,
    /// The dialog that lists what a save would write is open.
    saving: bool,
    /// When the pane was last drawn.
    drawn: f64,
    /// The rows below are out of date, whatever the generation says.
    stale: bool,
    /// [`Recorded::generation`] of the rows below.
    generation: u64,
    rows: Vec<Row>,
    /// Entries that pass the filters.
    passing: usize,
    modified: usize,
    changed: usize,
    unsaved: usize,
    /// Positions in [`Recorded::changes`], in the order shown.
    changes: Vec<usize>,
}

/// Why an edit was not even sent.
struct Trouble {
    path: String,
    why: String,
    since: f64,
}

/// How long a [`Trouble`] is shown, in seconds.
const TROUBLE_TIME: f64 = 12.0;
/// An edit that was going on when the pane was last drawn is dropped after this many seconds
/// without a frame: whoever made it was looking at something else since.
const AWAY: f64 = 1.0;

/// Differs from the default.
const MODIFIED: Color32 = Color32::from_rgb(0x60, 0xa5, 0xfa);
/// Changed while the session was recorded.
const CHANGED: Color32 = Color32::from_rgb(0x4a, 0xde, 0x80);
/// Changed, and not in effect.
const PENDING: Color32 = Color32::from_rgb(0xf5, 0x9e, 0x0b);
/// Edited, and in no file.
const UNSAVED: Color32 = Color32::from_rgb(0xf4, 0x72, 0xb6);

pub fn ui(ui: &mut Ui, cx: &mut Cx<'_>, state: &mut State) {
    let Some(session) = cx.session else { return super::no_session(ui) };
    let recorded = cx.config;
    if recorded.entries.is_empty() && recorded.changes.is_empty() {
        let problems: Vec<_> = recorded.problems().collect();
        if problems.is_empty() {
            ui.weak("This session has no configuration recorded.");
        } else {
            ui.colored_label(ui.visuals().error_fg_color, problems.join("\n"));
        }
        return;
    }
    let now = ui.input(|input| input.time);
    follow_stack(cx, state, now);

    let mut requests = Vec::new();
    heading(ui, cx, &session, state, &mut requests);
    controls(ui, state, recorded);
    if state.stale || state.generation != recorded.generation {
        rebuild(state, recorded);
    }
    if state.show_changes {
        changes::show(ui, cx, &session, state);
    } else {
        tree::show(ui, &session, state, recorded, &mut requests);
    }
    save_dialog::show(ui, state, recorded, &mut requests);

    if !state.live {
        return;
    }
    requests.into_iter().for_each(|request| cx.stack.send(request));
    let before = state.echoes.len();
    for (path, text) in state.echoes.end_frame(now, |path| recorded.value(path)) {
        // A value that cannot be sent was not taken for an edit in the first place.
        if let Ok(request) = set(&path, &text) {
            cx.stack.send(request);
        }
    }
    if state.echoes.len() != before {
        // A refused edit may have shown parts that the recorded value does not have.
        state.stale = true;
        ui.ctx().request_repaint();
    }
    if let Some(wait) = state.echoes.next_frame(now) {
        ui.ctx().request_repaint_after_secs(wait as f32);
    }
}

/// Takes in whether the stack can be edited in this frame, and what it says of its edits.
fn follow_stack(cx: &Cx<'_>, state: &mut State, now: f64) {
    if state.live != cx.stack.live {
        state.live = cx.stack.live;
        state.stale = true;
    }
    if !state.live || now - state.drawn > AWAY {
        state.echoes.clear();
        state.trouble = None;
    }
    state.drawn = now;
    state.trouble.take_if(|trouble| now - trouble.since > TROUBLE_TIME);
    state.pending = cx.stack.status.map_or(0, |status| status.config_pending);
}

/// A text that must fit as a whole: a path that is cut is another path.
fn fixed<const N: usize>(text: &str) -> Option<FixedStr<N>> {
    let mut fixed = FixedStr::new();
    fixed.push_str(text).then_some(fixed)
}

/// The path of a request that is about one value or group. An empty path would be about
/// everything.
fn below(path: &str) -> Option<FixedStr<PATH>> {
    fixed(path).filter(|_| !path.is_empty())
}

/// The request that sets a value, or why it cannot be made.
pub(super) fn set(path: &str, text: &str) -> Result<Request, String> {
    let path = below(path).ok_or("the path is too long")?;
    let value = fixed(text)
        .ok_or_else(|| format!("the value takes {} bytes as text, and at most {VALUE} fit", text.len()))?;
    Ok(Request::ConfigSet { path, value })
}

/// Where values can be taken back to.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Back {
    /// What the files say.
    Drop,
    ToProject,
    ToDefault,
}

/// The request that takes the values at or below `path` back.
fn take_back(path: &str, back: Back) -> Option<Request> {
    let path = below(path)?;
    Some(match back {
        Back::Drop => Request::ConfigRevert { path },
        Back::ToProject => Request::ConfigReset { path, to_default: false },
        Back::ToDefault => Request::ConfigReset { path, to_default: true },
    })
}

fn heading(ui: &mut Ui, cx: &Cx<'_>, session: &Session<'_>, state: &mut State, requests: &mut Vec<Request>) {
    ui.horizontal_wrapped(|ui| {
        let time = timefmt::session(cx.transport.cursor, session.range.0);
        match cx.config.version {
            Some(version) if state.live => {
                ui.weak(format!("The running configuration, version {version}. Edits apply at once."));
            }
            Some(version) => {
                let why = cx.why_not_live().unwrap_or_default();
                ui.weak(format!("Recorded configuration at {time}, version {version}. Read-only. {why}"));
            }
            None => _ = ui.weak(format!("No configuration recorded yet at {time}.")),
        }
        let problems: Vec<_> = cx.config.problems().collect();
        if !problems.is_empty() {
            let text = count(problems.len(), "problem");
            // A damaged record can yield thousands.
            let shown = problems[..problems.len().min(20)].join("\n");
            ui.colored_label(ui.visuals().error_fg_color, text).on_hover_text(shown);
        }
    });
    if !state.live {
        return;
    }
    // Always there, so that the tree does not move when the first edit is made, and the
    // buttons before the text, so that they do not move when the number in it grows.
    ui.horizontal(|ui| {
        let waiting = state.pending > 0;
        let save = ui.add_enabled(waiting, egui::Button::new("Save..."));
        if save.on_hover_text("Shows what would be written, and asks").clicked() {
            state.saving = true;
        }
        ui.add_enabled_ui(waiting, |ui| {
            // Behind a menu, because it is beside the button to save and cannot be undone.
            ui.menu_button("Drop all edits", |ui| {
                if ui.button(format!("Drop {}", count(state.pending as usize, "edit"))).clicked() {
                    requests.push(Request::ConfigRevert { path: FixedStr::new() });
                    ui.close();
                }
            });
        });
        let edits = match state.pending {
            0 => "Everything is saved".to_string(),
            1 => "1 edit is not saved".to_string(),
            n => format!("{n} edits are not saved"),
        };
        let color = if waiting { UNSAVED } else { ui.visuals().weak_text_color() };
        ui.colored_label(color, edits);
    });
}

fn controls(ui: &mut Ui, state: &mut State, recorded: &Recorded) {
    let mut stale = false;
    ui.horizontal_wrapped(|ui| {
        ui.selectable_value(&mut state.show_changes, false, "Values");
        let changes = format!("Changes ({})", recorded.changes.len());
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
        if state.live {
            let unsaved = format!("unsaved ({})", state.unsaved);
            stale |= ui
                .checkbox(&mut state.only_unsaved, unsaved)
                .on_hover_text("Only values that were edited and wait for a save")
                .changed();
        }
        ui.separator();
        if ui.small_button("Open all").clicked() {
            state.closed.clear();
            stale = true;
        }
        if ui.small_button("Close all").clicked() {
            for entry in &recorded.entries {
                let groups = entry.path.match_indices('.').map(|(end, _)| entry.path[..end].to_string());
                state.closed.extend(groups);
            }
            stale = true;
        }
    });
    let shown = if state.show_changes {
        (state.changes.len(), recorded.changes.len())
    } else {
        (state.passing, recorded.entries.len())
    };
    let hint = "Search names, descriptions, values";
    stale |= search::bar(ui, &mut state.search, hint, Some(shown)).changed();
    state.stale |= stale;
}

fn rebuild(state: &mut State, recorded: &Recorded) {
    let State { echoes, live, .. } = &*state;
    let live = *live;
    let query = Query::parse(&state.search);
    let all = 0..recorded.entries.len();
    let is_unsaved = |index: usize| live && recorded.is_unsaved(index);
    let passing: Vec<usize> = all
        .clone()
        .filter(|&index| {
            // What is being edited does not vanish under the pointer.
            echoes.value(&recorded.entries[index].path).is_some()
                || (!state.only_modified || recorded.is_modified(index))
                    && (!state.only_changed || !recorded.history[index].is_empty())
                    && (!state.only_unsaved || !live || is_unsaved(index))
                    && entry_matches(recorded, index, &query)
        })
        .collect();
    let closed = if query.is_empty() { Some(&state.closed) } else { None };
    let mut rows = tree::tree_rows(recorded, &passing, closed, live);
    if live {
        rows = tree::with_parts(rows, recorded, &state.opened, |index| tree::shown(recorded, echoes, index));
    }
    let modified = all.clone().filter(|index| recorded.is_modified(*index)).count();
    let unsaved = all.filter(|index| is_unsaved(*index)).count();
    let changed = recorded.history.iter().filter(|history| !history.is_empty()).count();
    let changes = changes::change_rows(recorded, &query, state.changes_table.sort);
    let generation = recorded.generation;
    (state.modified, state.changed, state.unsaved) = (modified, changed, unsaved);
    state.passing = passing.len();
    (state.rows, state.changes) = (rows, changes);
    state.generation = generation;
    state.stale = false;
}

fn entry_matches(recorded: &Recorded, index: usize, query: &Query) -> bool {
    let entry = &recorded.entries[index];
    let value = recorded.values[index].as_ref();
    let raw = value.map_or("", |value| &value.text);
    let shown = value.map_or(String::new(), |value| display(entry, value));
    let mut texts = vec![entry.path.as_str(), &entry.doc, raw, &shown];
    texts.extend(entry.groups.iter().map(String::as_str));
    query.matches(&texts)
}

pub fn save(state: &State, out: &mut Table) {
    out["search"] = value(state.search.as_str());
    out["only_modified"] = value(state.only_modified);
    out["only_changed"] = value(state.only_changed);
    out["only_unsaved"] = value(state.only_unsaved);
    out["show_changes"] = value(state.show_changes);
    out["closed"] = value(Array::from_iter(state.closed.iter().map(String::as_str)));
    out["opened"] = value(Array::from_iter(state.opened.iter().map(String::as_str)));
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
        only_unsaved: flag("only_unsaved"),
        show_changes: flag("show_changes"),
        closed: settings::get_strs(table, "closed").map(str::to_string).collect(),
        opened: settings::get_strs(table, "opened").map(str::to_string).collect(),
        values_table: columns("values"),
        changes_table: columns("changes"),
        ..State::default()
    }
}

#[cfg(test)]
mod tests {
    use super::tree::{Counts, last_step};
    use super::*;
    use crate::cfg::Toml;
    use crate::testing::{Recording, at};

    /// The state of the pane over a demo session, `seconds` into it.
    fn demo(name: &str, seconds: f64) -> (State, Recorded) {
        let recording = Recording::demo(name, 30.0);
        let (mut state, mut recorded) = (State::default(), Recorded::default());
        recorded.update(&recording.reader, 1, at(seconds));
        rebuild(&mut state, &recorded);
        (state, recorded)
    }

    fn names(state: &State, recorded: &Recorded) -> Vec<String> {
        let name = |row: &Row| match row {
            Row::Group { path, depth, open, .. } => {
                format!("{}{} {}", "  ".repeat(*depth), if *open { "-" } else { "+" }, last_step(path))
            }
            Row::Entry { index, depth, .. } => {
                format!("{}{}", "  ".repeat(*depth), last_step(&recorded.entries[*index].path))
            }
            Row::Part { depth, part, .. } => format!("{}{}", "  ".repeat(*depth), part.name),
        };
        state.rows.iter().map(name).collect()
    }

    #[test]
    fn the_tree_puts_the_values_of_a_group_before_its_groups() {
        let (mut state, recorded) = demo("config-tree", 1.0);
        let rows = names(&state, &recorded);
        assert_eq!(rows[..5], ["- shell", "  tick_rate", "  teams", "  - network", "    vision"]);
        assert_eq!(rows[5..8], ["  - safety", "    manual_timeout", "    manual_ignores_halt"]);
        assert_eq!(rows[8..10], ["- soccer", "  name"], "declared after the groups of soccer");
        assert_eq!(rows.len(), 16 + 11);

        state.closed.extend(["soccer", "vision.ball", "vision.roi"].map(str::to_string));
        rebuild(&mut state, &recorded);
        let rows = names(&state, &recorded);
        assert_eq!(rows[8..], ["+ soccer", "- vision", "  merge_distance", "  + ball", "  + roi"]);
        assert!(
            matches!(state.rows[8], Row::Group { inside: Counts { values: 7, modified: 0, .. }, .. }),
            "{:?}",
            state.rows[8]
        );
        assert!(matches!(state.rows[9], Row::Group { inside: Counts { values: 4, modified: 1, .. }, .. }));
    }

    #[test]
    fn filters_leave_what_was_asked_for() {
        let (mut state, recorded) = demo("config-filter", 10.0);
        assert_eq!((state.passing, state.modified, state.changed), (16, 2, 3));
        state.only_modified = true;
        rebuild(&mut state, &recorded);
        assert_eq!(
            names(&state, &recorded),
            ["- soccer", "  - goalie", "    box_notch", "- vision", "  merge_distance"]
        );
        (state.only_modified, state.only_changed) = (false, true);
        rebuild(&mut state, &recorded);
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
            rebuild(&mut state, &recorded);
            assert_eq!(names(&state, &recorded), found, "{search}");
        }
    }

    #[test]
    fn the_parts_of_an_open_value_are_rows_while_it_can_be_edited() {
        let (mut state, recorded) = demo("config-parts", 1.0);
        state.opened.insert("soccer.kickoff.positions".to_string());
        rebuild(&mut state, &recorded);
        assert_eq!(state.rows.len(), 16 + 11, "a recording is only shown");
        state.live = true;
        rebuild(&mut state, &recorded);
        let at = names(&state, &recorded).iter().position(|name| name.ends_with("positions")).unwrap();
        assert_eq!(names(&state, &recorded)[at..at + 3], ["    positions", "      [0]", "      [1]"]);

        // An edit that is on its way has the parts it will have.
        let one = Toml::new(&"[[1.0, 2.0]]".parse().unwrap());
        state.echoes.edit("soccer.kickoff.positions", Some(one), false, 0.0);
        rebuild(&mut state, &recorded);
        assert_eq!(state.rows.len(), 16 + 11 + 1);
    }

    #[test]
    fn edits_that_are_not_saved_are_marked_and_filtered_while_live() {
        let (mut state, mut recorded) = demo("config-unsaved", 10.0);
        assert_eq!(state.unsaved, 0, "nobody knows of a recording what was saved later");
        (state.live, state.only_unsaved) = (true, true);
        rebuild(&mut state, &recorded);
        assert_eq!((state.unsaved, state.passing), (1, 1));
        assert_eq!(names(&state, &recorded), ["- soccer", "  - goalie", "    box_notch"]);
        assert!(matches!(state.rows[0], Row::Group { inside: Counts { unsaved: 1, .. }, .. }));
        let listed: Vec<_> = save_dialog::lines(&recorded)
            .iter()
            .map(|line| (line.entry.path.clone(), line.before.text.clone(), line.now.unwrap().text.clone()))
            .collect();
        assert_eq!(listed, [("soccer.goalie.box_notch".into(), "600.0".into(), "900.0".into())]);
        recorded.note_status(0, 2);
        rebuild(&mut state, &recorded);
        assert_eq!((state.unsaved, state.passing), (0, 0));
    }

    #[test]
    fn a_request_is_made_only_when_all_of_it_fits() {
        assert!(set("a.b", "1").is_ok() && set("a.b", &"1".repeat(VALUE)).is_ok());
        assert!(set("a.b", &"1".repeat(VALUE + 1)).unwrap_err().contains("361 bytes"));
        assert!(set(&"a".repeat(PATH + 1), "1").is_err() && set("", "1").is_err());
        assert!(take_back(&"a".repeat(PATH + 1), Back::Drop).is_none(), "a cut path is another path");
        assert_eq!(take_back("", Back::ToDefault), None, "never everything by accident");
        let path = fixed("soccer").unwrap();
        let expected = Request::ConfigReset { path, to_default: true };
        assert_eq!(take_back("soccer", Back::ToDefault), Some(expected));
    }

    #[test]
    fn changes_can_be_searched_and_sorted() {
        let (mut state, recorded) = demo("config-changes", 10.0);
        assert_eq!(state.changes, [0, 1, 2]);
        state.changes_table.sort = Some((1, false));
        rebuild(&mut state, &recorded);
        assert_eq!(state.changes, [1, 2, 0], "by path");
        state.changes_table.sort = Some((0, true));
        rebuild(&mut state, &recorded);
        assert_eq!(state.changes, [2, 1, 0]);
        state.search = "cone".into();
        rebuild(&mut state, &recorded);
        assert_eq!(state.changes, [2]);
    }

    #[test]
    fn what_was_set_up_survives_a_restart() {
        let state = State {
            search: "box".into(),
            only_modified: true,
            only_unsaved: true,
            show_changes: true,
            opened: ["soccer.kickoff.positions".to_string()].into(),
            closed: ["soccer".to_string()].into(),
            values_table: TableState { widths: vec![10.0, 20.0, 30.0], sort: None },
            ..State::default()
        };
        let mut table = Table::new();
        save(&state, &mut table);
        let loaded = load(&table);
        assert_eq!((loaded.search.as_str(), loaded.only_modified, loaded.only_changed), ("box", true, false));
        assert!(loaded.show_changes && loaded.closed == state.closed);
        assert!(loaded.only_unsaved && loaded.opened == state.opened);
        assert_eq!(loaded.values_table, state.values_table);
        assert!(load(&Table::new()).closed.is_empty());
    }
}
