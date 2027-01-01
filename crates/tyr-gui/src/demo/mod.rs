//! A made-up session, written with the same recorder calls the stack uses. It lets the
//! GUI be tried, tested and shown without a stack, cameras or robots.
//!
//! Nothing here is simulated physics. Robots and ball follow fixed curves, the game state
//! follows a fixed schedule, and two fake soccer modules draw, plot and log about them. The
//! schedule has what a viewer must cope with: a module that goes silent for a while, a team
//! that sees the field turned, config changes, logs of every level, repeated lines.
//!
//! A live demo also plays the stack ([`stack`]): it takes the orders of the control socket,
//! and its robots leave their curves to do what they are told by hand.

pub mod stack;

use std::f32::consts::TAU;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use base::field::FieldGeometry;
use base::msg::{
    BallState, CommandOwner, Commands, Facing, Feedback, GameState, Kicker, KickerState, ManualOrder, Motor,
    RobotCommand, RobotFeedback, RobotState, WorldFrame,
};
use base::{Angle, Duration, Module, RobotId, TeamColor, Timestamp, Vec2, Vec3};
use record::buffer::{Buffer, Filter};
use record::draw::{self, Align};
use record::item::{SiteKind, Sites};
use record::sink::{Context, install};
use record::store::{ConfigPart, Error, SegmentSize, TickRecord, Writer};
use record::{Color, Style, layer, log, plot};

use base::msg::shell::{self, Arbitrated, Operator};
use stack::Stack;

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

/// What the project file of the demo says, so that one value differs from its default.
const PROJECT_FILE: &str = "[vision]\nmerge_distance = 120.0\n";

/// Config edits that happen by themselves, at seconds into every cycle: the value is set to
/// the first text, or to the second if it is the first already.
const EDITS: [(f32, &str, [&str; 2]); 3] = [
    (8.0, "soccer.goalie.box_notch", ["900.0", "600.0"]),
    (26.0, "soccer.attack.aggressive", ["true", "false"]),
    (26.0, "soccer.attack.shot_cone", ["30.0", "25.0"]),
];

/// How fast a made-up robot drives and turns when it is not where it should be.
const SPEED: f32 = 3000.0;
const TURN: f32 = 6.0;
/// How often the made-up robots report.
const FEEDBACK_PERIOD: Duration = Duration::from_millis(100);

/// One module's ticks: its own buffer, and how far it has got.
struct Ticker {
    module: Module,
    team: Option<TeamColor>,
    period: Duration,
    buffer: Buffer,
    index: u64,
    next: Timestamp,
    /// The [`Stack::sites_version`] the buffer's filter was made from.
    filtered: u64,
}

impl Ticker {
    fn new(module: Module, team: Option<TeamColor>, period: Duration, start: Timestamp) -> Self {
        Self { module, team, period, buffer: Buffer::new(1 << 18), index: 0, next: start, filtered: u64::MAX }
    }
}

/// Where a made-up robot is. It follows its curve unless something keeps it from that.
#[derive(Clone, Copy, Default)]
struct Pose {
    position: Vec2,
    angle: Angle,
    velocity: Vec2,
}

/// What is recorded for one team beside its ticks.
#[derive(Default)]
struct TeamLog {
    operator: Option<Operator>,
    operators: u64,
    feedback: Option<Feedback>,
    feedbacks: u64,
    next_feedback: Timestamp,
}

struct Demo {
    writer: Writer,
    start: Timestamp,
    vision: Ticker,
    referee: Ticker,
    soccer: [Ticker; 2],
    frames: u64,
    stack: Stack,
    poses: [[Pose; ROBOTS]; 2],
    /// When the robots were last moved.
    moved: Timestamp,
    teams: [TeamLog; 2],
    /// Every call site that was described so far. A site describes itself once per thread,
    /// to the module that reaches it first, so the modules share what they learn.
    known: Sites,
    /// The [`Stack::sites_version`] that was recorded last, and how many records there are.
    sites_recorded: (u64, u64),
    /// The cycle and entry of [`EDITS`] that is due next, while the demo edits its config
    /// by itself.
    next_edit: Option<(u32, usize)>,
}

