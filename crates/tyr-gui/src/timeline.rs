//! Placeholder: the transport and the timeline.

use toml_edit::Table;

use crate::panes::Cx;
use crate::timefmt;
use crate::transport::Mode;

#[derive(Default)]
pub struct State {}

pub fn ui(ui: &mut egui::Ui, cx: &mut Cx<'_>, _state: &mut State) {
    let Some(session) = cx.session else {
        ui.weak("No session open.");
        return;
    };
    ui.horizontal(|ui| {
        let label = if cx.transport.mode == Mode::Paused { "▶" } else { "⏸" };
        if ui.button(label).clicked() {
            cx.transport.toggle(session.range);
        }
        ui.monospace(timefmt::session(cx.transport.cursor, session.range.0));
        ui.weak(format!("of {}", timefmt::session(session.range.1, session.range.0)));
    });
}

pub fn save(_state: &State, _out: &mut Table) {}

pub fn load(_table: &Table) -> State {
    State::default()
}
