//! Runs vision over a league game log and reports what it made of it.
//!
//! ```sh
//! cargo run --release -p vision --example gamelog -- match.log.gz [a|b] [seconds]
//! ```
//!
//! There is no ground truth in a log. The report has what can be judged without one (how
//! often the ball is lost, jumps, flights, speeds no ball has) and, where the log holds the
//! packets of a league tracker, how far vision is from it. The tracker is another filter over
//! the same detections, so a difference is a question, not an error.

// A tool, not the module: it reads files and the clock.
#![allow(clippy::disallowed_methods, clippy::disallowed_types, clippy::disallowed_macros)]

use std::collections::BTreeMap;
use std::io::Write;
use std::path::Path;
use std::time::Instant;

use base::field::Division;
use base::msg::{BallState, RobotState, WorldFrame};
use base::{Duration, RobotId, TeamColor, Timestamp, Vec2, Vec3};
use io::gamelog::{self, MessageType};
use proto::Message as _;
use proto::tracker::TrackerWrapperPacket;
use vision::{Config, Input, State};

/// A ball or robot further than this from where its own velocity put it has jumped, mm.
const JUMP: f32 = 150.0;
/// The ball counts as seen when its newest detection is no older than this.
const SEEN: Duration = Duration::from_millis(100);
/// No kicker in the league reaches this, mm/s.
const TOO_FAST: f32 = 8000.0;
/// No chip in the league reaches this, mm.
const TOO_HIGH: f32 = 3000.0;
/// A robot that is there for less than this has flickered.
const FLICKER: f64 = 0.3;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(path) = args.first() else {
        fail("usage: gamelog <file.log[.gz]> [a|b] [seconds]");
    };
    let division = match args.get(1).map(String::as_str) {
        Some("a" | "A") => Division::A,
        _ => Division::B,
    };
    let limit = args.get(2).and_then(|text| text.parse::<f64>().ok());
    let report = match run(Path::new(path), division, limit) {
        Ok(report) => report,
        Err(error) => fail(&format!("{path}: {error}")),
    };
    let mut out = std::io::stdout().lock();
    if out.write_all(report.as_bytes()).is_err() {
        std::process::exit(1);
    }
}

fn fail(message: &str) -> ! {
    // The only output channel a tool has.
    let _ = writeln!(std::io::stderr(), "{message}");
    std::process::exit(2)
}

/// What vision published for one thing, to compare with the tracker later.
#[derive(Clone, Copy)]
struct Pair {
    /// When ours is from, seconds on the recorder's clock.
    our_time: f64,
    ours: Vec2,
    our_velocity: Vec2,
    /// When the tracker says its state is from, seconds on its own clock.
    their_time: f64,
    theirs: Vec2,
    their_velocity: Option<Vec2>,
}

#[derive(Default)]
struct Camera {
    frames: u64,
    /// Packets that repeat the one before: recorders that listen on two interfaces log
    /// every packet twice.
    repeated: u64,
    first: Option<f64>,
    last: f64,
    numbers_lost: u64,
    number: Option<u32>,
    robots: u64,
    balls: u64,
}

#[derive(Default)]
struct Stats {
    packets: BTreeMap<&'static str, u64>,
    bad_packets: u64,
    cameras: BTreeMap<u32, Camera>,
    geometry: u64,
    start: Option<Timestamp>,
    end: Timestamp,

    tick_ns: Vec<u64>,

    // The ball.
    ticks: u64,
    no_ball: u64,
    ball_seen: u64,
    ball_lost: u64,
    losses: u64,
    longest_loss: f64,
    lost_since: Option<Timestamp>,
    ball_jumps: Vec<(f64, f32)>,
    flying: u64,
    flights: Vec<(f64, f64, f32)>,
    flight: Option<(Timestamp, f32)>,
    sliding: u64,
    slides: u64,
    was_sliding: bool,
    too_fast: u64,
    fastest: f32,
    last_ball: Option<(Timestamp, BallState)>,

