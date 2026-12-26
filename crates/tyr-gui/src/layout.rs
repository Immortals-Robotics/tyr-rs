//! The arrangement of the panes in the dock: the default one, and reading and writing it as
//! TOML so that it survives a restart.
//!
//! ```toml
//! root = { row = [{ column = ["field", "plots"], shares = [0.68, 0.32] }, { tabs = ["logs", "config"], active = 0 }], shares = [0.6, 0.4] }
//! hidden = ["sessions"]
//! ```

use egui_tiles::{Container, Linear, LinearDir, Tabs, Tile, TileId, Tiles, Tree};
use toml_edit::{Array, InlineTable, Table, Value, value};

use crate::panes::Pane;
use crate::settings;

const TREE_ID: &str = "dock";

/// The layout of a first run, in shares of the window so that it fits any size: the field
/// with the logs and the plots under it on the left, two groups of tabs on the right.
pub fn default() -> Tree<Pane> {
    let mut tiles = Tiles::default();
    let mut pane = |pane| tiles.insert_pane(pane);
    let (field, plots) = (pane(Pane::Field), pane(Pane::Plots));
    let (logs, inspector) = (pane(Pane::Logs), pane(Pane::Inspector));
    let (sessions, filter, config) = (pane(Pane::Sessions), pane(Pane::Filter), pane(Pane::Config));
    let (robots, plays) = (pane(Pane::Robots), pane(Pane::Plays));
    // Both need room, and nobody draws a play during a game.
    let field = tiles.insert_tab_tile(vec![field, plays]);
    let below = tiles.insert_tab_tile(vec![logs, plots]);
    let left = linear(&mut tiles, LinearDir::Vertical, &[(field, 0.7), (below, 0.3)]);
    let upper = tiles.insert_tab_tile(vec![robots, sessions]);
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

pub fn save(tree: &Tree<Pane>, out: &mut Table) {
    if let Some(root) = tree.root.and_then(|root| tile_value(&tree.tiles, root)) {
        out["root"] = value(root);
    }
    let hidden = Pane::ALL.into_iter().filter(|pane| !is_visible(tree, *pane));
    out["hidden"] = value(Array::from_iter(hidden.map(Pane::key)));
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
pub fn load(table: &Table) -> Tree<Pane> {
    let mut tiles = Tiles::default();
    let mut used = Vec::new();
    let root = table
        .get("root")
        .and_then(|root| root.as_value())
        .and_then(|root| build(root, &mut tiles, &mut used));
    let Some(root) = root else { return default() };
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

pub fn is_visible(tree: &Tree<Pane>, pane: Pane) -> bool {
    tree.tiles.find_pane(&pane).is_some_and(|id| tree.tiles.is_visible(id))
}

pub fn set_visible(tree: &mut Tree<Pane>, pane: Pane, visible: bool) {
    if let Some(id) = tree.tiles.find_pane(&pane) {
        tree.tiles.set_visible(id, visible);
    }
}

/// Shows a pane and brings its tab to the front.
pub fn focus(tree: &mut Tree<Pane>, pane: Pane) {
    set_visible(tree, pane, true);
    tree.make_active(|_, tile| matches!(tile, Tile::Pane(other) if *other == pane));
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The layout as nested text, which is what a round trip must keep.
    fn shape(tree: &Tree<Pane>) -> String {
        let mut table = Table::new();
        save(tree, &mut table);
        table.to_string()
    }

    #[test]
    fn the_default_has_every_pane_once() {
        let tree = default();
        for pane in Pane::ALL {
            assert!(is_visible(&tree, pane), "{pane:?}");
        }
        assert_eq!(tree.tiles.tiles().filter(|tile| tile.is_pane()).count(), Pane::ALL.len());
    }

    #[test]
    fn a_layout_survives_a_restart() {
        let mut tree = default();
        set_visible(&mut tree, Pane::Config, false);
        focus(&mut tree, Pane::Inspector);
        let mut table = Table::new();
        save(&tree, &mut table);
        let text = table.to_string();
        assert!(text.contains("shares = [0.6"), "{text}");
        let loaded = load(&text.parse::<toml_edit::DocumentMut>().unwrap());
        assert_eq!(shape(&loaded), text);
        assert!(!is_visible(&loaded, Pane::Config));
    }

    #[test]
    fn a_pane_missing_from_a_saved_layout_is_added() {
        let text = r#"root = { row = ["field", { tabs = ["logs", "no such pane"], active = 5 }], shares = [0.7, 0.3] }"#;
        let tree = load(&text.parse::<toml_edit::DocumentMut>().unwrap());
        for pane in Pane::ALL {
            assert!(tree.tiles.find_pane(&pane).is_some(), "{pane:?}");
        }
        assert_eq!(tree.tiles.tiles().filter(|tile| tile.is_pane()).count(), Pane::ALL.len());
    }

    #[test]
    fn a_broken_layout_falls_back_to_the_default() {
        for text in ["", "root = 3", "root = { tabs = [] }", r#"root = "nothing""#] {
            let tree = load(&text.parse::<toml_edit::DocumentMut>().unwrap());
            assert_eq!(shape(&tree), shape(&default()), "{text}");
        }
    }
}
