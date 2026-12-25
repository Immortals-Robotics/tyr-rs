//! Small signs painted as shapes. The fonts that come with egui have no glyph for most of
//! them, and a missing glyph is drawn as an empty box.

use egui::{Color32, Id, Painter, Pos2, Rect, Response, Sense, Shape, Stroke, Ui, vec2};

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