    // Robots.
    robot_counts: [BTreeMap<usize, u64>; 2],
    appeared: [[Option<Timestamp>; 16]; 2],
    appearances: u64,
    flickers: Vec<(f64, TeamColor, usize, f64)>,
    robot_jumps: Vec<(f64, TeamColor, usize, f32)>,
    last_robots: [[Option<(Timestamp, RobotState)>; 16]; 2],

    // Against the tracker.
    tracker_frames: u64,
    tracker_source: Option<String>,
    /// The least of receive time minus the tracker's own time.
    tracker_offset: f64,
    their_kicks: u64,
    their_kick: Option<f64>,
    ball_pairs: Vec<Pair>,
    robot_pairs: Vec<Pair>,
    angle_errors: Vec<f32>,
    ball_only_ours: u64,
    ball_only_theirs: u64,
    robots_only_ours: u64,
    robots_only_theirs: u64,
    robots_both: u64,
    fly_both: u64,
    fly_only_ours: u64,
    fly_only_theirs: u64,
}

fn run(path: &Path, division: Division, limit: Option<f64>) -> Result<String, gamelog::Error> {
    let mut log = gamelog::open(path)?;
    let mut state = Box::<State>::default();
    let cfg = Config::default();
    let mut world = WorldFrame::default();
    let mut stats = Stats { tracker_offset: f64::INFINITY, ..Stats::default() };

    while let Some(message) = log.next()? {
        let start = *stats.start.get_or_insert(message.time);
        stats.end = message.time;
        if limit.is_some_and(|limit| (message.time - start).as_secs_f64() > limit) {
            break;
        }
        match message.kind {
            MessageType::Vision => {
                *stats.packets.entry("vision").or_default() += 1;
                let Ok(packet) = proto::vision::decode(message.bytes) else {
                    stats.bad_packets += 1;
                    continue;
                };
                if let Some(wire) = &packet.geometry {
                    match io::convert::geometry(wire, division) {
                        Ok(geometry) => {
                            stats.geometry += 1;
                            let input = Input { geometry: Some(&geometry), detection: None };
                            vision::tick(&mut state, &input, &cfg, &mut world);
                        }
                        Err(_) => stats.bad_packets += 1,
                    }
                }
                if let Some(wire) = &packet.detection {
                    let Ok(frame) = io::convert::camera_frame(wire, message.time) else {
                        stats.bad_packets += 1;
                        continue;
                    };
                    stats.camera(&frame);
                    let input = Input { detection: Some(&frame), geometry: None };
                    let before = Instant::now();
                    vision::tick(&mut state, &input, &cfg, &mut world);
                    stats.tick_ns.push(before.elapsed().as_nanos() as u64);
                    stats.world(&world, start);
                }
            }
            MessageType::Tracker => {
                *stats.packets.entry("tracker").or_default() += 1;
                match TrackerWrapperPacket::decode(message.bytes) {
                    Ok(packet) => stats.tracker(&packet, message.time, &world),
                    Err(_) => stats.bad_packets += 1,
                }
            }
            MessageType::Referee => *stats.packets.entry("referee").or_default() += 1,
            MessageType::Vision2010 => *stats.packets.entry("vision 2010").or_default() += 1,
            MessageType::Other(_) => *stats.packets.entry("other").or_default() += 1,
        }
    }
    Ok(stats.report(&world))
}

fn seconds(from: Timestamp, to: Timestamp) -> f64 {
    (to - from).as_secs_f64()
}

fn index(team: TeamColor) -> usize {
    match team {
        TeamColor::Yellow => 0,
        TeamColor::Blue => 1,
    }
}

