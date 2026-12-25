//! The configuration a session recorded, read back from its TOML records.
//!
//! The stack writes three kinds of config record: the schema and the values when the session
//! starts, and every change after that. Their formats are documented on `schema_toml` and
//! `changes_toml` of `tyr::session`; the parsers here are the inverse. A part that makes no
//! sense is left out and named among the problems, so that a recording from a newer stack
//! still shows what this build does understand.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use base::Timestamp;
use config::{Entry, Kind, Restart};
use record::reader::{Body, Reader, StreamId};
use record::store::ConfigPart;
use toml_edit::{Array, DocumentMut, InlineTable, Item, Value};

/// More steps than any real path has, and few enough to build a tree by recursion.
const MAX_STEPS: usize = 32;
/// Change records parsed per call of [`Recorded::update`], so that a long session does not
/// hold up a frame.
const CHANGES_PER_UPDATE: usize = 256;

/// What a config change record says, in one line for a timeline marker:
/// `goalie.box_notch = 900.0`, with a count when several values changed together.
pub fn change_label(text: &str) -> Option<String> {
    let doc: DocumentMut = text.parse().ok()?;
    let changes = doc.get("changes")?.as_array()?;
    let first = changes.get(0)?.as_inline_table()?;
    let path = first.get("path")?.as_str()?;
    let new = first.get("new")?.to_string();
    let more = match changes.len() {
        1 => String::new(),
        n => format!(" and {} more", n - 1),
    };
    Some(format!("{path} = {}{more}", new.trim()))
}

/// One changed value, as a change record lists it.
#[derive(Clone, Debug, PartialEq)]
pub struct ValueChange {
    pub path: String,
    /// TOML text, as is `new`.
    pub old: String,
    pub new: String,
    /// The layer the new value comes from: `default`, `project`, `user` or `edit`.
    pub source: String,
}

/// A [`ValueChange`] and when it happened.
#[derive(Clone, Debug, PartialEq)]
pub struct Change {
    pub record: u64,
    /// The config version it led to.
    pub version: u64,
    pub time: Timestamp,
    pub value: ValueChange,
}

/// The entries of a schema record and what in it could not be read.
///
/// Two things are not in the record: the limits of an integer type, so that every
/// [`Kind::Int`] here has those of `i64`, and the docs of groups, so that every string of
/// [`Entry::groups`] is empty.
pub fn parse_schema(text: &str) -> (Vec<Entry>, Vec<String>) {
    parse_list(text, "values", "schema", entry)
}

/// The values of a change record and what in it could not be read.
pub fn parse_changes(text: &str) -> (Vec<ValueChange>, Vec<String>) {
    parse_list(text, "changes", "change", |table| {
        let toml = |key| table.get(key).map(value_text).ok_or(format!("no `{key}`"));
        Ok(ValueChange {
            path: text_of(table, "path")?,
            old: toml("old")?,
            new: toml("new")?,
            source: text_of(table, "source").unwrap_or_default(),
        })
    })
}

fn parse_list<T>(
    text: &str,
    key: &str,
    what: &str,
    parse: impl Fn(&InlineTable) -> Result<T, String>,
) -> (Vec<T>, Vec<String>) {
    let doc: DocumentMut = match text.parse() {
        Ok(doc) => doc,
        Err(error) => return (vec![], vec![format!("config {what}: {error}")]),
    };
    let Some(list) = doc.get(key).and_then(Item::as_array) else {
        return (vec![], vec![format!("config {what}: no list `{key}`")]);
    };
    let (mut out, mut problems) = (vec![], vec![]);
    for (index, value) in list.iter().enumerate() {
        match value.as_inline_table().ok_or("not a table".to_string()).and_then(&parse) {
            Ok(parsed) => out.push(parsed),
            Err(problem) => problems.push(format!("config {what}: entry {index}: {problem}")),
        }
    }
    (out, problems)
}

