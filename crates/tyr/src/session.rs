//! Starting a recording, and the configuration in it.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use base::time::Timestamp;
use config::toml::Value;
use config::{Change, Entry, Kind, Restart, Source, inline_table};
use record::recorder::{self, Producer, Recorder, Room};
use record::sessions::{Pruned, prune};
use record::store::{ConfigPart, Error, SegmentSize, Writer};

use crate::os::{self, Priority};
use crate::shell_cfg::{Cfg, Live, RecordingCfg};

/// Written to the session as the build that made it.
const BUILD: &str = concat!("tyr ", env!("CARGO_PKG_VERSION"));

pub struct Session<const N: usize> {
    /// The session's own directory.
    pub dir: PathBuf,
    pub recorder: Recorder,
    /// One per entry of `rooms`, in that order.
    pub producers: [Producer; N],
    /// What the retention limits cost. An `Err` means only that nothing was deleted.
    pub pruned: io::Result<Pruned>,
}

/// Starts the recording of a live run: deletes old sessions in `root` beyond the limits of `cfg`,
/// then does what [`begin`] does, with the configuration that `live` has in force. The driver
/// records later changes with [`record_config`].
pub fn start<const N: usize>(
    root: &Path,
    cfg: &RecordingCfg,
    live: &Live,
    now: Timestamp,
    rooms: [Room; N],
    size: SegmentSize,
) -> Result<Session<N>, Error> {
    fs::create_dir_all(root)?;
    // Leaves room for the new one.
    let keep = cfg.max_sessions.saturating_sub(1) as usize;
    let pruned = prune(root, keep, u64::from(cfg.max_size) * 1_000_000_000);
    let session = begin(root, &live.store().running(), live.version(), now, now, rooms, size)?;
    Ok(Session { pruned, ..session })
}

/// Creates a session in `root`, named by its creation, with `cfg` in it as `version`, and
/// starts the recorder thread, which has low priority. Deletes nothing.
///
/// `created` is the wall clock's time and `started` the first time on the clock of the run,
/// which differ in a replay and a simulation.
pub fn begin<const N: usize>(
    root: &Path,
    cfg: &Cfg,
    version: u64,
    created: Timestamp,
    started: Timestamp,
    rooms: [Room; N],
    size: SegmentSize,
) -> Result<Session<N>, Error> {
    let mut writer = create(root, created, started, size)?;
    writer.config(ConfigPart::Schema, version, started, schema_toml(&config::schema::<Cfg>()).as_bytes())?;
    writer.config(ConfigPart::Values, version, started, config::to_text(cfg).as_bytes())?;
    let dir = writer.dir().to_path_buf();
    // A recorder at normal priority is still a recorder, and there is nobody to tell here.
    let (recorder, producers) = recorder::start(writer, rooms, || _ = os::set_priority(Priority::Low))?;
    Ok(Session { dir, recorder, producers, pruned: Ok(Pruned::default()) })
}

/// Records that `cfg` is in force as `version` from `now` on. The thread that publishes a
/// configuration calls it for every version, with the value it published
/// (`Store::running`, not `Store::value`) and the [`Room`] of
/// [`CONFIG_ROOM`](crate::streams::CONFIG_ROOM).
///
/// The values are written in full, for replay, and `changes` beside them, for people.
pub fn record_config(rec: &mut Producer, version: u64, now: Timestamp, cfg: &Cfg, changes: &[Change]) {
    rec.config(ConfigPart::Values, version, now, config::to_text(cfg).as_bytes());
    if !changes.is_empty() {
        rec.config(ConfigPart::Change, version, now, changes_toml(changes).as_bytes());
    }
}

/// The most sessions that can begin in one second.
const MAX_IN_ONE_SECOND: u32 = 100;

