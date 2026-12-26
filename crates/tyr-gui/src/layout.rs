//! The arrangement of the panes, in the main window and in windows of their own: the default
//! one, what can be changed about it, and reading and writing it as TOML so that it survives a
//! restart.
//!
//! ```toml
//! root = { row = [{ column = ["field", "plots"], shares = [0.68, 0.32] }, { tabs = ["logs", "config"], active = 0 }], shares = [0.6, 0.4] }
//! hidden = ["sessions", "plots"]
//! windows = [{ root = { tabs = ["plots"], active = 0 }, size = [800.0, 600.0], at = [1920.0, 0.0] }]
//! ```
//!
//! Every pane has a place in the main window, also while it is somewhere else: it is hidden
//! there, and that is where it comes back to.

use egui::{Pos2, Rect, Vec2};
use egui_tiles::{Container, Linear, LinearDir, Tabs, Tile, TileId, Tiles, Tree};
use toml_edit::{Array, InlineTable, Table, Value, value};

use crate::panes::Pane;
use crate::settings;

const TREE_ID: &str = "dock";
/// A window of panes is at least this large.
pub const LEAST: Vec2 = egui::vec2(480.0, 360.0);
/// A drop nearer to an edge than this part of the group's size puts the pane beside the group.
const EDGE: f32 = 0.25;

pub struct Layout {
    pub main: Tree<Pane>,
    pub windows: Vec<Window>,
    /// As [`Window::focused`], for the main window.
    pub main_focused: f64,
    /// The number of the next window.
    next: u64,
    /// The system cannot have more windows that work (see `crate::on_wayland`), so none is opened.
    pub only_main: bool,
}

/// A window beside the main one, with a dock of its own.
pub struct Window {
    /// What tells it from the others. Not used again while the program runs.
    pub id: u64,
    pub tree: Tree<Pane>,
    /// Where it opens. It stays as it is while the window is open, or the window would be put
    /// back whenever somebody moves it.
    pub opens: Place,
    /// Where it is.
    pub now: Place,
    /// Where it has to be put. It is not known before the window is there on what scale its screen
    /// is, and so what its points are.
    pub moves: Option<Pos2>,
    /// It has been drawn.
    pub shown: bool,
    /// When it had the focus last, in egui's time: the later, the further in front it is.
    pub focused: f64,
    /// A pane in it was asked for, so it has to come to the front.
    pub raise: bool,
    /// As `App::busy`, for this window.
    pub busy: bool,
}

/// Where a window is on the screens.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Place {
    /// In the units that are common to all screens (see `dock::Area`). `None` leaves it to the system.
    pub at: Option<Pos2>,
    /// In the window's own points.
    pub size: Vec2,
    pub maximized: bool,
}

/// Where in a dock a pane is dropped: on which group of tabs, and among its tabs or beside it.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Spot {
    pub group: TileId,
    pub side: Side,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Side {
    Tabs,
    Left,
    Right,
    Above,
    Below,
}

impl Layout {
    pub fn is_visible(&self, pane: Pane) -> bool {
        self.window_of(pane).is_some() || is_visible(&self.main, pane)
    }

    pub fn is_in_main(&self, pane: Pane) -> bool {
        is_visible(&self.main, pane)
    }

    /// Whether a window beside the main one has no other pane, and so goes with this one.
    pub fn is_alone(&self, pane: Pane) -> bool {
        self.window_of(pane).is_some_and(|window| panes(&self.windows[window].tree).len() == 1)
    }

    /// The window that has `pane`, if it is not the main one.
    fn window_of(&self, pane: Pane) -> Option<usize> {
        self.windows.iter().position(|window| window.tree.tiles.find_pane(&pane).is_some())
    }

    /// Shows a pane and brings its tab, and the window it is in, to the front.
    pub fn focus(&mut self, pane: Pane) {
        let Some(window) = self.window_of(pane) else { return focus(&mut self.main, pane) };
        let window = &mut self.windows[window];
        window.raise = true;
        focus(&mut window.tree, pane);
    }

    /// Hides a pane wherever it is. It comes back in the main window.
    pub fn hide(&mut self, pane: Pane) {
        self.take(pane);
        set_visible(&mut self.main, pane, false);
    }

    /// Puts panes that have a window of their own back to where they were in the main one.
    pub fn dock(&mut self, panes: &[Pane]) {
        for pane in panes {
            self.take(*pane);
            focus(&mut self.main, *pane);
        }
    }

