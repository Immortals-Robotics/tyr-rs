//! The docks of the main window and of the windows beside it: how they look, and how a pane gets
//! from one to another. `egui_tiles` moves tabs within one dock; what goes on outside of the
//! window that a tab is dragged from is done here.

use egui::{Color32, LayerId, Pos2, Rect, Stroke, Ui, Vec2, vec2};
use egui_tiles::{Tile, TileId, Tiles, Tree, UiResponse};

use crate::layout::{self, Layout, Place};
use crate::panes::{self, Cx, Pane, Panes};
use crate::theme;
use crate::widgets::icons;

/// The height of the bar with the tabs of a group.
pub const TAB_BAR: f32 = 26.0;

/// What a person asked for in a dock. Done after all of them are drawn.
enum Edit {
    Hide(Pane),
    /// Into a window of its own, as large as it is.
    Open(Pane, Vec2),
    /// Back into the main window, all of them.
    Dock(Vec<Pane>),
}

/// Tabs that are dragged and are outside the window they come from.
pub struct Carried {
    from: Option<u64>,
    panes: Vec<Pane>,
    front: Pane,
    size: Vec2,
    /// The pointer, in the units that are common to all screens (see [`Area`]).
    at: Pos2,
    dropped: bool,
}

/// Shows the panes of all windows in one frame, and gives each the frame's context.
pub struct Dock<'a, 'b> {
    pub cx: &'a mut Cx<'b>,
    pub panes: &'a mut Panes,
    /// What was carried at the end of the last frame.
    carried: Option<Carried>,
    now: Option<Carried>,
    edits: Vec<Edit>,
    /// The window that is being drawn.
    window: Option<u64>,
    /// The dragged tab is outside of it, so it is not going to be dropped in it.
    outside: bool,
}

impl<'a, 'b> Dock<'a, 'b> {
    pub fn new(cx: &'a mut Cx<'b>, panes: &'a mut Panes, carried: Option<Carried>) -> Self {
        Self { cx, panes, carried, now: None, edits: Vec::new(), window: None, outside: false }
    }

    /// Shows the dock of one window; `None` is the main one.
    pub fn show(&mut self, ui: &mut Ui, tree: &mut Tree<Pane>, window: Option<u64>) {
        self.window = window;
        let dragged = tree.dragged_id(ui.ctx());
        let pointer = ui.input(|input| input.pointer.interact_pos());
        let outside = dragged.zip(pointer).filter(|(_, at)| !ui.ctx().viewport_rect().contains(*at));
        self.outside = outside.is_some();
        let dropped = self.outside && ui.input(|input| input.pointer.any_released());
        // The dock drops a tab on what is nearest, also when it is let go outside of the window.
        let before = dropped.then(|| tree.clone());
        if let Some((tile, at)) = outside {
            let (panes, front) = layout::panes_in(tree, tile);
            // A tab that is not in front has no size of its own.
            let rect = tree.tiles.rect(tile).or_else(|| tree.tiles.rect(tree.tiles.parent_of(tile)?));
            if let (Some(front), Some(area)) = (front, Area::of(ui.ctx(), window)) {
                let size = rect.map_or(Vec2::ZERO, |rect| rect.size());
                self.now =
                    Some(Carried { from: window, panes, front, size, at: area.to_screens(at), dropped });
            }
        }
        tree.ui(self, ui);
        if let Some(before) = before {
            *tree = before;
        }
        self.show_target(ui, tree);
    }

    /// Where the tabs go that are carried over this window from another one.
    fn show_target(&self, ui: &Ui, tree: &Tree<Pane>) {
        let Some(carried) = &self.carried else { return };
        if carried.from == self.window {
            return;
        }
        let Some(point) = Area::of(ui.ctx(), self.window).and_then(|area| area.point(carried.at)) else {
            return;
        };
        if let Some((_, rect)) = layout::spot_at(tree, point) {
            let layer = LayerId::new(egui::Order::Foreground, egui::Id::unique("dock target"));
            let stroke = Stroke::new(1.0, theme::ACCENT);
            let fill = theme::ACCENT.gamma_multiply(0.25);
            ui.ctx().layer_painter(layer).rect(rect, 1.0, fill, stroke, egui::StrokeKind::Inside);
        }
    }