/// The name says when the session began; a second one in the same second gets a number.
fn create(root: &Path, created: Timestamp, started: Timestamp, size: SegmentSize) -> Result<Writer, Error> {
    let name = dir_name(created);
    for number in 1..=MAX_IN_ONE_SECOND {
        let dir = if number == 1 { root.join(&name) } else { root.join(format!("{name}-{number}")) };
        match Writer::create(&dir, created, started, BUILD, size) {
            Err(Error::Io(error)) if error.kind() == io::ErrorKind::AlreadyExists => {}
            result => return result,
        }
    }
    let error = format!("{MAX_IN_ONE_SECOND} sessions named {name} exist already in {}", root.display());
    Err(io::Error::new(io::ErrorKind::AlreadyExists, error).into())
}

/// `2026-12-25_08-24-02`, in UTC. The names sort by time, and Windows accepts them.
pub fn dir_name(time: Timestamp) -> String {
    const DAY: i64 = 86_400;
    let seconds = time.as_nanos().div_euclid(1_000_000_000);
    let (year, month, day) = civil_from_days(seconds.div_euclid(DAY));
    let second = seconds.rem_euclid(DAY);
    let (hour, minute, second) = (second / 3600, second / 60 % 60, second % 60);
    format!("{year:04}-{month:02}-{day:02}_{hour:02}-{minute:02}-{second:02}")
}

/// Year, month and day in the Gregorian calendar of a number of days since 1970-01-01.
///
/// Counts years from March, so that the leap day is the last of its year, and in cycles of
/// 400 years, which all have the same length.
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    const CYCLE: i64 = 400 * 365 + 97;
    /// From 0000-03-01 to 1970-01-01.
    const TO_1970: i64 = 719_468;
    let days = days + TO_1970;
    let day_of_cycle = days.rem_euclid(CYCLE);
    // Takes the leap days out: one every 4 years, but not every 100, but every 400.
    let year_of_cycle =
        (day_of_cycle - day_of_cycle / 1460 + day_of_cycle / 36_524 - day_of_cycle / (CYCLE - 1)) / 365;
    let day_of_year = day_of_cycle - (365 * year_of_cycle + year_of_cycle / 4 - year_of_cycle / 100);
    // March is 0. Five months in a row always have 153 days.
    let month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month + 2) / 5 + 1;
    let (month, next_year) = if month < 10 { (month + 3, 0) } else { (month - 9, 1) };
    (days.div_euclid(CYCLE) * 400 + year_of_cycle + next_year, month, day)
}

/// The description of every config value, as the session stores it: a TOML document with one
/// line per value, in declaration order.
///
/// ```toml
/// values = [
///   { path = "goalie.box_notch", doc = "Depth of the notch", type = "float", unit = "mm", min = 0.0, max = 2000.0, step = 10.0, default = 600.0, user = false, restart = "live" },
/// ]
/// ```
///
/// - `unit`, `min`, `max` and `step` are left out when the value has none.
/// - `restart` is `live`, `module` or `process`.
/// - `type` is `bool`, `int`, `float`, `duration`, `angle`, `vec2`, `address` or `text`, or
///   a table with one key when the type has parts: `{ enum = ["A", "B"] }`,
///   `{ text = 256 }` (the most bytes), `{ array = { len = 3, item = <type> } }`,
///   `{ list = { max = 8, item = <type> } }`, `{ per_robot = <type> }`,
///   `{ optional = <type> }`, `{ struct = [<values>] }`.
pub fn schema_toml(schema: &[Entry]) -> String {
    document("values", schema.iter().map(entry_toml))
}

/// Changes of config values, as the session stores them, in the form of [`schema_toml`]:
///
/// ```toml
/// changes = [
///   { path = "goalie.box_notch", old = 600.0, new = 900.0, source = "user" },
/// ]
/// ```
///
/// `source` is the layer the new value comes from: `default`, `project`, `user` or `edit`.
pub fn changes_toml(changes: &[Change]) -> String {
    let source = |source| match source {
        Source::Default => "default",
        Source::Project => "project",
        Source::User => "user",
        Source::Edit => "edit",
    };
    document(
        "changes",
        changes.iter().map(|change| {
            inline_table([
                ("path", change.path.as_str().into()),
                ("old", parsed(&change.old)),
                ("new", parsed(&change.new)),
                ("source", source(change.source).into()),
            ])
        }),
    )
}

