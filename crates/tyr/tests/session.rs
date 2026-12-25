//! A recording from start to finish, read back.

// clippy.toml allows it inside `#[test]` functions, but not in the helpers beside them.
#![allow(clippy::unwrap_used)]

use std::fs;
use std::path::PathBuf;

use base::ids::{Module, TeamColor};
use base::time::Timestamp;
use config::{Change, Kind, RecordedChange, Restart, Source};
use record::reader::{Body, Reader, State, StreamId};
use record::recorder::Room;
use record::store::{ConfigPart, SegmentSize};
use tyr::safety::{Arbitrated, halt_all};
use tyr::session;
use tyr::shell_cfg::{Cfg, Live};
use tyr::streams::CONFIG_ROOM;

const SIZE: SegmentSize = SegmentSize { bytes: 1 << 20, rows: 256 };
const ROOM: Room = Room { records: 8, record_bytes: 8192, debug: 2, debug_bytes: 1024 };
const NOW: Timestamp = Timestamp::from_nanos(1_735_689_600_000_000_000);

struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("tyr-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn live(dir: &Dir) -> Live {
    let project = dir.0.join("config.toml");
    fs::write(&project, "shell.tick_rate = 200\nshell.recording.max_sessions = 2\n").unwrap();
    Live::open(project, dir.0.join("user.toml"))
}

fn names(root: &PathBuf) -> Vec<String> {
    let mut names: Vec<_> =
        fs::read_dir(root).unwrap().map(|entry| entry.unwrap().file_name().into_string().unwrap()).collect();
    names.sort();
    names
}

#[test]
fn a_session_holds_the_config_and_what_was_recorded() {
    let dir = Dir::new("session");
    let live = live(&dir);
    let cfg = *live.store().value();
    let root = dir.0.join("new/sessions");
    let started = session::start(&root, &cfg.shell.recording, &live, NOW, [ROOM], SIZE).unwrap();
    assert_eq!(started.dir, root.join("2025-01-01_00-00-00"));
    assert!(started.pruned.is_ok());

    let team = TeamColor::Blue;
    let sent = Arbitrated { commands: halt_all(team, NOW, true), ..Default::default() };
    let [mut producer] = started.producers;
    producer.message(Module::Shell as u8, Some(team), 1, NOW, &sent);
    let (stats, result) = started.recorder.stop();
    result.unwrap();
    assert_eq!((stats.records_written, stats.records_dropped), (1, 0));

    let reader = Reader::open(&started.dir).unwrap();
    assert_eq!(reader.state(), State::Closed);
    assert!(reader.build().starts_with("tyr "));
    let first = |id: StreamId| reader.get(reader.stream(id)[0]).unwrap();
    let text = |part| {
        let entry = first(StreamId::config(part));
        assert_eq!(entry.key, live.version());
        let Body::Config(_, bytes) = entry.body else { panic!() };
        String::from_utf8(bytes.to_vec()).unwrap()
    };
    let (values, problems) = config::from_text::<Cfg>(&text(ConfigPart::Values));
    assert_eq!((values, problems), (cfg, vec![]));
    let mut schema = config::schema::<Cfg>();
    assert!(schema.iter().any(|entry| entry.path == "shell.safety.world_timeout"));
    for entry in &mut schema {
        // The text does not have the limits of the integer type, nor the doc comments of groups.
        if let Kind::Int { min, max } = &mut entry.kind {
            (*min, *max) = (i64::MIN, i64::MAX);
        }
        entry.groups.iter_mut().for_each(String::clear);
    }
    assert_eq!(config::parse_schema(&text(ConfigPart::Schema)), Ok(schema));

    let ty = reader.type_of::<Arbitrated>().unwrap().number;
    let entry = first(StreamId::message(Module::Shell as u8, Some(team), ty));
    let Body::Message(message) = entry.body else { panic!() };
    assert_eq!(message.read::<Arbitrated>().unwrap(), sent);
}

/// Replay needs the values of every version, and people want to know what changed.
#[test]
fn a_change_records_all_values_and_the_change() {
    let dir = Dir::new("session-config");
    let mut cfg = Cfg::default();
    let started = session::begin(&dir.0, &cfg, 1, NOW, NOW, [CONFIG_ROOM], SIZE).unwrap();
    let [mut rec] = started.producers;
    cfg.shell.tick_rate = 250;
    let change = Change {
        path: "shell.tick_rate".into(),
        old: "100".into(),
        new: "250".into(),
        source: Source::Edit,
        restart: Restart::Live,
    };
    session::record_config(&mut rec, 2, NOW, &cfg, &[change]);
    session::record_config(&mut rec, 3, NOW, &Cfg::default(), &[]);
    let (stats, result) = started.recorder.stop();
    result.unwrap();
    assert_eq!((stats.records_written, stats.records_too_large), (3, 0));

    let reader = Reader::open(&started.dir).unwrap();
    let text = |part, version| {
        let number = reader.with_key(StreamId::config(part), version)?;
        let Body::Config(_, bytes) = reader.get(number).unwrap().body else { panic!() };
        Some(String::from_utf8(bytes.to_vec()).unwrap())
    };
    let rates = [1, 2, 3].map(|version| {
        let (cfg, problems) = config::from_text::<Cfg>(&text(ConfigPart::Values, version).unwrap());
        assert_eq!(problems, []);
        cfg.shell.tick_rate
    });
    assert_eq!(rates, [100, 250, 100]);
    let changes = config::parse_changes(&text(ConfigPart::Change, 2).unwrap());
    let change = RecordedChange {
        path: "shell.tick_rate".into(),
        old: "100".into(),
        new: "250".into(),
        source: Source::Edit,
    };
    assert_eq!(changes, Ok(vec![change]));
    assert_eq!(text(ConfigPart::Change, 3), None);
}

#[test]
fn sessions_of_one_second_get_numbers_and_old_ones_go() {
    let dir = Dir::new("retention");
    let live = live(&dir);
    let cfg = &live.store().value().shell.recording;
    let root = dir.0.join("sessions");
    let start = || {
        let started = session::start(&root, cfg, &live, NOW, [ROOM], SIZE).unwrap();
        started.recorder.stop().1.unwrap();
    };
    start();
    start();
    assert_eq!(names(&root), ["2025-01-01_00-00-00", "2025-01-01_00-00-00-2"]);
    // The limit is two, the new one included.
    start();
    assert_eq!(names(&root).len(), 2);
}

#[test]
fn a_second_can_have_a_hundred_sessions() {
    let dir = Dir::new("crowded");
    let live = live(&dir);
    let cfg = &live.store().value().shell.recording;
    let root = dir.0.join("sessions");
    // Directories that are no sessions, so they are not pruned.
    let name = "2025-01-01_00-00-00";
    fs::create_dir_all(root.join(name)).unwrap();
    for number in 2..100 {
        fs::create_dir(root.join(format!("{name}-{number}"))).unwrap();
    }
    let start = || session::start(&root, cfg, &live, NOW, [ROOM], SIZE);
    let last = start().unwrap();
    assert_eq!(last.dir, root.join(format!("{name}-100")));
    let error = start().err().unwrap().to_string();
    assert!(error.contains("100 sessions named 2025-01-01_00-00-00 exist already in "), "{error}");
    last.recorder.stop().1.unwrap();
}

#[test]
fn a_directory_that_cannot_be_made_is_an_error() {
    let dir = Dir::new("blocked");
    let live = live(&dir);
    let cfg = &live.store().value().shell.recording;
    let root = dir.0.join("config.toml");
    assert!(session::start(&root, cfg, &live, NOW, [ROOM], SIZE).is_err());
}
