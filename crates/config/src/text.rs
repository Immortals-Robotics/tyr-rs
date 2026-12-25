//! The schema and the changes of a config as text, for a recording, and reading them back
//! without the type they came from.
//!
//! Both are TOML documents with one line per item. The values themselves are written by
//! [`to_text`](crate::to_text).

use core::fmt;

use toml_edit::{DocumentMut, InlineTable, Value};

use crate::{Change, Entry, Kind, Restart, Source, inline_table};

const VALUES: &str = "values";
const CHANGES: &str = "changes";

const RESTARTS: [(&str, Restart); 3] =
    [("live", Restart::Live), ("module", Restart::Module), ("process", Restart::Process)];
const SOURCES: [(&str, Source); 4] = [
    ("default", Source::Default),
    ("project", Source::Project),
    ("user", Source::User),
    ("edit", Source::Edit),
];

/// Why a text could not be read.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum TextError {
    /// It is not TOML. The line counts from 1.
    Syntax { line: usize, message: String },
    /// It has no array of this name, so it is a document of another kind.
    NoList(&'static str),
    /// The item at `index`, from 0, of the array `list` lacks `key` or has something unexpected
    /// there. The key can be the one of a struct's entry further inside.
    Item { list: &'static str, index: usize, key: &'static str },
}

impl fmt::Display for TextError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Syntax { line, message } => write!(f, "line {line}: {message}"),
            Self::NoList(list) => write!(f, "there is no array `{list}`"),
            Self::Item { list, index, key } => {
                write!(f, "`{list}[{index}]`: `{key}` is missing or not valid")
            }
        }
    }
}

/// The description of every config value: a TOML document with one line per value, in
/// declaration order. [`parse_schema`] reads it.
///
/// ```toml
/// values = [
///   { path = "goalie.box_notch", doc = "Depth of the notch", groups = ["The goalie"], type = "float", unit = "mm", min = 0.0, max = 2000.0, step = 10.0, default = 600.0, user = false, restart = "live" },
/// ]
/// ```
///
/// - `groups` has the doc comments of the groups the value is in. It is left out when there are none,
///   and so are `unit`, `min`, `max` and `step`.
/// - `restart` is `live`, `module` or `process`.
/// - `type` is `bool`, `int`, `float`, `duration`, `angle`, `vec2`, `address` or `text`, or
///   a table with one key when the type has parts: `{ int = [0, 255] }` (the limits of the integer
///   type, which are those of `i64` for a plain `int`; `min` and `max` can be tighter),
///   `{ enum = ["A", "B"] }`,
///   `{ text = 256 }` (the most bytes), `{ array = { len = 3, item = <type> } }`,
///   `{ list = { max = 8, item = <type> } }`, `{ per_robot = <type> }`,
///   `{ optional = <type> }`, `{ struct = [<values>] }`.
pub fn schema_toml(schema: &[Entry]) -> String {
    document(VALUES, schema.iter().map(entry_toml))
}

/// Changes of config values, in the form of [`schema_toml`]. [`parse_changes`] reads it.
///
/// ```toml
/// changes = [
///   { path = "goalie.box_notch", old = 600.0, new = 900.0, source = "user", restart = "live" },
/// ]
/// ```
///
/// `source` is the layer the new value comes from: `default`, `project`, `user` or `edit`.
/// `restart` is as in the schema.
pub fn changes_toml(changes: &[Change]) -> String {
    document(
        CHANGES,
        changes.iter().map(|change| {
            inline_table([
                ("path", change.path.as_str().into()),
                ("old", parsed(&change.old)),
                ("new", parsed(&change.new)),
                ("source", name_of(&SOURCES, change.source).into()),
                ("restart", name_of(&RESTARTS, change.restart).into()),
            ])
        }),
    )
}

/// Reads what [`schema_toml`] wrote. Keys it does not know are ignored.
pub fn parse_schema(text: &str) -> Result<Vec<Entry>, TextError> {
    parse_list(text, VALUES, parse_entry)
}

/// Reads what [`changes_toml`] wrote. Keys it does not know are ignored.
pub fn parse_changes(text: &str) -> Result<Vec<Change>, TextError> {
    parse_list(text, CHANGES, |change| {
        Ok(Change {
            path: string(change, "path")?,
            old: value_text(change, "old").ok_or("old")?,
            new: value_text(change, "new").ok_or("new")?,
            source: named(change, "source", &SOURCES)?,
            restart: named(change, "restart", &RESTARTS)?,
        })
    })
}

