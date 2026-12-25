//! A made-up session, written with the same recorder calls the stack uses. It lets the
//! viewer be tried, tested and shown without a stack, cameras or robots.
//!
//! Nothing here is simulated physics. Robots and ball follow fixed curves, the game state
//! follows a fixed schedule, and two fake soccer modules draw, plot and log about them. The
//! schedule has what a viewer must cope with: a module that goes silent for a while, a team
//! that sees the field turned, config changes, logs of every level, repeated lines.

use std::f32::consts::TAU;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use base::field::FieldGeometry;
use base::msg::{BallState, GameState, RobotState, WorldFrame};
use base::{Angle, Duration, Module, RobotId, TeamColor, Timestamp, Vec2, Vec3};
use record::buffer::{Buffer, Filter, Override};
use record::draw::{self, Align};
use record::item::{SiteKind, Sites};
use record::sink::{Context, install};
use record::store::{ConfigPart, Error, SegmentSize, TickRecord, Writer};
use record::{Color, Style, layer, log, plot};

const ROBOTS: usize = 6;
/// The game state schedule repeats after this long.
const CYCLE: f32 = 40.0;
const VISION_PERIOD: Duration = Duration::from_nanos(16_666_667);
const AI_PERIOD: Duration = Duration::from_millis(10);
/// A live demo closes its session after this long, so that a forgotten one does not fill
/// the disk.
const LIVE_LIMIT: std::time::Duration = std::time::Duration::from_secs(600);
/// History that a live demo starts with, so that there is something to scroll back to.
const PREROLL: Duration = Duration::from_secs(20);

/// Small segments: a demo is short, and a segment takes its full size on disk at once.
const SEGMENT: SegmentSize = SegmentSize { bytes: 8 << 20, rows: 8 << 10 };

const SCHEMA: &str = r#"values = [
  { path = "shell.tick_rate", doc = "Ticks of the AI per second", groups = ["The process and its threads"], type = "int", unit = "Hz", min = 10, max = 1000, default = 100, user = false, restart = "process" },
  { path = "shell.teams", doc = "Which teams this process plays", groups = ["The process and its threads"], type = { enum = ["None", "Yellow", "Blue", "Both"] }, default = "Both", user = true, restart = "live" },
  { path = "shell.network.vision", doc = "Multicast group and port of SSL-Vision", groups = ["The process and its threads", "Addresses of the league software"], type = "address", default = "224.5.23.2:10006", user = true, restart = "process" },
  { path = "soccer.goalie.box_notch", doc = "Depth of the notch in the goalie box", groups = ["The soccer AI", "The goalie"], type = "float", unit = "mm", min = 0.0, max = 2000.0, step = 10.0, default = 600.0, user = false, restart = "live" },
  { path = "soccer.goalie.clear_hysteresis", doc = "How long the ball must be clear before the goalie stops clearing", groups = ["The soccer AI", "The goalie"], type = "duration", default = "300ms", user = false, restart = "live" },
  { path = "soccer.attack.shot_cone", doc = "Widest angle of a shot that is still taken", groups = ["The soccer AI", "Shots at the goal"], type = "angle", unit = "deg", min = 0.0, max = 90.0, default = 25.0, user = false, restart = "live" },
  { path = "soccer.attack.aggressive", doc = "Shoot from the own half", groups = ["The soccer AI", "Shots at the goal"], type = "bool", default = false, user = false, restart = "live" },
  { path = "soccer.kickoff.positions", doc = "Where the robots wait at a kickoff", groups = ["The soccer AI", "Kickoffs"], type = { list = { max = 8, item = "vec2" } }, unit = "mm", default = [[-200.0, 0.0], [-1000.0, 1500.0]], user = false, restart = "live" },
  { path = "soccer.kick.calibration", doc = "Kick speed per unit of charge, for the robots that were measured", groups = ["The soccer AI", "Kicker calibration"], type = { per_robot = "float" }, default = { 3 = 1.05 }, user = false, restart = "live" },
  { path = "soccer.name", doc = "The team name sent to the game controller", groups = ["The soccer AI"], type = { text = 32 }, default = "Immortals", user = false, restart = "module" },
  { path = "vision.ball.max_speed", doc = "A ball faster than this is a wrong detection", groups = ["The vision filter", "The ball filter"], type = { optional = "float" }, unit = "mm/s", default = "none", user = false, restart = "live" },
  { path = "vision.merge_distance", doc = "Detections of two cameras closer than this are one object", groups = ["The vision filter"], type = "float", unit = "mm", min = 0.0, max = 500.0, step = 5.0, default = 150.0, user = false, restart = "live" },
]
"#;

