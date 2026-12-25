//! The pipeline in virtual time: no threads, no sockets, no clock.
//!
//! The caller says what arrives when and at which times to step. Replay and the tests are loops
//! around it, and so is the in-process simulator:
//!
//! ```text
//! loop {
//!     the simulator steps to `now`, with the last `out.arbitrated.commands`
//!     headless.feed(source, now, packet)          for each packet it sent
//!     headless.perceive(now)
//!     headless.tick_team(team, now, &operator, &feedback)
//! }
//! ```
//!
//! With a recording it waits for the recorder instead of losing records, since nothing here has
//! to be on time.

use base::hash::Fnv;
use base::ids::{Module, RobotId, TeamColor};
use base::msg::shell::Operator;
use base::msg::{Feedback, WorldFrame};
use base::schema::to_bytes;
use base::time::Timestamp;
use base::{Angle, Record, Vec2};
use config::Change;
use jobs::Jobs;
use proto::{referee, vision};
use record::reader::Message;
use record::recorder::Producer;

use crate::modules::Modules;
#[cfg(feature = "hot-reload")]
use crate::pipeline::Reloaded;
use crate::pipeline::{
    Perception, PerceptionMemory, Team, TeamInput, TeamMemory, TeamOutput, World, perception_packet,
    perception_record, perception_step, team_record, team_step,
};
#[cfg(feature = "hot-reload")]
use crate::reload::Code;
use crate::session;
use crate::shell_cfg::Cfg;
use crate::streams::Source;
use guard::Panic;

/// When a step happened on the clock of the run. Only the recording shows it.
#[derive(Clone, Copy)]
pub(crate) struct Moments {
    pub(crate) start: Timestamp,
    pub(crate) end: Timestamp,
    /// `None` when the link did not get the commands.
    pub(crate) commands_sent: Option<Timestamp>,
}

impl Moments {
    /// Everything takes no time.
    fn at(now: Timestamp) -> Self {
        Self { start: now, end: now, commands_sent: Some(now) }
    }
}

pub struct Headless {
    pub perception: Perception,
    /// The newest one.
    pub world: World,
    /// By [`TeamColor::index`]; made at the first tick of the team.
    teams: [Option<(Team, TeamOutput)>; 2],
    modules: Modules,
    jobs: Jobs,
    cfg: Cfg,
    config_version: u64,
    rec: Option<Producer>,
    hash: OutputHash,
}

impl Headless {
    /// `rec` is a producer with [`HEADLESS_ROOM`](crate::streams::HEADLESS_ROOM) of a session that
    /// has `cfg` as `config_version`, as [`session::begin`] writes it.
    pub fn new(cfg: &Cfg, config_version: u64, jobs: Jobs, rec: Option<Producer>, modules: Modules) -> Self {
        Self {
            perception: Perception::new(rec.as_ref(), modules),
            world: World::default(),
            teams: [None, None],
            modules,
            jobs,
            cfg: *cfg,
            config_version,
            rec,
            hash: OutputHash::default(),
        }
    }

    /// Ready to write what the next call has to record.
    pub(crate) fn rec(&mut self) -> Option<&mut Producer> {
        if let Some(rec) = &self.rec {
            rec.wait_for_room();
        }
        self.rec.as_mut()
    }

    /// Takes in a packet. Times must not go back, here and in the other calls.
    pub fn feed(&mut self, source: Source, arrival: Timestamp, bytes: &[u8]) {
        self.rec();
        perception_packet(&mut self.perception, source, arrival, bytes, self.rec.as_mut());
    }

    /// Makes a world of the packets since the last call. After a panic the world is the old one.
    pub fn perceive(&mut self, now: Timestamp) -> Result<&World, Panic> {
        self.perceive_at(now, &Moments::at(now))
    }

