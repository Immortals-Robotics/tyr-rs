//! The configuration file that has the playbook, read and written on a thread of its own: a disk
//! that is asleep or far away must not stop the window, which may be holding robots.

use std::path::Path;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::thread::JoinHandle;
use std::time::Instant;

use base::Duration;
use base::msg::BallModel;
use config::{Config, Problem, ProblemKind, SaveTo, Store};
use playbook::{Pace, Playbook};

/// The values that a save writes.
const LIST: &str = "soccer.plays.list";
const ENABLED: &str = "soccer.plays.enabled";
const PLAYS: &str = "soccer.plays";
/// The file of this machine, as the stack looks for it: in the directory it is started in.
pub const USER: &str = "user.toml";
/// How often the file is looked at for changes from outside.
const LOOK: std::time::Duration = std::time::Duration::from_millis(400);
/// Between two looks at a file that is about to be written.
const SETTLE: std::time::Duration = std::time::Duration::from_millis(10);
/// How long the end of the window waits for a save.
const LONGEST_SAVE: std::time::Duration = std::time::Duration::from_secs(5);

/// The part of the stack's configuration that the pane is about. A test in `soccer` guards the names
/// and the defaults.
#[derive(Config, Clone, Copy, PartialEq, Debug)]
struct Root {
    soccer: Soccer,
}

#[derive(Config, Clone, Copy, PartialEq, Debug)]
struct Soccer {
    plays: Playbook,
    profiles: Profiles,
    script: Script,
}

#[derive(Config, Clone, Copy, PartialEq, Debug)]
struct Profiles {
    normal: Profile,
}

#[derive(Config, Clone, Copy, PartialEq, Debug)]
struct Profile {
    /// Top speed
    #[config(default = 3300.0)]
    speed: f32,
    /// Top acceleration
    #[config(default = 4000.0)]
    accel: f32,
}

#[derive(Config, Clone, Copy, PartialEq, Debug)]
struct Script {
    /// From the order to kick until the ball leaves
    #[config(default = Duration::from_millis(250))]
    kicker_delay: Duration,
}

impl Root {
    fn pace(&self) -> Pace {
        let Profile { speed, accel } = self.soccer.profiles.normal;
        Pace { speed, accel, kicker_delay: self.soccer.script.kicker_delay, ball: BallModel::default() }
    }
}

/// What the file says. The thread sends this whenever that may have changed.
#[derive(Clone, PartialEq, Debug)]
pub struct Contents {
    pub book: Box<Playbook>,
    pub pace: Pace,
    /// What is wrong with the file or its plays, for a person to read.
    pub problems: Vec<String>,
    /// This answers a save, and says whether everything was written.
    pub saved: Option<bool>,
}

/// Asks for `book` to be written, over the plays that the pane knows to be in the file.
struct Save {
    book: Playbook,
    known: Playbook,
}

pub struct File {
    /// `None` once the thread is to end.
    asks: Option<Sender<Box<Save>>>,
    answers: Receiver<Contents>,
    /// A save is not answered yet.
    is_saving: bool,
    thread: Option<JoinHandle<()>>,
}

impl File {
    /// Opens the file. `wake` is called from the thread for every answer.
    pub fn open(path: &Path, wake: impl Fn() + Send + 'static) -> std::io::Result<Self> {
        let (asks, for_thread) = channel();
        let (to_window, answers) = channel();
        let project = path.to_path_buf();
        let run = move || serve(&project, &for_thread, &to_window, wake);
        let thread = std::thread::Builder::new().name("plays file".into()).spawn(run)?;
        Ok(Self { asks: Some(asks), answers, is_saving: false, thread: Some(thread) })
    }

    /// Asks for `book` to be written. The answer comes with [`Self::poll`]. Nothing is written when
    /// the file does not have the plays `known` any more, so that nobody's work is lost unseen.
    pub fn save(&mut self, book: &Playbook, known: &Playbook) {
        if let Some(asks) = &self.asks {
            // The thread is gone only after a panic, and then no answer comes either.
            self.is_saving = asks.send(Box::new(Save { book: *book, known: *known })).is_ok();
        }
    }