    /// Asks for the panes of a window that is being closed.
    pub fn close(&mut self, tree: &Tree<Pane>) {
        self.edits.push(Edit::Dock(layout::panes(tree)));
    }

    /// Does what was asked for. Returns what is still carried.
    pub fn finish(self, ctx: &egui::Context, layout: &mut Layout) -> Option<Carried> {
        for edit in self.edits {
            match edit {
                Edit::Hide(pane) => layout.hide(pane),
                Edit::Open(pane, size) => {
                    layout.open(&[pane], pane, Place { at: None, size, maximized: false });
                }
                Edit::Dock(panes) => layout.dock(&panes),
            }
        }
        let carried = self.now?;
        if carried.dropped {
            let_go(ctx, layout, &carried);
            return None;
        }
        // The window under the pointer is drawn before it knows, if it is the main one.
        ctx.request_repaint();
        Some(carried)
    }
}

/// Lets go of the tabs: in the window that is under the pointer, or in a new one.
fn let_go(ctx: &egui::Context, layout: &mut Layout, carried: &Carried) {
    // Which window is in front is not known. The ones beside the main one are the smaller ones,
    // and one that is behind it can hardly be aimed at.
    let windows = layout.windows.iter().map(|window| (Some(window.id), &window.tree));
    let all = windows.chain([(None, &layout.main)]).filter(|(window, _)| *window != carried.from);
    let under = all
        .filter_map(|(window, tree)| {
            let point = Area::of(ctx, window)?.point(carried.at)?;
            Some((window, layout::spot_at(tree, point).map(|(spot, _)| spot)))
        })
        .next();
    match under {
        Some((window, Some(spot))) => layout.put(&carried.panes, carried.front, window, spot),
        // Over a window, but over none of its groups: nothing was meant.
        Some((_, None)) => {}
        None => {
            let Some(area) = Area::of(ctx, carried.from) else { return };
            // The pointer stays on the tab.
            let at = (carried.at.to_vec2() / area.scale - vec2(40.0, 40.0)).to_pos2();
            let source = layout.windows.iter().find(|window| Some(window.id) == carried.from);
            let whole = source.filter(|window| layout::panes(&window.tree).len() == carried.panes.len());
            if let Some(window) = whole {
                ctx.send_viewport_cmd_to(window.viewport(), egui::ViewportCommand::OuterPosition(at));
            } else {
                let place = Place { at: Some(at), size: carried.size, maximized: false };
                layout.open(&carried.panes, carried.front, place);
            }
        }
    }
}

/// Where the inside of a window is on the screens.
///
/// egui gives it in the points of the window, which are not the same length on two screens of
/// different scale. The systems place windows in pixels, and macOS in its own points.
struct Area {
    inner: Rect,
    /// From the points of the window to the common units.
    scale: f32,
}

impl Area {
    /// `None` when the system does not say, as Wayland.
    fn of(ctx: &egui::Context, window: Option<u64>) -> Option<Self> {
        let zoom = ctx.zoom_factor();
        let (inner, native) = ctx.input(|input| {
            let info = input.raw.viewports.get(&layout::viewport(window))?;
            Some((info.inner_rect?, info.native_pixels_per_point.unwrap_or(1.0)))
        })?;
        Some(Self { inner, scale: if cfg!(target_os = "macos") { zoom } else { zoom * native } })
    }

    fn to_screens(&self, point: Pos2) -> Pos2 {
        ((self.inner.min + point.to_vec2()).to_vec2() * self.scale).to_pos2()
    }

    /// A point of the screens in the window's own points, if the window has it.
    fn point(&self, at: Pos2) -> Option<Pos2> {
        let at = (at.to_vec2() / self.scale).to_pos2();
        self.inner.contains(at).then(|| (at - self.inner.min).to_pos2())
    }
}

