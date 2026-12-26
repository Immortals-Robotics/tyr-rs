//! The configuration a session recorded, read back from its TOML records.
//!
//! The stack writes three kinds of config record: the schema and the values when the session
//! starts, and every change after that. `config` writes the schema and the changes and reads
//! them back; a record it cannot read is named among the problems.

use std::collections::HashMap;

use base::Timestamp;
use config::{Entry, Restart, Source};
use record::reader::{Body, Reader, StreamId};
use record::store::ConfigPart;
use toml_edit::{DocumentMut, Value};

use crate::settings;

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

/// A recorded value: its TOML text, and what that says, so that a pane can show it in every
/// frame without parsing it again.
#[derive(Clone, Debug)]
pub struct Toml {
    pub text: String,
    pub value: Value,
}

impl Toml {
    /// A value without the spaces and comments around it.
    pub fn new(value: &Value) -> Self {
        let value = value.clone().decorated("", "");
        Self { text: value.to_string(), value }
    }

    /// A text that is not TOML stands for itself.
    fn parse(text: &str) -> Self {
        Self { text: text.to_string(), value: text.parse().unwrap_or_else(|_| text.into()) }
    }
}

impl PartialEq for Toml {
    fn eq(&self, other: &Self) -> bool {
        self.text == other.text
    }
}

/// One changed value, as a change record lists it.
#[derive(Clone, Debug, PartialEq)]
pub struct ValueChange {
    pub path: String,
    pub old: Toml,
    pub new: Toml,
    /// The layer the new value comes from.
    pub source: Source,
}

/// What a layer of the configuration is called on the screen.
pub fn source_name(source: Source) -> &'static str {
    match source {
        Source::Default => "default",
        Source::Project => "project",
        Source::User => "this machine",
        Source::Edit => "edit",
    }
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

/// The entries of a schema record, or why it could not be read.
pub fn parse_schema(text: &str) -> (Vec<Entry>, Vec<String>) {
    match config::parse_schema(text) {
        Ok(entries) => (entries, vec![]),
        Err(error) => (vec![], vec![format!("config schema: {error}")]),
    }
}

/// The values of a change record, or why it could not be read.
pub fn parse_changes(text: &str) -> (Vec<ValueChange>, Vec<String>) {
    let change = |change: config::Change| ValueChange {
        path: change.path,
        old: Toml::parse(&change.old),
        new: Toml::parse(&change.new),
        source: change.source,
    };
    match config::parse_changes(text) {
        Ok(changes) => (changes.into_iter().map(change).collect(), vec![]),
        Err(error) => (vec![], vec![format!("config change: {error}")]),
    }
}

/// The value at a dotted path of a values document, with its text on one line.
pub fn lookup(doc: &DocumentMut, path: &str) -> Option<Toml> {
    let item = path.split('.').try_fold(doc.as_item(), |item, key| item.get(key))?;
    item.clone().into_value().ok().map(|value| Toml::new(&value))
}

fn value_text(value: &Value) -> String {
    Toml::new(value).text
}

/// Whether two TOML texts say the same value: `600` and `600.0` do, and so do `[1,2]` and
/// `[1, 2]`.
pub fn same_value(a: &Toml, b: &Toml) -> bool {
    fn same(a: &Value, b: &Value) -> bool {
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
            _ => match (settings::number(a), settings::number(b)) {
                (Some(a), Some(b)) => a == b,
                _ => value_text(a) == value_text(b),
            },
        }
    }
    a.text == b.text || same(&a.value, &b.value)
}

/// The configuration of the open session at the cursor. It reads the recording again only
/// when there are new config records or the cursor crossed one.
#[derive(Default)]
pub struct Recorded {
    /// Counts the times anything below became something else.
    pub generation: u64,
    /// Every value of the stack, in declaration order.
    pub entries: Vec<Entry>,
    /// The default of each entry.
    pub defaults: Vec<Toml>,
    /// The value of each entry at the cursor. `None` when it is not recorded.
    pub values: Vec<Option<Toml>>,
    /// The values the modules run with at the cursor, as the stack last recorded them in full.
    /// A value that waits for a restart is the old one here.
    pub running: Vec<Option<Toml>>,
    /// For each entry, its positions in [`Self::changes`].
    pub history: Vec<Vec<usize>>,
    /// Every change of the session, oldest first, also those after the cursor.
    pub changes: Vec<Change>,
    /// The config version in force at the cursor. `None` before the first values.
    pub version: Option<u64>,

