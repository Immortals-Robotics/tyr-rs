//! Tries a play in the simulator: runs `tyr try` as a process of its own, and reads the recording
//! that it leaves behind, for the pane to play back.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use base::msg::{GameState, WorldFrame};
use base::{RobotId, TeamColor, Timestamp, Vec2, Vec3};
use playbook::Play;
use record::reader::{Body, Reader};
use record::store::Kind;

use crate::tyr::{self, STOPPED, Scratch, Task};

/// Who takes the free kick in a try.
pub const US: TeamColor = TeamColor::Blue;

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

/// A try that is going on.
pub type Trial = Task<Box<Tried>>;

/// Starts one in a new directory of `scratch`, while the pane shows the one that recorded `shown`.
/// `wake` is called when it is done.
pub fn start(
    setup: Setup,
    scratch: &mut Scratch,
    shown: Option<&Path>,
    wake: impl FnOnce() + Send + 'static,
) -> io::Result<Trial> {
    let (dir, old) = scratch.next(shown);
    let work = move |stop: &AtomicBool| {
        tyr::remove(old);
        run(setup, &dir, stop).map(Box::new)
    };
    Task::start("play trial", work, wake)
}

fn run(setup: Setup, dir: &Path, stop: &AtomicBool) -> Result<Tried, String> {
    let (play, record) = (dir.join("play.toml"), dir.join("sessions"));
    let cannot = |error: io::Error| format!("Cannot write the play in {}: {error}", dir.display());
    std::fs::create_dir_all(dir).map_err(cannot)?;
    std::fs::write(&play, config::to_text(&setup.play)).map_err(cannot)?;
    let said = tyr::run(dir, stop, |command| {
        command.arg("try").arg(&setup.config).arg("--play-file").arg(&play);
        command.arg("--ball").arg(format!("{},{}", setup.ball.x, setup.ball.y));
        command.args(["--opponents", &setup.opponents.to_string(), "--seed", &setup.seed.to_string()]);
        command.arg("--record").arg(&record);
    })?;
    let session = tyr::session_in(&record)?;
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
}
