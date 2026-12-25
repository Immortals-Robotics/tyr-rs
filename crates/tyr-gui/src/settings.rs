//! What the viewer remembers between runs: the layout, and the state each pane chooses to
//! keep. It is one TOML document with a table per pane, stored through eframe.
//!
//! These are the viewer's own settings on this machine. The stack's configuration is
//! something else and is not written from here.

use toml_edit::{DocumentMut, Item, Table};

/// The key the document is stored under.
pub const KEY: &str = "tyr-gui";

/// The table `name` of the document, or an empty one. Loading from an empty table gives
/// the defaults, so a pane needs no separate first-run path.
pub fn table(doc: &DocumentMut, name: &str) -> Table {
    doc.get(name).and_then(Item::as_table).cloned().unwrap_or_default()
}

pub fn get_bool(table: &Table, key: &str) -> Option<bool> {
    table.get(key)?.as_bool()
}

pub fn get_f32(table: &Table, key: &str) -> Option<f32> {
    let item = table.get(key)?;
    item.as_float().or_else(|| item.as_integer().map(|integer| integer as f64)).map(|number| number as f32)
}

pub fn get_i64(table: &Table, key: &str) -> Option<i64> {
    table.get(key)?.as_integer()
}

pub fn get_str<'a>(table: &'a Table, key: &str) -> Option<&'a str> {
    table.get(key)?.as_str()
}

/// The strings of an array; entries of another type are left out.
pub fn get_strs<'a>(table: &'a Table, key: &str) -> impl Iterator<Item = &'a str> {
    let array = table.get(key).and_then(Item::as_array);
    array.into_iter().flatten().filter_map(|entry| entry.as_str())
}

/// The numbers of an array; entries of another type are left out.
pub fn get_f32s<'a>(table: &'a Table, key: &str) -> impl Iterator<Item = f32> + 'a {
    let array = table.get(key).and_then(Item::as_array);
    array.into_iter().flatten().filter_map(|entry| {
        entry
            .as_float()
            .or_else(|| entry.as_integer().map(|integer| integer as f64))
            .map(|number| number as f32)
    })
}
