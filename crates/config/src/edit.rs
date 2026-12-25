//! Changing one value in a TOML document and leaving everything else as the author wrote it.

use toml_edit::{Array, Decor, DocumentMut, InlineTable, Item, RawString, Table, TableLike, Value};

/// Sets the value at a dotted path. Missing tables are created; an existing value keeps its
/// comments and spacing. Fails when something on the way is not a table.
///
/// `base` is the value the edit started from: a robot id is deleted only when it was there.
pub(crate) fn put(
    doc: &mut DocumentMut,
    path: &str,
    value: Value,
    base: Option<&Value>,
) -> Result<(), String> {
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
    merge_key(table, key, value, base);
    Ok(())
}

/// Removes the value at a dotted path, if there is one.
pub(crate) fn remove(doc: &mut DocumentMut, path: &str) {
    let (groups, key) = path.rsplit_once('.').unwrap_or(("", path));
    let mut table: &mut dyn TableLike = doc.as_table_mut();
    for group in groups.split('.').filter(|group| !group.is_empty()) {
        let Some(next) = table.get_mut(group).and_then(Item::as_table_like_mut) else { return };
        table = next;
    }
    table.remove(key);
}

/// `edited` with what changed from `base` to `now` since the edit was made: an entry of a table
/// that the edit left alone follows `now`. Anything but a table is the edit's as a whole.
pub(crate) fn rebase(edited: &Value, base: &Value, now: &Value) -> Value {
    let (Value::InlineTable(edited), Value::InlineTable(base), Value::InlineTable(now)) = (edited, base, now)
    else {
        return edited.clone();
    };
    let text =
        |table: &InlineTable, key: &str| table.get(key).map(|value| value.to_string().trim().to_string());
    let untouched = |key: &str| text(edited, key) == text(base, key);
    let kept = edited.iter().filter(|(key, _)| !untouched(key));
    let followed = now.iter().filter(|(key, _)| untouched(key));
    let mut entries: Vec<_> =
        kept.chain(followed).map(|(key, value)| (key.to_string(), value.clone())).collect();
    // The order `RobotArray` writes, so that equal tables have equal text.
    entries.sort_by_key(|(key, _)| key.parse::<u32>().ok());
    Value::InlineTable(entries.into_iter().collect())
}

fn merge_key(table: &mut dyn TableLike, key: &str, value: Value, base: Option<&Value>) {
    let Some(old) = table.get_mut(key) else {
        table.insert(key, Item::Value(value));
        return;
    };
    // The comments above the first `[[path]]`, which may be the header of the whole file, go
    // above the empty list that replaces it.
    let emptied = value.as_array().is_some_and(Array::is_empty);
    let first = old.as_array_of_tables().filter(|_| emptied).and_then(|tables| tables.get(0));
    let comments = first.map(|table| text_of(table.decor().prefix()));
    merge_item(old, value, base);
    if let (Some(comments), Some(mut key)) = (comments, table.key_mut(key)) {
        *key.leaf_decor_mut() = Decor::new(comments, " ");
    }
}

fn merge_item(old: &mut Item, new: Value, base: Option<&Value>) {
    match (old, new) {
        (Item::Value(old), new) => merge_value(old, new, base),
        (Item::Table(old), Value::InlineTable(new)) => merge_table(old, new, base),
        // An empty list has no `[[path]]` form.
        (Item::ArrayOfTables(old), Value::Array(new))
            if !new.is_empty() && new.iter().all(Value::is_inline_table) =>
        {
            while old.len() > new.len() {
                old.remove(old.len() - 1);
            }
            for (i, new) in new.into_iter().enumerate() {
                let Value::InlineTable(new) = new else { continue };
                match old.get_mut(i) {
                    Some(old) => merge_table(old, new, item_of(base, i)),
                    None => old.push(new.into_table()),
                }
            }
        }
        (old, new) => *old = Item::Value(new),
    }
}

fn merge_value(old: &mut Value, new: Value, base: Option<&Value>) {
    match (old, new) {
        (Value::InlineTable(old), Value::InlineTable(new)) => merge_table(old, new, base),
        (Value::Array(old), Value::Array(new)) => {
            while old.len() > new.len() {
                pop(old);
            }
            for (i, new) in new.into_iter().enumerate() {
                match old.get_mut(i) {
                    Some(old) => merge_value(old, new, item_of(base, i)),
                    None => push(old, new),
                }
            }
        }
        (old, mut new) => {
            *new.decor_mut() = old.decor().clone();
            *old = new;
        }
    }
}

fn item_of(base: Option<&Value>, i: usize) -> Option<&Value> {
    base?.as_array()?.get(i)
}