    session: u64,
    schema_record: Option<u64>,
    schema_problems: Vec<String>,
    values_record: Option<u64>,
    values_version: u64,
    values_problems: Vec<String>,
    /// The first values of the session: what a value that needs a restart runs with.
    startup: Vec<Option<Toml>>,
    /// The newest config version of which every edit is known to be saved.
    saved_version: u64,
    change_problems: Vec<String>,
    change_records: usize,
    /// How many of `changes` are at or before the cursor.
    applied: usize,
    by_path: HashMap<String, usize>,
}

impl Recorded {
    /// Brings everything up to date with the session `reader` reads, which has the serial
    /// number `session`, at `cursor`. Returns whether there is more to read, which the next
    /// call goes on with.
    pub fn update(&mut self, reader: &Reader, session: u64, cursor: Timestamp) -> bool {
        if self.session != session {
            let generation = self.generation + 1;
            *self = Self { generation, session, ..Self::default() };
        }

        let records = reader.stream(StreamId::config(ConfigPart::Change));
        let end = records.len().min(self.change_records + CHANGES_PER_UPDATE);
        let new = records.get(self.change_records..end).unwrap_or(&[]);
        let known = self.changes.len();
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
            self.defaults = self.entries.iter().map(|entry| Toml::parse(&entry.default)).collect();
            self.by_path =
                self.entries.iter().enumerate().map(|(index, entry)| (entry.path.clone(), index)).collect();
        }
        let mut listed = known;
        if new_schema {
            self.history = vec![vec![]; self.entries.len()];
            listed = 0;
        }
        for (position, change) in self.changes.iter().enumerate().skip(listed) {
            if let Some(index) = self.by_path.get(&change.value.path) {
                self.history[*index].push(position);
            }
        }

        let values = part(ConfigPart::Values);
        let new_values = new_schema || values != self.values_record;
        if new_values {
            self.values_record = values;
            self.read_values(reader);
        }
        if new_schema {
            let first = reader.stream(StreamId::config(ConfigPart::Values)).first();
            // One that cannot be read is among the problems when the cursor is at it.
            let first = first.and_then(|record| read_document(reader, *record).ok());
            self.startup = self.values_in(first.as_ref().map(|(_, doc)| doc));
        }