fn text_of(table: &InlineTable, key: &str) -> Result<String, String> {
    table.get(key).and_then(Value::as_str).map(str::to_string).ok_or(format!("no text `{key}`"))
}

fn entry(table: &InlineTable) -> Result<Entry, String> {
    let path = text_of(table, "path")?;
    let steps = path.split('.').count();
    if steps > MAX_STEPS {
        return Err(format!("a path of {steps} steps"));
    }
    let wrong = |error: String| format!("`{path}`: {error}");
    let toml = |key| table.get(key).map(value_text);
    Ok(Entry {
        doc: text_of(table, "doc").unwrap_or_default(),
        groups: vec![String::new(); steps - 1],
        kind: kind(table.get("type").ok_or("no `type`".into()).map_err(wrong)?).map_err(wrong)?,
        unit: text_of(table, "unit").unwrap_or_default(),
        range: toml("min").zip(toml("max")),
        step: toml("step"),
        default: toml("default").ok_or("no `default`".into()).map_err(wrong)?,
        user: table.get("user").and_then(Value::as_bool).unwrap_or(false),
        restart: match table.get("restart").and_then(Value::as_str) {
            Some("module") => Restart::Module,
            Some("process") => Restart::Process,
            _ => Restart::Live,
        },
        path,
    })
}

/// The recursion is bounded by the nesting the TOML parser accepts.
fn kind(value: &Value) -> Result<Kind, String> {
    if let Some(name) = value.as_str() {
        return Ok(match name {
            "bool" => Kind::Bool,
            "int" => Kind::Int { min: i64::MIN, max: i64::MAX },
            "float" => Kind::Float,
            "duration" => Kind::Duration,
            "angle" => Kind::Angle,
            "vec2" => Kind::Vec2,
            "address" => Kind::Address,
            "text" => Kind::Text { max: None },
            _ => return Err(format!("unknown type `{name}`")),
        });
    }
    let unknown = || format!("unknown type `{}`", value_text(value));
    let (key, part) = value.as_inline_table().and_then(|table| table.iter().next()).ok_or_else(unknown)?;
    let size = |part: &Value, key: Option<&str>| {
        let number = key.map_or(Some(part), |key| part.as_inline_table()?.get(key));
        number.and_then(Value::as_integer).and_then(|size| usize::try_from(size).ok()).ok_or_else(unknown)
    };
    let item = || {
        let item = part.as_inline_table().and_then(|part| part.get("item")).ok_or_else(unknown)?;
        kind(item).map(Box::new)
    };
    let list = || part.as_array().ok_or_else(unknown);
    Ok(match key {
        "text" => Kind::Text { max: Some(size(part, None)?) },
        "enum" => Kind::Enum(list()?.iter().filter_map(Value::as_str).map(str::to_string).collect()),
        "array" => Kind::Array { len: size(part, Some("len"))?, item: item()? },
        "list" => Kind::List { max: size(part, Some("max"))?, item: item()? },
        "per_robot" => Kind::PerRobot(Box::new(kind(part)?)),
        "optional" => Kind::Optional(Box::new(kind(part)?)),
        "struct" => Kind::Struct(entries(list()?)?),
        _ => return Err(unknown()),
    })
}

fn entries(list: &Array) -> Result<Vec<Entry>, String> {
    list.iter().map(|value| entry(value.as_inline_table().ok_or("not a table")?)).collect()
}

/// The value at a dotted path of a values document, as TOML text on one line.
pub fn lookup(doc: &DocumentMut, path: &str) -> Option<String> {
    let item = path.split('.').try_fold(doc.as_item(), |item, key| item.get(key))?;
    item.clone().into_value().ok().map(|value| value_text(&value))
}

/// A value without the spaces and comments around it.
fn value_text(value: &Value) -> String {
    value.clone().decorated("", "").to_string()
}

