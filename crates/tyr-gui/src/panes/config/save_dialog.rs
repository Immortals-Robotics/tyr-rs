//! The dialog that lists what a save writes and asks for it. Nothing in the GUI saves the
//! configuration but its two buttons.
//!
//! It is a window over the panes and not a modal one: the emergency stop in the top bar
//! stays in reach.

use base::containers::FixedStr;
use base::msg::control::Request;
use config::Entry;
use egui::{Align2, Grid, ScrollArea, Ui, Window, vec2};

use super::format::{count, display};
use super::{State, UNSAVED};
use crate::cfg::{Recorded, Toml};

/// An edit that a save writes.
pub(super) struct Line<'a> {
    pub(super) entry: &'a Entry,
    pub(super) before: &'a Toml,
    pub(super) now: Option<&'a Toml>,
}

/// The edits at the cursor that are known not to be saved.
pub(super) fn lines(recorded: &Recorded) -> Vec<Line<'_>> {
    let line = |(index, entry)| {
        let before = recorded.saved_value(index)?;
        Some(Line { entry, before, now: recorded.values[index].as_ref() })
    };
    recorded.entries.iter().enumerate().filter_map(line).collect()
}

pub(super) fn show(ui: &Ui, state: &mut State, recorded: &Recorded, requests: &mut Vec<Request>) {
    if !state.saving {
        return;
    }
    // What is listed is what the stack has only while the view is live.
    if !state.live {
        state.saving = false;
        return;
    }
    let lines = lines(recorded);
    let mut open = true;
    let mut done = false;
    let window = Window::new("Save the configuration")
        .id(ui.scope_id().with("save"))
        .open(&mut open)
        .collapsible(false)
        .resizable(false)
        .pivot(Align2::CENTER_CENTER)
        .default_pos(ui.ctx().content_rect().center());
    window.show(ui.ctx(), |ui| {
        if lines.is_empty() {
            ui.label("The recording shows no edit that is not saved.");
        } else {
            ui.label("These edits are written to the configuration files of the stack:");
            ScrollArea::vertical().max_height(320.0).show(ui, |ui| table(ui, &lines));
        }
        let unknown = (state.pending as usize).saturating_sub(lines.len());
        if unknown > 0 {
            let edits = count(state.pending as usize, "edit");
            let text = format!(
                "The stack counts {edits} to save. A reset that takes a value out of a file is \
                 saved too, and cannot be listed here."
            );
            ui.colored_label(UNSAVED, text);
        }
        ui.weak(
            "A value that the file of this machine sets already is saved there, also one that \
             belongs to the project.",
        );
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.spacing_mut().button_padding = vec2(10.0, 4.0);
            let can = state.pending > 0;
            let save = ui.add_enabled(can, egui::Button::new("Save"));
            let save = save.on_hover_text("Each value goes to the file it is listed with");
            let here = ui.add_enabled(can, egui::Button::new("Save all for this machine"));
            let here = here.on_hover_text("Every value goes to the file of this machine");
            for (button, per_machine) in [(save, false), (here, true)] {
                if button.clicked() {
                    requests.push(Request::ConfigSave { path: FixedStr::new(), per_machine });
                    done = true;
                }
            }
            done |= ui.button("Cancel").clicked();
        });
    });
    state.saving = open && !done;
}

fn table(ui: &mut Ui, lines: &[Line<'_>]) {
    /// Longer values are cut; the whole text is in the hover.
    const LONGEST: usize = 60;
    let value = |ui: &mut Ui, entry: &Entry, value: Option<&Toml>| {
        let text = value.map_or_else(|| "not recorded".to_string(), |value| display(entry, value));
        match text.char_indices().nth(LONGEST) {
            Some((end, _)) => _ = ui.label(format!("{}...", &text[..end])).on_hover_text(&text),
            None => _ = ui.label(text),
        }
    };
    Grid::new("edits").num_columns(4).striped(true).spacing(vec2(16.0, 4.0)).show(ui, |ui| {
        for title in ["Value", "Before", "Now", "Saved to"] {
            ui.weak(title);
        }
        ui.end_row();
        for Line { entry, before, now } in lines {
            ui.label(&entry.path);
            value(ui, entry, Some(before));
            value(ui, entry, *now);
            ui.label(if entry.user { "this machine" } else { "the project" });
            ui.end_row();
        }
    });
}
