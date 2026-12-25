//! Where the field is on the screen. The screen is in egui points with y down, the field in
//! mm with y up.

use base::Vec2;
use egui::{Pos2, Rect};

/// How far from the field's centre the middle of the view can be moved, mm per axis.
const MAX_OFFSET: f32 = 20_000.0;
/// Points per mm that the wheel stops at: 100 m fill a window, and a robot fills one.
const MIN_SCALE: f32 = 0.01;
const MAX_SCALE: f32 = 5.0;
/// Free space around a fitted field, as a share of the pane.
const MARGIN: f32 = 0.03;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Camera {
    /// The point of the field in the middle of the view.
    pub center: Vec2,
    /// Points per mm.
    pub scale: f32,
    /// The view is turned half a turn, as from the other side of the field.
    pub flip: bool,
}

impl Default for Camera {
    fn default() -> Self {
        Self { center: Vec2::ZERO, scale: 0.1, flip: false }
    }
}

impl Camera {
    /// 1, or -1 when the view is flipped: what a direction on the field is multiplied with.
    pub fn sign(&self) -> f32 {
        if self.flip { -1.0 } else { 1.0 }
    }

    pub fn to_screen(&self, view: Rect, point: Vec2) -> Pos2 {
        let offset = (point - self.center) * self.sign() * self.scale;
        view.center() + egui::vec2(offset.x, -offset.y)
    }

    pub fn to_field(&self, view: Rect, pos: Pos2) -> Vec2 {
        let offset = pos - view.center();
        self.center + Vec2::new(offset.x, -offset.y) * self.sign() / self.scale
    }

    /// Shows all of an area that reaches `half` to every side of the field's centre.
    pub fn fit(&mut self, view: Rect, half: Vec2) {
        let room = view.size() * (0.5 * (1.0 - 2.0 * MARGIN));
        // A pane can be squeezed to nothing. It is fitted again once it has a size.
        let scale = (room.x / half.x.max(1.0)).min(room.y / half.y.max(1.0));
        self.center = Vec2::ZERO;
        self.scale = scale.clamp(0.001, MAX_SCALE);
    }

    /// Zooms by `factor` and keeps what is under `pos` there.
    pub fn zoom_about(&mut self, view: Rect, pos: Pos2, factor: f32) {
        let under = self.to_field(view, pos);
        self.scale *= factor;
        self.limit();
        self.center += under - self.to_field(view, pos);
        self.limit();
    }

    /// Moves the picture by `delta` points.
    pub fn pan(&mut self, delta: egui::Vec2) {
        self.center -= Vec2::new(delta.x, -delta.y) * self.sign() / self.scale;
        self.limit();
    }

    /// Brings values from the settings file or a wild scroll back into the allowed range.
    pub fn limit(&mut self) {
        let fallback = Self::default();
        if !self.scale.is_finite() {
            self.scale = fallback.scale;
        }
        if !self.center.is_finite() {
            self.center = fallback.center;
        }
        self.scale = self.scale.clamp(MIN_SCALE, MAX_SCALE);
        self.center = self.center.clamp(Vec2::splat(-MAX_OFFSET), Vec2::splat(MAX_OFFSET));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::pos2;

    const VIEW: Rect = Rect { min: pos2(100.0, 50.0), max: pos2(1100.0, 650.0) };

    fn close(a: Vec2, b: Vec2) -> bool {
        a.distance(b) < 0.05
    }

    #[test]
    fn a_fitted_field_is_whole_and_centred() {
        let half = Vec2::new(6700.0, 5200.0);
        for flip in [false, true] {
            let mut camera = Camera { center: Vec2::new(300.0, 1.0), scale: 3.0, flip };
            camera.fit(VIEW, half);
            let corners = [camera.to_screen(VIEW, half), camera.to_screen(VIEW, -half)];
            assert!(corners.iter().all(|corner| VIEW.shrink(5.0).contains(*corner)), "{corners:?}");
            assert_eq!(camera.to_screen(VIEW, Vec2::ZERO), VIEW.center());
            // It fills the pane in one direction.
            assert!((corners[0].y - corners[1].y).abs() > 0.9 * VIEW.height());
        }
    }

    #[test]
    fn a_pane_without_a_size_does_not_break_the_camera() {
        let mut camera = Camera::default();
        camera.fit(Rect::from_min_size(VIEW.min, egui::Vec2::ZERO), Vec2::new(6700.0, 5200.0));
        assert!(camera.scale > 0.0 && camera.to_field(VIEW, VIEW.min).is_finite());
    }

    #[test]
    fn screen_and_field_undo_each_other() {
        for flip in [false, true] {
            let camera = Camera { center: Vec2::new(-1200.0, 700.0), scale: 0.25, flip };
            for pos in [VIEW.min, VIEW.max, pos2(400.0, 77.0)] {
                assert!(camera.to_screen(VIEW, camera.to_field(VIEW, pos)).distance(pos) < 1e-2);
            }
        }
    }

    #[test]
    fn zooming_keeps_the_point_under_the_pointer() {
        for flip in [false, true] {
            let mut camera = Camera { center: Vec2::new(500.0, -200.0), scale: 0.1, flip };
            let pos = pos2(300.0, 500.0);
            let under = camera.to_field(VIEW, pos);
            for factor in [1.3, 1.02, 0.4, 5.0] {
                camera.zoom_about(VIEW, pos, factor);
                assert!(close(camera.to_field(VIEW, pos), under), "flip {flip}, {factor}");
            }
        }
    }

    #[test]
    fn zoom_stops_at_its_limits() {
        let mut camera = Camera::default();
        camera.zoom_about(VIEW, VIEW.center(), 1e9);
        assert_eq!(camera.scale, MAX_SCALE);
        camera.zoom_about(VIEW, VIEW.center(), 0.0);
        assert_eq!(camera.scale, MIN_SCALE);
        camera.zoom_about(VIEW, VIEW.center(), f32::NAN);
        assert!(camera.scale.is_finite() && camera.center.is_finite());
    }

    #[test]
    fn dragging_moves_the_field_with_the_pointer() {
        for flip in [false, true] {
            let mut camera = Camera { flip, ..Default::default() };
            let (from, delta) = (pos2(300.0, 300.0), egui::vec2(40.0, -25.0));
            let grabbed = camera.to_field(VIEW, from);
            camera.pan(delta);
            assert!(close(camera.to_field(VIEW, from + delta), grabbed));
        }
    }

    #[test]
    fn flipping_turns_the_view_half_a_turn() {
        let camera = Camera { center: Vec2::ZERO, scale: 0.1, flip: false };
        let flipped = Camera { flip: true, ..camera };
        let point = Vec2::new(1000.0, 500.0);
        // +x is right and +y is up, or the other way around.
        assert_eq!(camera.to_screen(VIEW, point), VIEW.center() + egui::vec2(100.0, -50.0));
        assert_eq!(flipped.to_screen(VIEW, point), VIEW.center() + egui::vec2(-100.0, 50.0));
    }
}
