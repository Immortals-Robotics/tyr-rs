//! Placeholder.

use toml_edit::Table;

use super::Cx;

#[derive(Default)]
pub struct State {}

pub fn ui(ui: &mut egui::Ui, cx: &mut Cx<'_>, _state: &mut State) {
    if cx.session.is_none() {
        return super::no_session(ui);
    }
    ui.weak("Not built yet.");
}

pub fn save(_state: &State, _out: &mut Table) {}

pub fn load(_table: &Table) -> State {
    State::default()
}

/// Frees what the renderer holds on the GPU.
pub fn destroy(_state: &mut State, _gl: &eframe::glow::Context) {}