    pub(crate) fn perceive_at(&mut self, now: Timestamp, moments: &Moments) -> Result<&World, Panic> {
        let start = moments.start;
        let (cfg, version) = (&self.cfg, self.config_version);
        let result = perception_step(&mut self.perception, start, now, cfg, version, &mut self.world);
        self.rec();
        perception_record(&mut self.perception, moments.end, self.rec.as_mut());
        result?;
        self.world.published = Some(now);
        self.hash.world.add(&self.world.frame);
        Ok(&self.world)
    }

    /// One tick of a team on the newest world. What a simulator has to be sent is
    /// `arbitrated.commands`.
    pub fn tick_team(
        &mut self,
        team: TeamColor,
        now: Timestamp,
        operator: &Operator,
        feedback: &Feedback,
    ) -> &TeamOutput {
        let world = self.world;
        self.tick_team_at(team, now, &Moments::at(now), world.seen(), operator, feedback)
    }

    /// [`tick_team`](Self::tick_team) on a world of the caller's choice.
    pub(crate) fn tick_team_at(
        &mut self,
        color: TeamColor,
        now: Timestamp,
        moments: &Moments,
        world: Option<&World>,
        operator: &Operator,
        feedback: &Feedback,
    ) -> &TeamOutput {
        self.rec();
        let input = TeamInput {
            start: moments.start,
            now,
            world,
            operator,
            feedback,
            cfg: &self.cfg,
            config_version: self.config_version,
        };
        let (team, out) = self.teams[color.index()].get_or_insert_with(|| {
            (Team::new(color, self.rec.as_ref(), self.modules), TeamOutput::default())
        });
        team_step(team, &input, &mut self.jobs, out);
        team_record(team, &input, out, moments.end, moments.commands_sent, self.rec.as_mut());
        let hash = &mut self.hash.teams[color.index()];
        if let Some(commands) = &out.commands {
            hash.add(commands);
        }
        hash.add(&out.arbitrated);
        out
    }

    /// Goes on after a snapshot of perception that was taken after the step `key` at `time`, when `frame`
    /// was the newest world. See [`Perception::restore`]. This and what is restored for the teams is the
    /// first that a new recording gets, so that it can be replayed too.
    pub(crate) fn restore_perception<'r>(
        &mut self,
        (key, time): (u64, Timestamp),
        memory: &PerceptionMemory,
        frame: &WorldFrame,
        states: [impl Iterator<Item = Message<'r>>; 2],
    ) -> [bool; 2] {
        let restored = self.perception.restore(memory, states);
        self.world = World {
            frame: *frame,
            packet_arrival: memory.packet_arrival,
            frame_arrival: memory.frame_arrival,
            published: None,
        };
        self.rec();
        if let Some(rec) = &mut self.rec {
            if self.world.seen().is_some() {
                rec.message(Module::Vision as u8, None, frame.id, time, frame);
            }
            self.perception.snapshot(key, time, rec);
        }
        restored
    }

    /// The same for a team; see [`Team::restore`].
    pub(crate) fn restore_team<'r>(
        &mut self,
        color: TeamColor,
        (key, time): (u64, Timestamp),
        memory: &TeamMemory,
        states: impl Iterator<Item = Message<'r>>,
    ) -> bool {
        self.rec();
        let mut team = Team::new(color, self.rec.as_ref(), self.modules);
        let restored = team.restore(memory, states);
        if let Some(rec) = &mut self.rec {
            team.snapshot(key, time, rec);
        }
        self.teams[color.index()] = Some((team, TeamOutput::default()));
        restored
    }

    /// The team, to resume it at a recorded tick.
    pub(crate) fn team(&mut self, color: TeamColor) -> &mut Team {
        let new = || (Team::new(color, self.rec.as_ref(), self.modules), TeamOutput::default());
        &mut self.teams[color.index()].get_or_insert_with(new).0
    }

    /// Lets the AI of both teams go on with `code` from their next tick on. Returns by
    /// [`TeamColor::index`] what became of their states; see [`Team::play_with`].
    #[cfg(feature = "hot-reload")]
    pub fn play_with(&mut self, code: Code) -> [Option<Reloaded>; 2] {
        self.modules = Modules::Loaded(code);
        self.teams.each_mut().map(|team| team.as_mut()?.0.play_with(code))
    }

    pub fn cfg(&self) -> &Cfg {
        &self.cfg
    }

    pub fn config_version(&self) -> u64 {
        self.config_version
    }

    /// Changes the configuration from the next step on and records it as the next version.
    /// `changes` is for people who read the recording and may be empty.
    pub fn set_config(&mut self, cfg: &Cfg, now: Timestamp, changes: &[Change]) {
        let version = self.config_version + 1;
        self.use_config(cfg, version);
        if let Some(rec) = self.rec() {
            session::record_config(rec, version, now, cfg, changes);
        }
    }

    /// The same without recording it.
    pub(crate) fn use_config(&mut self, cfg: &Cfg, version: u64) {
        self.cfg = *cfg;
        self.config_version = version;
    }

    /// Over every world, commands and arbitrated commands so far. Two runs with the same outputs
    /// have the same hash, in whichever order the calls for perception and the teams were made.
    pub fn hash(&self) -> u64 {
        self.hash.finish()
    }
}

