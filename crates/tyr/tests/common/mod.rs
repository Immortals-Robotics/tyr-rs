//! A game in virtual time that touches everything the pipeline does.

// Not every test binary uses all of it.
#![allow(dead_code, unreachable_pub, clippy::unwrap_used)]

use std::fs;
use std::path::{Path, PathBuf};

use base::ids::{RobotId, TeamColor};
use base::msg::shell::{Operator, Stop, StopLatch, StopReason};
use base::msg::{Facing, Feedback, Manual, ManualOrder, RobotFeedback};
use base::time::{Duration, Timestamp};
use base::{Angle, Vec2};
use jobs::Jobs;
use proto::Message as _;
use proto::referee::{Command, Stage};
use record::item::decode;
use record::reader::{Body, Reader};
use record::recorder::{Recorder, Stats};
use record::store::SegmentSize;
use tyr::headless::{Headless, referee_packet, vision_packet};
use tyr::modules::Modules;
use tyr::modules::standin::{PANIC_CAMERA, PANIC_COUNTER};
use tyr::session;
use tyr::shell_cfg::Cfg;
use tyr::streams::{HEADLESS_ROOM, Source};

pub const START: Timestamp = Timestamp::from_nanos(1_735_689_600_000_000_000);
pub const YELLOW: TeamColor = TeamColor::Yellow;
pub const BLUE: TeamColor = TeamColor::Blue;

/// Small enough that a few seconds take several segments.
pub const SIZE: SegmentSize = SegmentSize { bytes: 2 << 20, rows: 1024 };

/// A directory of its own, gone when the test ends.
pub struct Dir(pub PathBuf);