/// Whether two TOML texts say the same value: `600` and `600.0` do, and so do `[1,2]` and
/// `[1, 2]`.
pub fn same_value(a: &str, b: &str) -> bool {
    fn same(a: &Value, b: &Value) -> bool {
        let number = |value: &Value| value.as_float().or(value.as_integer().map(|int| int as f64));
        match (a, b) {
            (Value::Integer(a), Value::Integer(b)) => a.value() == b.value(),
            (Value::String(a), Value::String(b)) => a.value() == b.value(),
            (Value::Array(a), Value::Array(b)) => {
                a.len() == b.len() && a.iter().zip(b).all(|(a, b)| same(a, b))
            }
            (Value::InlineTable(a), Value::InlineTable(b)) => {
                let found = |key, value| b.get(key).is_some_and(|other| same(value, other));
                a.len() == b.len() && a.iter().all(|(key, value)| found(key, value))
            }
            _ => match (number(a), number(b)) {
                (Some(a), Some(b)) => a == b,
                _ => value_text(a) == value_text(b),
            },
        }
    }
    a == b || matches!((a.parse(), b.parse()), (Ok(a), Ok(b)) if same(&a, &b))
}

/// The configuration of the open session at the cursor. It reads the recording again only
/// when there are new config records or the cursor crossed one.
#[derive(Default)]
pub struct Recorded {
    /// Counts the times anything below became something else.
    pub generation: u64,
    /// Every value of the stack, in declaration order.
    pub entries: Vec<Entry>,
    /// The value of each entry at the cursor, as TOML text. `None` when it is not recorded.
    pub values: Vec<Option<String>>,
    /// The values the recording started from, before any change.
    pub initial: Vec<Option<String>>,
    /// For each entry, its positions in [`Self::changes`].
    pub history: Vec<Vec<usize>>,
    /// Every change of the session, oldest first, also those after the cursor.
    pub changes: Vec<Change>,
    /// The config version in force at the cursor. `None` before the first values.
    pub version: Option<u64>,

    session: Option<(PathBuf, Timestamp)>,
    schema_record: Option<u64>,
    schema_problems: Vec<String>,
    values_record: Option<u64>,
    values_version: u64,
    values_problems: Vec<String>,
    change_problems: Vec<String>,
    change_records: usize,
    /// How many of `changes` are at or before the cursor.
    applied: usize,
    by_path: HashMap<String, usize>,
}

impl Recorded {
    /// Brings everything up to date with the session in `dir` at `cursor`. Returns whether
    /// there is more to read, which the next call goes on with.
    pub fn update(&mut self, reader: &Reader, dir: &Path, cursor: Timestamp) -> bool {
        let started = reader.time_range().0;
        let same = self.session.as_ref().is_some_and(|(open, start)| open == dir && *start == started);
        if !same {
            let generation = self.generation + 1;
            *self = Self { generation, session: Some((dir.to_path_buf(), started)), ..Self::default() };
        }

        let records = reader.stream(StreamId::config(ConfigPart::Change));
        let end = records.len().min(self.change_records + CHANGES_PER_UPDATE);
        let new = records.get(self.change_records..end).unwrap_or(&[]);
        for &record in new {
            self.read_changes(reader, record);
        }
        let more = end < records.len();
        self.change_records = end;

        let part = |part| reader.at(StreamId::config(part), cursor);
        // Before the first schema there is still the first schema to go by.
        let schema = part(ConfigPart::Schema)
            .or_else(|| reader.stream(StreamId::config(ConfigPart::Schema)).first().copied());
        let new_schema = schema != self.schema_record;
        if new_schema {
            self.schema_record = schema;
            let text = schema.map(|record| config_text(reader, record));
            (self.entries, self.schema_problems) = match text {
                None => (vec![], vec![]),
                Some(Ok((_, text))) => parse_schema(text),
                Some(Err(problem)) => (vec![], vec![format!("config schema: {problem}")]),
            };
            self.by_path =
                self.entries.iter().enumerate().map(|(index, entry)| (entry.path.clone(), index)).collect();
        }
        if new_schema || !new.is_empty() {
            self.history = vec![vec![]; self.entries.len()];
            for (position, change) in self.changes.iter().enumerate() {
                if let Some(index) = self.by_path.get(&change.value.path) {
                    self.history[*index].push(position);
                }
            }
        }

        let values = part(ConfigPart::Values);
        let new_values = new_schema || values != self.values_record;
        if new_values {
            self.values_record = values;
            self.read_values(reader);
        }

        let applied = self.changes.partition_point(|change| change.time <= cursor);
        if new_values || !new.is_empty() || applied != self.applied {
            self.applied = applied;
            self.apply_changes();
            self.generation += 1;
        }
        more
    }