impl Stats {
    fn camera(&mut self, frame: &base::msg::raw::CameraFrame) {
        let camera = self.cameras.entry(frame.camera).or_default();
        let captured = frame.captured.as_nanos() as f64 * 1e-9;
        if camera.number == Some(frame.number) {
            camera.repeated += 1;
            return;
        }
        camera.frames += 1;
        camera.first.get_or_insert(captured);
        camera.last = captured;
        if let Some(number) = camera.number {
            let step = frame.number.wrapping_sub(number);
            if (2..1000).contains(&step) {
                camera.numbers_lost += u64::from(step - 1);
            }
        }
        camera.number = Some(frame.number);
        camera.robots += frame.robots.iter().map(|team| team.len() as u64).sum::<u64>();
        camera.balls += frame.balls.len() as u64;
    }

    /// Takes in the world published after one camera frame.
    fn world(&mut self, world: &WorldFrame, start: Timestamp) {
        let at = seconds(start, world.time);
        self.ticks += 1;
        self.ball(world, start, at);

        for team in TeamColor::BOTH {
            let robots = world.team(team);
            let count = robots.iter().count();
            *self.robot_counts[index(team)].entry(count).or_default() += 1;
            for id in 0..16 {
                let robot = robots.get(RobotId::from_index(id)).copied();
                let appeared = &mut self.appeared[index(team)][id];
                match (robot, *appeared) {
                    (Some(_), None) => {
                        *appeared = Some(world.time);
                        self.appearances += 1;
                    }
                    (None, Some(since)) => {
                        let stayed = seconds(since, world.time);
                        if stayed < FLICKER {
                            self.flickers.push((seconds(start, since), team, id, stayed));
                        }
                        *appeared = None;
                    }
                    _ => {}
                }
                let last = &mut self.last_robots[index(team)][id];
                if let (Some(robot), Some((time, before))) = (robot, *last) {
                    let dt = (world.time - time).as_secs_f32();
                    let off = robot.position.distance(before.position + before.velocity * dt);
                    if dt > 0.0 && dt < 0.1 && off > JUMP {
                        self.robot_jumps.push((at, team, id, off));
                    }
                }
                *last = robot.map(|robot| (world.time, robot));
            }
        }
    }

    fn ball(&mut self, world: &WorldFrame, start: Timestamp, at: f64) {
        let Some(ball) = world.ball else {
            self.no_ball += 1;
            return;
        };
        let seen = world.time - ball.last_seen <= SEEN;
        if seen {
            self.ball_seen += 1;
            if let Some(since) = self.lost_since.take() {
                self.longest_loss = self.longest_loss.max(seconds(since, world.time));
            }
        } else {
            self.ball_lost += 1;
            if self.lost_since.is_none() {
                self.lost_since = Some(world.time);
                self.losses += 1;
            }
        }

        if let Some((time, before)) = self.last_ball
            && seen
        {
            let dt = (world.time - time).as_secs_f32();
            let expected = before.position + before.velocity * dt;
            let off = ball.position.truncate().distance(expected.truncate());
            if dt > 0.0 && dt < 0.1 && off > JUMP {
                self.ball_jumps.push((at, off));
            }
        }
        self.last_ball = seen.then_some((world.time, ball));

        let speed = ball.velocity.truncate().length();
        self.fastest = self.fastest.max(speed);
        self.too_fast += u64::from(speed > TOO_FAST);

        if ball.position.z > 0.0 {
            self.flying += 1;
            let flight = self.flight.get_or_insert((world.time, 0.0));
            flight.1 = flight.1.max(ball.position.z);
        } else if let Some((since, height)) = self.flight.take() {
            self.flights.push((seconds(start, since), seconds(since, world.time), height));
        }
        // Only a fit to a kick says that a ball slides: its surface is slower than it is.
        let sliding = ball.position.z == 0.0
            && speed > 500.0
            && (ball.spin * world.ball_model.radius).distance(ball.velocity.truncate()) > 300.0;
        self.sliding += u64::from(sliding);
        self.slides += u64::from(sliding && !self.was_sliding);
        self.was_sliding = sliding;
    }

