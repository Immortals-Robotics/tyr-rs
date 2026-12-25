//! Changing one value in a TOML document and leaving everything else as the author wrote it.

use toml_edit::{DocumentMut, InlineTable, Item, Table, TableLike, Value};

/// Sets the value at a dotted path. Missing tables are created; an existing value keeps its
/// comments and spacing. Fails when something on the way is not a table.
pub(crate) fn put(doc: &mut DocumentMut, path: &str, value: Value) -> Result<(), String> {
    let (groups, key) = path.rsplit_once('.').unwrap_or(("", path));
    let mut inline = false;
    let mut table: &mut dyn TableLike = doc.as_table_mut();
    for group in groups.split('.').filter(|group| !group.is_empty()) {
        let item = table.entry(group).or_insert_with(|| {
            if inline {
                return Item::Value(Value::InlineTable(InlineTable::new()));
            }
            let mut table = Table::new();
            // No `[soccer]` header when it would hold nothing but `[soccer.goalie]`.
            table.set_implicit(true);
            Item::Table(table)
        });
        inline = item.is_inline_table();
        table = item.as_table_like_mut().ok_or_else(|| format!("`{group}` in the file is not a table"))?;
    }
    merge_key(table, key, value);
    Ok(())
}

fn merge_key(table: &mut dyn TableLike, key: &str, value: Value) {
    match table.get_mut(key) {
        Some(old) => merge_item(old, value),
        None => {
            table.insert(key, Item::Value(value));
        }
    }
}

fn merge_item(old: &mut Item, new: Value) {
    match (old, new) {
        (Item::Value(old), new) => merge_value(old, new),
        (Item::Table(old), Value::InlineTable(new)) => merge_table(old, new),
        (Item::ArrayOfTables(old), Value::Array(new))
            if old.len() == new.len() && new.iter().all(Value::is_inline_table) =>
        {
            for (old, new) in old.iter_mut().zip(new) {
                if let Value::InlineTable(new) = new {
                    merge_table(old, new);
                }
            }
        }
        (old, new) => *old = Item::Value(new),
    }
}

fn merge_value(old: &mut Value, new: Value) {
    match (old, new) {
        (Value::InlineTable(old), Value::InlineTable(new)) => merge_table(old, new),
        (Value::Array(old), Value::Array(new)) if old.len() == new.len() => {
            for (old, new) in old.iter_mut().zip(new) {
                merge_value(old, new);
            }
        }
        (old, mut new) => {
            *new.decor_mut() = old.decor().clone();
            *old = new;
        }
    }
}

fn merge_table(old: &mut dyn TableLike, new: InlineTable) {
    // A robot id that is gone from a per-robot table has to go from the file. Any other key
    // that is not in `new` is one this binary does not know, and stays.
    let is_robot_id = |key: &str| key.bytes().all(|b| b.is_ascii_digit());
    let stale: Vec<String> = old
        .iter()
        .map(|(key, _)| key.to_string())
        .filter(|key| is_robot_id(key) && !new.contains_key(key))
        .collect();
    for key in stale {
        old.remove(&key);
    }
    for (key, value) in new {
        merge_key(old, &key, value);
    }
}