    /// Back to how it is on a first run.
    pub fn reset(&mut self) {
        self.main = default_main();
        self.windows.clear();
    }

    /// Puts the panes of all windows back.
    pub fn gather(&mut self) {
        while let Some(window) = self.windows.last() {
            self.dock(&panes(&window.tree));
        }
    }

    /// Opens a window with `panes` as tabs, `front` in front.
    pub fn open(&mut self, panes: &[Pane], front: Pane, place: Place) {
        if self.only_main || panes.is_empty() {
            return;
        }
        for pane in panes {
            self.hide(*pane);
        }
        let mut tiles = Tiles::default();
        let children: Vec<TileId> = panes.iter().map(|pane| tiles.insert_pane(*pane)).collect();
        let root = tiles.insert_tab_tile(children);
        self.add(root, tiles, Place { size: place.size.max(LEAST), ..place });
        let last = self.windows.len() - 1;
        focus(&mut self.windows[last].tree, front);
    }

    /// Moves `panes` to `spot` in a window, or in the main one for `None`.
    pub fn put(&mut self, panes: &[Pane], front: Pane, window: Option<u64>, spot: Spot) {
        let is_there = |tree: &Tree<Pane>| tree.tiles.get_container(spot.group).is_some();
        let known = match window {
            None => is_there(&self.main),
            Some(id) => self.windows.iter().any(|window| window.id == id && is_there(&window.tree)),
        };
        if !known {
            return;
        }
        for pane in panes {
            self.hide(*pane);
        }
        let tree = match window {
            None => &mut self.main,
            // Still there: only a window that has lost its last pane goes, and it had none of these.
            Some(id) => match self.windows.iter_mut().find(|window| window.id == id) {
                Some(window) => &mut window.tree,
                None => return self.dock(panes),
            },
        };
        insert(tree, panes, spot);
        focus(tree, front);
    }

    /// Takes a pane out of the window it is in, and the window away with its last pane.
    fn take(&mut self, pane: Pane) {
        let Some(at) = self.window_of(pane) else { return };
        let tree = &mut self.windows[at].tree;
        if let Some(tile) = tree.tiles.find_pane(&pane) {
            tree.remove_recursively(tile);
        }
        if panes(tree).is_empty() {
            self.windows.remove(at);
        }
    }

    fn add(&mut self, root: TileId, tiles: Tiles<Pane>, place: Place) {
        self.windows.push(Window::new(self.next, root, tiles, place));
        self.next += 1;
    }
}

impl Window {
    fn new(id: u64, root: TileId, tiles: Tiles<Pane>, place: Place) -> Self {
        let tree = Tree::new(egui::Id::unique((TREE_ID, id)), root, tiles);
        Self {
            id,
            tree,
            opens: place,
            now: place,
            moves: place.at,
            shown: false,
            focused: 0.0,
            raise: false,
            busy: false,
        }
    }

    pub fn viewport(&self) -> egui::ViewportId {
        viewport(Some(self.id))
    }
}

/// What egui calls a window of the layout; `None` is the main one.
pub fn viewport(window: Option<u64>) -> egui::ViewportId {
    window.map_or(egui::ViewportId::ROOT, |id| egui::ViewportId::from_hash_of(("panes", id)))
}

/// The panes of a dock, in the order of [`Pane::ALL`].
pub fn panes(tree: &Tree<Pane>) -> Vec<Pane> {
    Pane::ALL.into_iter().filter(|pane| tree.tiles.find_pane(pane).is_some()).collect()
}

/// The panes that are shown in `tile`, in the order of the tabs, and the one in front.
pub fn panes_in(tree: &Tree<Pane>, tile: TileId) -> (Vec<Pane>, Option<Pane>) {
    fn collect(tree: &Tree<Pane>, tile: TileId, panes: &mut Vec<Pane>) {
        match tree.tiles.get(tile).filter(|_| tree.tiles.is_visible(tile)) {
            Some(Tile::Pane(pane)) => panes.push(*pane),
            Some(Tile::Container(container)) => {
                container.children().for_each(|child| collect(tree, *child, panes));
            }
            None => {}
        }
    }
    let mut panes = Vec::new();
    collect(tree, tile, &mut panes);
    let active = match tree.tiles.get_container(tile) {
        Some(Container::Tabs(tabs)) => tabs.active.and_then(|tile| tree.tiles.get_pane(&tile).copied()),
        _ => None,
    };
    let front = active.or(panes.first().copied());
    (panes, front)
}