fn document(key: &str, items: impl Iterator<Item = Value>) -> String {
    let lines: String = items.map(|item| format!("  {},\n", item.decorated("", ""))).collect();
    format!("{key} = [\n{lines}]\n")
}

/// The `config` crate hands out values as TOML text. Text that is none stays readable as a
/// string.
fn parsed(text: &str) -> Value {
    text.trim().parse::<Value>().map_or_else(|_| text.into(), |value| value.decorated("", ""))
}

fn entry_toml(entry: &Entry) -> Value {
    let restart = match entry.restart {
        Restart::Live => "live",
        Restart::Module => "module",
        Restart::Process => "process",
    };
    let (min, max) = entry.range.as_ref().map(|(min, max)| (min, max)).unzip();
    let unit = Some(&entry.unit).filter(|unit| !unit.is_empty());
    let fields = [
        ("path", Some(entry.path.as_str().into())),
        ("doc", Some(entry.doc.as_str().into())),
        ("type", Some(kind_toml(&entry.kind))),
        ("unit", unit.map(|unit| unit.as_str().into())),
        ("min", min.map(|min| parsed(min))),
        ("max", max.map(|max| parsed(max))),
        ("step", entry.step.as_deref().map(parsed)),
        ("default", Some(parsed(&entry.default))),
        ("user", Some(entry.user.into())),
        ("restart", Some(restart.into())),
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
        // The limits of the integer type itself; `min` and `max` have the tighter ones.
        Kind::Int { .. } => "int".into(),
        Kind::Float => "float".into(),
        Kind::Duration => "duration".into(),
        Kind::Angle => "angle".into(),
        Kind::Vec2 => "vec2".into(),
        Kind::Address => "address".into(),
        Kind::Text { max: None } => "text".into(),
        Kind::Text { max: Some(max) } => part("text", (*max as i64).into()),
        Kind::Enum(names) => part("enum", names.iter().map(String::as_str).collect()),
        Kind::Array { len, item } => items("array", ("len", *len), item),
        Kind::List { max, item } => items("list", ("max", *max), item),
        Kind::PerRobot(item) => part("per_robot", kind_toml(item)),
        Kind::Optional(item) => part("optional", kind_toml(item)),
        Kind::Struct(entries) => part("struct", entries.iter().map(entry_toml).collect()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use base::containers::FixedVec;
    use base::{RobotArray, Vec2};
    use config::Config;
    use toml_edit::DocumentMut;

    #[test]
    fn names_of_known_moments() {
        // Checked with `date -u -d @<seconds>`.
        for (seconds, name) in [
            (0, "1970-01-01_00-00-00"),
            (951_782_399, "2000-02-28_23-59-59"),
            (951_782_400, "2000-02-29_00-00-00"),
            (951_868_800, "2000-03-01_00-00-00"),
            (1_709_208_000, "2024-02-29_12-00-00"),
            (1_735_689_599, "2024-12-31_23-59-59"),
            (1_735_689_600, "2025-01-01_00-00-00"),
            (1_740_787_199, "2025-02-28_23-59-59"),
            (1_740_787_200, "2025-03-01_00-00-00"),
            (4_107_542_399, "2100-02-28_23-59-59"),
            (4_107_542_400, "2100-03-01_00-00-00"),
            (-1, "1969-12-31_23-59-59"),
        ] {
            assert_eq!(dir_name(Timestamp::from_nanos(seconds * 1_000_000_000)), name);
        }
        assert_eq!(dir_name(Timestamp::from_nanos(-1)), "1969-12-31_23-59-59");
    }

    #[test]
    fn every_day_follows_the_one_before() {
        let is_leap = |year| year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
        let (mut year, mut month, mut day) = (1600, 1, 1);
        // 1600-01-01 to beyond 2400, every day.
        for days in -135_140..160_000 {
            assert_eq!(civil_from_days(days), (year, month, day));
            let length = match month {
                2 => 28 + i64::from(is_leap(year)),
                4 | 6 | 9 | 11 => 30,
                _ => 31,
            };
            day += 1;
            if day > length {
                (month, day) = (month + 1, 1);
            }
            if month > 12 {
                (year, month) = (year + 1, 1);
            }
        }
    }

    #[derive(Config, Clone, Copy)]
    struct Item {
        /// Has a "quote"
        #[config(default = 1.5, unit = "mm", range = 0.0..=2.0, step = 0.5)]
        x: f32,
    }

    #[derive(Config, Clone)]
    struct Everything {
        /// One of the plain types
        #[config(default = 3, user, restart = "module")]
        int: i32,
        /// Text
        #[config(default = "it's".into())]
        text: base::FixedStr<16>,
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
        #[config(default = None)]
        optional: Option<base::Duration>,
        item: Item,
    }

    #[test]
    fn the_schema_can_be_parsed() {
        let text = schema_toml(&config::schema::<Everything>());
        assert_eq!(text.lines().count(), 7 + 2, "a line for each value\n{text}");
        let doc: DocumentMut = text.parse().unwrap();
        let entry = |path: &str| {
            let values = doc["values"].as_array().unwrap().iter();
            let found = values.map(|value| value.as_inline_table().unwrap());
            found.into_iter().find(|entry| entry["path"].as_str() == Some(path)).unwrap()
        };
        let kind = |path: &str| entry(path)["type"].clone().decorated("", "").to_string();

        let x = entry("item.x");
        assert_eq!(x["doc"].as_str(), Some("Has a \"quote\""));
        assert_eq!((x["min"].as_float(), x["max"].as_float()), (Some(0.0), Some(2.0)));
        assert_eq!((x["step"].as_float(), x["default"].as_float()), (Some(0.5), Some(1.5)));
        assert_eq!((x["unit"].as_str(), x["type"].as_str()), (Some("mm"), Some("float")));
        assert_eq!((x["user"].as_bool(), x["restart"].as_str()), (Some(false), Some("live")));
        let int = entry("int");
        assert_eq!((int["user"].as_bool(), int["restart"].as_str()), (Some(true), Some("module")));
        assert!(!int.contains_key("unit") && !int.contains_key("min") && !int.contains_key("step"));
        assert_eq!(entry("text")["default"].as_str(), Some("it's"));
        assert_eq!(kind("text"), "{ text = 16 }");
        assert_eq!(kind("array"), r#"{ array = { len = 2, item = "vec2" } }"#);
        assert!(
            kind("list").starts_with(r#"{ list = { max = 4, item = { struct = [{ path = "x""#),
            "{}",
            kind("list")
        );
        assert_eq!(kind("per_robot"), r#"{ per_robot = "bool" }"#);
        assert_eq!(kind("optional"), r#"{ optional = "duration" }"#);
    }

    #[test]
    fn changes_can_be_parsed() {
        let change = |path: &str, old: &str, new: &str| Change {
            path: path.into(),
            old: old.into(),
            new: new.into(),
            source: Source::User,
            restart: Restart::Live,
        };
        let text = changes_toml(&[change("a.b", "600.0", "900.0"), change("c", "\"1s\"", "[1.0, 2.0]")]);
        let doc: DocumentMut = text.parse().unwrap();
        let changes = doc["changes"].as_array().unwrap();
        let first = changes.get(0).unwrap().as_inline_table().unwrap();
        assert_eq!((first["path"].as_str(), first["source"].as_str()), (Some("a.b"), Some("user")));
        assert_eq!((first["old"].as_float(), first["new"].as_float()), (Some(600.0), Some(900.0)));
        assert_eq!(changes.len(), 2);
        assert!(changes_toml(&[]).parse::<DocumentMut>().is_ok());
    }
}
