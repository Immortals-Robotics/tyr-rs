//! Signs: those of the icon font, to be used in any text, the buttons that show only a sign,
//! and a few that are painted as shapes because they must sit on a pixel.

use egui::{Button, Color32, Id, Painter, Pos2, Rect, Response, Sense, Shape, Stroke, Ui, vec2};

macro_rules! signs {
    ($($name:ident = $sign:literal,)*) => {
        $(pub const $name: &str = $sign;)*
        #[cfg(test)]
        pub const ALL: &[&str] = &[$($name),*];
    };
}

// Of Font Awesome 6 Free, solid.
signs! {
    FIELD = "\u{f03d}",
    PLOTS = "\u{f201}",
    LOGS = "\u{f120}",
    FILTER = "\u{f0b0}",
    CONFIG = "\u{f013}",
    INSPECTOR = "\u{f002}",
    SESSIONS = "\u{f1c0}",
    ROBOTS = "\u{f544}",
    PLAYS = "\u{f4d7}",
    SIMULATOR = "\u{f0c3}",
    GAME_CONTROLLER = "\u{f0e3}",
    PLAY = "\u{f04b}",
    STOP = "\u{f04d}",
    PAUSE = "\u{f04c}",
    STEP_BACK = "\u{f048}",
    STEP_FORWARD = "\u{f051}",
    FIT = "\u{f065}",
    FLIP = "\u{f362}",
    WORLD = "\u{f544}",
    REGION = "\u{f565}",
    REFRESH = "\u{f021}",
    RESET = "\u{f2ea}",
    UNDO = "\u{f0e2}",
    REDO = "\u{f2f9}",
    OPEN = "\u{f07c}",
    SAVE = "\u{f0c7}",
    DELETE = "\u{f1f8}",
    COPY = "\u{f0c5}",
    ADD = "\u{f067}",
    DOWN = "\u{f063}",
    HAND = "\u{f256}",
    WARNING = "\u{f071}",
    ERROR = "\u{f06a}",
    INFO = "\u{f05a}",
    BUG = "\u{f188}",
    TRACE = "\u{f54b}",
    LIVE = "\u{f519}",
    REPEAT = "\u{f363}",
    LIST = "\u{f0ca}",
    GROUP = "\u{f5fd}",
    AI = "\u{f2db}",
    WINDOW = "\u{f2d2}",
    DOCK = "\u{f090}",
    AIM = "\u{f05b}",
    DOWNLOAD = "\u{f019}",
    BROWSER = "\u{f35d}",
}

/// All as wide, whatever the sign, and as high as the other buttons.
const BUTTON: egui::Vec2 = vec2(28.0, 22.0);

/// A sign with a word, for buttons and tabs.
pub fn with(sign: &str, text: &str) -> String {
    format!("{sign}  {text}")
}

/// A button that shows only a sign. What it does is in the hint, with the key if it has one.
pub fn button(ui: &mut Ui, sign: &str, hint: &str) -> Response {
    named(ui.add(Button::new(sign).min_size(BUTTON)), None, hint)
}

/// The same without a face, beside the tabs.
pub fn quiet_button(ui: &mut Ui, sign: &str, hint: &str) -> Response {
    named(ui.add(Button::new(sign).frame_when_inactive(false).small().min_size(vec2(22.0, 18.0))), None, hint)
}

/// A sign that is lit while `on`, to be added to a toolbar.
pub fn framed<'a>(on: bool, sign: impl egui::IntoAtoms<'a>) -> Button<'a> {
    Button::selectable(on, sign).frame_when_inactive(true).min_size(BUTTON)
}

pub fn selectable(ui: &mut Ui, on: bool, sign: &str, hint: &str) -> Response {
    named(ui.add(framed(on, sign)), Some(on), hint)
}

/// The same for something that is on or off.
pub fn toggle(ui: &mut Ui, on: &mut bool, sign: &str, hint: &str) -> Response {
    let mut response = selectable(ui, *on, sign, hint);
    if response.clicked() {
        *on = !*on;
        response.mark_changed();
    }
    response
}

/// For a screen reader, a sign from the private part of Unicode is no name.
/// `on` is for a button that shows whether something is on.
pub fn named(response: Response, on: Option<bool>, hint: &str) -> Response {
    response.widget_info(|| {
        let info = egui::WidgetInfo::labeled(egui::accesskit::Role::Button, response.enabled(), hint);
        egui::WidgetInfo { selected: on, ..info }
    });
    response.on_hover_text(hint)
}

/// The triangle of a branch in a tree: pointing down when open, right when closed.
pub fn disclosure(painter: &Painter, center: Pos2, open: bool, color: Color32) {
    let corners = if open {
        [vec2(-4.0, -2.0), vec2(4.0, -2.0), vec2(0.0, 3.0)]
    } else {
        [vec2(-2.0, -4.0), vec2(3.0, 0.0), vec2(-2.0, 4.0)]
    };
    painter.add(Shape::convex_polygon(corners.map(|corner| center + corner).to_vec(), color, Stroke::NONE));
}

/// The arrow beside the title of the column a table is sorted by.
pub fn sort_arrow(painter: &Painter, center: Pos2, descending: bool, color: Color32) {
    let tip = if descending { 3.0 } else { -3.0 };
    let corners = [vec2(-3.5, -tip), vec2(3.5, -tip), vec2(0.0, tip)];
    painter.add(Shape::convex_polygon(corners.map(|corner| center + corner).to_vec(), color, Stroke::NONE));
}

/// A filled dot, such as the one before "LIVE".
pub fn dot(painter: &Painter, center: Pos2, color: Color32) {
    painter.circle_filled(center, 4.0, color);
}

/// A small button that shows a cross: clear this, close this.
pub fn cross_button(ui: &mut Ui, hint: &str) -> Response {
    let (_, response) = ui.allocate_exact_size(vec2(16.0, 16.0), Sense::click());
    cross_on(ui, response, hint)
}

/// The same button in a place that is already laid out, such as the end of a painted row.
pub fn cross_button_at(ui: &Ui, rect: Rect, id: Id, hint: &str) -> Response {
    cross_on(ui, ui.interact(rect, id, Sense::click()), hint)
}

fn cross_on(ui: &Ui, response: Response, hint: &str) -> Response {
    let visuals = ui.visuals();
    let color = if response.hovered() { visuals.strong_text_color() } else { visuals.weak_text_color() };
    let center = response.rect.center();
    for corner in [vec2(3.0, 3.0), vec2(3.0, -3.0)] {
        ui.painter().line_segment([center - corner, center + corner], Stroke::new(1.5, color));
    }
    response.on_hover_text(hint)
}