const VALUES: &str = r#"[shell]
tick_rate = 100
teams = "Both"

[shell.network]
vision = "224.5.23.2:10006"

[soccer]
name = "Immortals"

[soccer.goalie]
box_notch = 600.0
clear_hysteresis = "300ms"

[soccer.attack]
shot_cone = 25.0
aggressive = false

[soccer.kickoff]
positions = [[-200.0, 0.0], [-1000.0, 1500.0]]

[soccer.kick.calibration]
3 = 1.05

[vision]
merge_distance = 120.0

[vision.ball]
max_speed = "none"
"#;

/// Changes of config values, at seconds into every cycle.
const CHANGES: [(f32, &str); 2] = [
    (
        8.0,
        "changes = [\n  { path = \"soccer.goalie.box_notch\", old = 600.0, new = 900.0, source = \"edit\", restart = \"live\" },\n]\n",
    ),
    (
        26.0,
        "changes = [\n  { path = \"soccer.attack.aggressive\", old = false, new = true, source = \"edit\", restart = \"live\" },\n  { path = \"soccer.attack.shot_cone\", old = 25.0, new = 30.0, source = \"edit\", restart = \"live\" },\n]\n",
    ),
];

/// One module's ticks: its own buffer, and how far it has got.
struct Ticker {
    module: Module,
    team: Option<TeamColor>,
    period: Duration,
    buffer: Buffer,
    index: u64,
    next: Timestamp,
    /// How many of the demo's known sites the buffer's filter was made from.
    filtered: usize,
}

impl Ticker {
    fn new(module: Module, team: Option<TeamColor>, period: Duration, start: Timestamp) -> Self {
        Self { module, team, period, buffer: Buffer::new(1 << 18), index: 0, next: start, filtered: 0 }
    }
}

struct Demo {
    writer: Writer,
    start: Timestamp,
    vision: Ticker,
    referee: Ticker,
    soccer: [Ticker; 2],
    frames: u64,
    config_version: u64,
    /// Every call site that was described so far. A site describes itself once per thread,
    /// to the module that reaches it first, so the modules share what they learn.
    known: Sites,
    /// The cycle and entry of [`CHANGES`] that is due next.
    next_change: (u32, usize),
}

impl Demo {
    fn create(dir: &Path, created: Timestamp) -> Result<Self, Error> {
        let mut writer = Writer::create(dir, created, created, "tyr-gui demo", SEGMENT)?;
        writer.config(ConfigPart::Schema, 1, created, SCHEMA.as_bytes())?;
        writer.config(ConfigPart::Values, 1, created, VALUES.as_bytes())?;
        Ok(Self {
            writer,
            start: created,
            vision: Ticker::new(Module::Vision, None, VISION_PERIOD, created),
            referee: Ticker::new(Module::Referee, None, VISION_PERIOD, created),
            soccer: TeamColor::BOTH.map(|team| Ticker::new(Module::Soccer, Some(team), AI_PERIOD, created)),
            frames: 0,
            config_version: 1,
            known: Sites::default(),
            next_change: (0, 0),
        })
    }

