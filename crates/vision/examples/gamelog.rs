//! Runs vision over a league game log and reports what it made of it.
//!
//! ```sh
//! cargo run --release -p vision --example gamelog -- match.log.gz [a|b] [trace=FROM-TO]... \
//!     [clip=NAME:FROM-TO]... [clips=DIR] [ref=TRACKER] [beat=off]
//! ```
//!
//! `trace=937.5-938.5` adds every tick between those seconds of the log to the report: the
//! published ball, the raw ball detections and the trackers' balls.
//!
//! `clip=chip:937.4-938.7` writes what the cameras sent between those seconds to
//! `DIR/chip.clip`, in the text format that `tests/common/clip.rs` reads: a piece of a real
//! match small enough to keep as a test. It holds the ball detections and the robots near
//! them, and with `ref=1` the ball of the log's second tracker to compare with.
//!
//! `beat=off` runs vision with the capture times as the cameras sent them
//! (`clock.regular_frames`), to see what putting them on the cameras' beat changes.
//!
//! There is no ground truth in a log. The report has what can be judged without one (how
//! often the ball is lost, jumps, flights, speeds no ball has) and, where the log holds the
//! packets of a league tracker, how far vision is from it. The tracker is another filter over
//! the same detections, so a difference is a question, not an error.

// A tool, not the module: it reads files and the clock.
#![allow(clippy::disallowed_methods, clippy::disallowed_types, clippy::disallowed_macros)]

use std::collections::{BTreeMap, VecDeque};
use std::io::Write;
use std::path::Path;
use std::time::Instant;

use base::field::Division;
use base::msg::raw::{CameraFrame, Geometry};
use base::msg::{BallState, RobotState, WorldFrame};
use base::{Duration, RobotId, TeamColor, Timestamp, Vec2, Vec3};
use io::gamelog::{self, MessageType};
use proto::Message as _;
use proto::tracker::TrackerWrapperPacket;
use vision::clock::Beat;
use vision::kick::Kind;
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
/// A clip begins with the capture times of this many frames of each camera from before it:
/// what vision needs to find the rate of the camera, which takes it a second or two.
const CLIP_LEAD: usize = 160;
/// A clip keeps the robots this close to a ball detection, mm.
const CLIP_ROBOTS: f32 = 1200.0;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(path) = args.first() else {
        fail(
            "usage: gamelog <file.log[.gz]> [a|b] [trace=FROM-TO]... [clip=NAME:FROM-TO]... [clips=DIR] [ref=N] [beat=off]",
        );
    };
    let division = match args.get(1).map(String::as_str) {
        Some("a" | "A") => Division::A,
        _ => Division::B,
    };
    let traces: Vec<(f64, f64)> = args
        .iter()
        .filter_map(|arg| arg.strip_prefix("trace=")?.split_once('-'))
        .filter_map(|(from, to)| Some((from.parse().ok()?, to.parse().ok()?)))
        .collect();
    let clips: Vec<Clip> = args
        .iter()
        .filter_map(|arg| arg.strip_prefix("clip=")?.split_once(':'))
        .filter_map(|(name, span)| {
            let (from, to) = span.split_once('-')?;
            Some(Clip {
                name: name.to_owned(),
                from: from.parse().ok()?,
                to: to.parse().ok()?,
                ..Clip::default()
            })
        })
        .collect();
    let clip_dir = args.iter().find_map(|arg| arg.strip_prefix("clips=")).unwrap_or(".");
    let clip_reference = args.iter().find_map(|arg| arg.strip_prefix("ref=")?.parse().ok());
    let regular_frames = !args.iter().any(|arg| arg == "beat=off");
    let stats = Stats { traces, clips, clip_reference, regular_frames, ..Stats::default() };
    let (report, clips) = match run(Path::new(path), division, stats) {
        Ok(done) => done,
        Err(error) => fail(&format!("{path}: {error}")),
    };
    for clip in &clips {
        let file = Path::new(clip_dir).join(format!("{}.clip", clip.name));
        if let Err(error) = std::fs::write(&file, &clip.text) {
            fail(&format!("{}: {error}", file.display()));
        }
    }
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