/// What a pane that is dropped at `point` joins, and the place it will have there. Over a bar of
/// the window that is what is nearest.
pub fn spot_at(tree: &Tree<Pane>, point: Pos2) -> Option<(Spot, Rect)> {
    let all = tree.tiles.rect(tree.root()?)?;
    let point = point.clamp(all.min, all.max);
    let shown = tree.active_tiles();
    let groups = tree.tiles.iter().filter(|(tile, _)| shown.contains(*tile));
    let groups = groups.filter(|(_, tile)| matches!(tile, Tile::Container(Container::Tabs(_))));
    let mut under = groups.filter_map(|(tile, _)| Some((*tile, tree.tiles.rect(*tile)?)));
    // The gaps between the groups belong to one of them.
    let (group, rect) = under.find(|(_, rect)| rect.expand(3.0).contains(point))?;
    let [x, y] = [(point.x - rect.left()) / rect.width(), (point.y - rect.top()) / rect.height()];
    let edges = [(x, Side::Left), (1.0 - x, Side::Right), (y, Side::Above), (1.0 - y, Side::Below)];
    let (distance, side) = edges.into_iter().min_by(|a, b| a.0.total_cmp(&b.0))?;
    // The bar with the tabs is at the upper edge, and a tab is dropped there to join them.
    let on_tabs = point.y < rect.top() + crate::dock::TAB_BAR;
    let side = if distance > EDGE || on_tabs { Side::Tabs } else { side };
    let place = match side {
        Side::Tabs => rect,
        Side::Left => rect.split_left_right_at_fraction(0.5).0,
        Side::Right => rect.split_left_right_at_fraction(0.5).1,
        Side::Above => rect.split_top_bottom_at_fraction(0.5).0,
        Side::Below => rect.split_top_bottom_at_fraction(0.5).1,
    };
    Some((Spot { group, side }, place))
}

/// Puts panes where they are dropped. One that has a place in the tree leaves it.
fn insert(tree: &mut Tree<Pane>, panes: &[Pane], spot: Spot) {
    let group = match spot.side {
        Side::Tabs => spot.group,
        Side::Left | Side::Right | Side::Above | Side::Below => {
            let new = tree.tiles.insert_new(Tile::Container(Tabs::default().into()));
            // The two go into a container that takes the group's number, so that whatever the
            // group was in has it at the same place and with the same share.
            let Some(old) = tree.tiles.remove(spot.group) else { return };
            let old = tree.tiles.insert_new(old);
            let (dir, children) = match spot.side {
                Side::Left => (LinearDir::Horizontal, vec![new, old]),
                Side::Right | Side::Tabs => (LinearDir::Horizontal, vec![old, new]),
                Side::Above => (LinearDir::Vertical, vec![new, old]),
                Side::Below => (LinearDir::Vertical, vec![old, new]),
            };
            tree.tiles.insert(spot.group, Tile::Container(Linear::new(dir, children).into()));
            new
        }
    };
    for pane in panes {
        let tile = tree.tiles.find_pane(pane).unwrap_or_else(|| tree.tiles.insert_pane(*pane));
        tree.move_tile_to_container(tile, group, usize::MAX, false);
        tree.tiles.set_visible(tile, true);
    }
}

pub fn default() -> Layout {
    with_main(default_main())
}

fn with_main(main: Tree<Pane>) -> Layout {
    Layout { main, windows: Vec::new(), main_focused: 0.0, next: 0, only_main: false }
}