    /// What of the config records could not be read.
    pub fn problems(&self) -> impl Iterator<Item = &str> {
        let all = [&self.schema_problems, &self.values_problems, &self.change_problems];
        all.into_iter().flatten().map(String::as_str)
    }

    /// The entry with this path.
    pub fn find(&self, path: &str) -> Option<&Entry> {
        self.by_path.get(path).and_then(|index| self.entries.get(*index))
    }

    /// Whether the change at this position of [`Self::changes`] is at or before the cursor.
    pub fn is_applied(&self, change: usize) -> bool {
        change < self.applied
    }

    /// Whether the entry differs at the cursor from its default. Not for one without a value.
    pub fn is_modified(&self, index: usize) -> bool {
        self.values[index].as_ref().is_some_and(|value| !same_value(value, &self.entries[index].default))
    }

    /// Whether the entry was changed to a value that the stack does not use yet, because
    /// something has to restart first.
    pub fn is_pending(&self, index: usize) -> bool {
        let (now, before) = (&self.values[index], &self.initial[index]);
        self.entries[index].restart != Restart::Live
            && matches!((now, before), (Some(now), Some(before)) if !same_value(now, before))
    }

    fn read_changes(&mut self, reader: &Reader, record: u64) {
        let (values, problems) = match config_text(reader, record) {
            Ok((_, text)) => parse_changes(text),
            Err(problem) => (vec![], vec![format!("config change: {problem}")]),
        };
        self.change_problems.extend(problems);
        let Ok(entry) = reader.get(record) else { return };
        let (version, time) = (entry.key, entry.time);
        self.changes.extend(values.into_iter().map(|value| Change { record, version, time, value }));
    }

    fn read_values(&mut self, reader: &Reader) {
        self.initial = vec![None; self.entries.len()];
        self.values_problems.clear();
        let Some(record) = self.values_record else { return };
        let parsed = config_text(reader, record).and_then(|(version, text)| {
            let doc = text.parse::<DocumentMut>().map_err(|error| error.to_string())?;
            Ok((version, doc))
        });
        match parsed {
            Ok((version, doc)) => {
                self.values_version = version;
                self.initial = self.entries.iter().map(|entry| lookup(&doc, &entry.path)).collect();
            }
            Err(problem) => self.values_problems.push(format!("config values: {problem}")),
        }
    }

    fn apply_changes(&mut self) {
        self.values.clone_from(&self.initial);
        self.version = self.values_record.map(|_| self.values_version);
        for change in &self.changes[..self.applied] {
            // One written before the values is already in them.
            if self.values_record.is_none_or(|values| change.record < values) {
                continue;
            }
            self.version = Some(change.version);
            if let Some(index) = self.by_path.get(&change.value.path) {
                self.values[*index] = Some(change.value.new.clone());
            }
        }
    }
}

