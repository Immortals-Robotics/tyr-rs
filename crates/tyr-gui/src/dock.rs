//! The docks of the main window and of the windows beside it: how they look, and how a pane gets
//! from one to another. `egui_tiles` moves tabs within one dock; what goes on outside of the
//! window that a tab is dragged from is done here.

use std::time::{Duration, Instant};

use egui::{Color32, LayerId, Pos2, Rect, Stroke, Ui, Vec2};
use egui_tiles::{Tile, TileId, Tiles, Tree, UiResponse};

use crate::layout::{self, Layout, Place};
use crate::panes::{self, Cx, Pane, Panes};
use crate::theme;
use crate::widgets::icons;

/// The height of the bar with the tabs of a group.
pub const TAB_BAR: f32 = 26.0;

/// What a button does that opens a window or takes one away is done after this long, and nothing
/// that is asked for meanwhile: the second click of a double click must not land on what is under
/// the window that went, or in the one that came.
///
/// The time egui takes for a double click.
const SETTLE: Duration = Duration::from_millis(300);

/// What a person asked for in a dock. Done after all of them are drawn.
enum Edit {
    Hide(Pane),
    /// Into a window of its own, as large as it is.
    Open(Pane, Vec2),
    /// Back into the main window.
    Dock(Pane),
    /// All of a window back into the main one, because the window was closed.
    Close(Vec<Pane>),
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

/// What is remembered of the docks from one frame to the next.
#[derive(Default)]
pub struct Memory {
    carried: Option<Carried>,
    asked: Option<(Edit, Instant)>,
}

/// A window of the layout, and a point in it.
type Target = (Option<u64>, Pos2);

/// Shows the panes of all windows in one frame, and gives each the frame's context.
pub struct Dock<'a, 'b> {
    pub cx: &'a mut Cx<'b>,
    pub panes: &'a mut Panes,
    /// Where what was carried in the last frame would go.
    target: Option<Target>,
    asked: Option<(Edit, Instant)>,
    now: Option<Carried>,
    edits: Vec<Edit>,
    /// The window that is being drawn.
    window: Option<u64>,
    /// The dragged tab is outside of it, so it is not going to be dropped in it.
    outside: bool,
    only_main: bool,
}

impl<'a, 'b> Dock<'a, 'b> {
    pub fn new(
        ctx: &egui::Context,
        cx: &'a mut Cx<'b>,
        panes: &'a mut Panes,
        memory: Memory,
        layout: &Layout,
    ) -> Self {
        let Memory { carried, asked } = memory;
        let target = carried.and_then(|carried| under(ctx, layout, &carried));
        let only_main = layout.only_main;
        Self {
            cx,
            panes,
            target,
            asked,
            now: None,
            edits: Vec::new(),
            window: None,
            outside: false,
            only_main,
        }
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
        let Some((_, point)) = self.target.filter(|(window, _)| *window == self.window) else { return };
        if let Some((_, rect)) = layout::spot_at(tree, point) {
            let layer = LayerId::new(egui::Order::Foreground, egui::Id::unique("dock target"));
            let stroke = Stroke::new(1.0, theme::ACCENT);
            let fill = theme::ACCENT.gamma_multiply(0.25);
            ui.ctx().layer_painter(layer).rect(rect, 1.0, fill, stroke, egui::StrokeKind::Inside);
        }
    }

    /// Asks for the panes of a window that is being closed.
    pub fn close(&mut self, tree: &Tree<Pane>) {
        self.edits.push(Edit::Close(layout::panes(tree)));
    }

