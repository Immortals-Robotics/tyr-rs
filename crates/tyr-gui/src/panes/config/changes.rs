//! The list of the changes that were made while the session was recorded.

use egui::{TextStyle, Ui};

use super::format::display;
use super::tree::row_height;
use super::{CHANGED, Cx, Session, State};
use crate::cfg::{Change, Recorded, Toml, ValueChange, source_name};
use crate::timefmt;
use crate::widgets::copy_item;
use crate::widgets::search::Query;
use crate::widgets::table::{self, Column, Spec};

const COLUMNS: [Column; 5] = [
    Column { title: "Time", width: 80.0 },
    Column { title: "Name", width: 210.0 },
    Column { title: "Old", width: 110.0 },
    Column { title: "New", width: 110.0 },
    Column { title: "From", width: 60.0 },
];

/// The changes that pass, sorted by a column of the table or, without one, by time.
pub(super) fn change_rows(recorded: &Recorded, query: &Query, sort: Option<(usize, bool)>) -> Vec<usize> {
    let changes = &recorded.changes;
    let passes = |change: &Change| {
        let ValueChange { path, old, new, source } = &change.value;
        let doc = recorded.find(path).map_or("", |entry| &entry.doc);
        query.matches(&[path, &old.text, &new.text, source_name(*source), doc])
    };
    let mut rows: Vec<usize> = (0..changes.len()).filter(|index| passes(&changes[*index])).collect();
    if let Some((column, descending)) = sort {
        let text = |index: usize| {
            let change = &changes[index].value;
            match column {
                1 => change.path.as_str(),
                2 => change.old.text.as_str(),
                3 => change.new.text.as_str(),
                _ => source_name(change.source),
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

pub(super) fn show(ui: &mut Ui, cx: &mut Cx<'_>, session: &Session<'_>, state: &mut State) {
    let State { changes, changes_table, .. } = state;
    let recorded = cx.config;
    if recorded.changes.is_empty() {
        ui.weak("Nothing was changed while this session was recorded.");
        return;
    }
    let height = row_height(ui);
    let id = ui.scope_id().with("changes");
    let mut seek = None;
    let spec = Spec {
        id,
        columns: &COLUMNS,
        rows: changes.len(),
        row_height: height,
        sortable: true,
        scroll_to: None,
    };
    ui.spacing_mut().item_spacing.y = 0.0;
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
        let show = |value: &Toml| entry.map_or_else(|| value.text.clone(), |entry| display(entry, value));
        row.text(&timefmt::session(*time, session.range.0), font.clone(), color);
        row.text(&value.path, font.clone(), color);
        row.text(&show(&value.old), font.clone(), color);
        row.text(&show(&value.new), font.clone(), new_color);
        row.text(source_name(value.source), font, color);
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
            copy_item(ui, "Copy new value", || value.new.text.clone());
            copy_item(ui, "Copy old value", || value.old.text.clone());
            copy_item(ui, "Copy path", || value.path.clone());
        });
    });
    state.stale |= shown.sort_changed;
    if let Some(time) = seek {
        cx.transport.seek(time);
        ui.ctx().request_repaint();
    }
}