    fn tracker(&mut self, packet: &TrackerWrapperPacket, received: Timestamp, world: &WorldFrame) {
        // Logs can hold the trackers of several teams. The first one seen is the reference.
        let source = self.tracker_source.get_or_insert_with(|| packet.uuid.clone());
        let Some(frame) = packet.tracked_frame.as_ref().filter(|_| *source == packet.uuid) else {
            return;
        };
        if !frame.timestamp.is_finite() || self.ticks == 0 {
            return;
        }
        self.tracker_frames += 1;
        let received = received.as_nanos() as f64 * 1e-9;
        self.tracker_offset = self.tracker_offset.min(received - frame.timestamp);
        let our_time = world.time.as_nanos() as f64 * 1e-9;

        if let Some(kick) = &frame.kicked_ball
            && self.their_kick != Some(kick.start_timestamp)
        {
            self.their_kick = Some(kick.start_timestamp);
            self.their_kicks += 1;
        }

        let theirs = frame.balls.first().filter(|ball| ball.visibility.is_none_or(|v| v > 0.5));
        let ours = world.ball.filter(|ball| world.time - ball.last_seen <= SEEN);
        match (ours, theirs) {
            (Some(ours), Some(theirs)) => {
                let position = Vec3::new(theirs.pos.x, theirs.pos.y, theirs.pos.z) * 1000.0;
                if position.is_finite() {
                    self.ball_pairs.push(Pair {
                        our_time,
                        ours: ours.position.truncate(),
                        our_velocity: ours.velocity.truncate(),
                        their_time: frame.timestamp,
                        theirs: position.truncate(),
                        their_velocity: theirs.vel.map(|v| Vec2::new(v.x, v.y) * 1000.0),
                    });
                    match (ours.position.z > 0.0, position.z > 30.0) {
                        (true, true) => self.fly_both += 1,
                        (true, false) => self.fly_only_ours += 1,
                        (false, true) => self.fly_only_theirs += 1,
                        (false, false) => {}
                    }
                }
            }
            (Some(_), None) => self.ball_only_ours += 1,
            (None, Some(_)) => self.ball_only_theirs += 1,
            (None, None) => {}
        }

        let mut matched = [[false; 16]; 2];
        for robot in frame.robots.iter().filter(|robot| robot.visibility.is_none_or(|v| v > 0.5)) {
            let team = match robot.robot_id.team {
                Some(1) => TeamColor::Yellow,
                Some(2) => TeamColor::Blue,
                _ => continue,
            };
            let Some(id) = robot.robot_id.id.map(|id| id as usize).filter(|id| *id < 16) else {
                continue;
            };
            let theirs = Vec2::new(robot.pos.x, robot.pos.y) * 1000.0;
            let Some(ours) = world.team(team).get(RobotId::from_index(id)) else {
                self.robots_only_theirs += 1;
                continue;
            };
            matched[index(team)][id] = true;
            self.robots_both += 1;
            self.robot_pairs.push(Pair {
                our_time,
                ours: ours.position,
                our_velocity: ours.velocity,
                their_time: frame.timestamp,
                theirs,
                their_velocity: robot.vel.map(|v| Vec2::new(v.x, v.y) * 1000.0),
            });
            let turn = (ours.angle.rad() - robot.orientation).rem_euclid(std::f32::consts::TAU);
            self.angle_errors.push(turn.min(std::f32::consts::TAU - turn).to_degrees());
        }
        for team in TeamColor::BOTH {
            for (id, _) in world.team(team).iter() {
                self.robots_only_ours += u64::from(!matched[index(team)][id.index()]);
            }
        }
    }

