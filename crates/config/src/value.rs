//! The trait, the types that can be a value, and how they read from and write to TOML.

use core::fmt;
use core::ops::RangeInclusive;
use std::net::SocketAddrV4;

use base::{Angle, Duration, FixedStr, FixedVec, MAX_ROBOTS, RobotArray, RobotId, TeamColor, Vec2};
use toml_edit::{Array, InlineTable, Item, Value};

use crate::{Entry, Kind, enum_kind};

/// A value, or a struct of values. Implement it with `#[derive(Config)]`.
#[diagnostic::on_unimplemented(
    message = "`{Self}` cannot be used in a config",
    note = "derive `Config` for it, or use one of the value types of the `config` crate"
)]
pub trait Config: Clone {
    /// What `range` and `step` are given in: the number itself, degrees for an `Angle`, a
    /// `Duration` for a `Duration`, and for a container whatever its items use.
    type Scalar: Scalar;

    /// True for a struct, which as a field is a table of its own.
    const GROUP: bool = false;

    fn kind() -> Kind;

    /// Overwrites `self` with `item`. Problems go to the loader, which then drops the value
    /// as a whole, so an implementation may leave `self` half written.
    fn load(&mut self, item: &Item, loader: &mut Loader<'_>);

    fn to_toml(&self) -> Value;

    /// Whether every number in the value lies in `range`.
    fn in_range(&self, _range: &RangeInclusive<Self::Scalar>) -> bool {
        true
    }

    /// Sets every value tagged `restart` to what it is in `startup`. The tags inside a container
    /// do not count, only the one of the container.
    fn hold_restart(&mut self, _startup: &Self) {}

    /// For a group, appends the entries below `path` with `self` as the defaults.
    fn describe(&self, _path: &str, _out: &mut Vec<Entry>) {}
}

/// A type that `range` and `step` can be given in.
pub trait Scalar: Copy + PartialOrd {
    /// As TOML.
    fn text(self) -> String;
}

/// The [`Config::Scalar`] of a type that has no numbers. It has no values, so `range` and
/// `step` on such a type do not compile.
#[derive(Clone, Copy, PartialEq, PartialOrd, Debug)]
pub enum NoRange {}

impl Scalar for NoRange {
    fn text(self) -> String {
        match self {}
    }
}

/// Where a value or a problem comes from, from the lowest layer to the highest.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub enum Source {
    /// The `default` in the source code.
    Default,
    /// The project file, which is committed.
    Project,
    /// The per-machine file.
    User,
    /// An edit that is applied and not saved.
    Edit,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum ProblemKind {
    /// The file could not be read or written.
    File,
    /// The text is not TOML. Nothing in it was used.
    Syntax,
    /// No value has this path. The key stays in the file.
    UnknownKey,
    /// The value was not used; the layer below shows through.
    WrongType,
    /// The value was not used; the layer below shows through.
    OutOfRange,
}

/// Something wrong with a config file, an edit or a default.
#[derive(Clone, PartialEq, Debug)]
pub struct Problem {
    pub source: Source,
    pub kind: ProblemKind,
    /// The value concerned, for example `soccer.goalie.box_notch`. An item of a container
    /// is `path[2]` or `path.key`. Empty when the problem is with the file.
    pub path: String,
    /// Counted from 1; 0 when there is no position.
    pub line: u32,
    /// In characters from 1; 0 when there is no position.
    pub column: u32,
    pub message: String,
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self.source {
            Source::Default => "default",
            Source::Project => "project file",
            Source::User => "user file",
            Source::Edit => "edit",
        })?;
        if self.line > 0 {
            write!(f, ", line {} column {}", self.line, self.column)?;
        }
        if !self.path.is_empty() {
            write!(f, ", `{}`", self.path)?;
        }
        write!(f, ": {}", self.message)
    }
}

/// State while one TOML text is read into a config.
pub struct Loader<'a> {
    source: Source,
    /// The text the items were parsed from, to turn their offsets into lines.
    text: &'a str,
    path: String,
    problems: &'a mut Vec<Problem>,
}

impl<'a> Loader<'a> {
    pub(crate) fn new(source: Source, text: &'a str, problems: &'a mut Vec<Problem>) -> Self {
        Self { source, text, path: String::new(), problems }
    }

    /// Reports a problem with the value being loaded.
    pub fn problem(&mut self, item: &Item, kind: ProblemKind, message: String) {
        self.problem_at(item.span().map(|span| span.start), kind, message);
    }