/// The layout of a first run, in shares of the window so that it fits any size: the field
/// with the logs and the plots under it on the left, two groups of tabs on the right.
fn default_main() -> Tree<Pane> {
    let mut tiles = Tiles::default();
    let mut pane = |pane| tiles.insert_pane(pane);
    let (field, plots) = (pane(Pane::Field), pane(Pane::Plots));
    let (logs, inspector) = (pane(Pane::Logs), pane(Pane::Inspector));
    let (sessions, filter, config) = (pane(Pane::Sessions), pane(Pane::Filter), pane(Pane::Config));
    let (robots, plays) = (pane(Pane::Robots), pane(Pane::Plays));
    let (simulator, gc) = (pane(Pane::Simulator), pane(Pane::GameController));
    // Both need room, and nobody draws a play during a game.
    let field = tiles.insert_tab_tile(vec![field, plays]);
    let below = tiles.insert_tab_tile(vec![logs, plots]);
    let left = linear(&mut tiles, LinearDir::Vertical, &[(field, 0.7), (below, 0.3)]);
    let upper = tiles.insert_tab_tile(vec![robots, sessions, simulator, gc]);
    let lower = tiles.insert_tab_tile(vec![config, filter, inspector]);
    let right = linear(&mut tiles, LinearDir::Vertical, &[(upper, 0.5), (lower, 0.5)]);
    let root = linear(&mut tiles, LinearDir::Horizontal, &[(left, 0.62), (right, 0.38)]);
    Tree::new(egui::Id::unique(TREE_ID), root, tiles)
}

fn linear(tiles: &mut Tiles<Pane>, dir: LinearDir, children: &[(TileId, f32)]) -> TileId {
    let mut linear = Linear::new(dir, children.iter().map(|(child, _)| *child).collect());
    for (child, share) in children {
        linear.shares.set_share(*child, *share);
    }
    tiles.insert_container(linear)
}

pub fn save(layout: &Layout, out: &mut Table) {
    let main = &layout.main;
    let root_of = |tree: &Tree<Pane>| tree.root.and_then(|root| tile_value(&tree.tiles, root));
    if let Some(root) = root_of(main) {
        out["root"] = value(root);
    }
    let hidden = Pane::ALL.into_iter().filter(|pane| !is_visible(main, *pane));
    out["hidden"] = value(Array::from_iter(hidden.map(Pane::key)));
    let pair = |x: f32, y: f32| Array::from_iter([f64::from(x), f64::from(y)]);
    let windows = layout.windows.iter().filter_map(|window| {
        let mut table = InlineTable::new();
        table.insert("root", root_of(&window.tree)?);
        table.insert("size", pair(window.now.size.x, window.now.size.y).into());
        if let Some(at) = window.now.at {
            table.insert("at", pair(at.x, at.y).into());
        }
        if window.now.maximized {
            table.insert("maximized", true.into());
        }
        Some(Value::from(table))
    });
    let windows = Array::from_iter(windows);
    if !windows.is_empty() {
        out["windows"] = value(windows);
    }
}

fn tile_value(tiles: &Tiles<Pane>, id: TileId) -> Option<Value> {
    let children = |children: &[TileId]| -> Array {
        children.iter().filter_map(|child| tile_value(tiles, *child)).collect()
    };
    Some(match tiles.get(id)? {
        Tile::Pane(pane) => pane.key().into(),
        Tile::Container(Container::Tabs(tabs)) => {
            let mut table = InlineTable::new();
            table.insert("tabs", children(&tabs.children).into());
            let active =
                tabs.active.and_then(|active| tabs.children.iter().position(|child| *child == active));
            table.insert("active", (active.unwrap_or(0) as i64).into());
            table.into()
        }
        Tile::Container(Container::Linear(linear)) => {
            let key = match linear.dir {
                LinearDir::Horizontal => "row",
                LinearDir::Vertical => "column",
            };
            let mut table = InlineTable::new();
            table.insert(key, children(&linear.children).into());
            let shares = linear.children.iter().map(|child| f64::from(linear.shares[*child]));
            table.insert("shares", Array::from_iter(shares).into());
            table.into()
        }
        // The viewer never makes a grid; one that appears anyway is kept as a row.
        Tile::Container(Container::Grid(grid)) => {
            let mut table = InlineTable::new();
            table.insert("row", children(&grid.children().copied().collect::<Vec<_>>()).into());
            table.into()
        }
    })
}

