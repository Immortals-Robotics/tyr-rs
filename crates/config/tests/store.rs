//! Layers, edits, saving and reloading, on real files.

// Clippy allows it inside `#[test]` functions only, not in their helpers.
#![allow(clippy::unwrap_used)]

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::SystemTime;

use base::{Duration, RobotArray};
use config::{Change, Config, ProblemKind, Restart, SaveTo, Source, Store, from_text};

#[derive(Config, Clone, PartialEq, Debug)]
struct Goalie {
    /// Depth of the notch
    #[config(default = 600.0, unit = "mm", range = 0.0..=2000.0)]
    notch: f32,
    /// Clear hysteresis
    #[config(default = Duration::from_millis(300))]
    hysteresis: Duration,
}

#[derive(Config, Clone, PartialEq, Debug)]
struct Planner {
    /// Smallest radius
    #[config(default = 100.0)]
    radius: f32,
    /// How many steps
    #[config(default = 2)]
    steps: i32,
}

#[derive(Config, Clone, PartialEq, Debug)]
struct Soccer {
    goalie: Goalie,
    planner: Planner,
}

#[derive(Config, Clone, PartialEq, Debug)]
struct Net {
    /// Network interface
    #[config(default = "".into(), user, restart = "module")]
    interface: base::FixedStr<16>,
    /// Kick correction per robot
    #[config(default = RobotArray::new())]
    kick: RobotArray<f32>,
    /// Corner points
    #[config(default = [0.0; 3])]
    points: [f32; 3],
}

#[derive(Config, Clone, PartialEq, Debug)]
struct Root {
    soccer: Soccer,
    net: Net,
}

const NOTCH: &str = "soccer.goalie.notch";

/// A directory of its own for each test, removed at the end.
struct Dir(PathBuf);