    pub fn is_saving(&self) -> bool {
        self.is_saving
    }

    /// What the file says, when there is news.
    pub fn poll(&mut self) -> Option<Contents> {
        let contents = self.answers.try_recv().ok()?;
        self.is_saving &= contents.saved.is_none();
        Some(contents)
    }
}

impl Drop for File {
    fn drop(&mut self) {
        self.asks = None;
        // A save that is going on is finished first. Otherwise there is nothing to wait for, and the
        // thread may be stuck in a disk that does not answer.
        let end = Instant::now() + LONGEST_SAVE;
        while self.is_saving
            && self.thread.as_ref().is_some_and(|thread| !thread.is_finished())
            && Instant::now() < end
        {
            std::thread::sleep(SETTLE);
        }
    }
}

fn serve(path: &Path, asks: &Receiver<Box<Save>>, answers: &Sender<Contents>, wake: impl Fn()) {
    let mut store = Store::<Root>::open(path, USER);
    let mut before = None;
    // Whether the last save worked, and what was wrong with it.
    let (mut saved, mut failed) = (None, vec![]);
    loop {
        let contents = contents(&store, saved.take(), &failed);
        if contents.saved.is_some() || before.as_ref() != Some(&contents) {
            before = Some(Contents { saved: None, ..contents.clone() });
            if answers.send(contents).is_err() {
                return;
            }
            wake();
        }
        match asks.recv_timeout(LOOK) {
            Ok(ask) => {
                failed = save(&mut store, &ask);
                saved = Some(failed.is_empty());
            }
            Err(RecvTimeoutError::Timeout) => {
                if store.poll().is_some() {
                    // What was wrong with a save was wrong with the file before.
                    failed.clear();
                }
            }
            Err(RecvTimeoutError::Disconnected) => return,
        }
    }
}

/// Returns what went wrong.
fn save(store: &mut Store<Root>, Save { book, known }: &Save) -> Vec<String> {
    // The store takes a change over when it has seen it twice.
    store.poll();
    std::thread::sleep(SETTLE);
    store.poll();
    if store.problems().iter().any(|problem| problem.path.starts_with(PLAYS)) {
        // What could not be read is not in the pane, so writing the pane's plays would delete it.
        return vec!["Not saved. Correct the plays in the file first, or they would be lost.".into()];
    }
    if store.value().soccer.plays != *known {
        return vec!["Not saved, because the plays in the file have just changed.".into()];
    }
    for (path, value) in [(LIST, book.list.to_toml()), (ENABLED, book.enabled.to_toml())] {
        if let Err(problem) = store.set(path, &value.to_string()) {
            store.revert("");
            return vec![problem.to_string()];
        }
    }
    let (_, failed) = store.save("", SaveTo::Home);
    // The pane keeps what it has. Here it would look as if it were in the file.
    store.revert("");
    failed.iter().map(Problem::to_string).collect()
}

fn contents(store: &Store<Root>, saved: Option<bool>, failed: &[String]) -> Contents {
    let root = store.value();
    // The rest of the file belongs to others, and most of it is unknown here.
    let ours = |problem: &&Problem| match problem.kind {
        ProblemKind::File | ProblemKind::Syntax => true,
        _ => problem.path.starts_with(PLAYS),
    };
    let problems = store.problems().iter().filter(ours).map(Problem::to_string);
    Contents {
        book: Box::new(root.soccer.plays),
        pace: root.pace(),
        problems: problems.chain(failed.iter().cloned()).collect(),
        saved,
    }
}