    pub(crate) fn problem_at(&mut self, offset: Option<usize>, kind: ProblemKind, message: String) {
        let before = offset.and_then(|offset| self.text.get(..offset));
        let (line, column) = before.map_or((0, 0), |before| {
            let line_start = before.rfind('\n').map_or(0, |i| i + 1);
            (before.matches('\n').count() + 1, before[line_start..].chars().count() + 1)
        });
        self.problems.push(Problem {
            source: self.source,
            kind,
            path: self.path.clone(),
            line: line as u32,
            column: column as u32,
            message,
        });
    }

    fn wrong_type(&mut self, item: &Item, expected: impl fmt::Display) {
        self.problem(
            item,
            ProblemKind::WrongType,
            format!("expected {expected}, found {}", describe_item(item)),
        );
    }

    /// Assigns `value`, or reports that `item` is not what was expected.
    fn set<T>(&mut self, item: &Item, out: &mut T, value: Option<T>, expected: impl fmt::Display) {
        match value {
            Some(value) => *out = value,
            None => self.wrong_type(item, expected),
        }
    }

    /// Whether `item` is a table. Reports the keys that are not in `known`.
    pub fn table(&mut self, item: &Item, known: &[&str]) -> bool {
        let Some(table) = item.as_table_like() else {
            self.wrong_type(item, "a table");
            return false;
        };
        for (key, value) in table.iter().filter(|(key, _)| !known.contains(key)) {
            // The position of the key, since that of a header table is its whole header.
            let offset = table.key(key).and_then(|key| key.span()).or_else(|| value.span());
            self.below(format_args!(".{key}"), |loader| {
                let message = "there is no such config value".to_string();
                loader.problem_at(offset.map(|span| span.start), ProblemKind::UnknownKey, message);
            });
        }
        true
    }

    /// Loads the field `name` when `table` has it. A value that has a problem or lies outside
    /// `range` keeps what it held.
    pub fn field<T: Config>(
        &mut self,
        table: &Item,
        name: &str,
        field: &mut T,
        range: Option<RangeInclusive<T::Scalar>>,
    ) {
        let Some(item) = table.get(name) else { return };
        self.below(format_args!(".{name}"), |loader| {
            if T::GROUP {
                return field.load(item, loader);
            }
            let earlier = loader.problems.len();
            let mut value = field.clone();
            value.load(item, loader);
            if loader.problems[earlier..].iter().any(|p| p.kind != ProblemKind::UnknownKey) {
                return;
            }
            match range {
                Some(range) if !value.in_range(&range) => {
                    let (lo, hi) = (range.start().text(), range.end().text());
                    let message = format!("{} is not within {lo} to {hi}", value.to_toml());
                    loader.problem(item, ProblemKind::OutOfRange, message);
                }
                _ => *field = value,
            }
        });
    }

    /// Loads the variant whose name `item` holds.
    pub fn variant<T: Clone>(&mut self, item: &Item, out: &mut T, variants: &[(&str, T)]) {
        let found = item.as_str().and_then(|text| variants.iter().find(|(name, _)| *name == text));
        let names = variants.iter().map(|(name, _)| format!("\"{name}\"")).collect::<Vec<_>>();
        self.set(
            item,
            out,
            found.map(|(_, value)| value.clone()),
            format_args!("one of {}", names.join(", ")),
        );
    }

    /// Runs `f` with the path extended by `suffix`.
    fn below(&mut self, suffix: fmt::Arguments<'_>, f: impl FnOnce(&mut Self)) {
        let len = self.path.len();
        let suffix = suffix.to_string();
        self.path.push_str(if len == 0 { suffix.trim_start_matches('.') } else { &suffix });
        f(self);
        self.path.truncate(len);
    }

    /// The items of an array, which can also be written as `[[path]]` tables.
    fn items(&mut self, item: &Item) -> Option<Vec<Item>> {
        if let Some(array) = item.as_array() {
            Some(array.iter().cloned().map(Item::Value).collect())
        } else if let Some(tables) = item.as_array_of_tables() {
            Some(tables.iter().cloned().map(Item::Table).collect())
        } else {
            self.wrong_type(item, "an array");
            None
        }
    }
}

/// What a problem message calls `item`: short values are quoted, others named by type.
fn describe_item(item: &Item) -> String {
    match item {
        Item::Value(value @ (Value::String(_) | Value::Integer(_) | Value::Float(_) | Value::Boolean(_))) => {
            value.clone().decorated("", "").to_string()
        }
        _ => item.type_name().to_string(),
    }
}