impl egui_tiles::Behavior<Pane> for Dock<'_, '_> {
    fn pane_ui(&mut self, ui: &mut Ui, _tile: TileId, pane: &mut Pane) -> UiResponse {
        let margin = if *pane == Pane::Field { 0 } else { 8 };
        ui.painter().rect_filled(ui.max_rect(), 0.0, theme::PANE);
        egui::Frame::new().inner_margin(margin).show(ui, |ui| match pane {
            Pane::Field => panes::field::ui(ui, self.cx, &mut self.panes.field),
            Pane::Plots => panes::plots::ui(ui, self.cx, &mut self.panes.plots),
            Pane::Logs => panes::logs::ui(ui, self.cx, &mut self.panes.logs),
            Pane::Filter => panes::filter::ui(ui, self.cx, &mut self.panes.filter),
            Pane::Config => panes::config::ui(ui, self.cx, &mut self.panes.config),
            Pane::Inspector => panes::inspector::ui(ui, self.cx, &mut self.panes.inspector),
            Pane::Sessions => panes::sessions::ui(ui, self.cx, &mut self.panes.sessions),
            Pane::Robots => panes::robots::ui(ui, self.cx, &mut self.panes.robots),
            Pane::Plays => panes::plays::ui(ui, self.cx, &mut self.panes.plays),
        });
        UiResponse::None
    }

    fn tab_title_for_pane(&mut self, pane: &Pane) -> egui::WidgetText {
        icons::with(pane.icon(), pane.title()).into()
    }

    /// The buttons are for the tab in front, once for the group, so that no tab changes its width.
    fn top_bar_right_ui(
        &mut self,
        tiles: &Tiles<Pane>,
        ui: &mut Ui,
        _tile: TileId,
        tabs: &egui_tiles::Tabs,
        _scroll: &mut f32,
    ) {
        let front = tabs.active.and_then(|tile| Some((tile, *tiles.get_pane(&tile)?)));
        let Some((tile, pane)) = front else { return };
        ui.add_space(4.0);
        if icons::cross_button(ui, "Close this pane (the View menu brings it back)").clicked() {
            self.edits.push(Edit::Hide(pane));
        }
        let (sign, hint) = if self.window.is_none() {
            (
                icons::WINDOW,
                "Give this pane a window of its own, for another screen. Or drag its tab out of this window",
            )
        } else {
            (icons::DOCK, "Put this pane back into the main window. Or drag its tab there")
        };
        if icons::quiet_button(ui, sign, hint).clicked() {
            let size = tiles.rect(tile).map_or(Vec2::ZERO, |rect| rect.size());
            self.edits.push(match self.window {
                None => Edit::Open(pane, size),
                Some(_) => Edit::Dock(vec![pane]),
            });
        }
    }

    /// The tab in front is part of the pane below it, and has a line over it.
    fn on_tab_button(
        &mut self,
        tiles: &mut Tiles<Pane>,
        tile: TileId,
        tab: egui::Response,
    ) -> egui::Response {
        let front = tiles.iter().any(|(_, other)| {
            matches!(other, Tile::Container(egui_tiles::Container::Tabs(tabs)) if tabs.active == Some(tile))
        });
        if front {
            let painter = tab.ctx.layer_painter(tab.layer_id).with_clip_rect(tab.interact_rect);
            painter.hline(tab.rect.x_range(), tab.rect.top() + 1.0, Stroke::new(2.0, theme::ACCENT));
        }
        tab
    }

    fn paint_drag_preview(
        &self,
        visuals: &egui::Visuals,
        painter: &egui::Painter,
        parent: Option<Rect>,
        preview: Rect,
    ) {
        if self.outside {
            return;
        }
        let (fill, stroke) = (self.drag_preview_color(visuals), self.drag_preview_stroke(visuals));
        if let Some(parent) = parent {
            painter.rect_stroke(parent, 1.0, stroke, egui::StrokeKind::Inside);
        }
        painter.rect(preview, 1.0, fill, stroke, egui::StrokeKind::Inside);
    }

    fn tab_bar_height(&self, _style: &egui::Style) -> f32 {
        TAB_BAR
    }

    fn tab_title_spacing(&self, _visuals: &egui::Visuals) -> f32 {
        10.0
    }

    fn gap_width(&self, _style: &egui::Style) -> f32 {
        3.0
    }

    fn tab_bar_color(&self, _visuals: &egui::Visuals) -> Color32 {
        theme::BACK
    }

    fn tab_bar_hline_stroke(&self, _visuals: &egui::Visuals) -> Stroke {
        Stroke::NONE
    }