/// The plays as a recorded configuration has them. `None` when it is not a list of plays.
pub fn recorded(list: &str) -> Option<Playbook> {
    let (book, problems) = config::from_text(&format!("list = {list}"));
    problems.is_empty().then_some(book)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::TempDir;
    use playbook::Play;

    /// Waits for the next answer that `wanted` takes.
    fn wait(file: &File, wanted: impl Fn(&Contents) -> bool) -> Contents {
        let answers = std::iter::repeat_with(|| {
            file.answers.recv_timeout(std::time::Duration::from_secs(10)).expect("the thread answers")
        });
        answers.into_iter().find(wanted).expect("endless")
    }

    #[test]
    fn a_save_changes_the_plays_and_nothing_else() {
        let dir = TempDir::new("plays-file");
        std::fs::create_dir(dir.path()).unwrap();
        let path = dir.path().join("config.toml");
        let text = "# Ours\n[vision]\ncamera_timeout = \"2s\"\n\n[soccer.profiles.normal]\nspeed = 2500.0\n\n\
                    [[soccer.plays.list]]\nname = \"first\"\nweight = 3.0\n";
        std::fs::write(&path, text).unwrap();
        let mut file = File::open(&path, || {}).unwrap();
        let first = wait(&file, |_| true);
        assert_eq!((first.problems.len(), first.pace.speed), (0, 2500.0));
        assert_eq!(first.book.list[0].name.as_str(), "first");

        let mut book = *first.book;
        book.list[0].weight = 7.0;
        assert!(book.list.push(Play { name: "second".into(), ..Play::default() }));
        file.save(&book, &first.book);
        let answer = wait(&file, |contents| contents.saved.is_some());
        assert_eq!((answer.saved, &*answer.book), (Some(true), &book));
        let written = std::fs::read_to_string(&path).unwrap();
        for kept in ["# Ours", "camera_timeout = \"2s\"", "speed = 2500.0"] {
            assert!(written.contains(kept), "{written}");
        }
        assert_eq!(written.matches("[[soccer.plays.list]]").count(), 2, "{written}");
        let list = book.list.to_toml().to_string();
        assert_eq!(recorded(&list).map(|recorded| recorded.list), Some(book.list));

        // A change from outside is noticed.
        std::fs::write(&path, written.replace("second", "third")).unwrap();
        let outside = wait(&file, |contents| contents.book.list[1].name.as_str() == "third");
        assert_eq!(outside.saved, None);
    }

    #[test]
    fn a_broken_file_is_not_written() {
        // Text that is no TOML, a value that a play cannot have, and a name that nobody knows.
        let list = "[[soccer.plays.list]]\nname = \"mine\"\n";
        for text in ["[soccer\n", &format!("{list}weight = 1000.0\n"), &format!("{list}wieght = 5.0\n")] {
            let dir = TempDir::new("plays-broken");
            std::fs::create_dir(dir.path()).unwrap();
            let path = dir.path().join("config.toml");
            std::fs::write(&path, text).unwrap();
            let mut file = File::open(&path, || {}).unwrap();
            assert!(!wait(&file, |_| true).problems.is_empty(), "{text}");
            let book = Playbook { list: [Play::default()].into_iter().collect(), ..Playbook::default() };
            file.save(&book, &Playbook::default());
            let answer = wait(&file, |contents| contents.saved.is_some());
            assert_eq!(answer.saved, Some(false), "{text}");
            assert!(!answer.problems.is_empty());
            assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
        }
    }

    #[test]
    fn a_change_that_nobody_has_seen_is_not_overwritten() {
        let dir = TempDir::new("plays-raced");
        std::fs::create_dir(dir.path()).unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "[[soccer.plays.list]]\nname = \"mine\"\n").unwrap();
        let mut file = File::open(&path, || {}).unwrap();
        let known = wait(&file, |_| true).book;
        let theirs = "[[soccer.plays.list]]\nname = \"theirs\"\n";
        std::fs::write(&path, theirs).unwrap();
        let mut book = *known;
        book.list[0].weight = 7.0;
        file.save(&book, &known);
        let answer = wait(&file, |contents| contents.saved.is_some());
        assert_eq!((answer.saved, answer.book.list[0].name.as_str()), (Some(false), "theirs"));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), theirs);
        // Now it has been seen.
        file.save(&book, &answer.book);
        assert_eq!(wait(&file, |contents| contents.saved.is_some()).saved, Some(true));
    }
}