    /// Writes everything that happens before `until`.
    fn run(&mut self, until: Timestamp) -> Result<(), Error> {
        loop {
            // The module whose next tick is the earliest goes first, as in a real stack.
            let next = [self.vision.next, self.referee.next, self.soccer[0].next, self.soccer[1].next];
            let (which, time) =
                (0..4).map(|i| (i, next[i])).min_by_key(|(_, time)| *time).unwrap_or((0, until));
            if time >= until {
                return Ok(());
            }
            self.changes(time)?;
            let seconds = (time - self.start).as_secs_f64() as f32;
            let world = world_at(seconds, time, self.frames);
            match which {
                0 => {
                    self.frames += 1;
                    self.writer.message(Module::Vision as u8, None, world.id, time, &world)?;
                    let (ticker, known) = (&mut self.vision, &mut self.known);
                    tick(&mut self.writer, ticker, known, time, &world, self.config_version, |_| {
                        vision(seconds, &world);
                    })?;
                }
                // The referee module goes silent for a while in every cycle.
                1 if (12.0..16.0).contains(&(seconds % CYCLE)) => self.referee.next += self.referee.period,
                1 => {
                    let (ticker, known) = (&mut self.referee, &mut self.known);
                    tick(&mut self.writer, ticker, known, time, &world, self.config_version, |_| {
                        referee(seconds, &world);
                    })?;
                }
                _ => {
                    let (ticker, known) = (&mut self.soccer[which - 2], &mut self.known);
                    tick(&mut self.writer, ticker, known, time, &world, self.config_version, |team| {
                        soccer(seconds, &world, team.unwrap_or(TeamColor::Yellow));
                    })?;
                }
            }
        }
    }

    fn changes(&mut self, time: Timestamp) -> Result<(), Error> {
        let (cycle, entry) = self.next_change;
        let (at, text) = CHANGES[entry];
        let due = self.start + Duration::from_secs_f32(cycle as f32 * CYCLE + at);
        if time >= due {
            self.config_version += 1;
            self.writer.config(ConfigPart::Change, self.config_version, due, text.as_bytes())?;
            self.next_change = if entry + 1 < CHANGES.len() { (cycle, entry + 1) } else { (cycle + 1, 0) };
        }
        Ok(())
    }
}

/// Runs one tick of a fake module and records it.
fn tick(
    writer: &mut Writer,
    ticker: &mut Ticker,
    known: &mut Sites,
    time: Timestamp,
    world: &WorldFrame,
    config_version: u64,
    emit: impl FnOnce(Option<TeamColor>),
) -> Result<(), Error> {
    // Blue defends +x here, so its AI sees the field turned, as the real one will.
    let mirror = ticker.team == Some(TeamColor::Blue);
    // The sites that are off by default are switched on, so that the demo shows them.
    let count = known.iter().count();
    if ticker.filtered != count {
        ticker.buffer.filter = everything_on(known);
        ticker.filtered = count;
    }
    let context =
        Context { module: ticker.module as u8, team: ticker.team, tick: ticker.index, time, mirror };
    {
        let _sink = install(&mut ticker.buffer, context);
        emit(ticker.team);
    }
    let record = TickRecord {
        module: ticker.module as u8,
        team: ticker.team,
        index: ticker.index,
        start: time,
        // A made-up duration that wobbles, so that plots of it have something to show.
        end: time + ticker.period * (0.2 + 0.1 * f64::from((ticker.index as f32 * 0.37).sin())),
        time,
        dt: ticker.period,
        packet_arrival: Some(world.time),
        world: Some(world.id),
        config_version,
        ..Default::default()
    };
    writer.tick(&record, ticker.buffer.as_bytes())?;
    if !ticker.buffer.sites().is_empty() {
        writer.sites(&record, ticker.buffer.sites())?;
        known.add(ticker.buffer.sites());
        ticker.buffer.forget_sites();
    }
    ticker.buffer.clear();
    ticker.index += 1;
    ticker.next += ticker.period;
    Ok(())
}