fn document(key: &str, items: impl Iterator<Item = Value>) -> String {
    let lines: String = items.map(|item| format!("  {},\n", item.decorated("", ""))).collect();
    format!("{key} = [\n{lines}]\n")
}

fn name_of<T: PartialEq>(names: &[(&'static str, T)], value: T) -> &'static str {
    names.iter().find(|(_, named)| *named == value).map(|(name, _)| *name).expect("every variant has a name")
}

/// This crate hands out values as TOML text. Text that is none stays readable as a string.
fn parsed(text: &str) -> Value {
    let Ok(mut value) = text.trim().parse::<Value>() else { return text.into() };
    // The default spacing. An empty one would be kept and give `old =1`.
    value.decor_mut().clear();
    value
}

fn entry_toml(entry: &Entry) -> Value {
    let (min, max) = entry.range.as_ref().map(|(min, max)| (min, max)).unzip();
    let unit = Some(&entry.unit).filter(|unit| !unit.is_empty());
    let groups = Some(&entry.groups).filter(|groups| !groups.is_empty());
    let fields = [
        ("path", Some(entry.path.as_str().into())),
        ("doc", Some(entry.doc.as_str().into())),
        ("groups", groups.map(|groups| texts(groups))),
        ("type", Some(kind_toml(&entry.kind))),
        ("unit", unit.map(|unit| unit.as_str().into())),
        ("min", min.map(|min| parsed(min))),
        ("max", max.map(|max| parsed(max))),
        ("step", entry.step.as_deref().map(parsed)),
        ("default", Some(parsed(&entry.default))),
        ("user", Some(entry.user.into())),
        ("restart", Some(name_of(&RESTARTS, entry.restart).into())),
    ];
    fields.into_iter().filter_map(|(key, value)| Some((key, value?))).collect()
}

fn kind_toml(kind: &Kind) -> Value {
    let part = |key, value| inline_table([(key, value)]);
    let items = |key, size: (&str, usize), item| {
        part(key, inline_table([(size.0, (size.1 as i64).into()), ("item", kind_toml(item))]))
    };
    match kind {
        Kind::Bool => "bool".into(),
        Kind::Int { min: i64::MIN, max: i64::MAX } => "int".into(),
        Kind::Int { min, max } => part("int", [*min, *max].into_iter().collect()),
        Kind::Float => "float".into(),
        Kind::Duration => "duration".into(),
        Kind::Angle => "angle".into(),
        Kind::Vec2 => "vec2".into(),
        Kind::Address => "address".into(),
        Kind::Text { max: None } => "text".into(),
        Kind::Text { max: Some(max) } => part("text", (*max as i64).into()),
        Kind::Enum(names) => part("enum", texts(names)),
        Kind::Array { len, item } => items("array", ("len", *len), item),
        Kind::List { max, item } => items("list", ("max", *max), item),
        Kind::PerRobot(item) => part("per_robot", kind_toml(item)),
        Kind::Optional(item) => part("optional", kind_toml(item)),
        Kind::Struct(entries) => part("struct", entries.iter().map(entry_toml).collect()),
    }
}

fn texts(texts: &[String]) -> Value {
    texts.iter().map(String::as_str).collect()
}

/// The key of an item that is missing or has the wrong value.
type BadKey = &'static str;

fn parse_list<T>(
    text: &str,
    list: &'static str,
    parse: impl Fn(&InlineTable) -> Result<T, BadKey>,
) -> Result<Vec<T>, TextError> {
    let doc: DocumentMut = text.parse().map_err(|error: toml_edit::TomlError| {
        let before = error.span().and_then(|span| text.get(..span.start)).unwrap_or_default();
        let message = error.message().trim().replace('\n', ", ");
        TextError::Syntax { line: before.matches('\n').count() + 1, message }
    })?;
    let items = doc.get(list).and_then(|item| item.as_array()).ok_or(TextError::NoList(list))?;
    let parse = |(index, item): (usize, &Value)| {
        // An item that is no table has none of the keys.
        let table = item.as_inline_table().ok_or("path");
        table.and_then(&parse).map_err(|key| TextError::Item { list, index, key })
    };
    items.iter().enumerate().map(parse).collect()
}

fn parse_entry(entry: &InlineTable) -> Result<Entry, BadKey> {
    let path = string(entry, "path")?;
    let range = match (value_text(entry, "min"), value_text(entry, "max")) {
        (Some(min), Some(max)) => Some((min, max)),
        (None, None) => None,
        (None, _) => return Err("min"),
        (_, None) => return Err("max"),
    };
    Ok(Entry {
        doc: string(entry, "doc")?,
        groups: entry.get("groups").map_or(Some(vec![]), parse_texts).ok_or("groups")?,
        kind: parse_kind(entry.get("type").ok_or("type")?)?,
        unit: if entry.contains_key("unit") { string(entry, "unit")? } else { String::new() },
        range,
        step: value_text(entry, "step"),
        default: value_text(entry, "default").ok_or("default")?,
        user: entry.get("user").and_then(Value::as_bool).ok_or("user")?,
        restart: named(entry, "restart", &RESTARTS)?,
        path,
    })
}

/// The recursion ends: the TOML parser refuses text that is nested deeply.
fn parse_kind(kind: &Value) -> Result<Kind, BadKey> {
    const BAD: BadKey = "type";
    if let Some(name) = kind.as_str() {
        return Ok(match name {
            "bool" => Kind::Bool,
            "int" => Kind::Int { min: i64::MIN, max: i64::MAX },
            "float" => Kind::Float,
            "duration" => Kind::Duration,
            "angle" => Kind::Angle,
            "vec2" => Kind::Vec2,
            "address" => Kind::Address,
            "text" => Kind::Text { max: None },
            _ => return Err(BAD),
        });
    }
    let table = kind.as_inline_table().filter(|table| table.len() == 1).ok_or(BAD)?;
    let (name, part) = table.iter().next().ok_or(BAD)?;
    let count = |value: &Value| value.as_integer().and_then(|n| usize::try_from(n).ok()).ok_or(BAD);
    let list = || part.as_array().ok_or(BAD);
    let items = |size: &str| {
        let part = part.as_inline_table().ok_or(BAD)?;
        let size = count(part.get(size).ok_or(BAD)?)?;
        Ok((size, Box::new(parse_kind(part.get("item").ok_or(BAD)?)?)))
    };
    Ok(match name {
        "text" => Kind::Text { max: Some(count(part)?) },
        "int" => {
            let limits: Option<Vec<i64>> = list()?.iter().map(Value::as_integer).collect();
            let Some(&[min, max]) = limits.as_deref() else { return Err(BAD) };
            Kind::Int { min, max }
        }
        "enum" => Kind::Enum(parse_texts(part).ok_or(BAD)?),
        "array" => {
            let (len, item) = items("len")?;
            Kind::Array { len, item }
        }
        "list" => {
            let (max, item) = items("max")?;
            Kind::List { max, item }
        }
        "per_robot" => Kind::PerRobot(Box::new(parse_kind(part)?)),
        "optional" => Kind::Optional(Box::new(parse_kind(part)?)),
        "struct" => {
            let entries = list()?.iter().map(|entry| parse_entry(entry.as_inline_table().ok_or(BAD)?));
            Kind::Struct(entries.collect::<Result<_, _>>()?)
        }
        _ => return Err(BAD),
    })
}

fn parse_texts(list: &Value) -> Option<Vec<String>> {
    list.as_array()?.iter().map(|text| text.as_str().map(str::to_string)).collect()
}

fn string(table: &InlineTable, key: BadKey) -> Result<String, BadKey> {
    table.get(key).and_then(Value::as_str).map(str::to_string).ok_or(key)
}

fn named<T: Copy>(table: &InlineTable, key: BadKey, names: &[(&str, T)]) -> Result<T, BadKey> {
    let name = table.get(key).and_then(Value::as_str).ok_or(key)?;
    names.iter().find(|(known, _)| *known == name).map(|(_, value)| *value).ok_or(key)
}

/// A value as the TOML text it was made from.
fn value_text(table: &InlineTable, key: &str) -> Option<String> {
    table.get(key).map(|value| value.clone().decorated("", "").to_string())
}
