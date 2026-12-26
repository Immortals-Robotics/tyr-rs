//! The widgets that more than one pane uses, each written once as a plain function over
//! plain state.

use base::{TeamColor, Vec2};
use egui::{Align2, Button, Color32, DragValue, FontId, Label, Rect, RichText, Ui, UiBuilder, pos2};
use record::item::Level;

use crate::theme;

pub mod icons;
pub mod search;
pub mod table;

/// The colour of a log level, the same in the logs, on the timeline and in the filter.
pub fn level_color(level: Level) -> Color32 {
    match level {
        Level::Error => theme::BAD,
        Level::Warn => theme::WARN,
        Level::Info => theme::TEXT,
        Level::Debug => theme::TEXT_WEAK,
        Level::Trace => theme::TEXT_FAINT,
    }
}

pub fn level_icon(level: Level) -> &'static str {
    match level {
        Level::Error => icons::ERROR,
        Level::Warn => icons::WARNING,
        Level::Info => icons::INFO,
        Level::Debug => icons::BUG,
        Level::Trace => icons::TRACE,
    }
}

pub fn level_name(level: Level) -> &'static str {
    match level {
        Level::Error => "error",
        Level::Warn => "warn",
        Level::Info => "info",
        Level::Debug => "debug",
        Level::Trace => "trace",
    }
}

pub const LEVELS: [Level; 5] = [Level::Error, Level::Warn, Level::Info, Level::Debug, Level::Trace];

/// The colour a team is shown in everywhere outside the recorded drawings, which bring
/// their own.
pub fn team_color(team: TeamColor) -> Color32 {
    match team {
        TeamColor::Yellow => theme::YELLOW,
        TeamColor::Blue => theme::BLUE,
    }
}

/// A choice with a colour of its own. On the usual colour of what is chosen its text could not
/// be read, so there it lies on a shade of itself.
pub fn tinted(chosen: bool, text: &str, color: Color32) -> Button<'static> {
    let button = Button::selectable(chosen, RichText::new(text).color(color));
    if chosen { button.fill(color.gamma_multiply(0.25)) } else { button }
}

/// A point of the field, in mm in the world frame. A field of division A with its surroundings is
/// well inside the range.
pub fn point_edit(ui: &mut Ui, point: &mut Vec2) {
    for (name, number) in [("x ", &mut point.x), ("y ", &mut point.y)] {
        let edit = DragValue::new(number).range(-10_000.0..=10_000.0).speed(5.0).max_decimals(0);
        ui.add(edit.prefix(name).suffix(" mm"));
    }
}

/// What a pane says in the middle of `rect` when it has nothing else to show there.
pub fn centred_note(ui: &mut Ui, rect: Rect, text: &str) {
    let mut middle = ui.new_child(UiBuilder::new().max_rect(rect));
    let label = Label::new(RichText::new(text).weak()).selectable(false);
    middle.centered_and_justified(|ui| ui.add(label));
}

/// An item of a context menu that copies a text. The text is made when it is clicked, since
/// the menu is laid out every frame that it is open.
pub fn copy_item(ui: &mut Ui, label: &str, text: impl FnOnce() -> String) {
    if ui.button(label).clicked() {
        ui.copy_text(text());
        ui.close();
    }
}

/// How far each level of a tree is indented. The triangle of a branch has this much room.
const INDENT: f32 = 14.0;

/// Begins a row of a tree in `rect`: paints the triangle of a branch that is open or closed,
/// and returns where the content of a row at `depth` starts, with or without a triangle.
pub fn tree_indent(ui: &Ui, rect: Rect, depth: usize, open: Option<bool>, color: Color32) -> f32 {
    let left = rect.left() + INDENT * depth as f32;
    if let Some(open) = open {
        icons::disclosure(ui.painter(), pos2(left + 4.0, rect.center().y), open, color);
    }
    left + INDENT
}

/// A name in a tree, painted into the cell `ui`. The row it is in handles the clicks.
pub fn tree_cell(ui: &Ui, depth: usize, open: Option<bool>, name: &str, font: &FontId, color: Color32) {
    let rect = ui.max_rect();
    let at = pos2(tree_indent(ui, rect, depth, open, color), rect.center().y);
    ui.painter().text(at, Align2::LEFT_CENTER, name, font.clone(), color);
}