/// A filter that switches on the layers and the debug logs among the described sites.
fn everything_on(sites: &Sites) -> Filter {
    let off = sites
        .iter()
        .filter(|(_, site)| !site.kind.on_by_default() && site.kind != SiteKind::Log(log::Level::Trace));
    let overrides: Vec<Override> = off.map(|(site, _)| Override { site, enabled: true }).collect();
    Filter::new(&overrides)
}

fn game_at(seconds: f32) -> GameState {
    let (yellow, blue) = (TeamColor::Yellow, TeamColor::Blue);
    match seconds % CYCLE {
        t if t < 2.0 => GameState::Halt,
        t if t < 5.0 => GameState::Stop,
        t if t < 6.0 => GameState::Kickoff { team: yellow, ready: false },
        t if t < 7.0 => GameState::Kickoff { team: yellow, ready: true },
        t if t < 20.0 => GameState::Running,
        t if t < 23.0 => GameState::FreeKick { team: blue },
        t if t < 33.0 => GameState::Running,
        t if t < 37.0 => GameState::BallPlacement { team: yellow, target: Vec2::new(-1500.0, 1000.0) },
        _ => GameState::Stop,
    }
}

fn robot_at(seconds: f32, team: TeamColor, robot: usize) -> (Vec2, Angle) {
    let side = if team == TeamColor::Yellow { -1.0 } else { 1.0 };
    let phase = robot as f32 * 1.7 + side;
    let home = Vec2::new(side * (700.0 + 620.0 * robot as f32), (robot as f32 - 2.5) * 800.0 * side);
    let turn = 0.5 + 0.07 * robot as f32;
    let (sin, cos) = (seconds * turn + phase).sin_cos();
    (home + Vec2::new(cos * 420.0, sin * 600.0), Angle::from_rad(seconds * turn + phase + TAU / 4.0))
}

fn ball_at(seconds: f32) -> Vec3 {
    let (x, y) = ((seconds * 0.43).sin() * 3600.0, (seconds * 0.71 + 1.0).sin() * 2300.0);
    // A chip now and then.
    let hop = (seconds % 9.0 - 8.0).max(0.0);
    Vec3::new(x, y, 3000.0 * hop * (1.0 - hop))
}

fn world_at(seconds: f32, time: Timestamp, id: u64) -> WorldFrame {
    let mut world = WorldFrame { id, time, field: FieldGeometry::DIVISION_B, ..Default::default() };
    for team in TeamColor::BOTH {
        for robot in 0..ROBOTS {
            // One robot leaves the field for a while.
            if robot == 4 && team == TeamColor::Blue && (18.0..24.0).contains(&(seconds % CYCLE)) {
                continue;
            }
            let (position, angle) = robot_at(seconds, team, robot);
            let (ahead, _) = robot_at(seconds + 0.01, team, robot);
            let state = RobotState {
                position,
                velocity: (ahead - position) * 100.0,
                angle,
                angular_velocity: 0.5,
                last_seen: time,
                quality: 1.0,
            };
            world.robots[team.index()].insert(RobotId::from_index(robot), state);
        }
    }
    let ball = ball_at(seconds);
    let velocity = (ball_at(seconds + 0.01) - ball) * 100.0;
    world.ball = Some(BallState { position: ball, velocity, last_seen: time, ..Default::default() });
    let game = game_at(seconds);
    let since = time - Duration::from_secs_f32(seconds % 1.0);
    world.referee.set_game(game, since);
    world.referee.positive_half = TeamColor::Blue;
    world
}