        let applied = self.changes.partition_point(|change| change.time <= cursor);
        if new_values || !new.is_empty() || applied != self.applied {
            if new_values || applied < self.applied {
                self.values.clone_from(&self.running);
                self.version = self.values_record.map(|_| self.values_version);
                self.applied = 0;
            }
            self.apply_until(applied);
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

    /// The value at the cursor of the entry with this path.
    pub fn value(&self, path: &str) -> Option<&Toml> {
        self.by_path.get(path).and_then(|index| self.values.get(*index)?.as_ref())
    }

    /// The value the stack runs with at the cursor, also while an edit waits for a restart.
    pub fn running(&self, path: &str) -> Option<&Toml> {
        self.by_path.get(path).and_then(|index| self.running.get(*index)?.as_ref())
    }

    /// Whether the change at this position of [`Self::changes`] is at or before the cursor.
    pub fn is_applied(&self, change: usize) -> bool {
        change < self.applied
    }

    /// Whether the entry differs at the cursor from its default. Not for one without a value.
    pub fn is_modified(&self, index: usize) -> bool {
        self.values[index].as_ref().is_some_and(|value| !same_value(value, &self.defaults[index]))
    }

    /// Whether the entry was changed to a value that the stack does not use yet, because
    /// something has to restart first.
    pub fn is_pending(&self, index: usize) -> bool {
        let (now, running) = (&self.values[index], &self.running[index]);
        self.entries[index].restart != Restart::Live
            && matches!((now, running), (Some(now), Some(running)) if !same_value(now, running))
    }

    /// Takes in what the running stack says of its configuration: how many edits wait for a
    /// save, and at which version. Only of the stack that records this session.
    pub fn note_status(&mut self, pending: u32, version: u64) {
        if pending == 0 && self.saved_version != version {
            self.saved_version = version;
            self.generation += 1;
        }
    }

    /// Whether the value at the cursor is an edit that is not saved. An approximation from the
    /// recorded changes, because the recording does not say which edits wait: a reset that
    /// waits for a save is not seen, and a save does not come back as a change, so it is
    /// known only from the status of the stack ([`Self::note_status`]). Without one, an edit
    /// counts as not saved.
    pub fn is_unsaved(&self, index: usize) -> bool {
        self.saved_value(index).is_some()
    }

    /// The value an entry had before its edits that are not saved. `None` without any.
    pub fn saved_value(&self, index: usize) -> Option<&Toml> {
        let applied = self.history[index].iter().rev().filter(|change| self.is_applied(**change));
        let edits = applied
            .map(|change| &self.changes[*change])
            .take_while(|change| change.value.source == Source::Edit && change.version > self.saved_version);
        edits.last().map(|first| &first.value.old)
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
        self.values_problems.clear();
        let document = self.values_record.map(|record| read_document(reader, record));
        let document = match document {
            Some(Ok((version, doc))) => {
                self.values_version = version;
                Some(doc)
            }
            Some(Err(problem)) => {
                self.values_problems.push(format!("config values: {problem}"));
                None
            }
            None => None,
        };
        self.running = self.values_in(document.as_ref());
    }

    /// The value a document has for each entry.
    fn values_in(&self, doc: Option<&DocumentMut>) -> Vec<Option<Toml>> {
        self.entries.iter().map(|entry| lookup(doc?, &entry.path)).collect()
    }

    /// Applies the changes that follow on those that are applied, up to position `end`.
    fn apply_until(&mut self, end: usize) {
        for change in &self.changes[self.applied..end] {
            let Some(values) = self.values_record else { continue };
            let index = self.by_path.get(&change.value.path).copied();
            // One written before the values is already in them, unless it still waits for a
            // restart: the values are what the modules run with.
            let waits = |index: usize| {
                self.entries[index].restart != Restart::Live && self.running[index] == self.startup[index]
            };
            if change.record < values && !index.is_some_and(waits) {
                continue;
            }
            self.version = self.version.max(Some(change.version));
            if let Some(index) = index {
                self.values[index] = Some(change.value.new.clone());
            }
        }
        self.applied = end;
    }
}

/// The version and the content of a values record.
fn read_document(reader: &Reader, record: u64) -> Result<(u64, DocumentMut), String> {
    let (version, text) = config_text(reader, record)?;
    Ok((version, text.parse::<DocumentMut>().map_err(|error| error.to_string())?))
}

/// The version and the text of a config record.
fn config_text(reader: &Reader, record: u64) -> Result<(u64, &str), String> {
    let entry = reader.get(record).map_err(|error| error.to_string())?;
    let Body::Config(_, bytes) = entry.body else { return Err("not a config record".into()) };
    let text = std::str::from_utf8(bytes).map_err(|error| error.to_string())?;
    Ok((entry.key, text))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::demo::stack::Cfg;
    use crate::testing::{Recording, START, TempDir, at};
    use config::{Kind, Store};
    use record::store::{SegmentSize, Writer};

    const SIZE: SegmentSize = SegmentSize { bytes: 1 << 20, rows: 1 << 10 };
    fn value<'a>(recorded: &'a Recorded, path: &str) -> &'a str {
        &recorded.values[recorded.by_path[path]].as_ref().unwrap().text
    }

    #[test]
    fn the_demo_configuration_is_read_back_at_every_moment() {
        let recording = Recording::demo("config", 30.0);
        let reader = &recording.reader;
        let mut recorded = Recorded::default();
        assert!(!recorded.update(reader, 1, at(1.0)));
        assert_eq!(recorded.problems().count(), 0, "{:?}", recorded.problems().collect::<Vec<_>>());
        assert_eq!(recorded.entries.len(), 16);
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
        let modified: Vec<_> = (0..16)
            .filter(|index| recorded.is_modified(*index))
            .map(|index| recorded.entries[index].path.as_str())
            .collect();
        assert_eq!(modified, ["vision.merge_distance"]);

        assert_eq!(recorded.changes.len(), 3, "also those after the cursor");
        let generation = recorded.generation;
        recorded.update(reader, 1, at(7.9));
        assert_eq!(recorded.generation, generation, "no change was crossed");
        recorded.update(reader, 1, at(8.0));
        assert_eq!(value(&recorded, "soccer.goalie.box_notch"), "900.0");
        assert_eq!((recorded.version, recorded.generation), (Some(2), generation + 1));
        recorded.update(reader, 1, at(29.0));
        assert_eq!(value(&recorded, "soccer.attack.aggressive"), "true");
        assert_eq!(value(&recorded, "soccer.attack.shot_cone"), "30.0");
        assert_eq!(recorded.version, Some(4), "each of the two edits at 26 s made a version");
        recorded.update(reader, 1, at(1.0));
        assert_eq!(value(&recorded, "soccer.goalie.box_notch"), "600.0", "back in time");
    }

    #[test]
    fn newer_values_replace_the_changes_before_them() {
        let dir = TempDir::new("values");
        let mut writer = Writer::create(dir.path(), START, START, "test", SIZE).unwrap();
        let schema = r#"values = [{ path = "a", doc = "", type = "int", default = 0, user = false, restart = "process" }]"#;
        let mut put = |part, version, seconds, text: &str| {
            writer.config(part, version, at(seconds), text.as_bytes()).unwrap();
        };
        put(ConfigPart::Schema, 1, 0.0, schema);
        put(ConfigPart::Values, 1, 0.0, "a = 1");
        put(
            ConfigPart::Change,
            2,
            1.0,
            "changes = [{ path = 'a', old = 1, new = 2, source = 'edit', restart = 'live' }]",
        );
        put(ConfigPart::Values, 3, 2.0, "a = 3");
        put(
            ConfigPart::Change,
            4,
            3.0,
            "changes = [{ path = 'a', old = 3, new = 4, source = 'edit', restart = 'live' }]",
        );
        put(ConfigPart::Change, 5, 4.0, "changes = [");
        writer.close();
        let recording = Recording::open(dir);
        let reader = &recording.reader;
        let mut recorded = Recorded::default();
        for (seconds, now, version, pending) in
            [(0.5, "1", 1, false), (1.5, "2", 2, true), (2.5, "3", 3, false), (3.5, "4", 4, true)]
        {
            recorded.update(reader, 1, at(seconds));
            assert_eq!((value(&recorded, "a"), recorded.version), (now, Some(version)));
            assert_eq!(recorded.is_pending(0), pending, "{seconds}");
        }
        assert_eq!(recorded.problems().count(), 1, "the broken change is reported");
    }

    type Edit = fn(&mut Store<Cfg>) -> Vec<config::Change>;

    /// Records what a real store does with `edits`, as the stack does it: a second for each,
    /// the values the modules run with and the changes.
    fn edited(label: &str, edits: &[Edit]) -> Recording {
        let dir = TempDir::new(label);
        let mut writer = Writer::create(dir.path(), START, START, "test", SIZE).unwrap();
        let mut store = Store::<Cfg>::open(dir.path().join("config.toml"), dir.path().join("user.toml"));
        let mut put = |part, version, text: &str| {
            writer.config(part, version, at(version as f64 - 1.0), text.as_bytes()).unwrap();
        };
        put(ConfigPart::Schema, 1, &config::schema_toml(store.schema()));
        put(ConfigPart::Values, 1, &config::to_text(&store.running()));
        for (number, edit) in edits.iter().enumerate() {
            let (changes, version) = (edit(&mut store), number as u64 + 2);
            if !changes.is_empty() {
                put(ConfigPart::Values, version, &config::to_text(&store.running()));
                put(ConfigPart::Change, version, &config::changes_toml(&changes));
            }
        }
        writer.close();
        Recording::open(dir)
    }

    #[test]
    fn a_value_that_waits_for_a_restart_waits_also_after_other_edits() {
        let recording = edited(
            "restart",
            &[
                |store| store.set("shell.tick_rate", "200").unwrap(),
                |store| store.set("soccer.goalie.box_notch", "900.0").unwrap(),
                |store| store.revert("shell.tick_rate"),
            ],
        );
        let mut recorded = Recorded::default();
        for (seconds, rate, waits, version) in
            [(0.0, "100", false, 1), (1.0, "200", true, 2), (2.0, "200", true, 3), (3.0, "100", false, 4)]
        {
            recorded.update(&recording.reader, 1, at(seconds));
            let index = recorded.by_path["shell.tick_rate"];
            assert_eq!(value(&recorded, "shell.tick_rate"), rate, "at {seconds} s");
            assert_eq!((recorded.is_pending(index), recorded.version), (waits, Some(version)));
            assert_eq!(recorded.running[index].as_ref().unwrap().text, "100");
        }
    }

    #[test]
    fn an_edit_is_unsaved_until_it_is_reverted_reset_or_saved() {
        let recording = edited(
            "unsaved",
            &[
                |store| store.set("soccer.goalie.box_notch", "900.0").unwrap(),
                |store| store.set("soccer.goalie.box_notch", "950.0").unwrap(),
                |store| store.set("vision.merge_distance", "200.0").unwrap(),
                |store| store.revert("soccer.goalie"),
                |store| store.reset("vision", Source::Default),
                |store| store.set("vision.merge_distance", "210.0").unwrap(),
            ],
        );
        let mut recorded = Recorded::default();
        let unsaved = |recorded: &Recorded| {
            ["soccer.goalie.box_notch", "vision.merge_distance"].map(|path| {
                let index = recorded.by_path[path];
                assert_eq!(recorded.is_unsaved(index), recorded.saved_value(index).is_some());
                recorded.saved_value(index).map(|value| value.text.clone())
            })
        };
        let (notch, merge) = (Some("600.0".to_string()), Some("150.0".to_string()));
        for (seconds, expected) in [
            (0.0, [None, None]),
            (1.0, [notch.clone(), None]),
            (2.0, [notch.clone(), None]),
            (3.0, [notch, merge.clone()]),
            (4.0, [None, merge.clone()]),
            (5.0, [None, None]),
            (6.0, [None, merge]),
        ] {
            recorded.update(&recording.reader, 1, at(seconds));
            assert_eq!(unsaved(&recorded), expected, "at {seconds} s");
        }

        // The stack says that version 2 had nothing to save any more, and later that all has.
        recorded.update(&recording.reader, 1, at(3.0));
        recorded.note_status(0, 2);
        assert_eq!(unsaved(&recorded)[0].as_deref(), Some("900.0"), "only what came after the save");
        recorded.note_status(2, 4);
        assert_eq!(unsaved(&recorded)[1].as_deref(), Some("150.0"), "a save that is not over");
        let generation = recorded.generation;
        recorded.note_status(0, 4);
        assert_eq!((unsaved(&recorded), recorded.generation), ([None, None], generation + 1));
    }

    /// More changes than one update takes in, twice a second, to three entries of which the
    /// schema has two.
    fn many_changes(label: &str) -> Recording {
        let dir = TempDir::new(label);
        let mut writer = Writer::create(dir.path(), START, START, "test", SIZE).unwrap();
        let mut put = |part, version, seconds, text: &str| {
            writer.config(part, version, at(seconds), text.as_bytes()).unwrap();
        };
        let schema = r#"values = [
            { path = "a", doc = "", type = "int", default = 0, user = false, restart = "live" },
            { path = "b", doc = "", type = "int", default = 0, user = false, restart = "live" },
        ]"#;
        put(ConfigPart::Schema, 1, 0.0, schema);
        put(ConfigPart::Values, 1, 0.0, "a = 0\nb = 0");
        for n in 1..=600 {
            let path = ["a", "b", "gone"][n % 3];
            let text = format!(
                "changes = [{{ path = '{path}', old = 0, new = {n}, source = 'edit', restart = 'live' }}]"
            );
            put(ConfigPart::Change, n as u64 + 1, n as f64 / 2.0, &text);
        }
        writer.close();
        Recording::open(dir)
    }

    #[test]
    fn moving_the_cursor_back_over_a_change_undoes_it() {
        let recording = many_changes("back");
        let mut recorded = Recorded::default();
        while recorded.update(&recording.reader, 1, at(0.0)) {}
        // Change `n` is made at `n / 2` seconds, and every third is to `b`.
        for (seconds, a, b, version) in [
            (0.0, "0", "0", 1),
            (0.5, "0", "1", 2),
            (1.6, "3", "1", 4),
            (1.4, "0", "1", 3),
            (300.0, "600", "598", 601),
            (299.6, "597", "598", 600),
            (0.6, "0", "1", 2),
            (0.0, "0", "0", 1),
            (2.0, "3", "4", 5),
        ] {
            recorded.update(&recording.reader, 1, at(seconds));
            let found = (value(&recorded, "a"), value(&recorded, "b"), recorded.version);
            assert_eq!(found, (a, b, Some(version)), "at {seconds} s");
            assert_eq!(recorded.is_modified(0), a != "0");
        }
    }

    #[test]
    fn the_history_grows_with_the_changes_that_come_in() {
        let recording = many_changes("history");
        let mut recorded = Recorded::default();
        let mut updates = 1;
        while recorded.update(&recording.reader, 1, at(300.0)) {
            updates += 1;
        }
        assert_eq!((updates, recorded.changes.len()), (3, 600));
        assert_eq!(value(&recorded, "b"), "598");
        for (index, path) in ["a", "b"].into_iter().enumerate() {
            let of_entry =
                recorded.changes.iter().enumerate().filter(|(_, change)| change.value.path == path);
            assert_eq!(recorded.history[index], of_entry.map(|(at, _)| at).collect::<Vec<_>>());
        }
    }

    #[test]
    fn a_session_without_config_has_no_entries() {
        let dir = TempDir::new("none");
        Writer::create(dir.path(), START, START, "test", SIZE).unwrap().close();
        let recording = Recording::open(dir);
        let reader = &recording.reader;
        let mut recorded = Recorded::default();
        recorded.update(reader, 1, at(0.0));
        assert!(recorded.entries.is_empty() && recorded.changes.is_empty());
        assert_eq!((recorded.version, recorded.problems().count()), (None, 0));
    }

    #[test]
    fn a_text_that_cannot_be_read_is_a_problem_and_no_entries() {
        for text in ["values = [", "", "values = [3]"] {
            let (entries, problems) = parse_schema(text);
            assert_eq!((entries.len(), problems.len()), (0, 1), "{text}");
        }
        let (changes, problems) = parse_changes("changes = 3");
        assert_eq!((changes.len(), problems.len()), (0, 1));
    }

    #[test]
    fn equal_values_may_be_written_differently() {
        let same_value = |a, b| same_value(&Toml::parse(a), &Toml::parse(b));
        assert!(same_value("600", "600.0") && same_value("[1.0,2]", "[1, 2.0]"));
        assert!(same_value("{ a = 1, b = 2 }", "{b=2,a=1}") && same_value("\"x\"", "'x'"));
        assert!(!same_value("1", "true") && !same_value("[1]", "[1, 2]"));
        assert!(!same_value("9007199254740993", "9007199254740992"), "beyond the precision of a float");
    }
}