    /// Does what was asked for.
    pub fn finish(self, ctx: &egui::Context, layout: &mut Layout) -> Memory {
        let mut asked = self.asked;
        if let Some(left) = settle(layout, &mut asked, self.edits, Instant::now()) {
            ctx.request_repaint_after(left);
        }
        let mut carried = self.now;
        if let Some(dropped) = carried.take_if(|carried| carried.dropped) {
            let_go(ctx, layout, &dropped);
        }
        if carried.is_some() {
            // A window that is drawn before the one the tabs come from learns of them only now.
            ctx.request_repaint();
        }
        Memory { carried, asked }
    }
}

/// Does the edits, or keeps one until [`SETTLE`] is over. Returns how long that is from `now`.
fn settle(
    layout: &mut Layout,
    asked: &mut Option<(Edit, Instant)>,
    edits: Vec<Edit>,
    now: Instant,
) -> Option<Duration> {
    for edit in edits {
        match edit {
            Edit::Close(panes) => layout.dock(&panes),
            // What the pane was in stays, with less in it.
            Edit::Hide(pane) if !layout.is_alone(pane) => layout.hide(pane),
            edit => _ = asked.get_or_insert((edit, now)),
        }
    }
    let (edit, since) = asked.take()?;
    if let Some(left) = SETTLE.checked_sub(now.duration_since(since)).filter(|left| !left.is_zero()) {
        *asked = Some((edit, since));
        return Some(left);
    }
    match edit {
        Edit::Hide(pane) => layout.hide(pane),
        Edit::Open(pane, size) => layout.open(&[pane], pane, Place { at: None, size, maximized: false }),
        Edit::Dock(pane) => layout.dock(&[pane]),
        Edit::Close(panes) => layout.dock(&panes),
    }
    None
}

/// The window that the carried tabs are over. Of two it is the one that had the focus last, which is
/// the best guess at which is in front.
fn under(ctx: &egui::Context, layout: &Layout, carried: &Carried) -> Option<Target> {
    let beside = layout.windows.iter().map(|window| (window.focused, Some(window.id)));
    let mut windows: Vec<_> = beside.chain([(layout.main_focused, None)]).collect();
    windows.sort_by(|a, b| b.0.total_cmp(&a.0));
    let mut others = windows.into_iter().map(|(_, window)| window).filter(|window| *window != carried.from);
    others.find_map(|window| Some((window, Area::of(ctx, window)?.point(carried.at)?)))
}

/// Lets go of the tabs: in the window that is under the pointer, or in a new one.
fn let_go(ctx: &egui::Context, layout: &mut Layout, carried: &Carried) {
    if let Some((window, point)) = under(ctx, layout, carried) {
        let tree = match window {
            None => Some(&layout.main),
            Some(id) => layout.windows.iter().find(|window| window.id == id).map(|window| &window.tree),
        };
        match tree.and_then(|tree| layout::spot_at(tree, point)) {
            Some((spot, _)) => layout.put(&carried.panes, carried.front, window, spot),
            // Only the main window can be empty.
            None => layout.dock(&carried.panes),
        }
        return;
    }
    let Some(area) = Area::of(ctx, carried.from) else { return };
    // The pointer stays on the tab.
    let at = carried.at - Vec2::splat(40.0) * area.scale;
    let source = layout.windows.iter_mut().find(|window| Some(window.id) == carried.from);
    let whole = source.filter(|window| layout::panes(&window.tree).len() == carried.panes.len());
    if let Some(window) = whole {
        window.moves = Some(at);
    } else {
        let place = Place { at: Some(at), size: carried.size, maximized: false };
        layout.open(&carried.panes, carried.front, place);
    }
}

/// Where the inside of a window is on the screens.
///
/// egui gives it in the points of the window, which are not the same length on two screens of
/// different scale. The systems place windows in pixels, and macOS in its own points.
pub struct Area {
    inner: Rect,
    /// From the points of the window to the common units.
    pub scale: f32,
}

impl Area {
    /// `None` when the system does not say: it is minimized, or this is Wayland.
    pub fn of(ctx: &egui::Context, window: Option<u64>) -> Option<Self> {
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
            Pane::Simulator => panes::simulator::ui(ui, self.cx, &mut self.panes.simulator),
            Pane::GameController => panes::gc::ui(ui, self.cx, &mut self.panes.gc),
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
        if self.only_main {
            return;
        }
        let (sign, hint) = if self.window.is_none() {
            let hint =
                "Give this pane a window of its own, for another screen. Or drag its tab out of this window";
            (icons::WINDOW, hint)
        } else {
            (icons::DOCK, "Put this pane back into the main window. Or drag its tab there")
        };
        if icons::quiet_button(ui, sign, hint).clicked() {
            let size = tiles.rect(tile).map_or(Vec2::ZERO, |rect| rect.size());
            self.edits.push(match self.window {
                None => Edit::Open(pane, size),
                Some(_) => Edit::Dock(pane),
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
    use egui::vec2;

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

    /// Gives every group of the layout its place. Each window has its dock in all of it.
    fn draw(layout: &mut Layout, size: Vec2) {
        let windows = layout.windows.iter_mut().map(|window| &mut window.tree);
        for tree in windows.chain([&mut layout.main]) {
            let screen_rect = Some(Rect::from_min_size(Pos2::ZERO, size));
            let ctx = crate::testing::context();
            let mut output = ctx.run_ui(egui::RawInput { screen_rect, ..Default::default() }, |ui| {
                tree.ui(&mut Bare, ui);
            });
            output.textures_delta.clear();
        }
    }

    /// Lets go of `panes`, carried from `from`, at a point of the screens. The windows are where
    /// `places` says, on a screen of the given scale.
    fn drop_at(
        layout: &mut Layout,
        places: &[(Option<u64>, Pos2, f32)],
        from: Option<u64>,
        panes: &[Pane],
        at: Pos2,
    ) {
        let size = vec2(800.0, 600.0);
        draw(layout, size);
        let info = |(window, at, scale): &(Option<u64>, Pos2, f32)| {
            let info = egui::ViewportInfo {
                inner_rect: Some(Rect::from_min_size(*at, size)),
                native_pixels_per_point: Some(*scale),
                ..Default::default()
            };
            (layout::viewport(*window), info)
        };
        let input = egui::RawInput { viewports: places.iter().map(info).collect(), ..Default::default() };
        let carried = Carried { from, panes: panes.to_vec(), front: panes[0], size, at, dropped: true };
        let mut output = egui::Context::default().run_ui(input, |ui| let_go(ui.ctx(), layout, &carried));
        output.textures_delta.clear();
    }

    #[test]
    #[cfg(not(target_os = "macos"))]
    fn a_tab_goes_to_the_window_under_it_or_gets_one_where_it_is_dropped() {
        let mut layout = layout::default();
        // The main window is on a screen of twice the scale, 1600 pixels wide.
        let main = (None, Pos2::ZERO, 2.0);
        drop_at(&mut layout, &[main], None, &[Pane::Plots], Pos2::new(4500.0, 300.0));
        assert_eq!(layout.windows[0].moves, Some(Pos2::new(4420.0, 220.0)), "in pixels, whatever the scale");
        let first = Some(layout.windows[0].id);

        // Into the middle of it.
        let beside = (first, Pos2::new(4000.0, 0.0), 1.0);
        drop_at(&mut layout, &[main, beside], None, &[Pane::Logs], Pos2::new(4400.0, 300.0));
        assert_eq!(layout.windows.len(), 1);
        assert_eq!(layout::panes(&layout.windows[0].tree), [Pane::Plots, Pane::Logs]);

        // All that a window has: it moves, and stays the same window.
        let both = [Pane::Plots, Pane::Logs];
        drop_at(&mut layout, &[main, beside], first, &both, Pos2::new(6000.0, 300.0));
        assert_eq!((layout.windows.len(), Some(layout.windows[0].id)), (1, first));
        assert_eq!(layout.windows[0].moves, Some(Pos2::new(5960.0, 260.0)));

        // Of two windows over each other, the one that had the focus last gets it.
        drop_at(&mut layout, &[main, beside], None, &[Pane::Config], Pos2::new(6000.0, 300.0));
        let over = (Some(layout.windows[1].id), Pos2::new(4000.0, 0.0), 1.0);
        layout.windows[1].focused = 5.0;
        drop_at(&mut layout, &[main, beside, over], None, &[Pane::Filter], Pos2::new(4400.0, 300.0));
        assert_eq!(layout::panes(&layout.windows[1].tree), [Pane::Filter, Pane::Config]);

        // The main window lies over both: a tab does not go to where nobody sees it.
        layout.main_focused = 6.0;
        let covering = (None, Pos2::new(4000.0, 0.0), 1.0);
        let over = Some(layout.windows[1].id);
        drop_at(&mut layout, &[covering, beside], over, &[Pane::Filter], Pos2::new(4400.0, 300.0));
        assert!(layout.is_in_main(Pane::Filter));
    }

    #[test]
    fn a_double_click_opens_or_closes_one_window() {
        let (start, mut layout, mut asked) = (Instant::now(), layout::default(), None);
        let open = |pane| vec![Edit::Open(pane, Vec2::ZERO)];
        assert_eq!(settle(&mut layout, &mut asked, open(Pane::Logs), start), Some(SETTLE));
        // The second click finds the tab that comes to the front.
        assert!(settle(&mut layout, &mut asked, open(Pane::Plots), start + SETTLE / 2).is_some());
        assert!(layout.windows.is_empty());
        assert_eq!(settle(&mut layout, &mut asked, vec![], start + SETTLE), None);
        assert_eq!(layout::panes(&layout.windows[0].tree), [Pane::Logs]);
        assert!(asked.is_none() && layout.is_in_main(Pane::Plots));

        // The window goes with its last pane, so that waits too. Closing the window does not.
        let hide = vec![Edit::Hide(Pane::Logs)];
        assert_eq!(settle(&mut layout, &mut asked, hide, start), Some(SETTLE));
        assert_eq!(layout.windows.len(), 1);
        settle(&mut layout, &mut asked, vec![Edit::Close(vec![Pane::Logs])], start);
        assert!(layout.windows.is_empty() && layout.is_in_main(Pane::Logs));

        let (mut asked, hide) = (None, vec![Edit::Hide(Pane::Config)]);
        assert_eq!(settle(&mut layout, &mut asked, hide, start), None);
        assert!(!layout.is_visible(Pane::Config), "in the main window nothing waits");
    }

    #[test]
    fn a_main_window_without_panes_takes_them_back() {
        let mut layout = layout::default();
        layout.open(&Pane::ALL, Pane::Field, Place { at: None, size: Vec2::ZERO, maximized: false });
        let window = Some(layout.windows[0].id);
        let places = [(None, Pos2::ZERO, 1.0), (window, Pos2::new(4000.0, 0.0), 1.0)];
        drop_at(&mut layout, &places, window, &[Pane::Logs], Pos2::new(400.0, 300.0));
        assert!(layout.is_in_main(Pane::Logs));
        assert_eq!(layout::panes(&layout.windows[0].tree).len(), Pane::ALL.len() - 1);
    }
}