fn vision(seconds: f32, world: &WorldFrame) {
    let Some(ball) = world.ball else { return };
    plot!("ball speed", ball.velocity.truncate().length());
    plot!("ball position", ball.position);
    plot!("ball in the air", ball.position.z > 0.0);
    layer("detections", || {
        // What two cameras saw, a little apart.
        for offset in [Vec2::new(14.0, -9.0), Vec2::new(-11.0, 12.0)] {
            draw::point(ball.position.truncate() + offset, Color::ORANGE);
        }
    });
    if ball.position.z > 0.0 && ((seconds * 60.0) as u32).is_multiple_of(60) {
        log::info!("ball left the ground at {:.0} mm/s", ball.velocity.length());
    }
    if (seconds % 13.0) < 0.02 {
        log::warn!("camera {} delivered no frame for {} ms", 2, 48);
    }
}

fn referee(seconds: f32, world: &WorldFrame) {
    let since = (world.time - world.referee.since).as_secs_f32();
    plot!("time in state", since);
    if game_at(seconds) != game_at(seconds - VISION_PERIOD.as_secs_f32()) {
        log::info!("game state is now {:?}", world.referee.game);
    }
    if (seconds % CYCLE - 11.9).abs() < 0.01 {
        log::error!("no referee packet for {} ms, treating the game as lost", 500);
    }
}

/// What a soccer AI would show: where each robot is going and why.
fn soccer(seconds: f32, world: &WorldFrame, team: TeamColor) {
    // The AI attacks +x. Blue's world is turned for it, and its draws are turned back.
    let turn = if team == TeamColor::Blue { -1.0 } else { 1.0 };
    let color = Color::team(team);
    let ball = world.ball.map_or(Vec2::ZERO, |ball| ball.position.truncate()) * turn;
    let roles = ["goalie", "defender", "defender", "supporter", "attacker", "marker"];
    plot!("ball velocity", world.ball.map_or(Vec2::ZERO, |ball| ball.velocity.truncate() * turn));

    for (id, robot) in world.team(team).iter() {
        let position = robot.position * turn;
        let target = position.lerp(ball, 0.35);
        plot!("robot speed"[id.index()], robot.velocity.length());
        plot!("distance to target"[id.index()], position.distance(target));
        draw::arrow(position, target, color);
        draw::circle(target, 60.0, Style::outline(color, 12.0));
        draw::text(
            position + Vec2::new(0.0, 130.0),
            110.0,
            Align::BottomCenter,
            Color::WHITE,
            format_args!("{}", roles[id.index() % roles.len()]),
        );
        layer("paths", || {
            // A curved path from the robot to its target, sampled where it is drawn.
            let side = (target - position).perp().normalize_or_zero() * 250.0;
            let points = (0..=16).map(|i| {
                let s = i as f32 / 16.0;
                position.lerp(target, s) + side * (s * (1.0 - s) * 4.0)
            });
            draw::polyline(points, Style::outline(color.with_alpha(0.7), 8.0));
        });
        log::debug!("robot {} keeps the role {}", id.index(), roles[id.index() % roles.len()]);
    }

    layer("obstacles", || {
        for (_, robot) in world.team(team.opposite()).iter() {
            draw::circle(robot.position * turn, 180.0, Style::filled(Color::RED.with_alpha(0.15)));
        }
        let field = &world.field;
        let corner = Vec2::new(-field.half_length(), -field.penalty_area_width / 2.0);
        let size = Vec2::new(field.penalty_area_depth, field.penalty_area_width);
        draw::rectangle(
            corner,
            corner + size,
            Style { fill: Color::RED.with_alpha(0.08), stroke: Color::RED, width: 10.0 },
        );
    });
    layer("shot", || {
        let goal = world.field.opp_goal();
        let posts = world.field.goal_width / 2.0;
        let fill = Style::filled(color.with_alpha(0.12));
        draw::triangle(ball, goal + Vec2::new(0.0, posts), goal - Vec2::new(0.0, posts), fill);
        draw::segment(ball, goal, Style::outline(color, 6.0));
        draw::arc(
            ball,
            300.0,
            Angle::from_rad(-0.5),
            Angle::from_rad(0.5),
            Style::outline(Color::WHITE, 8.0),
        );
    });
    // The line the defenders hold, and where the goalie wants to be.
    draw::line(Vec2::new(-world.field.half_length() * 0.55, 0.0), Angle::from_deg(90.0), Color::GRAY);
    let keeper = Vec2::new(-world.field.half_length() + 200.0, (ball.y * 0.2).clamp(-400.0, 400.0));
    draw::robot(
        keeper,
        90.0,
        Angle::ZERO,
        RobotId::from_index(0),
        Style::outline(color.with_alpha(0.6), 10.0),
    );
    draw::point(ball, Color::PINK);

    let cycle = seconds % CYCLE;
    if (cycle % 3.0) < 0.01 {
        log::warn!("pass receiver {} is marked, looking for another", (seconds as usize) % ROBOTS);
    }
    if (cycle - 21.0).abs() < 0.005 && team == TeamColor::Blue {
        log::error!("no robot can take the free kick: {} candidates, all too far", 3);
    }
    if game_at(seconds) != game_at(seconds - AI_PERIOD.as_secs_f32()) {
        log::info!("play changed for {:?}", game_at(seconds));
    }
}

