//! Tries a play in the simulator: runs `tyr try` as a process of its own, and reads the recording
//! that it leaves behind, for the pane to play back.

use std::io;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::thread::JoinHandle;

use base::msg::{GameState, WorldFrame};
use base::{RobotId, TeamColor, Timestamp, Vec2, Vec3};
use playbook::Play;
use record::reader::{Body, Reader};
use record::store::Kind;

/// Who takes the free kick in a try.
pub const US: TeamColor = TeamColor::Blue;
/// How often the process is asked whether it is done.
const ASK: std::time::Duration = std::time::Duration::from_millis(30);

const STOPPED: &str = "Stopped.";

/// What to try.
#[derive(Clone, PartialEq, Debug)]
pub struct Setup {
    /// The configuration of the stack. The play in it does not matter.
    pub config: PathBuf,
    pub play: Play,
    /// In the frame of the field, on either side.
    pub ball: Vec2,
    pub opponents: u8,
    pub seed: u32,
}

/// What came of it.
#[derive(Clone, PartialEq, Debug)]
pub struct Tried {
    pub setup: Setup,
    /// What `tyr try` says about it.
    pub report: String,
    /// The recording, to be opened in the other panes.
    pub session: PathBuf,
    pub frames: Vec<Frame>,
    /// When the free kick was given and when the ball came into play, in seconds since the first frame.
    pub given: Option<f32>,
    pub in_play: Option<f32>,
}

/// The world as vision saw it.
#[derive(Clone, PartialEq, Debug)]
pub struct Frame {
    /// In seconds since the first frame.
    pub time: f32,
    pub ball: Option<Vec3>,
    pub robots: Vec<Robot>,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Robot {
    pub team: TeamColor,
    pub id: RobotId,
    pub position: Vec2,
    /// In radians.
    pub angle: f32,
}

impl Tried {
    pub fn duration(&self) -> f32 {
        self.frames.last().map_or(0.0, |frame| frame.time)
    }

    /// The frame that was current at `time`, and those before it.
    pub fn until(&self, time: f32) -> &[Frame] {
        let count = self.frames.partition_point(|frame| frame.time <= time);
        &self.frames[..count.max(1).min(self.frames.len())]
    }
}

type Outcome = Result<Box<Tried>, String>;

/// A try that is going on. It ends with this.
pub struct Trial {
    stop: Arc<AtomicBool>,
    outcome: Receiver<Outcome>,
    thread: Option<JoinHandle<()>>,
}

impl Trial {
    /// Starts one in a new directory of `scratch`, while the pane shows the one that recorded
    /// `shown`. `wake` is called when it is done.
    pub fn start(
        setup: Setup,
        scratch: &mut Scratch,
        shown: Option<&Path>,
        wake: impl FnOnce() + Send + 'static,
    ) -> io::Result<Self> {
        let (dir, old) = scratch.next(shown);
        let stop = Arc::new(AtomicBool::new(false));
        let (sender, outcome) = channel();
        let stopped = Arc::clone(&stop);
        let thread = std::thread::Builder::new().name("play trial".into()).spawn(move || {
            for old in old {
                // A session takes 64 MB. What cannot be removed now goes at the end.
                let _ = std::fs::remove_dir_all(old);
            }
            let outcome = run(setup, &dir, &stopped).map(Box::new);
            // Nobody waits any more when it was stopped.
            let _ = sender.send(outcome);
            wake();
        })?;
        Ok(Self { stop, outcome, thread: Some(thread) })
    }

    /// The outcome, once.
    pub fn poll(&self) -> Option<Outcome> {
        match self.outcome.try_recv() {
            Ok(outcome) => Some(outcome),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(Err("The try broke off.".into())),
        }
    }
}

impl Drop for Trial {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            // It kills the process and ends, at the latest after about ASK.
            let _ = thread.join();
        }
    }
}

/// The stack's program, which is installed beside this one.
fn program() -> Result<PathBuf, String> {
    let name = format!("tyr{}", std::env::consts::EXE_SUFFIX);
    let here = std::env::current_exe().map_err(|error| format!("Cannot find {name}: {error}"))?;
    let program = here.with_file_name(&name);
    if !program.is_file() {
        let dir = here.parent().unwrap_or(&here).display();
        return Err(format!("There is no {name} in {dir}. `cargo build -p tyr` makes it."));
    }
    Ok(program)
}

/// The process, which must not outlive whoever waits for it.
struct Process(Child);