fn merge_table(old: &mut dyn TableLike, new: InlineTable, base: Option<&Value>) {
    // A robot id that is gone from a per-robot table has to go from the file. Any other key
    // that is not in `new` is one this binary does not know, or one that was added to the file
    // after the edit was made, and stays.
    let base = base.and_then(Value::as_inline_table);
    let is_robot_id = |key: &str| !key.is_empty() && key.bytes().all(|b| b.is_ascii_digit());
    let stale: Vec<String> = base
        .into_iter()
        .flat_map(InlineTable::iter)
        .map(|(key, _)| key.to_string())
        .filter(|key| is_robot_id(key) && !new.contains_key(key))
        .collect();
    for key in stale {
        old.remove(&key);
    }
    for (key, value) in new {
        let base = base.and_then(|base| base.get(&key));
        merge_key(old, &key, value, base);
    }
}

fn text_of(raw: Option<&RawString>) -> String {
    raw.and_then(RawString::as_str).unwrap_or_default().to_string()
}

/// Takes the text between the last item and the bracket, without the comma that may be in it.
fn take_tail(array: &mut Array) -> String {
    let mut tail = String::new();
    if let Some(last) = array.iter_mut().last() {
        tail = text_of(last.decor().suffix());
        last.decor_mut().set_suffix("");
    }
    tail + &text_of(Some(array.trailing()))
}

/// Appends an item on a line of its own if the bracket has one, after the comments that follow
/// the last item.
fn push(array: &mut Array, mut new: Value) {
    let indent = array.iter().last().map(|last| text_of(last.decor().prefix())).unwrap_or_default();
    let indent = indent.rfind('\n').map_or("\n    ", |i| &indent[i..]).to_string();
    let tail = take_tail(array);
    if let Some(i) = tail.rfind('\n') {
        *new.decor_mut() = Decor::new(format!("{}{indent}", &tail[..i]), "");
        array.set_trailing(&tail[i..]);
    } else {
        array.set_trailing(tail);
        // The default spacing.
        new.decor_mut().clear();
    }
    array.push_formatted(new);
}

/// Removes the last item and the comment on its line, and keeps the comments around it.
fn pop(array: &mut Array) {
    let tail = take_tail(array);
    let below = tail.find('\n').map_or(tail.as_str(), |i| &tail[i..]);
    let removed = array.remove(array.len() - 1);
    let above = text_of(removed.decor().prefix());
    let above = above.rfind('\n').map_or("", |i| &above[..i]);
    // A comment runs to the end of its line, so the bracket needs another one.
    let newline = if above.contains('#') && !below.contains('\n') { "\n" } else { "" };
    array.set_trailing(format!("{above}{newline}{below}"));
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `value` put at `x` in `text`.
    fn after(text: &str, value: &str) -> String {
        let mut doc: DocumentMut = text.parse().expect("the test wrote TOML");
        put(&mut doc, "x", value.parse().expect("the test wrote TOML"), None).expect("`x` is at the root");
        let out = doc.to_string();
        let back: DocumentMut = out.parse().unwrap_or_else(|error| panic!("{out}\n{error}"));
        let compact = |text: &str| text.replace(' ', "");
        let mut plain = back["x"].as_array().expect("an array").clone();
        plain.iter_mut().for_each(|item| item.decor_mut().clear());
        plain.set_trailing("");
        plain.set_trailing_comma(false);
        assert_eq!(compact(&plain.to_string()), compact(value), "{out}");
        out
    }

    #[test]
    fn a_list_is_resized_around_its_comments() {
        for (text, value, expected) in [
            ("x = [1, 2]", "[1, 2, 3]", "x = [1, 2, 3]\n"),
            ("x = [ 1, 2 ]", "[1]", "x = [ 1 ]\n"),
            ("x = []", "[1, 2]", "x = [1, 2]\n"),
            ("x = [\n  1, # a\n  2, # b\n]\n", "[1, 2, 3, 4]", "x = [\n  1, # a\n  2, # b\n  3,\n  4,\n]\n"),
            ("x = [\n  1, # a\n  2 # b\n]\n", "[1, 2, 3]", "x = [\n  1, # a\n  2, # b\n  3\n]\n"),
            ("x = [\n  1, # a\n  2, # b\n  # c\n]\n", "[1]", "x = [\n  1, # a\n  # c\n]\n"),
            ("x = [\n  1, # a\n  2 ]\n", "[1]", "x = [\n  1 # a\n ]\n"),
            ("x = [\n  # a\n  1,\n]\n", "[]", "x = [\n  # a\n]\n"),
            ("x = [\n  # a\n]\n", "[1]", "x = [\n  # a\n    1\n]\n"),
        ] {
            assert_eq!(after(text, value), expected, "{text} to {value}");
        }
    }

    #[test]
    fn only_a_number_is_a_robot_id() {
        let mut doc: DocumentMut = "x = { \"\" = 1, 2 = 1, 3 = 1, a = 1 }".parse().expect("valid");
        let base = doc["x"].as_value().cloned();
        put(&mut doc, "x", "{ 2 = 5 }".parse().expect("valid"), base.as_ref()).expect("at the root");
        assert_eq!(doc.to_string(), "x = { \"\" = 1, 2 = 5, a = 1 }\n");
    }
}
