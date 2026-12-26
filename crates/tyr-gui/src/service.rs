//! A program that runs beside the window until somebody stops it: a simulator, a game controller.
//!
//! The window ends only what it has started itself, and that it does end when it is closed. One
//! that ran already is used as it is and left alone.

use std::io::{Read as _, Seek as _, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use egui::{RichText, ScrollArea, Ui};

use crate::tyr::Process;

/// How often the window looks whether the program still runs and what it said.
const LOOK: Duration = Duration::from_millis(500);
/// As much of what it said is shown.
const SHOWN: u64 = 16 * 1024;

pub struct Service {
    process: Option<Process>,
    /// What it says goes there. A file and not a pipe, which could fill up while nobody reads it.
    log: PathBuf,
    said: String,
    looked: Option<Instant>,
    /// Why it runs no longer, if nobody stopped it, or why it did not start.
    problem: Option<String>,
}

impl Service {
    /// `name` is for the file with what it says.
    pub fn new(name: &str) -> Self {
        let log = std::env::temp_dir().join(format!("tyr-gui-{name}-{}.log", std::process::id()));
        Self { process: None, log, said: String::new(), looked: None, problem: None }
    }

    pub fn is_running(&self) -> bool {
        self.process.is_some()
    }

    pub fn problem(&self) -> Option<&str> {
        self.problem.as_deref()
    }

    /// Starts `command`, or says in [`Service::problem`] why not.
    pub fn start(&mut self, command: Result<Command, String>) {
        self.stop();
        self.said.clear();
        self.looked = None;
        match command.and_then(|command| spawn(command, &self.log)) {
            Ok(process) => (self.process, self.problem) = (Some(process), None),
            Err(problem) => self.problem = Some(problem),
        }
    }

    pub fn stop(&mut self) {
        if self.process.take().is_some() {
            self.said = tail(&self.log);
        }
        self.problem = None;
    }

    /// Looks after the program, once per frame. Returns when the next frame has to come at the latest.
    pub fn poll(&mut self) -> Option<Duration> {
        let process = self.process.as_mut()?;
        let left = self.looked.and_then(|looked| LOOK.checked_sub(looked.elapsed()));
        if left.is_some() {
            return left;
        }
        self.looked = Some(Instant::now());
        let ended = match process.0.try_wait() {
            Ok(None) => None,
            Ok(Some(status)) => Some(format!("It ended by itself ({status}).")),
            Err(error) => Some(format!("It cannot be watched any more: {error}")),
        };
        self.said = tail(&self.log);
        if ended.is_some() {
            self.process = None;
            self.problem = ended;
            return None;
        }
        Some(LOOK)
    }

    /// What the program said, in what is left of the pane.
    pub fn output(&self, ui: &mut Ui) {
        if self.said.is_empty() {
            return;
        }
        ui.weak("What it says:");
        ScrollArea::both().id_salt("said").stick_to_bottom(true).auto_shrink([false, true]).show(ui, |ui| {
            let text = RichText::new(self.said.trim_end()).monospace();
            ui.add(egui::Label::new(text).extend());
        });
    }
}

impl Drop for Service {
    fn drop(&mut self) {
        self.stop();
        // It is not there when nothing was started.
        let _ = std::fs::remove_file(&self.log);
    }
}

fn spawn(mut command: Command, log: &Path) -> Result<Process, String> {
    let cannot = |error: std::io::Error| format!("Cannot write {}: {error}", log.display());
    let output = std::fs::File::create(log).map_err(cannot)?;
    let errors = output.try_clone().map_err(cannot)?;
    let child = command.stdin(Stdio::null()).stdout(output).stderr(errors).spawn();
    child
        .map(Process)
        .map_err(|error| format!("Cannot start {}: {error}", command.get_program().to_string_lossy()))
}

/// The last lines of a file, or nothing if it cannot be read.
fn tail(path: &Path) -> String {
    let read = || {
        let mut file = std::fs::File::open(path)?;
        let len = file.metadata()?.len();
        file.seek(SeekFrom::Start(len.saturating_sub(SHOWN)))?;
        let mut bytes = Vec::new();
        // It may have grown since.
        file.take(SHOWN).read_to_end(&mut bytes)?;
        if len > SHOWN {
            let line = bytes.iter().position(|byte| *byte == b'\n').map_or(0, |end| end + 1);
            bytes.drain(..line);
        }
        Ok::<_, std::io::Error>(String::from_utf8_lossy(&bytes).into_owned())
    };
    read().unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::TempDir;

    /// A program that every system has and that ends by itself: the one that runs this test.
    fn lists_the_tests() -> Command {
        let mut command = Command::new(std::env::current_exe().unwrap());
        command.args(["--list", "service::tests"]);
        command
    }

    fn wait(service: &mut Service) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while service.is_running() {
            assert!(Instant::now() < deadline, "it does not end");
            if let Some(left) = service.poll() {
                std::thread::sleep(left);
            }
        }
    }

    #[test]
    fn a_program_that_ends_by_itself_says_so_and_what_it_said_stays() {
        let mut service = Service::new("test-ends");
        service.start(Ok(lists_the_tests()));
        assert!(service.is_running());
        wait(&mut service);
        assert!(service.problem().unwrap().contains("ended by itself"));
        assert!(service.said.contains("what_it_said_stays"), "{}", service.said);
        let log = service.log.clone();
        assert!(log.exists());
        drop(service);
        assert!(!log.exists());
    }

    #[test]
    fn a_program_that_is_not_there_is_a_problem_in_words() {
        let mut service = Service::new("test-missing");
        service.start(Ok(Command::new("no-such-program")));
        assert!(!service.is_running());
        assert!(service.problem().unwrap().contains("no-such-program"));
        service.start(Err("There is none.".into()));
        assert_eq!(service.problem(), Some("There is none."));
        service.stop();
        assert_eq!(service.problem(), None);
    }

    #[test]
    fn only_whole_lines_of_the_end_are_shown() {
        let dir = TempDir::new("tail");
        std::fs::create_dir_all(dir.path()).unwrap();
        let path = dir.path().join("log");
        let lines: String = (0..5000).map(|n| format!("line {n}\n")).collect();
        std::fs::write(&path, &lines).unwrap();
        let shown = tail(&path);
        assert!(shown.len() < SHOWN as usize && shown.starts_with("line ") && shown.ends_with("4999\n"));
        assert_eq!(tail(&dir.path().join("none")), "");
    }
}