/// A piece of the log to write out as a test.
#[derive(Default)]
struct Clip {
    name: String,
    /// Seconds from the start of the log.
    from: f64,
    to: f64,
    text: String,
    /// What the times in the clip count from: the camera computers' clock and the recorder's.
    captured: i64,
    arrival: Timestamp,
    /// The tracker's own time of its newest frame written, to leave out the repeats.
    reference: f64,
    /// The cameras that have a frame in it.
    cameras: Vec<u32>,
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
    /// Heading, turn rate and the tracker's heading, for robots.
    turn: Option<(f32, f32, f32)>,
}

/// A while in which our ball and a tracker's are far apart on the ground.
struct Spell {
    from: f64,
    to: f64,
    samples: u32,
    /// In how many of them a camera had just detected a ball at ours, and at the tracker's.
    detected: [u32; 2],
    /// The stage and the referee's command when it began.
    referee: String,
    /// Our ball and the tracker's.
    first: (Vec2, Vec2),
    last: (Vec2, Vec2),
}

/// One tracker in the log, and how vision compares with it.
#[derive(Default)]
struct Reference {
    uuid: String,
    name: String,
    frames: u64,
    /// The least of receive time minus the tracker's own time, in this window of the log
    /// and in the one before. The two clocks drift, so the least of a whole match is off.
    offsets: [f64; 2],
    window: f64,
    has_height: bool,
    /// Receive times of the first report of each kick, seconds from the start of the log.
    kicks: Vec<f64>,
    kick: Option<f64>,
    ball_pairs: Vec<Pair>,
    robot_pairs: Vec<Pair>,
    ball_only_ours: u64,
    robots_only_ours: u64,
    robots_only_theirs: u64,
    robots_both: u64,
    /// While we have lost the ball and the tracker has not: how far our ball is from its
    /// ball, whether its ball is at a robot, whether a camera has just detected a ball there.
    lost_distance: Vec<f32>,
    lost_at_robot: u64,
    lost_but_detected: u64,
    /// While both have a ball more than 300 mm apart: a camera has just detected one at the
    /// tracker's ball, at ours.
    apart: u64,
    apart_detected_theirs: u64,
    apart_detected_ours: u64,
    apart_spells: Vec<Spell>,
    /// The tracker's flights: start, end, greatest height, whether ours flew during it.
    flights: Vec<(f64, f64, f32, bool)>,
    flight: Option<(f64, f64, f32, bool)>,
    /// Our flights as the tracker's frames sample them: start, end, whether its ball flew.
    our_flights: Vec<(f64, f64, bool)>,
    our_flight: Option<(f64, f64, bool)>,
}

impl Reference {
    fn offset(&self) -> f64 {
        self.offsets[0].min(self.offsets[1])
    }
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
    /// The camera's beat as vision finds it, to say how late the capture times are.
    beat: Beat,
    on_beat: u64,
    /// How often the beat was lost again.
    beat_lost: u64,
    /// Frames on the beat that the frame before them was given, after a stamp a period late
    /// that was taken for an image left out: vision leaves them out.
    shared_beat: u64,
    /// By how much each capture time was after its beat, µs.
    late: Vec<u32>,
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
    /// How the two kick fits compared in each tick of our flights.
    flight_fits: Vec<(f64, Vec<String>)>,
    sliding: u64,
    slides: u64,
    was_sliding: bool,
    was_flying: bool,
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

    /// When we were sliding after a flat kick: start and end, seconds from the start.
    slide_times: Vec<(f64, f64)>,
    slide: Option<(f64, f64)>,
    /// The ball detections of each camera's newest frame, with its arrival.
    raw: BTreeMap<u32, (Timestamp, Vec<Vec2>)>,
    traces: Vec<(f64, f64)>,
    trace: Vec<String>,
    references: Vec<Reference>,
    clips: Vec<Clip>,
    /// Whether vision puts capture times on the cameras' beat.
    regular_frames: bool,
    /// The capture times of each camera's newest frames, ns, for the lead of a clip.
    captured: BTreeMap<u32, VecDeque<i64>>,
    /// The tracker whose ball goes into the clips.
    clip_reference: Option<usize>,
    /// The stage of the game and the command in force.
    referee: String,
    geometry_seen: Option<Geometry>,
}