/// An inline table with these entries. Called by the derive.
pub fn inline_table<const N: usize>(entries: [(&str, Value); N]) -> Value {
    Value::InlineTable(InlineTable::from_iter(entries))
}

impl Config for bool {
    type Scalar = NoRange;
    fn kind() -> Kind {
        Kind::Bool
    }
    fn load(&mut self, item: &Item, loader: &mut Loader<'_>) {
        loader.set(item, self, item.as_bool(), "true or false");
    }
    fn to_toml(&self) -> Value {
        Value::from(*self)
    }
}

macro_rules! integers {
    ($($t:ty)*) => { $(
        impl Scalar for $t {
            fn text(self) -> String {
                self.to_string()
            }
        }
        impl Config for $t {
            type Scalar = $t;
            fn kind() -> Kind {
                Kind::Int { min: <$t>::MIN as i64, max: i64::try_from(<$t>::MAX).unwrap_or(i64::MAX) }
            }
            fn load(&mut self, item: &Item, loader: &mut Loader<'_>) {
                let value = item.as_integer().and_then(|v| <$t>::try_from(v).ok());
                let max = i64::try_from(<$t>::MAX).unwrap_or(i64::MAX);
                loader.set(item, self, value, format_args!("a whole number from {} to {max}", <$t>::MIN));
            }
            /// TOML integers are `i64`. A larger `u64`, which only a default can be, is written
            /// as text, so that it is reported when it is read back and never becomes another
            /// number.
            fn to_toml(&self) -> Value {
                i64::try_from(*self).map_or_else(|_| Value::from(self.to_string()), Value::from)
            }
            fn in_range(&self, range: &RangeInclusive<$t>) -> bool {
                range.contains(self)
            }
        }
    )* };
}
integers!(i8 i16 i32 i64 isize u8 u16 u32 u64 usize);

/// The `f64` with the shortest decimal form that reads back as `value`, so that `1.2` is
/// written `1.2` and not `1.2000000476837158`.
fn shortest(value: f32) -> f64 {
    value.to_string().parse().ok().filter(|&short: &f64| short as f32 == value).unwrap_or(value as f64)
}

/// The angle of this many degrees. Not every angle is a whole number of `f32` steps in degrees,
/// so a number with more digits than an `f32` has is converted in `f64`.
fn angle_from_deg(deg: f64) -> Angle {
    let single = deg as f32;
    if shortest(single) == deg { Angle::from_deg(single) } else { Angle::from_rad(deg.to_radians() as f32) }
}

/// Text as TOML, on one line: line breaks inside a value would be at the mercy of the line
/// endings of the file.
fn text_value(text: &str) -> Value {
    if !text.contains('\n') {
        return Value::from(text);
    }
    let mut quoted = String::from("\"");
    for c in text.chars() {
        match c {
            '\n' => quoted.push_str("\\n"),
            '"' | '\\' => quoted.extend(['\\', c]),
            c if c.is_control() => quoted.push_str(&format!("\\u{:04X}", c as u32)),
            c => quoted.push(c),
        }
    }
    quoted.push('"');
    quoted.parse().expect("everything special is escaped")
}

fn number(item: &Item) -> Option<f64> {
    item.as_float().or(item.as_integer().map(|v| v as f64))
}

impl Scalar for f32 {
    fn text(self) -> String {
        self.to_toml().to_string()
    }
}
impl Config for f32 {
    type Scalar = f32;
    fn kind() -> Kind {
        Kind::Float
    }
    fn load(&mut self, item: &Item, loader: &mut Loader<'_>) {
        let value = number(item).map(|v| v as f32).filter(|v| v.is_finite());
        loader.set(item, self, value, "a finite number");
    }
    fn to_toml(&self) -> Value {
        Value::from(shortest(*self))
    }
    fn in_range(&self, range: &RangeInclusive<f32>) -> bool {
        range.contains(self)
    }
}

impl Scalar for f64 {
    fn text(self) -> String {
        self.to_toml().to_string()
    }
}
impl Config for f64 {
    type Scalar = f64;
    fn kind() -> Kind {
        Kind::Float
    }
    fn load(&mut self, item: &Item, loader: &mut Loader<'_>) {
        loader.set(item, self, number(item).filter(|v| v.is_finite()), "a finite number");
    }
    fn to_toml(&self) -> Value {
        Value::from(*self)
    }
    fn in_range(&self, range: &RangeInclusive<f64>) -> bool {
        range.contains(self)
    }
}