    fn tab_outline_stroke(
        &self,
        _visuals: &egui::Visuals,
        _tiles: &Tiles<Pane>,
        _tile: TileId,
        _state: &egui_tiles::TabState,
    ) -> Stroke {
        Stroke::NONE
    }

    fn tab_bg_color(
        &self,
        _visuals: &egui::Visuals,
        _tiles: &Tiles<Pane>,
        _tile: TileId,
        state: &egui_tiles::TabState,
    ) -> Color32 {
        if state.active { theme::PANE } else { Color32::TRANSPARENT }
    }

    fn tab_text_color(
        &self,
        _visuals: &egui::Visuals,
        _tiles: &Tiles<Pane>,
        _tile: TileId,
        state: &egui_tiles::TabState,
    ) -> Color32 {
        if state.active { theme::TEXT_STRONG } else { theme::TEXT_WEAK }
    }

    fn simplification_options(&self) -> egui_tiles::SimplificationOptions {
        // Every pane keeps a tab, so that it always has a title and a way to close it.
        egui_tiles::SimplificationOptions { all_panes_must_have_tabs: true, ..Default::default() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::{Side, spot_at};

    #[test]
    fn a_point_is_the_same_on_screens_of_different_scale() {
        // A main window on a screen of twice the scale, and another window to its right.
        let main =
            Area { inner: Rect::from_min_size(Pos2::new(10.0, 20.0), vec2(1000.0, 800.0)), scale: 2.0 };
        let other =
            Area { inner: Rect::from_min_size(Pos2::new(2100.0, 0.0), vec2(500.0, 500.0)), scale: 1.0 };
        let at = main.to_screens(Pos2::new(1090.0, 80.0));
        assert_eq!(at, Pos2::new(2200.0, 200.0));
        assert_eq!(other.point(at), Some(Pos2::new(100.0, 200.0)));
        assert_eq!(main.point(at), None);
        assert_eq!(main.point(main.to_screens(Pos2::new(3.0, 4.0))), Some(Pos2::new(3.0, 4.0)));
    }

    /// Draws no pane, only the places they have.
    struct Bare;

    impl egui_tiles::Behavior<Pane> for Bare {
        fn pane_ui(&mut self, _: &mut Ui, _: TileId, _: &mut Pane) -> UiResponse {
            UiResponse::None
        }

        fn tab_title_for_pane(&mut self, pane: &Pane) -> egui::WidgetText {
            pane.title().into()
        }

        fn tab_bar_height(&self, _: &egui::Style) -> f32 {
            TAB_BAR
        }

        fn simplification_options(&self) -> egui_tiles::SimplificationOptions {
            egui_tiles::SimplificationOptions { all_panes_must_have_tabs: true, ..Default::default() }
        }
    }

    #[test]
    fn a_tab_joins_the_group_it_is_dropped_on_or_goes_beside_it() {
        let ctx = crate::testing::context();
        let mut layout = layout::default();
        layout.open(&[Pane::Logs], Pane::Logs, Place { at: None, size: Vec2::ZERO, maximized: false });
        let tree = &mut layout.windows[0].tree;
        let size = vec2(800.0, 600.0);
        let screen_rect = Some(Rect::from_min_size(Pos2::ZERO, size));
        let mut output = ctx.run_ui(egui::RawInput { screen_rect, ..Default::default() }, |ui| {
            tree.ui(&mut Bare, ui);
        });
        output.textures_delta.clear();
        let side = |x, y| spot_at(tree, Pos2::new(x, y)).map(|(spot, _)| spot.side);
        assert_eq!(side(400.0, 300.0), Some(Side::Tabs));
        assert_eq!(side(400.0, 12.0), Some(Side::Tabs), "on the bar with the tabs");
        assert_eq!(side(400.0, 60.0), Some(Side::Above));
        assert_eq!(side(400.0, 590.0), Some(Side::Below));
        assert_eq!(side(20.0, 300.0), Some(Side::Left));
        assert_eq!(side(790.0, 300.0), Some(Side::Right));
        assert_eq!(side(400.0, 640.0), Some(Side::Below), "on the row below the dock");
        let (_, place) = spot_at(tree, Pos2::new(20.0, 300.0)).unwrap();
        assert!(place.width() < size.x * 0.51 && place.height() > size.y * 0.9, "{place:?}");
    }
}