/// Writes a finished session of `seconds` seconds into the new directory `dir`.
pub fn write(dir: &Path, start: Timestamp, seconds: f64) -> Result<(), Error> {
    let mut demo = Demo::create(dir, start)?;
    demo.run(start + Duration::from_secs_f64(seconds))?;
    demo.writer.close();
    Ok(())
}

/// The time of the system clock.
pub fn now() -> Timestamp {
    let unix = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |since| since.as_nanos() as i64);
    Timestamp::from_nanos(unix)
}

const LIVE_PREFIX: &str = "tyr-gui-demo-";

/// Deletes the live demos that viewers left in `temp` because they were killed. One that a
/// viewer may still be showing is kept: its writer is alive, or it is from the last hour.
fn remove_leftovers(temp: &Path) {
    let Ok(sessions) = record::sessions::list(temp) else { return };
    let old = now() - Duration::from_secs(3600);
    for session in sessions {
        let ours = session
            .path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with(LIVE_PREFIX));
        if ours && !session.live && session.created < old {
            // Somebody else's files in the way are not worth a complaint.
            let _ = std::fs::remove_dir_all(&session.path);
        }
    }
}

/// A demo session that is being written by a thread, in real time.
pub struct Live {
    pub dir: PathBuf,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for Live {
    /// Ends the session and deletes it. Whoever has it open must close it first.
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        // On Windows this fails while a viewer still maps the files; the temp directory is
        // then left for the system to clean.
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Starts a session in the temp directory that grows in real time until [`Live`] is
/// dropped. It begins with some history already written.
pub fn start_live() -> io::Result<Live> {
    let now = now();
    let temp = std::env::temp_dir();
    remove_leftovers(&temp);
    let name = format!("{LIVE_PREFIX}{}-{}", std::process::id(), now.as_nanos() / 1_000_000);
    let dir = temp.join(name);
    let failed = |error: Error| io::Error::other(error.to_string());
    let mut demo = Demo::create(&dir, now - PREROLL).map_err(failed)?;
    demo.run(now).map_err(failed)?;
    let stop = Arc::new(AtomicBool::new(false));
    let thread = {
        let stop = Arc::clone(&stop);
        std::thread::Builder::new().name("demo".into()).spawn(move || {
            let began = Instant::now();
            while !stop.load(Ordering::Relaxed) && began.elapsed() < LIVE_LIMIT {
                let until = now + Duration::from_secs_f64(began.elapsed().as_secs_f64());
                // A full disk ends the demo; the viewer shows the session as it is.
                if demo.run(until).is_err() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
            demo.writer.close();
        })?
    };
    Ok(Live { dir, stop, thread: Some(thread) })
}