impl Drop for Process {
    fn drop(&mut self) {
        // Both fail when it is gone already, as it should be.
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn run(setup: Setup, dir: &Path, stop: &AtomicBool) -> Result<Tried, String> {
    let program = program()?;
    let (play, log, record) = (dir.join("play.toml"), dir.join("log.txt"), dir.join("sessions"));
    let text = |what: &str| {
        let what = format!("Cannot {what} in {}", dir.display());
        move |error: io::Error| format!("{what}: {error}")
    };
    std::fs::create_dir_all(dir).map_err(text("make a directory"))?;
    std::fs::write(&play, config::to_text(&setup.play)).map_err(text("write the play"))?;
    // To a file and not to a pipe, which could fill up while nobody reads it.
    let output = std::fs::File::create(&log).map_err(text("write a log"))?;
    let errors = output.try_clone().map_err(text("write a log"))?;
    let child = Command::new(&program)
        .arg("try")
        .arg(&setup.config)
        .arg("--play-file")
        .arg(&play)
        .arg("--ball")
        .arg(format!("{},{}", setup.ball.x, setup.ball.y))
        .args(["--opponents", &setup.opponents.to_string(), "--seed", &setup.seed.to_string()])
        .arg("--record")
        .arg(&record)
        .stdin(Stdio::null())
        .stdout(output)
        .stderr(errors)
        .spawn();
    let mut child =
        child.map(Process).map_err(|error| format!("Cannot start {}: {error}", program.display()))?;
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
    if !status.success() {
        return Err(format!("The try failed.\n{}", said.trim()));
    }
    let session = std::fs::read_dir(&record).map_err(text("find the recording"))?;
    let session = session.flatten().next().ok_or("The try left no recording.")?.path();
    let (frames, given, in_play) = read(&session, stop)?;
    Ok(Tried { setup, report: report(&said), session, frames, given, in_play })
}

/// What the program answered, without the lines of its log.
fn report(said: &str) -> String {
    let start = said.find("Free kick at").unwrap_or(0);
    let lines = said[start..].lines().take_while(|line| !line.contains("recorded to"));
    lines.collect::<Vec<_>>().join("\n")
}

type Read = (Vec<Frame>, Option<f32>, Option<f32>);

fn read(session: &Path, stop: &AtomicBool) -> Result<Read, String> {
    let cannot = |error| format!("Cannot read {}: {error}", session.display());
    let reader = Reader::open(session).map_err(cannot)?;
    let ty = reader.type_of::<WorldFrame>().map(|ty| ty.number);
    let stream = reader.streams().find(|id| id.kind == Kind::Message && Some(id.ty) == ty);
    let stream = stream.ok_or("The `tyr` beside this program is of another version. Build both anew.")?;
    let mut frames = vec![];
    let (mut given, mut in_play) = (None, None);
    let mut start: Option<Timestamp> = None;
    for number in reader.stream(stream) {
        if stop.load(Ordering::Relaxed) {
            return Err(STOPPED.into());
        }
        let Body::Message(message) = reader.get(*number).map_err(cannot)?.body else { continue };
        let world: WorldFrame = message.read().map_err(cannot)?;
        if world.time == Timestamp::ZERO {
            // From before the first picture.
            continue;
        }
        let start = *start.get_or_insert(world.time);
        let time = (world.time - start).as_secs_f32();
        let robots = TeamColor::BOTH.into_iter().flat_map(|team| {
            let robots = world.robots[team.index()].iter();
            robots.map(move |(id, robot)| Robot {
                team,
                id,
                position: robot.position,
                angle: robot.angle.rad(),
            })
        });
        frames.push(Frame { time, ball: world.ball.map(|ball| ball.position), robots: robots.collect() });
        match world.referee.game {
            GameState::FreeKick { .. } => _ = given.get_or_insert(time),
            GameState::Running if given.is_some() => _ = in_play.get_or_insert(time),
            _ => {}
        }
    }
    if frames.is_empty() {
        return Err("The recording has no world frames.".into());
    }
    Ok((frames, given, in_play))
}

/// Where the tries of this window go. It is removed with everything in it at the end.
pub struct Scratch {
    dir: PathBuf,
    count: u32,
    /// The tries that nobody opened.
    left: Vec<PathBuf>,
}

impl Default for Scratch {
    fn default() -> Self {
        static MADE: AtomicU64 = AtomicU64::new(0);
        let number = MADE.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("tyr-gui-plays-{}-{number}", std::process::id()));
        Self { dir, count: 0, left: vec![] }
    }
}

impl Scratch {
    /// A new directory for a try, and the ones that are to be removed: all but the one that recorded
    /// `shown`.
    fn next(&mut self, shown: Option<&Path>) -> (PathBuf, Vec<PathBuf>) {
        self.count += 1;
        let is_shown = |dir: &PathBuf| shown.is_some_and(|shown| shown.starts_with(dir));
        let (kept, old) = self.left.drain(..).partition(is_shown);
        self.left = kept;
        let dir = self.dir.join(self.count.to_string());
        self.left.push(dir.clone());
        (dir, old)
    }

    /// Keeps the try that `session` is from: another pane shows it.
    pub fn keep(&mut self, session: &Path) {
        self.left.retain(|dir| !session.starts_with(dir));
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        // It is not there when nothing was tried, and what is left is in the directory for that.
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_report_is_told_from_the_log() {
        let said = "12:00 warn: something\nFree kick at (4000, 3000)\nKicked 1.2 s after it was given\n\
                    12:00 info: recorded to /tmp/x\n";
        assert_eq!(report(said), "Free kick at (4000, 3000)\nKicked 1.2 s after it was given");
        assert_eq!(report("odd"), "odd");
    }

    #[test]
    fn a_time_finds_its_frame() {
        let frame = |time| Frame { time, ball: None, robots: vec![] };
        let setup =
            Setup { config: PathBuf::new(), play: Play::default(), ball: Vec2::ZERO, opponents: 0, seed: 0 };
        let frames = vec![frame(0.0), frame(0.5), frame(1.0)];
        let (report, session) = (String::new(), PathBuf::new());
        let tried = Tried { setup, report, session, frames, given: None, in_play: None };
        let last = |time| tried.until(time).last().unwrap().time;
        assert_eq!([last(-1.0), last(0.0), last(0.7), last(9.0)], [0.0, 0.0, 0.5, 1.0]);
        assert_eq!(tried.duration(), 1.0);
    }

    #[test]
    fn only_the_tries_that_somebody_looks_at_are_kept() {
        let mut scratch = Scratch::default();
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
}