fn run(path: &Path, division: Division, mut stats: Stats) -> Result<(String, Vec<Clip>), gamelog::Error> {
    let mut log = gamelog::open(path)?;
    let mut state = Box::<State>::default();
    let mut cfg = Config::default();
    cfg.clock.regular_frames = stats.regular_frames;
    let mut world = WorldFrame::default();

    while let Some(message) = log.next()? {
        let start = *stats.start.get_or_insert(message.time);
        stats.end = message.time;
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
                            stats.see_geometry(&geometry);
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
                    stats.clip(&frame, start);
                    let input = Input { detection: Some(&frame), geometry: None };
                    let before = Instant::now();
                    vision::tick(&mut state, &input, &cfg, &mut world);
                    stats.tick_ns.push(before.elapsed().as_nanos() as u64);
                    stats.world(&world, start);
                    stats.fits(&state, &world, start);
                }
            }
            MessageType::Referee => {
                *stats.packets.entry("referee").or_default() += 1;
                if let Ok(packet) = proto::referee::decode(message.bytes) {
                    stats.referee = format!("{:?}, {:?}", packet.stage(), packet.command());
                }
            }
            MessageType::Tracker => {
                *stats.packets.entry("tracker").or_default() += 1;
                match TrackerWrapperPacket::decode(message.bytes) {
                    Ok(packet) => stats.tracker(&packet, message.time, start, &world),
                    Err(_) => stats.bad_packets += 1,
                }
            }
            MessageType::Vision2010 => *stats.packets.entry("vision 2010").or_default() += 1,
            MessageType::Other(_) => *stats.packets.entry("other").or_default() += 1,
        }
    }
    let clips = std::mem::take(&mut stats.clips);
    Ok((stats.report(&world), clips))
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
        let had_beat = camera.beat.period().is_some();
        let on_beat = camera.beat.on_frame(frame.captured);
        if camera.beat.period().is_some() {
            camera.on_beat += 1;
            match on_beat {
                Some(on_beat) => camera.late.push(((frame.captured - on_beat).as_nanos() / 1000) as u32),
                None => camera.shared_beat += 1,
            }
        } else {
            camera.beat_lost += u64::from(had_beat);
        }
        let stamps = self.captured.entry(frame.camera).or_default();
        stamps.push_back(frame.captured.as_nanos());
        if stamps.len() > CLIP_LEAD + 1 {
            stamps.pop_front();
        }
        camera.robots += frame.robots.iter().map(|team| team.len() as u64).sum::<u64>();
        camera.balls += frame.balls.len() as u64;
        let balls = frame.balls.iter().map(|ball| ball.position).collect();
        self.raw.insert(frame.camera, (frame.arrival, balls));
    }

    /// Keeps the newest geometry, with the calibration of every camera seen so far: with one
    /// vision process per camera, a packet has only its own.
    fn see_geometry(&mut self, geometry: &Geometry) {
        let mut merged = *geometry;
        if let Some(before) = &self.geometry_seen {
            for camera in &before.cameras {
                if !merged.cameras.iter().any(|new| new.camera == camera.camera) {
                    // More cameras than a geometry holds are not kept.
                    let _ = merged.cameras.push(*camera);
                }
            }
        }
        self.geometry_seen = Some(merged);
    }

    /// Adds a camera frame to the clips it falls into.
    fn clip(&mut self, frame: &CameraFrame, start: Timestamp) {
        use std::fmt::Write as _;
        let at = seconds(start, frame.arrival);
        // Robots far from every ball a camera has just seen do nothing to the ball.
        let near = |position: Vec2| {
            let mut balls = self.raw.values().flat_map(|(_, balls)| balls).peekable();
            balls.peek().is_none() || balls.any(|ball| ball.distance(position) < CLIP_ROBOTS)
        };
        for clip in self.clips.iter_mut().filter(|clip| (clip.from..=clip.to).contains(&at)) {
            let out = &mut clip.text;
            if out.is_empty() {
                clip.captured = frame.captured.as_nanos();
                clip.arrival = frame.arrival;
                if let Some(geometry) = &self.geometry_seen {
                    let f = &geometry.field;
                    let _ = writeln!(
                        out,
                        "field {} {} {} {} {} {} {} {} {} {} {}",
                        f.length,
                        f.width,
                        f.goal_width,
                        f.goal_depth,
                        f.penalty_area_depth,
                        f.penalty_area_width,
                        f.boundary_width,
                        f.boundary_width_goal_line,
                        f.center_circle_radius,
                        f.line_thickness,
                        f.robot_radius
                    );
                    for camera in &geometry.cameras {
                        let p = camera.position;
                        let _ = writeln!(out, "camera {} {:.0} {:.0} {:.0}", camera.camera, p.x, p.y, p.z);
                    }
                }
            }
            let micros = |ns: i64| ns / 1000;
            if !clip.cameras.contains(&frame.camera) {
                clip.cameras.push(frame.camera);
                let stamps =
                    self.captured.get(&frame.camera).map(|stamps| stamps.iter()).into_iter().flatten();
                let times: Vec<i64> = stamps.map(|stamp| micros(stamp - clip.captured)).collect();
                let gaps: Vec<String> =
                    times.windows(2).map(|pair| (pair[1] - pair[0]).to_string()).collect();
                let _ = writeln!(out, "L {} {}", frame.camera, gaps.join(" "));
            }
            let _ = writeln!(
                out,
                "F {} {} {} {} {}",
                frame.camera,
                frame.number,
                micros(frame.captured.as_nanos() - clip.captured),
                micros((frame.sent - frame.captured).as_nanos()),
                micros((frame.arrival - clip.arrival).as_nanos()),
            );
            for ball in &frame.balls {
                let _ =
                    writeln!(out, "B {:.1} {:.1} {:.2}", ball.position.x, ball.position.y, ball.confidence);
            }
            for (team, robots) in ["y", "b"].into_iter().zip(&frame.robots) {
                for robot in robots.iter().filter(|robot| near(robot.position)) {
                    let angle = robot.angle.map_or("-".to_owned(), |angle| format!("{:.3}", angle.rad()));
                    let _ = writeln!(
                        out,
                        "R {team} {} {:.1} {:.1} {angle} {:.2}",
                        robot.id.index(),
                        robot.position.x,
                        robot.position.y,
                        robot.confidence
                    );
                }
            }
        }
    }

    /// Notes the two kick fits while the ball is in the air, and in the tick after.
    fn fits(&mut self, state: &State, world: &WorldFrame, start: Timestamp) {
        let flying = world.ball.is_some_and(|ball| ball.position.z > 0.0);
        let kicks = vision::kicks(state);
        let of = |kind| {
            kicks.fit(kind).map_or("-".to_owned(), |fit| {
                format!(
                    "{:.1}/{:.0}ms/{:.0}/{:.0}",
                    fit.error,
                    seconds(fit.time, world.time) * 1e3,
                    fit.kick.velocity.truncate().length(),
                    fit.kick.velocity.z
                )
            })
        };
        let line = || format!("{} {}", of(Kind::Flat), of(Kind::Chip));
        if flying {
            if !self.was_flying {
                self.flight_fits.push((seconds(start, world.time), Vec::new()));
            }
            if let Some((_, lines)) = self.flight_fits.last_mut()
                && lines.len() < 6
            {
                lines.push(line());
            }
        } else if self.was_flying
            && let Some((_, lines)) = self.flight_fits.last_mut()
        {
            lines.push(format!("end {:?} {}", kicks.best(), line()));
        }
        self.was_flying = flying;
    }

    fn traced(&self, at: f64) -> bool {
        self.traces.iter().any(|(from, to)| (*from..=*to).contains(&at))
    }

    /// Whether a camera detected a ball within 150 mm of `position` in its newest frame, if
    /// that is no older than 50 ms.
    fn detected(&self, position: Vec2, now: Timestamp) -> bool {
        self.raw.values().any(|(arrival, balls)| {
            (now - *arrival).abs() < Duration::from_millis(50)
                && balls.iter().any(|ball| ball.distance(position) < 150.0)
        })
    }

    /// Takes in the world published after one camera frame.
    fn world(&mut self, world: &WorldFrame, start: Timestamp) {
        let at = seconds(start, world.time);
        self.ticks += 1;
        self.ball(world, start, at);
        if self.traced(at) {
            let ball = world.ball.map_or("no ball".to_owned(), |ball| {
                format!(
                    "{:.0} v {:.0} spin {:.0} seen {:.3} s ago",
                    ball.position,
                    ball.velocity,
                    ball.spin * world.ball_model.radius,
                    seconds(ball.last_seen, world.time)
                )
            });
            let raw: Vec<String> = self
                .raw
                .iter()
                .filter(|(_, (arrival, _))| (world.time - *arrival).abs() < Duration::from_millis(40))
                .map(|(camera, (_, balls))| format!("cam {camera}: {balls:.0?}"))
                .collect();
            self.trace.push(format!("{at:9.3} ball {ball} | {}", raw.join(" ")));
        }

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
        if sliding {
            self.slide.get_or_insert((at, at)).1 = at;
        } else if let Some(slide) = self.slide.take() {
            self.slide_times.push(slide);
        }
    }

    fn tracker(
        &mut self,
        packet: &TrackerWrapperPacket,
        received: Timestamp,
        start: Timestamp,
        world: &WorldFrame,
    ) {
        let Some(frame) = packet.tracked_frame.as_ref().filter(|frame| frame.timestamp.is_finite()) else {
            return;
        };
        if self.ticks == 0 {
            return;
        }
        // Logs hold the trackers of several teams and of the league's own software.
        let which = match self.references.iter().position(|reference| reference.uuid == packet.uuid) {
            Some(which) => which,
            None => {
                self.references.push(Reference {
                    uuid: packet.uuid.clone(),
                    name: packet.source_name.clone().unwrap_or_default(),
                    offsets: [f64::INFINITY; 2],
                    ..Reference::default()
                });
                self.references.len() - 1
            }
        };
        let at = seconds(start, received);
        let now = received.as_nanos() as f64 * 1e-9;
        let our_time = world.time.as_nanos() as f64 * 1e-9;
        let theirs = frame.balls.first().filter(|ball| ball.visibility.is_none_or(|v| v > 0.5));
        let their_ball = theirs
            .map(|ball| Vec3::new(ball.pos.x, ball.pos.y, ball.pos.z) * 1000.0)
            .filter(|ball| ball.is_finite());
        let ours = world.ball.filter(|ball| world.time - ball.last_seen <= SEEN);
        let detected_theirs = their_ball.is_some_and(|ball| self.detected(ball.truncate(), received));
        let detected_ours = world.ball.is_some_and(|ball| self.detected(ball.position.truncate(), received));
        if self.traced(at) {
            let kick = frame.kicked_ball.map(|kick| format!(" kick v {:.2?}", kick.vel));
            self.trace.push(format!(
                "{at:9.3}     tracker {which}: {} {}",
                their_ball.map_or("no ball".to_owned(), |ball| format!("{ball:.0}")),
                kick.unwrap_or_default()
            ));
        }

        if self.clip_reference == Some(which)
            && let Some(ball) = their_ball
        {
            use std::fmt::Write as _;
            for clip in self.clips.iter_mut().filter(|clip| (clip.from..=clip.to).contains(&at)) {
                if !clip.text.is_empty() && clip.reference != frame.timestamp {
                    clip.reference = frame.timestamp;
                    let arrival = (received - clip.arrival).as_nanos() / 1000;
                    let _ = writeln!(clip.text, "T {arrival} {:.0} {:.0} {:.0}", ball.x, ball.y, ball.z);
                }
            }
        }

        let reference = &mut self.references[which];
        reference.frames += 1;
        if at - reference.window > 5.0 {
            reference.window = at;
            reference.offsets = [reference.offsets[1], f64::INFINITY];
        }
        reference.offsets[1] = reference.offsets[1].min(now - frame.timestamp);
        let their_time = frame.timestamp + reference.offset();

        if let Some(kick) = &frame.kicked_ball
            && reference.kick != Some(kick.start_timestamp)
        {
            reference.kick = Some(kick.start_timestamp);
            reference.kicks.push(at);
        }

        // Flights, theirs and ours, each with whether the other agrees at any time.
        let our_height = world.ball.map_or(0.0, |ball| ball.position.z);
        let their_height = their_ball.map_or(0.0, |ball| ball.z);
        reference.has_height |= their_height > 30.0;
        if their_height > 150.0 {
            let flight = reference.flight.get_or_insert((at, at, 0.0, false));
            *flight = (flight.0, at, flight.2.max(their_height), flight.3 || our_height > 0.0);
        } else if let Some(flight) = reference.flight.take() {
            reference.flights.push(flight);
        }
        if our_height > 0.0 {
            let flight = reference.our_flight.get_or_insert((at, at, false));
            *flight = (flight.0, at, flight.2 || their_height > 30.0);
        } else if let Some(flight) = reference.our_flight.take() {
            reference.our_flights.push(flight);
        }

        match (ours, their_ball) {
            (Some(ours), Some(theirs)) => {
                reference.ball_pairs.push(Pair {
                    our_time,
                    ours: ours.position.truncate(),
                    our_velocity: ours.velocity.truncate(),
                    their_time,
                    theirs: theirs.truncate(),
                    their_velocity: frame
                        .balls
                        .first()
                        .and_then(|ball| ball.vel)
                        .map(|v| Vec2::new(v.x, v.y) * 1000.0),
                    turn: None,
                });
                // On the ground only: in the air the two need not mean the same point.
                if our_height == 0.0
                    && their_height < 30.0
                    && ours.position.truncate().distance(theirs.truncate()) > 300.0
                {
                    reference.apart += 1;
                    reference.apart_detected_theirs += u64::from(detected_theirs);
                    reference.apart_detected_ours += u64::from(detected_ours);
                    let (ours, theirs) = (ours.position.truncate(), theirs.truncate());
                    match reference.apart_spells.last_mut() {
                        Some(spell) if at - spell.to < 0.2 => {
                            spell.to = at;
                            spell.last = (ours, theirs);
                            spell.samples += 1;
                            spell.detected[0] += u32::from(detected_ours);
                            spell.detected[1] += u32::from(detected_theirs);
                        }
                        _ => reference.apart_spells.push(Spell {
                            from: at,
                            to: at,
                            samples: 1,
                            detected: [u32::from(detected_ours), u32::from(detected_theirs)],
                            referee: self.referee.clone(),
                            first: (ours, theirs),
                            last: (ours, theirs),
                        }),
                    }
                }
            }
            (Some(_), None) => reference.ball_only_ours += 1,
            (None, Some(theirs)) => {
                if let Some(published) = world.ball {
                    let distance = published.position.truncate().distance(theirs.truncate());
                    reference.lost_distance.push(distance);
                }
                let at_robot = TeamColor::BOTH.into_iter().any(|team| {
                    world
                        .team(team)
                        .iter()
                        .any(|(_, robot)| robot.position.distance(theirs.truncate()) < 200.0)
                });
                reference.lost_at_robot += u64::from(at_robot);
                reference.lost_but_detected += u64::from(detected_theirs);
            }
            (None, None) => {}
        }

        let mut matched = [[false; 16]; 2];
        // Every fifth frame is enough for robots, and keeps a whole match in memory.
        let sample = reference.frames.is_multiple_of(5);
        for robot in frame.robots.iter().filter(|robot| robot.visibility.is_none_or(|v| v > 0.5)) {
            let team = match robot.robot_id.team {
                Some(1) => TeamColor::Yellow,
                Some(2) => TeamColor::Blue,
                _ => continue,
            };
            let Some(id) = robot.robot_id.id.map(|id| id as usize).filter(|id| *id < 16) else {
                continue;
            };
            let Some(ours) = world.team(team).get(RobotId::from_index(id)) else {
                reference.robots_only_theirs += 1;
                continue;
            };
            matched[index(team)][id] = true;
            reference.robots_both += 1;
            if sample {
                reference.robot_pairs.push(Pair {
                    our_time,
                    ours: ours.position,
                    our_velocity: ours.velocity,
                    their_time,
                    theirs: Vec2::new(robot.pos.x, robot.pos.y) * 1000.0,
                    their_velocity: robot.vel.map(|v| Vec2::new(v.x, v.y) * 1000.0),
                    turn: Some((ours.angle.rad(), ours.angular_velocity, robot.orientation)),
                });
            }
        }
        for team in TeamColor::BOTH {
            for (id, _) in world.team(team).iter() {
                reference.robots_only_ours += u64::from(!matched[index(team)][id.index()]);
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
        for calibration in self.geometry_seen.iter().flat_map(|geometry| &geometry.cameras) {
            let p = calibration.position;
            line(format!("camera {} is at {:.0} {:.0} {:.0}", calibration.camera, p.x, p.y, p.z));
        }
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
            let mut late = camera.late.clone();
            late.sort_unstable();
            let later = |than: u32| {
                100.0 * late.iter().filter(|late| **late > than).count() as f64 / late.len().max(1) as f64
            };
            line(format!(
                "camera {id}: on a beat in {:.2} % of frames, lost {} times, now of {:.3} ms, {} frames left out after a stamp a period late; capture times after it: median {} us, more than 1 ms in {:.2} %, 3 ms in {:.2} %, 6 ms in {:.2} %, worst {:.1} ms",
                100.0 * camera.on_beat as f64 / frames,
                camera.beat_lost,
                camera.beat.period().map_or(0.0, |period| period.as_secs_f64() * 1e3),
                camera.shared_beat,
                late.get(late.len() / 2).copied().unwrap_or(0),
                later(1000),
                later(3000),
                later(6000),
                late.last().copied().unwrap_or(0) as f64 / 1e3,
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
        let blips: Vec<String> = self
            .flights
            .iter()
            .filter(|flight| flight.1 < 0.1)
            .take(40)
            .map(|(at, lasted, height)| format!("{at:.2} ({:.0} ms, {height:.0} mm)", lasted * 1e3))
            .collect();
        line(format!("    the short ones: {}", blips.join(", ")));
        line("    fits in the first ticks of each flight, flat then chip: error/age/speed/climb".to_owned());
        self.flights.sort_by(|a, b| a.0.total_cmp(&b.0));
        for ((at, lines), (_, lasted, height)) in self.flight_fits.iter().zip(&self.flights) {
            line(format!("    F {at:.2} {:.0}ms {height:.0}mm: {}", lasted * 1e3, lines.join(" | ")));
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

        // What we took for a kick: a slide or a flight.
        let mut ours: Vec<(f64, f64)> = self.slide_times.clone();
        ours.extend(self.flights.iter().map(|(at, lasted, _)| (*at, at + lasted)));
        ours.sort_by(|a, b| a.0.total_cmp(&b.0));

        let median = |mut values: Vec<f32>, share: f32| {
            values.sort_by(f32::total_cmp);
            let at = ((values.len() as f32 - 1.0) * share).max(0.0) as usize;
            values.get(at).copied().unwrap_or(f32::NAN)
        };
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
        if self.references.is_empty() {
            line(String::new());
            line("tracker: the log has no tracker packets to compare with".into());
        }
        for (which, reference) in self.references.iter().enumerate() {
            line(String::new());
            line(format!(
                "tracker {which} ({} {}): {} frames, {} kicks reported, ball height {}",
                reference.name,
                reference.uuid,
                reference.frames,
                reference.kicks.len(),
                if reference.has_height { "reported" } else { "never above 30 mm" }
            ));
            // The tracker's state is from some time before it arrived, or after, if it
            // predicts. The shift that makes moving robots agree best is taken to be that.
            let moving: Vec<Pair> = reference
                .robot_pairs
                .iter()
                .copied()
                .filter(|pair| pair.our_velocity.length() > 500.0)
                .step_by(7)
                .collect();
            let errors = |pairs: &[Pair], shift: f64| -> Vec<f32> {
                pairs
                    .iter()
                    .map(|pair| {
                        let dt = (pair.their_time + shift - pair.our_time) as f32;
                        (pair.ours + pair.our_velocity * dt).distance(pair.theirs)
                    })
                    .collect()
            };
            let shift = (-150..=100)
                .map(|ms| f64::from(ms) * 1e-3)
                .min_by(|a, b| median(errors(&moving, *a), 0.5).total_cmp(&median(errors(&moving, *b), 0.5)))
                .unwrap_or(0.0);
            line(format!(
                "  its state fits ours best {:+.0} ms from its arrival ({} samples of moving robots)",
                shift * 1e3,
                moving.len()
            ));
            let velocity_errors = |pairs: &[Pair]| -> Vec<f32> {
                pairs
                    .iter()
                    .filter_map(|pair| pair.their_velocity.map(|theirs| pair.our_velocity.distance(theirs)))
                    .collect()
            };
            let headings: Vec<f32> = reference
                .robot_pairs
                .iter()
                .filter_map(|pair| {
                    let (angle, rate, theirs) = pair.turn?;
                    let dt = (pair.their_time + shift - pair.our_time) as f32;
                    let turn = (angle + rate * dt - theirs).rem_euclid(std::f32::consts::TAU);
                    Some(turn.min(std::f32::consts::TAU - turn).to_degrees())
                })
                .collect();
            line(spread("  robot position", errors(&reference.robot_pairs, shift), "mm"));
            line(spread("  robot velocity", velocity_errors(&reference.robot_pairs), "mm/s"));
            line(spread("  robot heading", headings, "deg"));
            line(format!(
                "  robots: in both {}, only in ours {}, only in the tracker {}",
                reference.robots_both, reference.robots_only_ours, reference.robots_only_theirs
            ));
            line(spread("  ball position", errors(&reference.ball_pairs, shift), "mm"));
            let mut far: Vec<(f32, &Pair)> =
                errors(&reference.ball_pairs, shift).into_iter().zip(&reference.ball_pairs).collect();
            far.sort_by(|a, b| b.0.total_cmp(&a.0));
            // One line per second of the log: the worst of a bad stretch stands for it.
            let mut shown: Vec<i64> = Vec::new();
            for (error, pair) in far {
                let at = pair.our_time - start.as_nanos() as f64 * 1e-9;
                if shown.len() == 8 || error < 1000.0 {
                    break;
                }
                if !shown.contains(&(at as i64)) {
                    shown.push(at as i64);
                    line(format!(
                        "    {error:.0} mm apart at {at:8.2} s: ours {:.0}, the tracker's {:.0}",
                        pair.ours, pair.theirs
                    ));
                }
            }
            line(spread("  ball velocity", velocity_errors(&reference.ball_pairs), "mm/s"));
            line(format!(
                "  ball on the ground more than 300 mm from the tracker's: {} samples; a camera had just detected a ball at the tracker's in {}, at ours in {}",
                reference.apart, reference.apart_detected_theirs, reference.apart_detected_ours
            ));
            let mut spells: Vec<&Spell> = reference.apart_spells.iter().collect();
            spells.sort_by_key(|spell| std::cmp::Reverse(spell.samples));
            for spell in spells.iter().take(25) {
                line(format!(
                    "    A {:.2} s for {:.2} s, {} samples, ball seen at ours {} at theirs {}: ours {:.0} to {:.0}, the tracker's {:.0} to {:.0} ({})",
                    spell.from,
                    spell.to - spell.from,
                    spell.samples,
                    spell.detected[0],
                    spell.detected[1],
                    spell.first.0,
                    spell.last.0,
                    spell.first.1,
                    spell.last.1,
                    spell.referee
                ));
            }
            let lost = reference.lost_distance.len();
            line(format!(
                "  ball lost by us and not by the tracker: {lost} samples, only we have it {}; of the {lost}: the tracker's ball is at a robot in {}, a camera had just detected a ball there in {}",
                reference.ball_only_ours, reference.lost_at_robot, reference.lost_but_detected
            ));
            line(spread("  then our ball is from the tracker's", reference.lost_distance.clone(), "mm"));

            let long: Vec<_> = reference.flights.iter().filter(|flight| flight.1 - flight.0 > 0.2).collect();
            let seen = long.iter().filter(|flight| flight.3).count();
            line(format!(
                "  flights of the tracker longer than 0.2 s: {}, of which ours flew in {seen}",
                long.len()
            ));
            for flight in long.iter().filter(|flight| !flight.3).take(20) {
                line(format!(
                    "    missed at {:8.2} s: {:.2} s, up to {:.0} mm",
                    flight.0,
                    flight.1 - flight.0,
                    flight.2
                ));
            }
            let agreed = reference.our_flights.iter().filter(|flight| flight.2).count();
            line(format!(
                "  our flights: {}, of which the tracker's ball was off the ground in {agreed}",
                reference.our_flights.len()
            ));
            for flight in reference.our_flights.iter().filter(|flight| !flight.2).take(20) {
                line(format!("    only ours at {:8.2} s: {:.2} s", flight.0, flight.1 - flight.0));
            }
            let found = reference
                .kicks
                .iter()
                .filter(|kick| ours.iter().any(|(from, to)| *from < **kick + 0.6 && *to > **kick - 0.3))
                .count();
            let known = ours
                .iter()
                .filter(|(from, to)| {
                    reference.kicks.iter().any(|kick| *from < kick + 0.6 && *to > kick - 0.3)
                })
                .count();
            line(format!(
                "  kicks: the tracker reports {}, of which we slide or fly at {found}; we slide or fly {} times, of which the tracker has a kick at {known}",
                reference.kicks.len(),
                ours.len()
            ));
            let missed = reference
                .kicks
                .iter()
                .filter(|kick| !ours.iter().any(|(from, to)| *from < **kick + 0.6 && *to > **kick - 0.3));
            let missed: Vec<String> = missed.map(|kick| format!("{kick:.1}")).collect();
            line(format!("    the tracker's kicks we have nothing at: {}", missed.join(" ")));
        }
        if !self.trace.is_empty() {
            line(String::new());
            for traced in &self.trace {
                line(traced.clone());
            }
        }
        out
    }
}