/// One hash for each stream of outputs.
#[derive(Default)]
struct OutputHash {
    world: StreamHash,
    teams: [StreamHash; 2],
}

#[derive(Default)]
struct StreamHash(Fnv);

impl StreamHash {
    fn add<T: Record>(&mut self, value: &T) {
        self.0.write(&to_bytes(value));
    }
}

impl OutputHash {
    fn finish(&self) -> u64 {
        let mut all = Fnv::new();
        for stream in [&self.world, &self.teams[0], &self.teams[1]] {
            all.write(&stream.0.finish().to_le_bytes());
        }
        all.finish()
    }
}

/// What the game controller would send, for a run without one. Fill in what else the scenario
/// needs, such as `designated_position`, and send its
/// [`encode_to_vec`](proto::Message::encode_to_vec).
///
/// `counter` and `command_time` change with every new command, `sent` with every packet. Yellow
/// has its goal on the +x side and robot 0 as the keeper of both teams.
pub fn referee_packet(
    command: referee::Command,
    stage: referee::Stage,
    counter: u32,
    command_time: Timestamp,
    sent: Timestamp,
) -> referee::Referee {
    let micros = |time: Timestamp| (time.as_nanos() / 1000).max(0) as u64;
    let team = referee::TeamInfo { max_allowed_bots: Some(11), ..Default::default() };
    referee::Referee {
        packet_timestamp: micros(sent),
        stage: stage as i32,
        command: command as i32,
        command_counter: counter,
        command_timestamp: micros(command_time),
        yellow: team.clone(),
        blue: team,
        blue_team_on_positive_half: Some(false),
        ..Default::default()
    }
}

/// What a camera would send, for tests. Captured and sent at `time`.
pub fn vision_packet(
    camera: u32,
    number: u32,
    time: Timestamp,
    balls: &[Vec2],
    robots: &[(TeamColor, RobotId, Vec2, Angle)],
) -> vision::WrapperPacket {
    let of_team = |team| {
        let robots = robots.iter().filter(move |robot| robot.0 == team);
        let robot = |&(_, id, at, angle): &(TeamColor, RobotId, Vec2, Angle)| vision::DetectionRobot {
            confidence: 1.0,
            robot_id: Some(id.get().into()),
            x: at.x,
            y: at.y,
            orientation: Some(angle.rad()),
            ..Default::default()
        };
        robots.map(robot).collect()
    };
    let ball = |at: &Vec2| vision::DetectionBall { confidence: 1.0, x: at.x, y: at.y, ..Default::default() };
    vision::WrapperPacket {
        detection: Some(vision::DetectionFrame {
            frame_number: number,
            t_capture: time.as_secs_f64(),
            t_sent: time.as_secs_f64(),
            camera_id: camera,
            balls: balls.iter().map(ball).collect(),
            robots_yellow: of_team(TeamColor::Yellow),
            robots_blue: of_team(TeamColor::Blue),
            ..Default::default()
        }),
        ..Default::default()
    }
}