impl Dir {
    pub fn new(name: &str) -> Self {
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

pub fn at(ms: i64) -> Timestamp {
    START + Duration::from_millis(ms)
}

pub fn id(index: usize) -> RobotId {
    RobotId::from_index(index)
}

/// A driver that records to a new session in `root`.
pub fn recording(root: &Path, jobs: Jobs, modules: Modules) -> (Headless, Recorder, PathBuf) {
    let cfg = Cfg::default();
    let started = session::begin(root, &cfg, 1, START, START, [HEADLESS_ROOM], SIZE).unwrap();
    let [rec] = started.producers;
    (Headless::new(&cfg, 1, jobs, Some(rec), modules), started.recorder, started.dir)
}

/// Records the whole scenario and returns where it is, the hash of its outputs and the counters.
pub fn record_scenario(root: &Path) -> (PathBuf, u64, Stats) {
    record_scenario_of(root, Modules::StandIn)
}

pub fn record_scenario_of(root: &Path, modules: Modules) -> (PathBuf, u64, Stats) {
    let (mut headless, recorder, dir) = recording(root, Jobs::inline(), modules);
    play(&mut headless, modules);
    let (stats, result) = recorder.stop();
    result.unwrap();
    assert_eq!((stats.records_dropped, stats.records_too_large, stats.debug_dropped), (0, 0, 0));
    (dir, headless.hash(), stats)
}

/// Milliseconds the scenario takes. Everything in it has a period of 5 ms or a multiple.
pub const LENGTH: i64 = 6500;
/// Steps of perception and ticks of each team in it.
pub const STEPS: u64 = LENGTH as u64 / 5;
pub const TICKS: u64 = LENGTH as u64 / 10;

pub fn detections(ms: i64) -> Vec<(TeamColor, RobotId, Vec2, Angle)> {
    let t = ms as f32 / 1000.0;
    let robot = |team: TeamColor, i: usize| {
        let (side, i_f) = (if team == YELLOW { 1.0 } else { -1.0 }, i as f32);
        let position = Vec2::new(side * (500.0 + 700.0 * i_f + 300.0 * t), 400.0 * i_f - 150.0 * t);
        (team, id(i), position, Angle::from_rad(t + i_f))
    };
    (0..6).flat_map(|i| [robot(YELLOW, i), robot(BLUE, i)]).collect()
}

/// Two cameras, a referee with a script, two teams that are each switched off for a while, a person who
/// takes a robot, presses the stop and arms it again, two changes of the configuration, packets that make no sense, and one
/// panic each in vision, in the referee and in an AI if they are stand-ins.
pub fn play(h: &mut Headless, modules: Modules) {
    let panics = modules == Modules::StandIn;
    guard::install_hook();
    let mut feedback = TeamColor::BOTH.map(|team| Feedback { team, ..Feedback::default() });
    for ms in (0..LENGTH).step_by(5) {
        let now = at(ms);
        if ms == 3200 || ms == 6000 {
            let mut cfg = *h.cfg();
            // The person below was last heard 100 ms ago.
            cfg.shell.safety.manual_timeout = Duration::from_millis(if ms == 3200 { 60 } else { 150 });
            h.set_config(&cfg, now, &[]);
        }

        let camera = (ms / 5 % 2) as u32;
        let ball = Vec2::new(ms as f32 - 1500.0, 0.25 * ms as f32);
        let mut frame = vision_packet(camera, ms as u32 / 10, now, &[ball], &detections(ms));
        if ms == 5700 {
            frame.detection.as_mut().unwrap().camera_id = PANIC_CAMERA;
        }
        h.feed(Source::Vision, now, &frame.encode_to_vec());
        if ms % 25 == 0
            && let Some(packet) = referee_at(ms)
        {
            h.feed(Source::Referee, now, &packet);
        }
        if ms % 700 == 35 {
            h.feed(Source::Vision, now, &[0xff; 40]);
            h.feed(Source::Referee, now, b"");
        }
        let panicked = h.perceive(now).is_err();
        assert_eq!(panicked, panics && (ms == 5600 || ms == 5700));

        if ms % 10 == 0 {
            for team in TeamColor::BOTH {
                if ms % 50 == 0 {
                    let robot =
                        RobotFeedback { time: now, ball_contact: ms % 100 == 0, ..Default::default() };
                    feedback[team.index()].robots.insert(id(2), robot);
                }
                let operator = operator_at(team, ms);
                let out = h.tick_team(team, now, &operator, &feedback[team.index()]);
                assert_eq!(out.panic.is_some(), panics && team == YELLOW && ms == 6100);
            }
        }
    }
}

fn referee_at(ms: i64) -> Option<Vec<u8>> {
    let (counter, since, command) = match ms {
        0..500 => return None,
        500..1000 => (1, 500, Command::Stop),
        1000..2500 => (2, 1000, Command::NormalStart),
        2500..3000 => (3, 2500, Command::Halt),
        3000..4000 => (4, 3000, Command::ForceStart),
        // Long enough to count as lost.
        4000..5300 => return None,
        5600 => (PANIC_COUNTER, 5600, Command::Halt),
        _ => (5, 5300, Command::ForceStart),
    };
    let mut packet = referee_packet(command, Stage::NormalFirstHalf, counter, at(since), at(ms));
    packet.blue_team_on_positive_half = Some(ms >= 3500);
    Some(packet.encode_to_vec())
}

fn operator_at(team: TeamColor, ms: i64) -> Operator {
    let mut operator = Operator::playing(team);
    // Yellow has a robot that a person holds by then, and blue has none.
    let off = if team == YELLOW { 1500..1700 } else { 4500..4800 };
    operator.run = !off.contains(&ms);
    if (2000..2200).contains(&ms) {
        operator.latch = StopLatch { stop: Some(Stop { reason: StopReason::Operator, time: at(2000) }) };
    }
    if team == YELLOW && ms >= 1200 {
        let target = if ms == 6100 { Vec2::INFINITY } else { Vec2::new(-2000.0, 1000.0) };
        let facing = Facing::Point { point: Vec2::ZERO };
        operator.manual = Manual { team, time: at(ms - 100), ..Manual::default() };
        operator.manual.orders.insert(id(1), ManualOrder::GoTo { target, facing });
    }
    operator
}

/// Every line that a tick has logged.
pub fn logs(session: &Path) -> Vec<String> {
    let reader = Reader::open(session).unwrap();
    let mut lines = vec![];
    for number in 0..reader.records() {
        let Ok(entry) = reader.get(number) else { continue };
        let Body::Tick(tick) = entry.body else { continue };
        lines.extend(decode(tick.debug).filter_map(|item| match item.body {
            record::item::Body::Log { text, .. } => Some(text.to_owned()),
            _ => None,
        }));
    }
    lines
}