/// The version and the text of a config record.
fn config_text(reader: &Reader, record: u64) -> Result<(u64, &str), String> {
    let entry = reader.get(record).map_err(|error| error.to_string())?;
    let Body::Config(_, bytes) = entry.body else { return Err("not a config record".into()) };
    let text = std::str::from_utf8(bytes).map_err(|error| error.to_string())?;
    Ok((entry.key, text))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::demo;
    use base::containers::FixedVec;
    use base::{Duration, RobotArray, Vec2};
    use config::Config;
    use record::store::{SegmentSize, Writer};

    const SIZE: SegmentSize = SegmentSize { bytes: 1 << 20, rows: 1 << 10 };
    const START: Timestamp = Timestamp::from_nanos(1_000_000_000_000);

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("tyr-gui-cfg-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    fn at(seconds: f64) -> Timestamp {
        START + Duration::from_secs_f64(seconds)
    }

    /// A finished demo session of `seconds` seconds and its directory.
    pub(crate) fn demo_session(name: &str, seconds: f64) -> (Reader, PathBuf) {
        let dir = temp(name);
        demo::write(&dir, START, seconds).unwrap();
        (Reader::open(&dir).unwrap(), dir)
    }

    fn value<'a>(recorded: &'a Recorded, path: &str) -> &'a str {
        recorded.values[recorded.by_path[path]].as_deref().unwrap()
    }

    #[test]
    fn the_demo_configuration_is_read_back_at_every_moment() {
        let (reader, dir) = demo_session("demo", 30.0);
        let mut recorded = Recorded::default();
        assert!(!recorded.update(&reader, &dir, at(1.0)));
        assert_eq!(recorded.problems().count(), 0, "{:?}", recorded.problems().collect::<Vec<_>>());
        assert_eq!(recorded.entries.len(), 12);
        assert!(recorded.values.iter().all(Option::is_some));

        let notch = recorded.find("soccer.goalie.box_notch").unwrap();
        assert_eq!(notch.range, Some(("0.0".into(), "2000.0".into())));
        assert_eq!((notch.step.as_deref(), notch.unit.as_str()), (Some("10.0"), "mm"));
        assert_eq!((&notch.kind, notch.default.as_str()), (&Kind::Float, "600.0"));
        let kind = |path: &str| recorded.find(path).unwrap().kind.clone();
        assert_eq!(kind("soccer.kickoff.positions"), Kind::List { max: 8, item: Box::new(Kind::Vec2) });
        assert_eq!(kind("soccer.kick.calibration"), Kind::PerRobot(Box::new(Kind::Float)));
        assert_eq!(kind("vision.ball.max_speed"), Kind::Optional(Box::new(Kind::Float)));
        assert_eq!(kind("soccer.name"), Kind::Text { max: Some(32) });
        let vision = recorded.find("shell.network.vision").unwrap();
        assert_eq!((vision.user, vision.restart, vision.groups.len()), (true, Restart::Process, 2));

        assert_eq!(value(&recorded, "soccer.kick.calibration"), "{ 3 = 1.05 }", "a table of its own");
        assert_eq!(value(&recorded, "soccer.goalie.box_notch"), "600.0");
        assert_eq!(recorded.version, Some(1));
        let modified: Vec<_> = (0..12)
            .filter(|index| recorded.is_modified(*index))
            .map(|index| recorded.entries[index].path.as_str())
            .collect();
        assert_eq!(modified, ["vision.merge_distance"]);

        assert_eq!(recorded.changes.len(), 3, "also those after the cursor");
        let generation = recorded.generation;
        recorded.update(&reader, &dir, at(7.9));
        assert_eq!(recorded.generation, generation, "no change was crossed");
        recorded.update(&reader, &dir, at(8.0));
        assert_eq!(value(&recorded, "soccer.goalie.box_notch"), "900.0");
        assert_eq!((recorded.version, recorded.generation), (Some(2), generation + 1));
        recorded.update(&reader, &dir, at(29.0));
        assert_eq!(value(&recorded, "soccer.attack.aggressive"), "true");
        assert_eq!(value(&recorded, "soccer.attack.shot_cone"), "30.0");
        assert_eq!(recorded.version, Some(3));
        recorded.update(&reader, &dir, at(1.0));
        assert_eq!(value(&recorded, "soccer.goalie.box_notch"), "600.0", "back in time");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn newer_values_replace_the_changes_before_them() {
        let dir = temp("values");
        let mut writer = Writer::create(&dir, START, START, "test", SIZE).unwrap();
        let schema = r#"values = [{ path = "a", type = "int", default = 0, restart = "process" }]"#;
        let mut put = |part, version, seconds, text: &str| {
            writer.config(part, version, at(seconds), text.as_bytes()).unwrap();
        };
        put(ConfigPart::Schema, 1, 0.0, schema);
        put(ConfigPart::Values, 1, 0.0, "a = 1");
        put(ConfigPart::Change, 2, 1.0, "changes = [{ path = 'a', old = 1, new = 2, source = 'edit' }]");
        put(ConfigPart::Values, 3, 2.0, "a = 3");
        put(ConfigPart::Change, 4, 3.0, "changes = [{ path = 'a', old = 3, new = 4, source = 'edit' }]");
        put(ConfigPart::Change, 5, 4.0, "changes = [");
        writer.close();
        let reader = Reader::open(&dir).unwrap();
        let mut recorded = Recorded::default();
        for (seconds, now, version, pending) in
            [(0.5, "1", 1, false), (1.5, "2", 2, true), (2.5, "3", 3, false), (3.5, "4", 4, true)]
        {
            recorded.update(&reader, &dir, at(seconds));
            assert_eq!((value(&recorded, "a"), recorded.version), (now, Some(version)));
            assert_eq!(recorded.is_pending(0), pending, "{seconds}");
        }
        assert_eq!(recorded.problems().count(), 1, "the broken change is reported");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_session_without_config_has_no_entries() {
        let dir = temp("none");
        Writer::create(&dir, START, START, "test", SIZE).unwrap().close();
        let reader = Reader::open(&dir).unwrap();
        let mut recorded = Recorded::default();
        recorded.update(&reader, &dir, at(0.0));
        assert!(recorded.entries.is_empty() && recorded.changes.is_empty());
        assert_eq!((recorded.version, recorded.problems().count()), (None, 0));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn what_makes_no_sense_is_reported_and_the_rest_is_kept() {
        assert_eq!(parse_schema("values = [").1.len(), 1);
        assert_eq!(parse_schema("").1.len(), 1);
        assert_eq!(parse_changes("changes = 3").1.len(), 1);
        let deep = "a.".repeat(100_000) + "a";
        let text = format!(
            r#"values = [
              3,
              {{ path = "{deep}", type = "int", default = 0 }},
              {{ path = "a", type = "quaternion", default = 0 }},
              {{ path = "b", type = {{ array = {{ len = -1, item = "int" }} }}, default = 0 }},
              {{ path = "c", type = {{ list = 3 }}, default = 0 }},
              {{ path = "d", type = "int" }},
              {{ path = "e", type = "int", default = 7, colour = "red" }},
            ]
            other = 1"#
        );
        let (entries, problems) = parse_schema(&text);
        assert_eq!(entries.iter().map(|entry| entry.path.as_str()).collect::<Vec<_>>(), ["e"]);
        assert_eq!(problems.len(), 6, "{problems:?}");
        assert!(problems[2].contains("quaternion"));
    }

    #[test]
    fn equal_values_may_be_written_differently() {
        assert!(same_value("600", "600.0") && same_value("[1.0,2]", "[1, 2.0]"));
        assert!(same_value("{ a = 1, b = 2 }", "{b=2,a=1}") && same_value("\"x\"", "'x'"));
        assert!(!same_value("1", "true") && !same_value("[1]", "[1, 2]"));
        assert!(!same_value("9007199254740993", "9007199254740992"), "beyond the precision of a float");
    }

    #[derive(Config, Clone, Copy)]
    struct Item {
        /// Has a "quote"
        #[config(default = 1.5, unit = "mm", range = 0.0..=2.0, step = 0.5)]
        x: f32,
    }

    #[derive(Config, Clone)]
    struct Everything {
        /// A whole number
        #[config(default = 3, user, restart = "module")]
        int: i64,
        /// Text
        #[config(default = "it's".into())]
        text: base::FixedStr<16>,
        /// Any text
        #[config(default = "a\nb".into())]
        long: String,
        /// An array
        #[config(default = [Vec2::X; 2])]
        array: [Vec2; 2],
        /// A list of structs
        #[config(default = FixedVec::new())]
        list: FixedVec<Item, 4>,
        /// For some robots
        #[config(default = RobotArray::new())]
        per_robot: RobotArray<bool>,
        /// Perhaps
        #[config(default = None, range = Duration::ZERO..=Duration::from_secs(1))]
        optional: Option<Duration>,
        /// A direction
        #[config(default = base::Angle::from_deg(45.0), range = 0.0..=90.0)]
        angle: base::Angle,
        item: Item,
    }

    /// Takes the type's own limits out of every integer: the recording does not have them.
    fn without_limits(entries: Vec<Entry>) -> Vec<Entry> {
        fn free(kind: Kind) -> Kind {
            let boxed = |item: Box<Kind>| Box::new(free(*item));
            match kind {
                Kind::Int { .. } => Kind::Int { min: i64::MIN, max: i64::MAX },
                Kind::Array { len, item } => Kind::Array { len, item: boxed(item) },
                Kind::List { max, item } => Kind::List { max, item: boxed(item) },
                Kind::PerRobot(item) => Kind::PerRobot(boxed(item)),
                Kind::Optional(item) => Kind::Optional(boxed(item)),
                Kind::Struct(entries) => Kind::Struct(without_limits(entries)),
                other => other,
            }
        }
        entries.into_iter().map(|entry| Entry { kind: free(entry.kind.clone()), ..entry }).collect()
    }

    #[test]
    fn the_schema_the_stack_writes_is_read_back() {
        for schema in [config::schema::<tyr::shell_cfg::Cfg>(), config::schema::<Everything>()] {
            let (entries, problems) = parse_schema(&tyr::session::schema_toml(&schema));
            assert_eq!(problems, Vec::<String>::new());
            assert_eq!(entries, without_limits(schema));
        }
    }

    #[test]
    fn the_values_the_stack_writes_are_read_back() {
        let text = config::to_text(&tyr::shell_cfg::Cfg::default());
        let doc: DocumentMut = text.parse().unwrap();
        for entry in config::schema::<tyr::shell_cfg::Cfg>() {
            assert_eq!(lookup(&doc, &entry.path).as_ref(), Some(&entry.default), "{}", entry.path);
        }
    }

    #[test]
    fn the_changes_the_stack_writes_are_read_back() {
        use config::Source;
        let sources = [
            (Source::Default, "default"),
            (Source::Project, "project"),
            (Source::User, "user"),
            (Source::Edit, "edit"),
        ];
        let values =
            [("600.0", "900.0"), ("\"1s\"", "\"a\\nb\""), ("[1.0, 2.0]", "[]"), ("{ 3 = 1.05 }", "{}")];
        let changes = sources.iter().zip(values).map(|((source, _), (old, new))| config::Change {
            path: format!("a.{old}"),
            old: old.into(),
            new: new.into(),
            source: *source,
            restart: Restart::Live,
        });
        let changes: Vec<_> = changes.collect();
        let (parsed, problems) = parse_changes(&tyr::session::changes_toml(&changes));
        assert_eq!(problems, Vec::<String>::new());
        let expected = changes.into_iter().zip(sources).map(|(change, (_, source))| ValueChange {
            path: change.path,
            old: change.old,
            new: change.new,
            source: source.into(),
        });
        assert_eq!(parsed, expected.collect::<Vec<_>>());
    }
}