/// The saved layout, or the default when there is none or it cannot be read. A pane the
/// saved layout does not know, because it is newer than the layout, joins the first group of
/// tabs instead of being lost.
pub fn load(table: &Table) -> Layout {
    let mut layout = with_main(load_main(table));
    let saved = table.get("windows").and_then(|windows| windows.as_array());
    let mut used = Vec::new();
    for window in saved.into_iter().flatten().filter_map(Value::as_inline_table) {
        let mut tiles = Tiles::default();
        let root = window.get("root").and_then(|root| build(root, &mut tiles, &mut used));
        let Some(root) = root else { continue };
        let pair = |key: &str| {
            let numbers = window.get(key).and_then(Value::as_array)?;
            let mut numbers = numbers.iter().filter_map(settings::number).map(|number| number as f32);
            let pair = egui::vec2(numbers.next()?, numbers.next()?);
            pair.is_finite().then_some(pair)
        };
        let place = Place {
            at: pair("at").map(Vec2::to_pos2),
            size: pair("size").unwrap_or(LEAST).clamp(LEAST, Vec2::splat(10_000.0)),
            maximized: window.get("maximized").and_then(Value::as_bool).unwrap_or(false),
        };
        layout.add(root, tiles, place);
    }
    for pane in used {
        set_visible(&mut layout.main, pane, false);
    }
    layout
}

fn load_main(table: &Table) -> Tree<Pane> {
    let mut tiles = Tiles::default();
    let mut used = Vec::new();
    let root = table
        .get("root")
        .and_then(|root| root.as_value())
        .and_then(|root| build(root, &mut tiles, &mut used));
    let Some(root) = root else { return default_main() };
    let mut tree = Tree::new(egui::Id::unique(TREE_ID), root, tiles);
    for pane in Pane::ALL.into_iter().filter(|pane| !used.contains(pane)) {
        add_pane(&mut tree, pane);
    }
    for pane in settings::get_strs(table, "hidden").filter_map(Pane::from_key) {
        set_visible(&mut tree, pane, false);
    }
    tree
}

fn build(value: &Value, tiles: &mut Tiles<Pane>, used: &mut Vec<Pane>) -> Option<TileId> {
    if let Some(key) = value.as_str() {
        let pane = Pane::from_key(key).filter(|pane| !used.contains(pane))?;
        used.push(pane);
        return Some(tiles.insert_pane(pane));
    }
    let table = value.as_inline_table()?;
    let mut children = |key: &str| -> Option<Vec<TileId>> {
        let children: Vec<TileId> =
            table.get(key)?.as_array()?.iter().filter_map(|child| build(child, tiles, used)).collect();
        (!children.is_empty()).then_some(children)
    };
    if let Some(children) = children("tabs") {
        let active = table.get("active").and_then(Value::as_integer).unwrap_or(0);
        let mut tabs = Tabs::new(children);
        tabs.active = tabs.children.get(active as usize).or(tabs.children.first()).copied();
        return Some(tiles.insert_container(tabs));
    }
    let (dir, children) = match children("row") {
        Some(children) => (LinearDir::Horizontal, children),
        None => (LinearDir::Vertical, children("column")?),
    };
    let mut linear = Linear::new(dir, children);
    let shares = table.get("shares").and_then(Value::as_array);
    let shares = shares.into_iter().flatten().map(|share| settings::number(share).unwrap_or(1.0) as f32);
    // Shares that are not all there, because a child was dropped, would go to the wrong ones.
    let shares: Vec<f32> = shares.collect();
    if shares.len() == linear.children.len() {
        for (child, share) in linear.children.clone().into_iter().zip(shares) {
            linear.shares.set_share(child, share.clamp(0.01, 100.0));
        }
    }
    Some(tiles.insert_container(linear))
}

/// Adds a pane to the first group of tabs, or beside the root when there is none.
fn add_pane(tree: &mut Tree<Pane>, pane: Pane) {
    let id = tree.tiles.insert_pane(pane);
    let tabs = tree.tiles.iter_mut().find_map(|(_, tile)| match tile {
        Tile::Container(Container::Tabs(tabs)) => Some(tabs),
        _ => None,
    });
    match (tabs, tree.root) {
        (Some(tabs), _) => tabs.add_child(id),
        (None, Some(root)) => tree.root = Some(tree.tiles.insert_horizontal_tile(vec![root, id])),
        (None, None) => tree.root = Some(id),
    }
}

fn is_visible(tree: &Tree<Pane>, pane: Pane) -> bool {
    tree.tiles.find_pane(&pane).is_some_and(|id| tree.tiles.is_visible(id))
}

fn set_visible(tree: &mut Tree<Pane>, pane: Pane, visible: bool) {
    if let Some(id) = tree.tiles.find_pane(&pane) {
        tree.tiles.set_visible(id, visible);
    }
}

