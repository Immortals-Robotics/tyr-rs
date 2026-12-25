//! What the editor and a recording need to know about every value.

use crate::{Config, Scalar};

/// What has to restart before a changed value takes effect.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug, Default)]
pub enum Restart {
    /// Nothing: the next tick uses it.
    #[default]
    Live,
    /// The module that owns the value.
    Module,
    Process,
}

/// The type of a value.
#[derive(Clone, PartialEq, Debug)]
pub enum Kind {
    Bool,
    Int {
        min: i64,
        max: i64,
    },
    Float,
    /// Text such as `"300ms"`.
    Duration,
    /// Degrees.
    Angle,
    /// `[x, y]`
    Vec2,
    /// `"224.5.23.2:10006"`
    Address,
    /// `max` is in bytes.
    Text {
        max: Option<usize>,
    },
    /// The names of the variants, one of which is the value.
    Enum(Vec<String>),
    /// Exactly `len` items.
    Array {
        len: usize,
        item: Box<Kind>,
    },
    /// Up to `max` items.
    List {
        max: usize,
        item: Box<Kind>,
    },
    /// A table from robot id to item, with an entry only for the robots that have one.
    PerRobot(Box<Kind>),
    /// The item, or `"none"`.
    Optional(Box<Kind>),
    /// A struct inside one of the containers above. Paths are relative to it.
    Struct(Vec<Entry>),
}

/// One value: its place in the tree and everything the source code says about it.
///
/// Values are TOML text, the form [`Store::set`](crate::Store::set) takes.
#[derive(Clone, PartialEq, Debug)]
pub struct Entry {
    /// For example `soccer.goalie.box_notch`.
    pub path: String,
    pub doc: String,
    /// The doc comments of the groups the value is in, one for each step of `path` before the
    /// last. Empty for a group that has none.
    pub groups: Vec<String>,
    pub kind: Kind,
    /// Empty when the value has none.
    pub unit: String,
    /// Both ends are allowed values.
    pub range: Option<(String, String)>,
    pub step: Option<String>,
    pub default: String,
    /// Whether a save goes to the per-machine file by default.
    pub user: bool,
    pub restart: Restart,
}

/// The attributes of a field, as the derive passes them on.
pub struct Meta<S> {
    pub doc: &'static str,
    pub unit: &'static str,
    pub range: Option<core::ops::RangeInclusive<S>>,
    pub step: Option<S>,
    pub user: bool,
    pub restart: Restart,
}

/// Every value of `T` in declaration order.
pub fn schema<T: Config + Default>() -> Vec<Entry> {
    let mut out = vec![];
    T::default().describe("", &mut out);
    out
}

/// Appends the entry of one field, or the entries of a group. Called by the derive.
pub fn describe<T: Config>(default: &T, path: &str, name: &str, meta: Meta<T::Scalar>, out: &mut Vec<Entry>) {
    let path = if path.is_empty() { name.to_string() } else { format!("{path}.{name}") };
    if T::GROUP {
        let first = out.len();
        default.describe(&path, out);
        for entry in &mut out[first..] {
            entry.groups.insert(0, meta.doc.to_string());
        }
        return;
    }
    out.push(Entry {
        path,
        doc: meta.doc.to_string(),
        groups: vec![],
        kind: T::kind(),
        unit: meta.unit.to_string(),
        range: meta.range.map(|range| (range.start().text(), range.end().text())),
        step: meta.step.map(Scalar::text),
        default: default.to_toml().to_string(),
        user: meta.user,
        restart: meta.restart,
    });
}

/// The kind of an enum with these variants. Called by the derive.
pub fn enum_kind(variants: &[&str]) -> Kind {
    Kind::Enum(variants.iter().map(|name| name.to_string()).collect())
}

/// The kind of a struct used as an array item. Called by the derive.
pub fn struct_kind<T: Config + Default>() -> Kind {
    Kind::Struct(schema::<T>())
}