impl Dir {
    fn new() -> Self {
        static COUNT: AtomicU32 = AtomicU32::new(0);
        let name = format!("tyr-config-{}-{}", std::process::id(), COUNT.fetch_add(1, Ordering::Relaxed));
        let dir = std::env::temp_dir().join(name);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
    fn with(project: &str, user: &str) -> Self {
        let dir = Self::new();
        fs::write(dir.project(), project).unwrap();
        fs::write(dir.user(), user).unwrap();
        dir
    }
    fn project(&self) -> PathBuf {
        self.0.join("config.toml")
    }
    fn user(&self) -> PathBuf {
        self.0.join("user.toml")
    }
    fn open(&self) -> Store<Root> {
        Store::open(self.project(), self.user())
    }
    fn project_text(&self) -> String {
        fs::read_to_string(self.project()).unwrap()
    }
    fn user_text(&self) -> String {
        fs::read_to_string(self.user()).unwrap()
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn change(path: &str, old: &str, new: &str, source: Source) -> Change {
    Change { path: path.into(), old: old.into(), new: new.into(), source, restart: Restart::Live }
}

fn source_of(store: &Store<Root>, path: &str) -> Source {
    store.source(store.schema().iter().position(|entry| entry.path == path).unwrap())
}

/// Polls until the change on disk has settled. Two polls must do.
fn poll_twice(store: &mut Store<Root>) -> Option<Vec<Change>> {
    assert_eq!(store.poll(), None, "a file that has just changed may still be being written");
    store.poll()
}

#[test]
fn layers_overlay_in_order() {
    let dir = Dir::with(
        "[soccer.goalie]\nnotch = 700.0\nhysteresis = \"1s\"\n[soccer.planner]\nradius = 1.0\n",
        "[soccer.goalie]\nhysteresis = \"2s\"\n[soccer.planner]\nradius = 2.0\n",
    );
    let mut store = dir.open();
    assert_eq!(store.problems(), []);
    store.set("soccer.planner.radius", "3").unwrap();
    let soccer = &store.value().soccer;
    assert_eq!(soccer.planner.steps, 2);
    assert_eq!(soccer.goalie.notch, 700.0);
    // Not marked `user`, and overridden per machine all the same.
    assert_eq!(soccer.goalie.hysteresis, Duration::from_secs(2));
    assert_eq!(soccer.planner.radius, 3.0);
    let paths = ["soccer.planner.steps", NOTCH, "soccer.goalie.hysteresis", "soccer.planner.radius"];
    let sources = paths.map(|path| source_of(&store, path));
    assert_eq!(sources, [Source::Default, Source::Project, Source::User, Source::Edit]);
}

#[test]
fn a_rejected_value_shows_the_layer_below() {
    let dir = Dir::with("soccer.goalie.notch = 700", "soccer.goalie.notch = 9999");
    let store = dir.open();
    assert_eq!(store.value().soccer.goalie.notch, 700.0);
    assert_eq!(source_of(&store, NOTCH), Source::Project);
    let [problem] = store.problems() else { panic!("{:?}", store.problems()) };
    assert_eq!((problem.source, problem.kind), (Source::User, ProblemKind::OutOfRange));
}

#[test]
fn opening_writes_nothing() {
    let dir = Dir::new();
    let store = dir.open();
    assert_eq!(store.value(), &Root::default());
    let [problem] = store.problems() else { panic!("{:?}", store.problems()) };
    assert_eq!((problem.source, problem.kind), (Source::Project, ProblemKind::File));
    drop(store);
    assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 0);
}

#[test]
fn a_broken_file_is_never_written() {
    let broken = "[soccer.goalie]\nnotch = 700.0\n[soccer.planner\nradius = 1.0\n";
    let dir = Dir::with(broken, "");
    let mut store = dir.open();
    assert_eq!(store.value(), &Root::default());
    let [problem] = store.problems() else { panic!("{:?}", store.problems()) };
    assert_eq!((problem.kind, problem.line), (ProblemKind::Syntax, 3));

    store.set(NOTCH, "800").unwrap();
    let (changes, failed) = store.save("", SaveTo::Home);
    assert_eq!((changes.len(), failed.len()), (0, 1));
    assert_eq!(failed[0].kind, ProblemKind::Syntax);
    assert_eq!(dir.project_text(), broken);
    assert_eq!(store.pending().len(), 1, "the edit is not lost");
    assert_eq!(store.value().soccer.goalie.notch, 800.0);
    // The other file is not affected.
    let (_, failed) = store.save("", SaveTo::User);
    assert_eq!((failed.len(), store.pending().len()), (0, 0));
    assert_eq!(dir.project_text(), broken);
}

#[test]
fn a_file_that_breaks_while_running_keeps_its_last_values() {
    let dir = Dir::with("soccer.goalie.notch = 700", "");
    let mut store = dir.open();
    fs::write(dir.project(), "soccer.goalie.notch = 7 7").unwrap();
    assert_eq!(poll_twice(&mut store), Some(vec![]));
    assert_eq!(store.problems()[0].kind, ProblemKind::Syntax);
    assert_eq!(store.value().soccer.goalie.notch, 700.0);
    assert_eq!(store.poll(), None, "reported once");

    fs::remove_file(dir.project()).unwrap();
    assert_eq!(poll_twice(&mut store), Some(vec![]));
    assert_eq!(store.problems()[0].kind, ProblemKind::File);
    assert_eq!(store.value().soccer.goalie.notch, 700.0);

    fs::write(dir.project(), "soccer.goalie.notch = 750").unwrap();
    assert_eq!(poll_twice(&mut store), Some(vec![change(NOTCH, "700.0", "750.0", Source::Project)]));
    assert_eq!(store.problems(), []);
}

#[test]
fn save_changes_one_value_and_nothing_else() {
    let project = "\
# The project's tuning
[vision]            # another binary owns this
gain = 1.2000000476837158 # odd digits

[soccer.planner]
steps =   4   # was 2
# radius of the first ring
radius=50.0

[soccer.goalie]
# measured in Cairo
notch    = 900.0   # default: 600
typo = \"kept\"

[[vision.cameras]]
id = 0
";
    let dir = Dir::with(project, "");
    let mut store = dir.open();
    let unknown: Vec<_> = store.problems().iter().map(|p| (p.kind, p.path.as_str())).collect();
    assert_eq!(
        unknown,
        [(ProblemKind::UnknownKey, "vision"), (ProblemKind::UnknownKey, "soccer.goalie.typo")]
    );

    assert_eq!(store.set(NOTCH, "0.1").unwrap(), [change(NOTCH, "900.0", "0.1", Source::Edit)]);
    assert_eq!(dir.project_text(), project, "applying does not save");
    let (changes, failed) = store.save("", SaveTo::Home);
    assert_eq!((changes, failed), (vec![], vec![]));
    assert_eq!(dir.project_text(), project.replace("900.0", "0.1"));
    assert_eq!(dir.user_text(), "");
    assert_eq!(store.pending(), []);
    assert_eq!(source_of(&store, NOTCH), Source::Project);
    assert_eq!((store.poll(), store.poll()), (None, None), "our own write is not a change");
    assert_eq!(dir.open().value(), store.value());
    assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 2, "no temporary file is left");
}

#[test]
fn save_creates_what_is_missing() {
    let dir = Dir::new();
    let mut store = dir.open();
    store.set(NOTCH, "700").unwrap();
    store.set("soccer.planner.steps", "3").unwrap();
    store.set("net.interface", "\"eth0\"").unwrap();
    assert_eq!(store.save("", SaveTo::Home), (vec![], vec![]));
    assert_eq!(dir.project_text(), "[soccer.goalie]\nnotch = 700.0\n\n[soccer.planner]\nsteps = 3\n");
    assert_eq!(dir.user_text(), "[net]\ninterface = \"eth0\"\n");
    assert_eq!(store.problems(), []);
}

#[test]
fn save_works_in_every_way_a_table_can_be_written() {
    for project in [
        "soccer = { planner = { steps = 1 } }\n",
        "soccer.planner.steps = 1\n",
        "[soccer]\nplanner.steps = 1\n",
        "[soccer]\nplanner = {}\n",
        "[soccer]\n\n[soccer.planner]\nsteps = 1\n\n[other]\n",
        "[soccer.planner]\nsteps = 1",
    ] {
        let dir = Dir::with(project, "");
        let mut store = dir.open();
        store.set(NOTCH, "700").unwrap();
        store.set("soccer.planner.radius", "7").unwrap();
        assert_eq!(store.save("", SaveTo::Home).1, [], "{project}");
        assert_eq!(store.pending(), [], "{project}");
        assert_eq!(dir.open().value(), store.value(), "{project} became {}", dir.project_text());
    }
}

#[test]
fn save_refuses_to_replace_a_value_by_a_table() {
    let dir = Dir::with("soccer.goalie = 3", "");
    let mut store = dir.open();
    store.set(NOTCH, "700").unwrap();
    let (_, failed) = store.save("", SaveTo::Home);
    assert!(failed[0].message.contains("`goalie` in the file is not a table"), "{failed:?}");
    assert_eq!(dir.project_text(), "soccer.goalie = 3");
    assert_eq!(store.pending().len(), 1);
}

#[test]
fn containers_keep_their_comments() {
    let project = "[net]\npoints = [\n  1.0, # left\n  2.0,\n  3.0, # right\n]\n[net.kick]\n1 = 1.1 # new coil\n2 = 1.2\n";
    let dir = Dir::with(project, "");
    let mut store = dir.open();
    store.set("net.points", "[1, 2.5, 3]").unwrap();
    store.set("net.kick", "{ 1 = 1.15, 7 = 0.9 }").unwrap();
    assert_eq!(store.save("", SaveTo::Home), (vec![], vec![]));
    let expected = project.replace("2.0,", "2.5,").replace("1.1 #", "1.15 #").replace("2 = 1.2", "7 = 0.9");
    assert_eq!(dir.project_text(), expected);
}

#[test]
fn saving_restores_a_deleted_file() {
    let dir = Dir::with("soccer.goalie.notch = 700 # tuned\n", "");
    let mut store = dir.open();
    store.set("soccer.goalie.hysteresis", "\"1s\"").unwrap();
    fs::remove_file(dir.project()).unwrap();
    assert_eq!(store.save("", SaveTo::Home), (vec![], vec![]));
    assert!(dir.project_text().starts_with("soccer.goalie.notch = 700 # tuned\n"), "{}", dir.project_text());
}

#[test]
fn line_endings_are_kept() {
    let dir = Dir::with("# one\r\n[soccer.goalie]\r\nnotch = 700.0 # two\r\n\r\n[other]\r\nx = 1\r\n", "");
    let mut store = dir.open();
    store.set(NOTCH, "800").unwrap();
    store.save("", SaveTo::Home);
    let expected = "# one\r\n[soccer.goalie]\r\nnotch = 800.0 # two\r\n\r\n[other]\r\nx = 1\r\n";
    assert_eq!(dir.project_text(), expected);
}

#[test]
fn each_value_goes_home() {
    let dir = Dir::with("", "[soccer.planner]\nradius = 5.0\n");
    let mut store = dir.open();
    store.set("net.interface", "\"eth0\"").unwrap(); // marked `user`
    store.set("soccer.planner.radius", "6").unwrap(); // overridden on this machine
    store.set("soccer.planner.steps", "9").unwrap();
    store.set(NOTCH, "700").unwrap();
    assert_eq!(store.save("soccer.goalie", SaveTo::User), (vec![], vec![]));
    assert_eq!(store.pending().len(), 3, "only what was asked for is saved");
    assert_eq!(store.save("", SaveTo::Home), (vec![], vec![]));
    assert_eq!(dir.project_text(), "[soccer.planner]\nsteps = 9\n");
    let (user, _) = from_text::<Root>(&dir.user_text());
    assert_eq!((user.soccer.planner.radius, user.soccer.goalie.notch), (6.0, 700.0));
    assert_eq!((user.net.interface.as_str(), user.soccer.planner.steps), ("eth0", 2));
    assert_eq!(store.pending(), []);
}

#[test]
fn edits_are_listed_and_reverted() {
    let dir = Dir::with("soccer.goalie.notch = 700", "");
    let mut store = dir.open();
    store.set(NOTCH, "800").unwrap();
    store.set("soccer.planner.steps", "5").unwrap();
    let changes = store.set(NOTCH, "900").unwrap();
    assert_eq!(changes, [change(NOTCH, "800.0", "900.0", Source::Edit)]);
    assert_eq!(
        store.pending(),
        [
            change("soccer.planner.steps", "2", "5", Source::Edit),
            change(NOTCH, "700.0", "900.0", Source::Edit),
        ]
    );
    assert_eq!(store.revert("soccer.goal"), [], "a path is not a text prefix");
    assert_eq!(store.revert(NOTCH), [change(NOTCH, "900.0", "700.0", Source::Project)]);
    assert_eq!(store.revert(""), [change("soccer.planner.steps", "5", "2", Source::Default)]);
    assert_eq!(store.pending(), []);
    // Setting what the files already say is no edit.
    assert_eq!(store.set(NOTCH, "700").unwrap(), []);
    assert_eq!(store.pending(), []);
}

#[test]
fn a_bad_edit_changes_nothing() {
    let dir = Dir::with("", "");
    let mut store = dir.open();
    for (path, text, kind) in [
        ("soccer.goalie.nothc", "1", ProblemKind::UnknownKey),
        ("soccer.goalie", "{ notch = 1 }", ProblemKind::UnknownKey),
        ("", "1", ProblemKind::UnknownKey),
        (NOTCH, "", ProblemKind::Syntax),
        (NOTCH, "1 2", ProblemKind::Syntax),
        (NOTCH, "\"1\"", ProblemKind::WrongType),
        (NOTCH, "2001", ProblemKind::OutOfRange),
    ] {
        let problem = store.set(path, text).unwrap_err();
        assert_eq!((problem.kind, problem.source), (kind, Source::Edit), "{path} = {text}");
        assert_eq!(problem.path, path);
    }
    assert_eq!(store.value(), &Root::default());
    assert_eq!(store.pending(), []);
}

#[test]
fn reload_reports_what_changed() {
    let dir = Dir::with("[soccer.goalie]\nnotch = 700.0\n", "");
    let mut store = dir.open();
    assert_eq!(store.poll(), None);
    store.set("soccer.planner.steps", "5").unwrap();

    fs::write(dir.project(), "[soccer.planner]\nradius = 1.0\nsteps = 7\n").unwrap();
    fs::write(dir.user(), "net.interface = \"eth0\"").unwrap();
    let mut interface = change("net.interface", "\"\"", "\"eth0\"", Source::User);
    interface.restart = Restart::Module;
    // A key that is gone from the file goes back to its default, and an edit stays on top.
    let expected = [
        change(NOTCH, "700.0", "600.0", Source::Default),
        change("soccer.planner.radius", "100.0", "1.0", Source::Project),
        interface,
    ];
    assert_eq!(poll_twice(&mut store).unwrap(), expected);
    assert_eq!(store.value().soccer.planner.steps, 5);
    assert_eq!(store.revert(""), [change("soccer.planner.steps", "5", "7", Source::Project)]);
}

#[test]
fn a_restored_older_file_is_reloaded() {
    let dir = Dir::with("soccer.goalie.notch = 700", "");
    let mut store = dir.open();
    fs::write(dir.project(), "soccer.goalie.notch = 500").unwrap();
    let last_year = SystemTime::now() - std::time::Duration::from_secs(365 * 86400);
    fs::File::options().write(true).open(dir.project()).unwrap().set_modified(last_year).unwrap();
    assert_eq!(poll_twice(&mut store), Some(vec![change(NOTCH, "700.0", "500.0", Source::Project)]));
}

#[test]
fn save_keeps_an_outside_change_it_has_not_seen() {
    let dir = Dir::with("soccer.goalie.notch = 700\n", "");
    let mut store = dir.open();
    store.set("soccer.planner.steps", "5").unwrap();
    fs::write(dir.project(), "soccer.goalie.notch = 750\n").unwrap();
    let (changes, failed) = store.save("", SaveTo::Home);
    assert_eq!(changes, [change(NOTCH, "700.0", "750.0", Source::Project)]);
    assert_eq!(failed, []);
    assert_eq!(dir.open().value(), store.value());
}

#[test]
fn two_stores_do_not_see_each_other() {
    let (a, b) = (Dir::with("soccer.goalie.notch = 1", ""), Dir::with("soccer.goalie.notch = 2", ""));
    let (mut store_a, mut store_b) = (a.open(), b.open());
    store_a.set("soccer.planner.steps", "9").unwrap();
    assert_eq!((store_b.poll(), store_b.pending()), (None, vec![]));
    assert_eq!(store_b.value().soccer.planner.steps, 2);
    let notches = [&store_a, &store_b].map(|store| store.value().soccer.goalie.notch);
    assert_eq!(notches, [1.0, 2.0]);
}

#[test]
fn a_default_outside_its_own_range_is_reported() {
    #[derive(Config, Clone)]
    struct Bad {
        /// Too large from the start
        #[config(default = 5, range = 0..=4)]
        x: i32,
    }
    let dir = Dir::with("", "");
    let store = Store::<Bad>::open(dir.project(), dir.user());
    let [problem] = store.problems() else { panic!("{:?}", store.problems()) };
    assert_eq!((problem.source, problem.kind), (Source::Default, ProblemKind::OutOfRange));
    assert_eq!(store.value().x, 5);
}

#[test]
fn the_effective_text_reads_back() {
    let dir = Dir::with("soccer.goalie.notch = 1e-7\nnet.kick.3 = 1.05", "net.interface = \"eth0\"");
    let store = dir.open();
    let (value, problems) = from_text::<Root>(&store.text());
    assert_eq!((&value, problems), (store.value(), vec![]));
}

#[cfg(unix)]
#[test]
fn a_symlink_stays_a_symlink() {
    let dir = Dir::new();
    let target = dir.0.join("shared.toml");
    fs::write(&target, "soccer.goalie.notch = 700\n").unwrap();
    std::os::unix::fs::symlink(&target, dir.project()).unwrap();
    let mut store = dir.open();
    store.set(NOTCH, "800").unwrap();
    assert_eq!(store.save("", SaveTo::Home), (vec![], vec![]));
    assert!(fs::symlink_metadata(dir.project()).unwrap().is_symlink());
    assert_eq!(fs::read_to_string(&target).unwrap(), "soccer.goalie.notch = 800.0\n");
}