/// Shows a pane and brings its tab to the front.
fn focus(tree: &mut Tree<Pane>, pane: Pane) {
    set_visible(tree, pane, true);
    tree.make_active(|_, tile| matches!(tile, Tile::Pane(other) if *other == pane));
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The layout as nested text, which is what a round trip must keep.
    fn shape(tree: &Layout) -> String {
        let mut table = Table::new();
        save(tree, &mut table);
        table.to_string()
    }

    #[test]
    fn the_default_has_every_pane_once() {
        let tree = default();
        for pane in Pane::ALL {
            assert!(tree.is_visible(pane), "{pane:?}");
        }
        assert_eq!(tree.main.tiles.tiles().filter(|tile| tile.is_pane()).count(), Pane::ALL.len());
    }

    #[test]
    fn a_layout_survives_a_restart() {
        let mut tree = default();
        tree.hide(Pane::Config);
        tree.focus(Pane::Inspector);
        let place =
            Place { at: Some(egui::pos2(-1920.0, 25.5)), size: egui::vec2(900.0, 700.0), maximized: true };
        tree.open(&[Pane::Plots, Pane::Logs], Pane::Logs, place);
        tree.open(&[Pane::Field], Pane::Field, Place { at: None, maximized: false, ..place });
        let mut table = Table::new();
        save(&tree, &mut table);
        let text = table.to_string();
        assert!(text.contains("shares = [0.6"), "{text}");
        let loaded = load(&text.parse::<toml_edit::DocumentMut>().unwrap());
        assert_eq!(shape(&loaded), text);
        assert!(!loaded.is_visible(Pane::Config));
        assert_eq!(loaded.windows.iter().map(|window| window.opens.at).collect::<Vec<_>>(), [place.at, None]);
        assert_eq!(loaded.windows[0].opens, place);
        assert!(loaded.windows[0].id != loaded.windows[1].id);
    }

    #[test]
    fn a_pane_missing_from_a_saved_layout_is_added() {
        let text = r#"root = { row = ["field", { tabs = ["logs", "no such pane"], active = 5 }], shares = [0.7, 0.3] }"#;
        let tree = load(&text.parse::<toml_edit::DocumentMut>().unwrap());
        for pane in Pane::ALL {
            assert!(tree.main.tiles.find_pane(&pane).is_some(), "{pane:?}");
        }
        assert_eq!(tree.main.tiles.tiles().filter(|tile| tile.is_pane()).count(), Pane::ALL.len());
    }

    #[test]
    fn a_broken_layout_falls_back_to_the_default() {
        for text in ["", "root = 3", "root = { tabs = [] }", r#"root = "nothing""#] {
            let tree = load(&text.parse::<toml_edit::DocumentMut>().unwrap());
            assert_eq!(shape(&tree), shape(&default()), "{text}");
        }
    }

    const PLACE: Place = Place { at: None, size: egui::vec2(500.0, 400.0), maximized: false };

    /// Every pane has one place in the main window, and is shown there or in one window.
    fn check(layout: &Layout) {
        for pane in Pane::ALL {
            let main = panes(&layout.main).iter().filter(|other| **other == pane).count();
            assert_eq!(main, 1, "{pane:?} in the main window");
            let all: Vec<Pane> = layout.windows.iter().flat_map(|window| panes(&window.tree)).collect();
            let elsewhere = all.iter().filter(|other| **other == pane).count();
            assert!(elsewhere + usize::from(is_visible(&layout.main, pane)) <= 1, "{pane:?} is shown twice");
        }
        assert!(layout.windows.iter().all(|window| !panes(&window.tree).is_empty()), "an empty window");
    }

    /// The group of tabs that has `pane` in front.
    fn group_of(tree: &Tree<Pane>, pane: Pane) -> TileId {
        tree.tiles.parent_of(tree.tiles.find_pane(&pane).unwrap()).unwrap()
    }

    #[test]
    fn a_pane_comes_back_to_where_it_was() {
        let mut layout = default();
        layout.focus(Pane::Plots);
        let before = shape(&layout);
        layout.open(&[Pane::Plots], Pane::Plots, PLACE);
        check(&layout);
        assert!(layout.is_visible(Pane::Plots) && !is_visible(&layout.main, Pane::Plots));
        layout.dock(&[Pane::Plots]);
        check(&layout);
        assert!(layout.windows.is_empty());
        assert_eq!(shape(&layout), before);
    }

    #[test]
    fn a_pane_that_is_closed_in_its_window_comes_back_in_the_main_one() {
        let mut layout = default();
        layout.open(&[Pane::Logs, Pane::Plots], Pane::Logs, PLACE);
        layout.hide(Pane::Logs);
        check(&layout);
        assert!(!layout.is_visible(Pane::Logs) && layout.is_visible(Pane::Plots));
        layout.focus(Pane::Logs);
        assert!(is_visible(&layout.main, Pane::Logs));
        assert!(!layout.windows[0].raise);
        layout.focus(Pane::Plots);
        assert!(layout.windows[0].raise, "the pane is in the other window, which may be behind this one");
        layout.hide(Pane::Plots);
        assert!(layout.windows.is_empty());
    }

    #[test]
    fn a_pane_can_be_dropped_at_every_side_of_every_group() {
        for side in [Side::Tabs, Side::Left, Side::Right, Side::Above, Side::Below] {
            // From the main window into another one, from there into the main one, and between two.
            let mut layout = default();
            layout.open(&[Pane::Plots], Pane::Plots, PLACE);
            layout.open(&[Pane::Filter], Pane::Filter, PLACE);
            let [first, second] = [0, 1].map(|at| layout.windows[at].id);
            let spot = |tree: &Tree<Pane>, pane| Spot { group: group_of(tree, pane), side };
            let to = spot(&layout.windows[0].tree, Pane::Plots);
            layout.put(&[Pane::Logs, Pane::Sessions], Pane::Sessions, Some(first), to);
            check(&layout);
            assert_eq!(panes(&layout.windows[0].tree).len(), 3, "{side:?}");

            let to = spot(&layout.windows[1].tree, Pane::Filter);
            layout.put(&[Pane::Plots], Pane::Plots, Some(second), to);
            check(&layout);

            let to = spot(&layout.main, Pane::Robots);
            layout.put(&[Pane::Filter, Pane::Plots], Pane::Plots, None, to);
            check(&layout);
            assert_eq!(layout.windows.len(), 1, "{side:?}: the window that lost its panes is still there");
            assert!(is_visible(&layout.main, Pane::Plots));
            let together = group_of(&layout.main, Pane::Plots) == group_of(&layout.main, Pane::Robots);
            assert_eq!(together, side == Side::Tabs);
            // Loading leaves out the group that lost its last pane, as the next frame does.
            let loaded = load_text(&shape(&layout));
            check(&loaded);
            assert_eq!(shape(&load_text(&shape(&loaded))), shape(&loaded), "{side:?}");
        }
    }

    fn load_text(text: &str) -> Layout {
        load(&text.parse::<toml_edit::DocumentMut>().unwrap())
    }

    #[test]
    fn a_system_that_has_one_window_gets_no_other() {
        let mut layout = Layout { only_main: true, ..default() };
        let before = shape(&layout);
        layout.open(&[Pane::Plots], Pane::Plots, PLACE);
        assert!(layout.windows.is_empty());
        assert_eq!(shape(&layout), before);
    }

    #[test]
    fn a_drop_on_a_group_that_is_gone_changes_nothing() {
        let mut layout = default();
        layout.open(&[Pane::Plots], Pane::Plots, PLACE);
        let before = shape(&layout);
        let spot = Spot { group: group_of(&layout.main, Pane::Robots), side: Side::Left };
        layout.put(&[Pane::Logs], Pane::Logs, Some(77), spot);
        assert_eq!(shape(&layout), before);
        check(&layout);
    }

    #[test]
    fn saved_windows_that_make_no_sense_lose_no_pane() {
        let text = r#"
            root = { tabs = ["field", "logs", "plots"], active = 0 }
            windows = [
                3,
                { size = [1.0, 2.0] },
                { root = { tabs = ["logs", "no such pane"] }, size = [nan, 5.0], at = [1.0] },
                { root = { tabs = ["logs", "plots"] }, size = [1e30, 5.0] },
                { root = { tabs = ["plots"] } },
            ]"#;
        let layout = load_text(text);
        check(&layout);
        assert_eq!(layout.windows.len(), 2);
        assert_eq!(layout.windows[0].opens, Place { at: None, size: LEAST, maximized: false });
        assert_eq!(layout.windows[1].opens.size, egui::vec2(10_000.0, LEAST.y));
    }
}