    fn report(mut self, world: &WorldFrame) -> String {
        use std::fmt::Write as _;
        let mut out = String::new();
        let mut line = |text: String| {
            let _ = writeln!(out, "{text}");
        };
        let (Some(start), end) = (self.start, self.end) else {
            return "the log is empty\n".into();
        };
        let length = seconds(start, end);
        line(format!("log: {length:.1} s, packets {:?}, rejected {}", self.packets, self.bad_packets));
        line(format!(
            "field: {:.0} x {:.0} mm, {} geometry packets",
            2.0 * world.field.half_length(),
            2.0 * world.field.half_width(),
            self.geometry
        ));
        for (id, camera) in &self.cameras {
            let span = camera.last - camera.first.unwrap_or(camera.last);
            let frames = camera.frames.max(1) as f64;
            line(format!(
                "camera {id}: {} frames and {} repeats, {:.1} Hz, {} frame numbers skipped, {:.1} robots and {:.2} balls a frame",
                camera.frames,
                camera.repeated,
                if span > 0.0 { (frames - 1.0) / span } else { 0.0 },
                camera.numbers_lost,
                camera.robots as f64 / frames,
                camera.balls as f64 / frames,
            ));
        }

        self.tick_ns.sort_unstable();
        let ns = |share: f64| {
            let at = ((self.tick_ns.len() as f64 - 1.0) * share).max(0.0) as usize;
            self.tick_ns.get(at).copied().unwrap_or(0) as f64 * 1e-3
        };
        let mean = self.tick_ns.iter().sum::<u64>() as f64 / self.tick_ns.len().max(1) as f64 * 1e-3;
        line(format!(
            "tick: {} ticks, mean {mean:.1} us, median {:.1}, 99% {:.1}, 99.9% {:.1}, worst {:.1}",
            self.ticks,
            ns(0.5),
            ns(0.99),
            ns(0.999),
            ns(1.0)
        ));

        let ticks = self.ticks.max(1) as f64;
        let share = |count: u64| 100.0 * count as f64 / ticks;
        line(String::new());
        line(format!(
            "ball: seen {:.1} % of ticks, lost {:.1} %, never found {:.1} %; lost {} times, longest {:.1} s",
            share(self.ball_seen),
            share(self.ball_lost),
            share(self.no_ball),
            self.losses,
            self.longest_loss
        ));
        line(format!(
            "ball: fastest {:.0} mm/s, faster than {TOO_FAST:.0} mm/s in {} ticks",
            self.fastest, self.too_fast
        ));
        line(format!(
            "ball: {} jumps of more than {JUMP:.0} mm from where it was going",
            self.ball_jumps.len()
        ));
        self.ball_jumps.sort_by(|a, b| b.1.total_cmp(&a.1));
        for (at, off) in self.ball_jumps.iter().take(15) {
            line(format!("    at {at:8.2} s: {off:.0} mm"));
        }
        let high = self.flights.iter().filter(|flight| flight.2 > TOO_HIGH).count();
        let short = self.flights.iter().filter(|flight| flight.1 < 0.1).count();
        line(format!(
            "ball: in the air {:.2} % of ticks, {} flights ({} above {TOO_HIGH:.0} mm, {} shorter than 0.1 s); sliding after a flat kick {:.2} % of ticks, {} times",
            share(self.flying),
            self.flights.len(),
            high,
            short,
            share(self.sliding),
            self.slides
        ));
        self.flights.sort_by(|a, b| b.2.total_cmp(&a.2));
        for (at, lasted, height) in self.flights.iter().take(15) {
            line(format!("    at {at:8.2} s: {lasted:.2} s, up to {height:.0} mm"));
        }

        line(String::new());
        for team in TeamColor::BOTH {
            let counts = &self.robot_counts[index(team)];
            let most = counts.iter().max_by_key(|(_, ticks)| **ticks).map_or(0, |(count, _)| *count);
            line(format!("{team}: mostly {most} robots; ticks by robot count {counts:?}"));
        }
        line(format!(
            "robots: {} appearances, {} of them gone again within {FLICKER} s, {} jumps of more than {JUMP:.0} mm",
            self.appearances,
            self.flickers.len(),
            self.robot_jumps.len()
        ));
        for (at, team, id, stayed) in self.flickers.iter().take(15) {
            line(format!("    at {at:8.2} s: {team} {id} for {stayed:.3} s"));
        }
        self.robot_jumps.sort_by(|a, b| b.3.total_cmp(&a.3));
        for (at, team, id, off) in self.robot_jumps.iter().take(15) {
            line(format!("    at {at:8.2} s: {team} {id} jumped {off:.0} mm"));
        }

        line(String::new());
        if self.tracker_frames == 0 {
            line("tracker: the log has no tracker packets to compare with".into());
            return out;
        }
        line(format!(
            "tracker: {} frames of source {}, {} kicks reported",
            self.tracker_frames,
            self.tracker_source.as_deref().unwrap_or("?"),
            self.their_kicks
        ));
        // The tracker's clock is not ours, and its state is from some time before it was
        // sent. The shift that makes moving robots agree best is taken to be that time.
        let moving: Vec<Pair> =
            self.robot_pairs.iter().copied().filter(|pair| pair.our_velocity.length() > 500.0).collect();
        let offset = self.tracker_offset;
        let errors = |pairs: &[Pair], shift: f64| -> Vec<f32> {
            pairs
                .iter()
                .map(|pair| {
                    let dt = (pair.their_time + offset + shift - pair.our_time) as f32;
                    (pair.ours + pair.our_velocity * dt).distance(pair.theirs)
                })
                .collect()
        };
        let median = |mut values: Vec<f32>, share: f32| {
            values.sort_by(f32::total_cmp);
            let at = ((values.len() as f32 - 1.0) * share).max(0.0) as usize;
            values.get(at).copied().unwrap_or(f32::NAN)
        };
        let shift = (-150..=50)
            .map(|ms| f64::from(ms) * 1e-3)
            .min_by(|a, b| median(errors(&moving, *a), 0.5).total_cmp(&median(errors(&moving, *b), 0.5)))
            .unwrap_or(0.0);
        line(format!(
            "tracker: its state is taken to be {:.0} ms older than its arrival (best fit over {} samples of moving robots)",
            -shift * 1e3,
            moving.len()
        ));
        let spread = |name: &str, values: Vec<f32>, unit: &str| {
            format!(
                "{name}: median {:.1} {unit}, 90% {:.1}, 99% {:.1}, worst {:.1} over {} samples",
                median(values.clone(), 0.5),
                median(values.clone(), 0.9),
                median(values.clone(), 0.99),
                median(values.clone(), 1.0),
                values.len()
            )
        };
        let velocity_errors = |pairs: &[Pair]| -> Vec<f32> {
            pairs
                .iter()
                .filter_map(|pair| pair.their_velocity.map(|theirs| pair.our_velocity.distance(theirs)))
                .collect()
        };
        line(spread("robot position against the tracker", errors(&self.robot_pairs, shift), "mm"));
        line(spread("robot velocity", velocity_errors(&self.robot_pairs), "mm/s"));
        line(spread("robot heading", self.angle_errors.clone(), "deg"));
        line(format!(
            "robots: in both {}, only in ours {}, only in the tracker {}",
            self.robots_both, self.robots_only_ours, self.robots_only_theirs
        ));
        let ball_errors = errors(&self.ball_pairs, shift);
        let elsewhere = ball_errors.iter().filter(|error| **error > 300.0).count();
        line(spread("ball position against the tracker", ball_errors, "mm"));
        line(spread("ball velocity", velocity_errors(&self.ball_pairs), "mm/s"));
        line(format!(
            "ball: more than 300 mm from the tracker's in {elsewhere} of {} samples; seen only by us {}, only by the tracker {}",
            self.ball_pairs.len(),
            self.ball_only_ours,
            self.ball_only_theirs
        ));
        line(format!(
            "ball in the air: both {}, only ours {}, only the tracker's {}",
            self.fly_both, self.fly_only_ours, self.fly_only_theirs
        ));
        out
    }
}