impl Demo {
    /// `listen` opens a control socket.
    fn create(dir: &Path, created: Timestamp, listen: bool) -> Result<Self, Error> {
        let mut writer = Writer::create(dir, created, created, "tyr-gui demo", SEGMENT)?;
        std::fs::write(dir.join("config.toml"), PROJECT_FILE)?;
        let stack = Stack::new(dir, listen).map_err(|error| io::Error::other(error.to_string()))?;
        let schema = config::schema_toml(stack.store.schema());
        writer.config(ConfigPart::Schema, 1, created, schema.as_bytes())?;
        writer.config(ConfigPart::Values, 1, created, config::to_text(&stack.store.running()).as_bytes())?;
        let poses = TeamColor::BOTH.map(|team| {
            std::array::from_fn(|robot| {
                let (position, angle) = robot_at(0.0, team, robot);
                Pose { position, angle, velocity: Vec2::ZERO }
            })
        });
        Ok(Self {
            writer,
            start: created,
            vision: Ticker::new(Module::Vision, None, VISION_PERIOD, created),
            referee: Ticker::new(Module::Referee, None, VISION_PERIOD, created),
            soccer: TeamColor::BOTH.map(|team| Ticker::new(Module::Soccer, Some(team), AI_PERIOD, created)),
            frames: 0,
            stack,
            poses,
            moved: created,
            teams: Default::default(),
            known: Sites::default(),
            sites_recorded: (0, 0),
            next_edit: Some((0, 0)),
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
            self.edit(time);
            self.record_config(time)?;
            self.record_sites(time)?;
            let seconds = (time - self.start).as_secs_f64() as f32;
            match which {
                0 => {
                    self.frames += 1;
                    self.move_robots(seconds, time);
                    let world = self.world(seconds, time, self.frames - 1);
                    self.writer.message(Module::Vision as u8, None, world.id, time, &world)?;
                    let config = self.stack.config_version;
                    let (ticker, known, stack) = (&mut self.vision, &mut self.known, &mut self.stack);
                    tick(
                        &mut self.writer,
                        ticker,
                        known,
                        stack,
                        time,
                        &world,
                        config,
                        Default::default(),
                        |_| {
                            vision(seconds, &world);
                        },
                    )?;
                }
                // The referee module goes silent for a while in every cycle.
                1 if (12.0..16.0).contains(&(seconds % CYCLE)) => self.referee.next += self.referee.period,
                1 => {
                    let world = self.world(seconds, time, self.frames.saturating_sub(1));
                    let config = self.stack.config_version;
                    let (ticker, known, stack) = (&mut self.referee, &mut self.known, &mut self.stack);
                    tick(
                        &mut self.writer,
                        ticker,
                        known,
                        stack,
                        time,
                        &world,
                        config,
                        Default::default(),
                        |_| {
                            referee(seconds, &world);
                        },
                    )?;
                }
                _ => {
                    let team = TeamColor::BOTH[which - 2];
                    let world = self.world(seconds, time, self.frames.saturating_sub(1));
                    let used = self.people_and_robots(team, &world, time)?;
                    let arbitrated = self.arbitrate(team, &world, time);
                    let index = self.soccer[which - 2].index;
                    self.writer.message(Module::Shell as u8, Some(team), index, time, &arbitrated)?;
                    let config = self.stack.config_version;
                    let (ticker, known, stack) =
                        (&mut self.soccer[which - 2], &mut self.known, &mut self.stack);
                    tick(&mut self.writer, ticker, known, stack, time, &world, config, used, |team| {
                        soccer(seconds, &world, team.unwrap_or(TeamColor::Yellow));
                    })?;
                }
            }
        }
    }

    /// Makes the config edit that is due, if the demo still edits by itself.
    fn edit(&mut self, time: Timestamp) {
        let Some((cycle, entry)) = self.next_edit else { return };
        let (at, path, values) = EDITS[entry];
        if time < self.start + Duration::from_secs_f32(cycle as f32 * CYCLE + at) {
            return;
        }
        let index = self.stack.store.schema().iter().position(|entry| entry.path == path);
        let now = index.map(|index| self.stack.store.texts()[index].as_str());
        let value = if now == Some(values[0]) { values[1] } else { values[0] };
        // The values are in range, so the store takes them.
        if let Ok(changes) = self.stack.store.set(path, value) {
            self.stack.changed(changes);
        }
        self.next_edit = Some(if entry + 1 < EDITS.len() { (cycle, entry + 1) } else { (cycle + 1, 0) });
    }

    /// From now on only the person at the control socket edits the config. What the demo
    /// edited by itself is taken back, so that nothing waits for a save nobody asked for.
    fn hand_over_config(&mut self) {
        self.next_edit = None;
        let changes = self.stack.store.revert("");
        self.stack.changed(changes);
    }

    /// Records the config versions that came into force, as the stack does: the values in
    /// full, and the changes beside them.
    fn record_config(&mut self, time: Timestamp) -> Result<(), Error> {
        for update in self.stack.take_updates() {
            let values = config::to_text(&self.stack.store.running());
            self.writer.config(ConfigPart::Values, update.version, time, values.as_bytes())?;
            let changes = config::changes_toml(&update.changes);
            self.writer.config(ConfigPart::Change, update.version, time, changes.as_bytes())?;
        }
        Ok(())
    }

    /// Moves every robot a step: along its curve, to where it was told by hand, or not at
    /// all when something halts it.
    fn move_robots(&mut self, seconds: f32, time: Timestamp) {
        let dt = (time - self.moved).as_secs_f32();
        self.moved = time;
        if dt <= 0.0 {
            return;
        }
        let game = game_at(seconds);
        let ball = ball_at(seconds).truncate();
        for team in TeamColor::BOTH {
            for robot in 0..ROBOTS {
                let id = RobotId::from_index(robot);
                let pose = &mut self.poses[team.index()][robot];
                let stay = (pose.position, pose.angle);
                let (owner, halt) = self.stack.rule(team, id, game, time);
                let behind_ball = |aim: Vec2| ball - (aim - ball).normalize_or_zero() * 120.0;
                let goal = Vec2::new(if team == TeamColor::Yellow { 4500.0 } else { -4500.0 }, 0.0);
                let (target, facing) = match (halt, owner, self.stack.order(team, id)) {
                    (Some(_), ..) => stay,
                    (None, CommandOwner::Ai, _) | (None, _, None) => {
                        if game == GameState::Halt {
                            stay
                        } else {
                            robot_at(seconds, team, robot)
                        }
                    }
                    (None, _, Some(order)) => match order {
                        ManualOrder::Hold => stay,
                        ManualOrder::GoTo { target, facing } => (
                            target,
                            match facing {
                                Facing::Angle { angle } => angle,
                                Facing::Point { point } => angle_to(target, point).unwrap_or(pose.angle),
                            },
                        ),
                        ManualOrder::KickBall { aim, .. }
                        | ManualOrder::OneTouch { aim, .. }
                        | ManualOrder::TurnAndShoot { aim, .. } => {
                            let aim = match aim {
                                base::msg::Aim::Point { point } => point,
                                base::msg::Aim::OpenGoal => goal,
                            };
                            let from = behind_ball(aim);
                            (from, angle_to(from, aim).unwrap_or(pose.angle))
                        }
                        ManualOrder::WaitForBall { position } => {
                            (position, angle_to(position, ball).unwrap_or(pose.angle))
                        }
                        ManualOrder::Intercept | ManualOrder::Capture => {
                            (ball, angle_to(pose.position, ball).unwrap_or(pose.angle))
                        }
                        ManualOrder::Dribble { target } => {
                            let from = behind_ball(target);
                            (from, angle_to(from, target).unwrap_or(pose.angle))
                        }
                        ManualOrder::Bench { command } if command.halt => stay,
                        // In the robot's own frame, x forwards: a second of it ahead.
                        ManualOrder::Bench { command } => (
                            pose.position + Vec2::from_angle(pose.angle.rad()).rotate(command.velocity),
                            pose.angle + command.target_angle,
                        ),
                    },
                };
                let to = target - pose.position;
                let step = to.clamp_length_max(SPEED * dt);
                let turn = (facing - pose.angle).rad().clamp(-TURN * dt, TURN * dt);
                *pose = Pose {
                    position: pose.position + step,
                    angle: pose.angle + Angle::from_rad(turn),
                    velocity: step / dt,
                };
            }
        }
    }

    fn world(&self, seconds: f32, time: Timestamp, id: u64) -> WorldFrame {
        let mut world = WorldFrame { id, time, field: FieldGeometry::DIVISION_B, ..Default::default() };
        let roi = self.stack.store.value().vision.roi;
        for team in TeamColor::BOTH {
            for (robot, pose) in self.poses[team.index()].iter().enumerate() {
                // One robot leaves the field for a while.
                if robot == 4 && team == TeamColor::Blue && (18.0..24.0).contains(&(seconds % CYCLE)) {
                    continue;
                }
                if !roi.contains(pose.position) {
                    continue;
                }
                let state = RobotState {
                    position: pose.position,
                    velocity: pose.velocity,
                    angle: pose.angle,
                    angular_velocity: 0.5,
                    last_seen: time,
                    quality: 1.0,
                };
                world.robots[team.index()].insert(RobotId::from_index(robot), state);
            }
        }
        let ball = ball_at(seconds);
        let velocity = (ball_at(seconds + 0.01) - ball) * 100.0;
        let seen = roi.contains(ball.truncate());
        world.ball =
            seen.then(|| BallState { position: ball, velocity, last_seen: time, ..Default::default() });
        let game = game_at(seconds);
        let since = time - Duration::from_secs_f32(seconds % 1.0);
        world.referee.set_game(game, since);
        world.referee.positive_half = TeamColor::Blue;
        world
    }

    /// Records every switched debug site, when the set is another than the one recorded last.
    fn record_sites(&mut self, time: Timestamp) -> Result<(), Error> {
        let (version, records) = self.sites_recorded;
        if version != self.stack.sites_version {
            let switch =
                |site: &record::buffer::Override| shell::Override { site: site.site, enabled: site.enabled };
            let sites = shell::Sites { switched: self.stack.sites.iter().map(switch).collect() };
            self.writer.message(Module::Shell as u8, None, records, time, &sites)?;
            self.sites_recorded = (self.stack.sites_version, records + 1);
        }
        Ok(())
    }

    /// Records what the people said and what the robots reported, when either differs from
    /// what was recorded last. Returns the numbers of the two values this tick uses.
    fn people_and_robots(
        &mut self,
        team: TeamColor,
        world: &WorldFrame,
        time: Timestamp,
    ) -> Result<Used, Error> {
        let operator = self.stack.operator(team);
        let log = &mut self.teams[team.index()];
        if log.operator != Some(operator) {
            self.writer.message(Module::Shell as u8, Some(team), log.operators, time, &operator)?;
            log.operator = Some(operator);
            log.operators += 1;
        }
        if time >= log.next_feedback {
            log.next_feedback = time + FEEDBACK_PERIOD;
            let seconds = (time - self.start).as_secs_f64() as f32;
            let feedback = feedback(team, world, seconds, time);
            if log.feedback != Some(feedback) {
                self.writer.message(Module::Shell as u8, Some(team), log.feedbacks, time, &feedback)?;
                log.feedback = Some(feedback);
                log.feedbacks += 1;
            }
        }
        let last = |count: u64| count.saturating_sub(1)..count;
        Ok(Used { manual: last(log.operators), feedback: last(log.feedbacks) })
    }

    /// What goes to the robots of one team, and who says so.
    fn arbitrate(&self, team: TeamColor, world: &WorldFrame, time: Timestamp) -> Arbitrated {
        let mut out =
            Arbitrated { commands: Commands { team, time, ..Default::default() }, ..Default::default() };
        let game = world.referee.game;
        for id in RobotId::all() {
            let (owner, halt) = self.stack.rule(team, id, game, time);
            out.owners[id.index()] = owner;
            out.overruled[id.index()] = halt;
            let pose = self.poses[team.index()].get(id.index());
            let bench = match self.stack.order(team, id) {
                Some(ManualOrder::Bench { command }) => Some(command),
                _ => None,
            };
            let command = match (halt, bench, pose) {
                (Some(_), ..) => RobotCommand { discharge: true, ..RobotCommand::HALT },
                (None, Some(command), _) => command,
                (None, None, Some(_)) if owner == CommandOwner::Ai && game == GameState::Halt => {
                    RobotCommand::HALT
                }
                (None, None, Some(pose)) => RobotCommand {
                    halt: false,
                    velocity: pose.velocity,
                    angle: pose.angle,
                    target_angle: pose.angle,
                    ..RobotCommand::HALT
                },
                // Nobody thought of a robot that is not there.
                (None, None, None) => {
                    out.overruled[id.index()] = Some(shell::HaltCause::NoCommand);
                    RobotCommand::HALT
                }
            };
            out.commands.robots.insert(id, command);
        }
        out
    }
}

/// The numbers of the operator and feedback messages a tick used.
#[derive(Default)]
struct Used {
    manual: std::ops::Range<u64>,
    feedback: std::ops::Range<u64>,
}

/// The direction from one point to another, unless they are the same point.
fn angle_to(from: Vec2, to: Vec2) -> Option<Angle> {
    let along = to - from;
    (along.length_squared() > 1.0).then(|| Angle::from_rad(along.y.atan2(along.x)))
}

/// What the robots of one team report about themselves.
fn feedback(team: TeamColor, world: &WorldFrame, seconds: f32, time: Timestamp) -> Feedback {
    let mut feedback = Feedback { team, ..Feedback::default() };
    let ball = world.ball.map(|ball| ball.position);
    for (id, robot) in world.team(team).iter() {
        let n = id.index() as f32;
        let near =
            ball.is_some_and(|ball| ball.z < 100.0 && ball.truncate().distance(robot.position) < 150.0);
        // Batteries run down at different rates, and one robot's is nearly empty.
        let battery =
            24.9 - 0.25 * n - seconds * (0.0008 + 0.0002 * n) - if id.index() == 5 { 2.6 } else { 0.0 };
        let charging = (seconds + n * 1.3) % 11.0 < 1.5;
        let speed = robot.velocity.length() / 40.0;
        let dribbler = if near { Motor { target: 80.0, actual: 71.0 } } else { Motor::default() };
        let wheel = |wheel: usize| {
            let target =
                speed * (0.9 + 0.1 * wheel as f32) * if wheel.is_multiple_of(2) { 1.0 } else { -1.0 };
            Motor { target, actual: target * 0.93 }
        };
        let mut motors = base::FixedVec::new();
        // Four wheels and the dribbler are what it holds.
        let _ = motors.extend_from_slice(&[wheel(0), wheel(1), wheel(2), wheel(3), dribbler]);
        let report = RobotFeedback {
            time,
            ball_contact: near,
            ir_blocked: Some(near),
            dribbler_force: Some(if near { 1.8 } else { 0.0 }),
            battery: Some((battery * 20.0).round() / 20.0),
            temperature: Some(((38.0 + 2.0 * n + seconds * 0.01) * 2.0).round() / 2.0),
            imu: None,
            kicker: Some(Kicker {
                state: if charging { KickerState::Charging } else { KickerState::Charged },
                voltage: if charging { 140.0 } else { 220.0 },
                // One board has a fault that it names.
                fault: id.index() == 2,
                faults: base::msg::KickerFaults { charge_timeout: id.index() == 2, ..Default::default() },
            }),
            motors,
        };
        feedback.robots.insert(id, report);
    }
    feedback
}

/// Runs one tick of a fake module and records it.
#[allow(clippy::too_many_arguments)]
fn tick(
    writer: &mut Writer,
    ticker: &mut Ticker,
    known: &mut Sites,
    stack: &mut Stack,
    time: Timestamp,
    world: &WorldFrame,
    config_version: u64,
    used: Used,
    emit: impl FnOnce(Option<TeamColor>),
) -> Result<(), Error> {
    // Blue defends +x here, so its AI sees the field turned, as the real one will.
    let mirror = ticker.team == Some(TeamColor::Blue);
    if ticker.filtered != stack.sites_version {
        ticker.buffer.filter = Filter::new(&stack.sites);
        ticker.filtered = stack.sites_version;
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
        manual: used.manual,
        feedback: used.feedback,
        ..Default::default()
    };
    writer.tick(&record, ticker.buffer.as_bytes())?;
    if !ticker.buffer.sites().is_empty() {
        writer.sites(&record, ticker.buffer.sites())?;
        known.add(ticker.buffer.sites());
        ticker.buffer.forget_sites();
        // The sites that are off by default are switched on as if somebody had asked for
        // each of them, so that the demo shows them. A person can switch them off again.
        let off = known
            .iter()
            .filter(|(_, site)| !site.kind.on_by_default() && site.kind != SiteKind::Log(log::Level::Trace));
        off.for_each(|(site, _)| stack.show_site(site));
    }
    ticker.buffer.clear();
    ticker.index += 1;
    ticker.next += ticker.period;
    Ok(())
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
    Vec3::new(x, y, (0.5 * base::ball::GRAVITY * hop * (0.8 - hop)).max(0.0))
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
    let mut demo = Demo::create(dir, start, false)?;
    demo.run(start + Duration::from_secs_f64(seconds))?;
    demo.writer.close();
    Ok(())
}

/// Writes a finished session as [`write`] does, and lets `step` give the made-up stack orders
/// ten times a second. It is told the seconds since the start and the time.
#[cfg(test)]
pub(crate) fn write_with(
    dir: &Path,
    start: Timestamp,
    seconds: f64,
    mut step: impl FnMut(&mut Stack, f64, Timestamp),
) -> Result<(), Error> {
    let mut demo = Demo::create(dir, start, false)?;
    for tenth in 0..(seconds * 10.0) as i64 {
        let now = start + Duration::from_millis(tenth * 100);
        demo.run(now)?;
        step(&mut demo.stack, tenth as f64 / 10.0, now);
    }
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
    /// The control port of the made-up stack.
    pub port: u16,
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
    let mut demo = Demo::create(&dir, now - PREROLL, true).map_err(failed)?;
    demo.run(now).map_err(failed)?;
    demo.hand_over_config();
    let port = demo.stack.port().unwrap_or_default();
    let stop = Arc::new(AtomicBool::new(false));
    let thread = {
        let stop = Arc::clone(&stop);
        std::thread::Builder::new().name("demo".into()).spawn(move || {
            let began = Instant::now();
            while !stop.load(Ordering::Relaxed) && began.elapsed() < LIVE_LIMIT {
                let until = now + Duration::from_secs_f64(began.elapsed().as_secs_f64());
                demo.stack.poll(until);
                // A full disk ends the demo; the viewer shows the session as it is.
                if demo.run(until).is_err() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
            demo.writer.close();
        })?
    };
    Ok(Live { dir, port, stop, thread: Some(thread) })
}