impl Scalar for Duration {
    fn text(self) -> String {
        self.to_toml().to_string()
    }
}
impl Config for Duration {
    type Scalar = Duration;
    fn kind() -> Kind {
        Kind::Duration
    }
    fn load(&mut self, item: &Item, loader: &mut Loader<'_>) {
        let value = item.as_str().and_then(Duration::parse);
        loader.set(item, self, value, "a duration such as \"300ms\", \"0.3s\" or \"2min\"");
    }
    fn to_toml(&self) -> Value {
        Value::from(self.to_string())
    }
    fn in_range(&self, range: &RangeInclusive<Duration>) -> bool {
        range.contains(self)
    }
}

impl Config for Angle {
    type Scalar = f32;
    fn kind() -> Kind {
        Kind::Angle
    }
    fn load(&mut self, item: &Item, loader: &mut Loader<'_>) {
        let value = number(item).filter(|v| (*v as f32).is_finite()).map(angle_from_deg);
        loader.set(item, self, value, "an angle in degrees");
    }
    /// The fewest digits that give the same angle: 45 is written `45.0` and not `45.000004`.
    fn to_toml(&self) -> Value {
        let deg = (self.rad() as f64).to_degrees();
        let rounded = (0..17).filter_map(|digits| format!("{deg:.digits$e}").parse().ok());
        let exact = |&deg: &f64| angle_from_deg(deg).rad().to_bits() == self.rad().to_bits();
        // All 17 digits fail only when they happen to be the short form of an `f32`, and then
        // the next number is not.
        Value::from(rounded.into_iter().find(exact).unwrap_or(deg.next_up()))
    }
    /// Whether the direction lies on the arc, however it is written: 270 and -90 are the same
    /// direction. The margin covers the conversion to radians and back.
    fn in_range(&self, range: &RangeInclusive<f32>) -> bool {
        const MARGIN: f32 = 1e-3;
        let (lo, hi) = (range.start() - MARGIN, range.end() + MARGIN);
        [-360.0, 0.0, 360.0].iter().any(|turn| (lo..=hi).contains(&(self.deg() + turn)))
    }
}

impl Config for Vec2 {
    type Scalar = f32;
    fn kind() -> Kind {
        Kind::Vec2
    }
    fn load(&mut self, item: &Item, loader: &mut Loader<'_>) {
        let mut xy = [0.0; 2];
        xy.load(item, loader);
        *self = Vec2::from_array(xy);
    }
    fn to_toml(&self) -> Value {
        self.to_array().to_toml()
    }
    fn in_range(&self, range: &RangeInclusive<f32>) -> bool {
        self.to_array().in_range(range)
    }
}

impl Config for SocketAddrV4 {
    type Scalar = NoRange;
    fn kind() -> Kind {
        Kind::Address
    }
    fn load(&mut self, item: &Item, loader: &mut Loader<'_>) {
        let value = item.as_str().and_then(|text| text.parse().ok());
        loader.set(item, self, value, "an address such as \"224.5.23.2:10006\"");
    }
    fn to_toml(&self) -> Value {
        Value::from(self.to_string())
    }
}

impl<const N: usize> Config for FixedStr<N> {
    type Scalar = NoRange;
    fn kind() -> Kind {
        Kind::Text { max: Some(N) }
    }
    fn load(&mut self, item: &Item, loader: &mut Loader<'_>) {
        let value = item.as_str().filter(|text| text.len() <= N).map(FixedStr::from_str_truncated);
        loader.set(item, self, value, format_args!("text of at most {N} bytes"));
    }
    fn to_toml(&self) -> Value {
        text_value(self.as_str())
    }
}

/// For shell-side config only: a module's config stays free of the heap.
impl Config for String {
    type Scalar = NoRange;
    fn kind() -> Kind {
        Kind::Text { max: None }
    }
    fn load(&mut self, item: &Item, loader: &mut Loader<'_>) {
        loader.set(item, self, item.as_str().map(str::to_string), "text");
    }
    fn to_toml(&self) -> Value {
        text_value(self.as_str())
    }
}

