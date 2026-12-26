//! Runs the stack's own program `tyr`, the one beside this one, for what only it can do: a try in
//! the simulator, and a replay with the AI as it is built now.

use std::io;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::thread::JoinHandle;

/// How often the process is asked whether it is done.
const ASK: std::time::Duration = std::time::Duration::from_millis(30);

/// The outcome of a [`Task`] that was told to stop.
pub const STOPPED: &str = "Stopped.";

/// Something that is worked on in a thread of its own. It is stopped when this is dropped.
pub struct Task<T> {
    stop: Arc<AtomicBool>,
    outcome: Receiver<Result<T, String>>,
    thread: Option<JoinHandle<()>>,
}

impl<T: Send + 'static> Task<T> {
    /// `work` has to end soon after its flag is set. `wake` is called when it is done.
    pub fn start(
        name: &str,
        work: impl FnOnce(&AtomicBool) -> Result<T, String> + Send + 'static,
        wake: impl FnOnce() + Send + 'static,
    ) -> io::Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let (sender, outcome) = channel();
        let stopped = Arc::clone(&stop);
        let thread = std::thread::Builder::new().name(name.into()).spawn(move || {
            // Nobody waits any more when it was stopped.
            let _ = sender.send(work(&stopped));
            wake();
        })?;
        Ok(Self { stop, outcome, thread: Some(thread) })
    }

    /// The outcome, once.
    pub fn poll(&self) -> Option<Result<T, String>> {
        match self.outcome.try_recv() {
            Ok(outcome) => Some(outcome),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(Err("It broke off.".into())),
        }
    }
}

impl<T> Drop for Task<T> {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            // It kills the process and ends, at the latest after about ASK.
            let _ = thread.join();
        }
    }
}

/// One of our other programs, which are installed beside this one. `package` is what builds it.
pub fn program(name: &str, package: &str) -> Result<PathBuf, String> {
    let name = format!("{name}{}", std::env::consts::EXE_SUFFIX);
    let here = std::env::current_exe().map_err(|error| format!("Cannot find {name}: {error}"))?;
    let program = here.with_file_name(&name);
    if !program.is_file() {
        let dir = here.parent().unwrap_or(&here).display();
        return Err(format!("There is no {name} in {dir}. `cargo build -p {package}` makes it."));
    }
    Ok(program)
}

/// The process, which must not outlive whoever waits for it.
pub struct Process(pub Child);

impl Process {
    /// Starts `command`. What it says goes to the file `log` and not to a pipe, which could fill up
    /// while nobody reads it.
    pub fn start(mut command: Command, log: &Path) -> Result<Self, String> {
        let cannot = |error: io::Error| format!("Cannot write {}: {error}", log.display());
        let output = std::fs::File::create(log).map_err(cannot)?;
        let errors = output.try_clone().map_err(cannot)?;
        let child = command.stdin(Stdio::null()).stdout(output).stderr(errors).spawn();
        child
            .map(Self)
            .map_err(|error| format!("Cannot start {}: {error}", command.get_program().to_string_lossy()))
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        // Both fail when it is gone already, as it should be.
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Runs the program with what `arguments` adds, until it ends or `stop` is set. Returns what it
/// said, also as part of the error when it failed.
pub fn run(dir: &Path, stop: &AtomicBool, arguments: impl FnOnce(&mut Command)) -> Result<String, String> {
    let program = program("tyr", "tyr")?;
    let log = dir.join("log.txt");
    std::fs::create_dir_all(dir).map_err(|error| format!("Cannot make {}: {error}", dir.display()))?;
    let mut command = Command::new(&program);
    arguments(&mut command);
    let mut child = Process::start(command, &log)?;
    let status = loop {
        if stop.load(Ordering::Relaxed) {
            return Err(STOPPED.into());
        }
        match child.0.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => std::thread::sleep(ASK),
            Err(error) => return Err(format!("Lost {}: {error}", program.display())),
        }
    };
    let said = std::fs::read_to_string(&log).unwrap_or_default();
    if status.success() { Ok(said) } else { Err(format!("It failed.\n{}", said.trim())) }
}

/// The session that the program recorded in `dir`, where nothing was before.
pub fn session_in(dir: &Path) -> Result<PathBuf, String> {
    let sessions = std::fs::read_dir(dir);
    let mut sessions =
        sessions.map_err(|error| format!("Cannot find the recording in {}: {error}", dir.display()))?;
    match sessions.next() {
        Some(Ok(session)) => Ok(session.path()),
        _ => Err("It left no recording.".into()),
    }
}

/// Where the recordings go that this window has made. It is removed with everything in it at the end.
pub struct Scratch {
    dir: PathBuf,
    count: u32,
    /// The recordings that nobody opened for good.
    left: Vec<PathBuf>,
}

impl Scratch {
    /// `what` is part of the directory's name.
    pub fn new(what: &str) -> Self {
        static MADE: AtomicU64 = AtomicU64::new(0);
        let number = MADE.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("tyr-gui-{what}-{}-{number}", std::process::id()));
        Self { dir, count: 0, left: vec![] }
    }

    /// A new directory for a recording, and the ones that are to be removed: all but the one that has
    /// `shown` in it.
    pub fn next(&mut self, shown: Option<&Path>) -> (PathBuf, Vec<PathBuf>) {
        self.count += 1;
        let is_shown = |dir: &PathBuf| shown.is_some_and(|shown| shown.starts_with(dir));
        let (kept, old) = self.left.drain(..).partition(is_shown);
        self.left = kept;
        let dir = self.dir.join(self.count.to_string());
        self.left.push(dir.clone());
        (dir, old)
    }

    /// Keeps what has `session` in it until the end: another pane shows it.
    pub fn keep(&mut self, session: &Path) {
        self.left.retain(|dir| !session.starts_with(dir));
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        // It is not there when nothing was recorded, and what is left is in the directory for that.
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Removes directories that [`Scratch::next`] gave up. A session takes 64 MB, so this is for a thread.
/// What cannot be removed now goes at the end.
pub fn remove(old: Vec<PathBuf>) {
    for old in old {
        let _ = std::fs::remove_dir_all(old);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_recordings_that_somebody_looks_at_are_kept() {
        let mut scratch = Scratch::new("test");
        let mut make = |shown: Option<&PathBuf>| {
            let (dir, old) = scratch.next(shown.map(PathBuf::as_path));
            old.iter().for_each(|dir| std::fs::remove_dir_all(dir).unwrap());
            let session = dir.join("sessions/a");
            std::fs::create_dir_all(&session).unwrap();
            session
        };
        let first = make(None);
        // Two that come to nothing: the first is still what the pane shows.
        let nothing = [make(Some(&first)), make(Some(&first))];
        assert!(first.exists() && !nothing[0].exists());
        scratch.keep(&first);
        let (_, old) = scratch.next(Some(&nothing[1]));
        assert!(old.is_empty(), "the other pane still shows the first one");
        let all = scratch.dir.clone();
        drop(scratch);
        assert!(!all.exists());
    }

    #[test]
    fn a_task_that_is_dropped_has_ended() {
        let (sender, ended) = channel();
        let work = move |stop: &AtomicBool| {
            while !stop.load(Ordering::Relaxed) {
                std::thread::yield_now();
            }
            sender.send(()).unwrap();
            Err::<(), _>(STOPPED.into())
        };
        let task = Task::start("test", work, || {}).unwrap();
        assert!(task.poll().is_none());
        drop(task);
        assert_eq!(ended.try_recv(), Ok(()));
    }
}