impl Config for TeamColor {
    type Scalar = NoRange;
    fn kind() -> Kind {
        enum_kind(&["Yellow", "Blue"])
    }
    fn load(&mut self, item: &Item, loader: &mut Loader<'_>) {
        loader.variant(item, self, &[("Yellow", TeamColor::Yellow), ("Blue", TeamColor::Blue)]);
    }
    fn to_toml(&self) -> Value {
        Value::from(match self {
            TeamColor::Yellow => "Yellow",
            TeamColor::Blue => "Blue",
        })
    }
}

impl<T: Config, const N: usize> Config for [T; N] {
    type Scalar = T::Scalar;
    fn kind() -> Kind {
        Kind::Array { len: N, item: Box::new(T::kind()) }
    }
    fn load(&mut self, item: &Item, loader: &mut Loader<'_>) {
        let Some(items) = loader.items(item) else { return };
        if items.len() != N {
            let message = format!("expected {N} items, found {}", items.len());
            return loader.problem(item, ProblemKind::WrongType, message);
        }
        for (i, (slot, item)) in self.iter_mut().zip(&items).enumerate() {
            loader.below(format_args!("[{i}]"), |loader| slot.load(item, loader));
        }
    }
    fn to_toml(&self) -> Value {
        Value::Array(Array::from_iter(self.iter().map(T::to_toml)))
    }
    fn in_range(&self, range: &RangeInclusive<T::Scalar>) -> bool {
        self.iter().all(|item| item.in_range(range))
    }
}

impl<T: Config + Copy + Default, const N: usize> Config for FixedVec<T, N> {
    type Scalar = T::Scalar;
    fn kind() -> Kind {
        Kind::List { max: N, item: Box::new(T::kind()) }
    }
    fn load(&mut self, item: &Item, loader: &mut Loader<'_>) {
        let Some(items) = loader.items(item) else { return };
        if items.len() > N {
            let message = format!("expected at most {N} items, found {}", items.len());
            return loader.problem(item, ProblemKind::WrongType, message);
        }
        self.clear();
        for (i, item) in items.iter().enumerate() {
            let mut value = T::default();
            loader.below(format_args!("[{i}]"), |loader| value.load(item, loader));
            // Fits: the length was checked above.
            let _ = self.push(value);
        }
    }
    fn to_toml(&self) -> Value {
        Value::Array(Array::from_iter(self.iter().map(T::to_toml)))
    }
    fn in_range(&self, range: &RangeInclusive<T::Scalar>) -> bool {
        self.iter().all(|item| item.in_range(range))
    }
}

/// A table from robot id to item: `{ 3 = 1.05, 11 = 0.98 }`.
impl<T: Config + Copy + Default> Config for RobotArray<T> {
    type Scalar = T::Scalar;
    fn kind() -> Kind {
        Kind::PerRobot(Box::new(T::kind()))
    }
    fn load(&mut self, item: &Item, loader: &mut Loader<'_>) {
        let Some(table) = item.as_table_like() else {
            return loader.wrong_type(item, "a table from robot id to value");
        };
        self.clear();
        for (key, item) in table.iter() {
            loader.below(format_args!(".{key}"), |loader| {
                let Some(id) = key.parse().ok().and_then(RobotId::new) else {
                    let message = format!("`{key}` is not a robot id from 0 to {}", MAX_ROBOTS - 1);
                    return loader.problem(item, ProblemKind::WrongType, message);
                };
                let mut value = T::default();
                value.load(item, loader);
                self.insert(id, value);
            });
        }
    }
    fn to_toml(&self) -> Value {
        Value::InlineTable(self.iter().map(|(id, value)| (id.to_string(), value.to_toml())).collect())
    }
    fn in_range(&self, range: &RangeInclusive<T::Scalar>) -> bool {
        self.iter().all(|(_, item)| item.in_range(range))
    }
}

/// `None` is written `"none"`, because TOML has no null and leaving the key out means "as in
/// the layer below".
impl<T: Config + Default> Config for Option<T> {
    type Scalar = T::Scalar;
    fn kind() -> Kind {
        Kind::Optional(Box::new(T::kind()))
    }
    fn load(&mut self, item: &Item, loader: &mut Loader<'_>) {
        if item.as_str() == Some("none") {
            *self = None;
        } else {
            self.get_or_insert_default().load(item, loader);
        }
    }
    fn to_toml(&self) -> Value {
        self.as_ref().map_or_else(|| Value::from("none"), T::to_toml)
    }
    fn in_range(&self, range: &RangeInclusive<T::Scalar>) -> bool {
        self.as_ref().is_none_or(|value| value.in_range(range))
    }
}
