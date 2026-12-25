//! The simulator as the stack sees it: commands in, camera frames and robot feedback out, in
//! the stack's types and units.
//!
//! The rest of this crate is SI and `f64` (m, s, rad, kg). The stack is millimetres and `f32`.
//! This module is the only place where the two meet.
//!
//! ```no_run
//! use base::{Duration, Timestamp};
//! use sim::adapter::{self, Input, Link, Output, Sim};
//!
//! let start = Timestamp::ZERO;
//! let world = sim::World::new(sim::SimConfig::default(), sim::field::Division::B);
//! let mut sim = Sim::new(world, start);
//! let mut out = Output::default();
//! let link = Link::default();
//! for tick in 1..=100 {
//!     // The commands of the tick before go in; what the cameras sent since comes out.
//!     let input = Input { until: start + Duration::from_millis(10 * tick), commands: &[] };
//!     adapter::step(&mut sim, &input, &link, &mut out);
//!     for frame in &out.frames {
//!         // Perception, at `frame.arrival`.
//!     }
//! }
//! ```
//!
//! A step is deterministic: the same world, seed and inputs give the same outputs on the same
//! binary.

use base::msg::raw::{
    BallDetection, BallHints, CameraCalibration, CameraFrame, ChipModel, Geometry, RobotDetection,
    SourceTime, StraightModel,
};
use base::msg::{Commands, Feedback, Kick, RobotFeedback, RobotState};
use base::{Angle, Duration, RobotArray, TeamColor, Timestamp};

use crate::field::FieldGeometry;
use crate::params::BallParams;
use crate::rng::chance;
use crate::types::{
    Event as CoreEvent, MoveCommand, RobotCommand, RobotId, Team, TeleportBall, TeleportRobot,
};
use crate::vision::{DetectionFrame, GeometryData, VisionOutput};
use crate::world::World;

const MM_PER_M: f64 = 1000.0;

/// A world and its place on the stack's clock.
#[derive(Clone, Debug)]
pub struct Sim {
    /// The simulation itself, in SI units. Everything that this module has no function for
    /// is done here: robot specs, realism, forces, camera rigs.
    pub world: World,
    /// The stack time at which the simulation's own time is zero.
    pub start: Timestamp,
    /// The newest reply of each team's robots, indexed by [`TeamColor::index`].
    feedback: [Feedback; 2],
}

/// How a robot turns a command of the stack into what the simulated firmware takes: a speed in
/// its own frame and a turning rate.
///
/// The driver fills this from the link's configuration (`io::convert::LinkCfg`), so that a
/// robot does the same here as behind a simulator on the network. The defaults are the
/// defaults there.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Link {
    /// mm/s.
    pub max_speed: f32,
    /// rad/s.
    pub max_angular_speed: f32,
    /// Of the dribbler bar's surface, mm/s.
    pub max_dribbler_speed: f32,
    /// Of the ball as it leaves the robot, mm/s.
    pub max_kick_speed: f32,
    /// Elevation at which a chipped ball leaves the robot.
    pub chip_angle: Angle,
    /// Turning rate per radian of heading error, 1/s.
    pub turn_gain: f32,
    /// Of the dribbler bar, mm. Turns its surface speed into rpm.
    pub dribbler_radius: f32,
}

impl Default for Link {
    fn default() -> Self {
        Self {
            max_speed: 6000.0,
            max_angular_speed: 20.0,
            max_dribbler_speed: 10000.0,
            max_kick_speed: 6500.0,
            chip_angle: Angle::from_deg(45.0),
            turn_gain: 18.0 / core::f32::consts::PI,
            dribbler_radius: 7.0,
        }
    }
}

/// What one step takes.
#[derive(Clone, Copy, Debug)]
pub struct Input<'a> {
    /// The stack time to advance to. The simulation moves in whole substeps and stops at the
    /// last one that does not pass this time, so it ends up to one substep short of it. A time
    /// that is not ahead advances nothing, and neither does a world whose substep is not a
    /// length of time. The commands are sent either way.
    pub until: Timestamp,
    /// Commands that go on the radio at the start of the step, one per team. They replace
    /// what the robots of that team were doing; a robot that is on the field and has none in
    /// here is halted. A team that is not in here carries on, and its robots stop by
    /// themselves once the simulation's `command_timeout` has passed.
    ///
    /// They are sent in the order of the slice, and with packet loss that order decides
    /// which random numbers a team gets: keep it the same from step to step. Nothing checks
    /// that a team is in here once; of two for one team the later one counts.
    ///
    /// [`Commands::time`] is not looked at.
    pub commands: &'a [Commands],
}

/// What one step gives. Reuse one value across steps: its buffers keep their memory.
#[derive(Clone, Debug, Default)]
pub struct Output {
    /// The stack time the simulation has reached.
    pub time: Timestamp,
    /// The camera frames whose packets went out during the step, oldest first. Each one's
    /// `arrival` is the stack time at which a receiver would have had it.
    pub frames: Vec<CameraFrame>,
    /// The newest geometry that went out during the step. The cameras send one every second or
    /// so; [`Sim::geometry`] gives it at any time.
    pub geometry: Option<Geometry>,
    /// What the robots last reported, indexed by [`TeamColor::index`]. Robots answer commands,
    /// so a team's entry changes only in a step that has commands for it, and each
    /// [`RobotFeedback::time`] says when that was.
    ///
    /// Nothing in here gets old by itself: a team that stops sending, or whose replies get
    /// lost, keeps its last entry. The caller drops what is too old, as it does for the real
    /// link (`io::convert::expire`).
    pub feedback: [Feedback; 2],
    /// What happened during the step, in order.
    pub events: Vec<Event>,
}

/// Something notable that happened in the simulation.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Event {
    /// A robot kicked the ball.
    Kick {
        team: TeamColor,
        robot: base::RobotId,
        /// Of the ball right after the kick, mm/s.
        speed: f32,
        /// Elevation of the kick. Zero for a flat one.
        angle: Angle,
    },
    /// The ball crossed a goal line between the posts and below the crossbar.
    Goal {
        /// The team whose goal it is, by where the simulation started the teams: blue
        /// defends -x.
        conceding: TeamColor,
    },
    /// The ball crossed a touch line, or a goal line outside the goal.
    BallLeftField,
    /// A robot lost the ball from its dribbler because it moved too hard.
    DribblerSlip { team: TeamColor, robot: base::RobotId },
    /// A robot and the ball came into contact: it kicked or dribbled the ball, or the ball met any part
    /// of it. Once per contact, which is over when the ball is a centimetre clear of the circle around
    /// the robot. A kick that begins a contact comes right after its touch.
    Touch { team: TeamColor, robot: base::RobotId },
    /// Two robots that touch moved towards each other. The simulation reports it in every
    /// substep in which they do, so one collision can give several.
    Collision { a: (TeamColor, base::RobotId), b: (TeamColor, base::RobotId) },
}

/// Where everything really is, without the cameras' noise and delay.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Truth {
    /// The stack time the simulation has reached, which is the time of everything in here.
    pub time: Timestamp,
    pub ball: BallTruth,
    /// Indexed by [`TeamColor::index`]. `last_seen` is `time` and `quality` is 1.
    pub robots: [RobotArray<RobotState>; 2],
}

/// The ball of a [`Truth`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct BallTruth {
    /// Mm. `z` is the height above the ground, so a ball that lies on it has 0.
    pub position: base::Vec3,
    /// Mm/s.
    pub velocity: base::Vec3,
}

impl Sim {
    /// `start` is the stack time at which the simulation's own time is zero. A world that has
    /// run before keeps its time.
    pub fn new(world: World, start: Timestamp) -> Self {
        let feedback = TeamColor::BOTH.map(|team| Feedback { team, ..Feedback::default() });
        Self { world, start, feedback }
    }

    /// The stack time the simulation has reached.
    pub fn time(&self) -> Timestamp {
        self.start + Duration::from_nanos(nanos(self.world.time().as_nanos()))
    }

    /// The length of the substeps that [`step`] advances in.
    pub fn substep(&self) -> Duration {
        Duration::from_nanos(nanos(self.world.config().substep_time().as_nanos()).max(1))
    }

    /// The field, the cameras and the ball as the cameras announce them.
    pub fn geometry(&self) -> Geometry {
        geometry(&self.world.vision().geometry(self.world.field(), &self.world.config().ball))
    }

    /// Where the ball and the robots are right now. For tests and scoring: the stack itself
    /// only ever sees what the cameras send.
    pub fn truth(&self) -> Truth {
        let time = self.time();
        let ball = self.world.ball().state;
        let radius = self.world.config().ball.radius;
        let mut truth = Truth {
            time,
            ball: BallTruth {
                position: mm3(ball.pos - crate::types::Vec3::new(0.0, 0.0, radius)),
                velocity: mm3(ball.vel),
            },
            robots: Default::default(),
        };
        for robot in self.world.robots().values() {
            let Some((team, id)) = robot_to_stack(robot.id) else { continue };
            let state = RobotState {
                position: mm2(robot.pos),
                velocity: mm2(robot.vel),
                angle: Angle::from_rad(robot.orientation as f32),
                angular_velocity: robot.omega as f32,
                last_seen: time,
                quality: 1.0,
            };
            truth.robots[team.index()].insert(id, state);
        }
        truth
    }

    /// Puts the ball on the ground at `position` (mm), rolling at `velocity` (mm/s).
    pub fn place_ball(&mut self, position: base::Vec2, velocity: base::Vec2) {
        let radius = self.world.config().ball.radius;
        let request = TeleportBall {
            position: Some(m2(position).extend(radius)),
            velocity: Some(m2(velocity).extend(0.0)),
            roll: true,
            ..TeleportBall::default()
        };
        self.world
            .teleport_ball(request)
            .expect("a teleport with a position and no force is always possible");
    }

    /// Puts a robot at `position` (mm), at rest and facing `angle`. A robot that is not on the
    /// field is added to it.
    pub fn place_robot(&mut self, team: TeamColor, id: base::RobotId, position: base::Vec2, angle: Angle) {
        let request = TeleportRobot {
            id: robot_to_sim(team, id),
            position: Some(m2(position)),
            orientation: Some(f64::from(angle.rad())),
            velocity: Some(crate::types::Vec2::ZERO),
            angular_velocity: Some(0.0),
            present: Some(true),
            by_force: false,
        };
        self.world
            .teleport_robot(request)
            .expect("a teleport with a position and no force is always possible");
    }

    /// Takes a robot off the field. Its last feedback stays until its team's next command.
    pub fn remove_robot(&mut self, team: TeamColor, id: base::RobotId) {
        let request = TeleportRobot {
            id: robot_to_sim(team, id),
            position: None,
            orientation: None,
            velocity: None,
            angular_velocity: None,
            present: Some(false),
            by_force: false,
        };
        self.world.teleport_robot(request).expect("removing a robot is always possible");
    }
}

/// Sends the commands, advances the simulation to `input.until`, and collects what the
/// cameras and the robots sent in between.
///
/// `input.until` has to be a time the simulation can reach: this runs a substep of physics for
/// every millisecond on the way.
pub fn step(sim: &mut Sim, input: &Input<'_>, link: &Link, out: &mut Output) {
    out.frames.clear();
    out.geometry = None;
    advance(sim, input, link, |output, arrival| {
        out.frames.push(camera_frame(&output.frame, arrival));
        if let Some(data) = &output.geometry {
            out.geometry = Some(geometry(data));
        }
    });
    finish(sim, out);
}

/// [`step`] for a caller that wants the cameras' output as the simulator made it: `vision`
/// gets every capture whose packet went out during the step, oldest first, with the stack
/// time at which a receiver would have had it. `out.frames` and `out.geometry` stay empty.
///
/// `sim-net` turns the captures into the bytes of league packets this way.
pub fn step_raw(
    sim: &mut Sim,
    input: &Input<'_>,
    link: &Link,
    out: &mut Output,
    vision: impl FnMut(&VisionOutput, Timestamp),
) {
    out.frames.clear();
    out.geometry = None;
    advance(sim, input, link, vision);
    finish(sim, out);
}

fn advance(sim: &mut Sim, input: &Input<'_>, link: &Link, mut vision: impl FnMut(&VisionOutput, Timestamp)) {
    for commands in input.commands {
        send(sim, commands, link);
    }
    let substep = sim.substep();
    let mut collect = |sim: &mut Sim| {
        let arrival = sim.time();
        for output in sim.world.drain_vision() {
            vision(&output, arrival);
        }
    };
    collect(sim);
    // A world whose configured substep has no length (zero, negative, not a number) would
    // never get there, and its physics is not defined.
    if sim.world.config().substep_time().as_nanos() == 0 {
        return;
    }
    while sim.time() + substep <= input.until {
        sim.world.step();
        collect(sim);
    }
}

fn finish(sim: &mut Sim, out: &mut Output) {
    out.events.clear();
    out.events.extend(sim.world.take_events().iter().filter_map(event));
    out.time = sim.time();
    out.feedback = sim.feedback;
}

/// One radio packet to the robots of a team, and their reply. Either can get lost, as the
/// realism says.
fn send(sim: &mut Sim, commands: &Commands, link: &Link) {
    let team = team_to_sim(commands.team);
    let realism = &sim.world.config().realism;
    let (command_loss, response_loss) = (realism.robot_command_loss, realism.robot_response_loss);
    if chance(&mut sim.world.rngs_mut().packet_loss, command_loss) {
        return;
    }
    for id in base::RobotId::all() {
        let robot = RobotId::new(team, id.get());
        if sim.world.robots().contains_key(&robot) {
            let command = robot_command(commands, id, link);
            sim.world.set_robot_command(robot, command).expect("the robot exists and the command is finite");
        }
    }
    if chance(&mut sim.world.rngs_mut().packet_loss, response_loss) {
        return;
    }
    let time = sim.time();
    let feedback = &mut sim.feedback[commands.team.index()];
    feedback.robots.clear();
    for robot in sim.world.robots().values().filter(|robot| robot.id.team == team) {
        let Some((_, id)) = robot_to_stack(robot.id) else { continue };
        let report = RobotFeedback { time, ball_contact: robot.ball_contact, ..RobotFeedback::default() };
        feedback.robots.insert(id, report);
    }
}

/// Brake, kicker and dribbler off.
const HALT: RobotCommand = RobotCommand {
    movement: Some(MoveCommand::LocalVelocity { forward: 0.0, left: 0.0, angular: 0.0 }),
    kick_speed: None,
    kick_angle_deg: 0.0,
    dribbler_rpm: None,
};

/// What robot `id` does with `commands`.
///
/// A robot that has no command, is halted, or has a command with a number that is not finite
/// halts. Speeds, kick and dribbler are limited to what `link` allows.
///
/// The arithmetic is `f32` and in the order of `io::convert::sim_control`, so that a robot
/// gets the same numbers here as over the simulation protocol. This crate cannot call that
/// function (`io` is shell code, and above it), so a change there has to be repeated here and
/// in [`Link`]. A test in `sim-net` compares the two and fails until it is.
pub fn robot_command(commands: &Commands, id: base::RobotId, link: &Link) -> RobotCommand {
    let Some(command) = commands.robots.get(id).filter(|command| !command.halt) else { return HALT };
    let dribbler = command.dribbler.unwrap_or_default();
    let kick = match command.kick {
        Kick::None => 0.0,
        Kick::Flat { speed } => speed,
        Kick::Chip { distance } => distance,
    };
    let numbers = [command.velocity.x, command.velocity.y, kick, dribbler.speed, dribbler.force];
    if !numbers.iter().all(|v| v.is_finite()) {
        return HALT;
    }

    const MM: f32 = MM_PER_M as f32;
    // In `f64`, where the square of no `f32` overflows.
    let max_speed = f64::from(link.max_speed.max(0.0));
    let velocity = command.velocity.as_dvec2().clamp_length_max(max_speed).as_vec2() / MM;
    let facing = command.angle.to_vec();
    let turn = (command.target_angle - command.angle).rad() * link.turn_gain;

    let max_kick = link.max_kick_speed.max(0.0) / MM;
    let (kick_speed, kick_angle) = match command.kick {
        Kick::None => (0.0, Angle::ZERO),
        Kick::Flat { speed } => ((speed / MM).clamp(0.0, max_kick), Angle::ZERO),
        Kick::Chip { distance } => {
            // A ball launched at speed v and elevation a lands v² sin(2a) / g away.
            let sin_2a = (link.chip_angle + link.chip_angle).sin();
            // Along the ground or straight up no speed gives a distance.
            let possible = distance > 0.0 && sin_2a > 0.01;
            let gravity = crate::GRAVITY as f32;
            let speed = if possible { (gravity * distance / MM / sin_2a).sqrt().min(max_kick) } else { 0.0 };
            (speed, if speed > 0.0 { link.chip_angle } else { Angle::ZERO })
        }
    };

    let bar = core::f32::consts::TAU * link.dribbler_radius;
    let dribbler_rpm = command
        .dribbler
        .map_or(0.0, |dribbler| clamp_abs(dribbler.speed, link.max_dribbler_speed) / bar * 60.0);

    let (forward, left) = (velocity.dot(facing), velocity.dot(facing.perp()));
    let angular = clamp_abs(turn, link.max_angular_speed);
    let numbers = [forward, left, angular, kick_speed, dribbler_rpm];
    if !numbers.iter().all(|v| v.is_finite()) {
        return HALT;
    }
    RobotCommand {
        movement: Some(MoveCommand::LocalVelocity {
            forward: forward.into(),
            left: left.into(),
            angular: angular.into(),
        }),
        kick_speed: Some(f64::from(kick_speed)).filter(|&speed| speed > 0.0),
        kick_angle_deg: kick_angle.deg().into(),
        dribbler_rpm: Some(f64::from(dribbler_rpm)).filter(|&rpm| rpm > 0.0),
    }
}

/// Limits the size of `value` and keeps its sign.
fn clamp_abs(value: f32, max: f32) -> f32 {
    let max = max.max(0.0);
    value.clamp(-max, max)
}

/// One camera's frame as the stack receives it at `arrival`.
///
/// Detections beyond what a [`CameraFrame`] holds, and robots with an id that no robot can
/// have, are left out and counted in `dropped`.
///
/// This is what `io` makes of the same frame sent as a packet, for everything a simulation
/// produces by itself. It does not repeat the checks `io` runs on wire data (coordinates
/// beyond 50 m, confidences outside 0 to 1, times before zero), which only a world set up
/// with absurd numbers fails. One case is not absurd: with a `vision_delay` shorter than the
/// `vision_processing_time`, the first frames are captured before the simulation's zero.
/// `captured` is negative here; `io` refuses those frames.
pub fn camera_frame(frame: &DetectionFrame, arrival: Timestamp) -> CameraFrame {
    let source_time = |seconds: f64| SourceTime::from_nanos(Timestamp::from_secs_f64(seconds).as_nanos());
    let mut out = CameraFrame {
        camera: frame.camera_id,
        number: frame.frame_number,
        captured: source_time(frame.t_capture),
        sent: source_time(frame.t_sent),
        arrival,
        ..CameraFrame::default()
    };
    for ball in &frame.balls {
        let detection = BallDetection { position: mm2(ball.pos), confidence: ball.confidence as f32 };
        out.dropped.overflow += u32::from(!out.balls.push(detection));
    }
    for (team, robots) in [(TeamColor::Yellow, &frame.robots_yellow), (TeamColor::Blue, &frame.robots_blue)] {
        let list = &mut out.robots[team.index()];
        for robot in robots {
            let Some(id) = base::RobotId::new(robot.number.into()) else {
                out.dropped.invalid += 1;
                continue;
            };
            let detection = RobotDetection {
                id,
                position: mm2(robot.pos),
                angle: Some(Angle::from_rad(robot.orientation as f32)),
                confidence: robot.confidence as f32,
            };
            out.dropped.overflow += u32::from(!list.push(detection));
        }
    }
    out
}

/// The geometry packet as the stack receives it.
///
/// A ball model with numbers that `io` would not take from the wire is left out here too.
/// The field and the cameras are not checked as `io` checks them: it refuses a field without
/// a length, a width or a goal width, takes the division's size for a penalty area, a centre
/// circle or a line under a millimetre, and leaves out a camera that is not above the
/// ground. Here those come through as the simulator has them.
pub fn geometry(data: &GeometryData) -> Geometry {
    let mut out = Geometry { field: field_to_stack(&data.field), ..Geometry::default() };
    for camera in &data.cameras {
        let calibration = CameraCalibration { camera: camera.camera_id, position: mm3(camera.position) };
        out.cameras_dropped += u32::from(!out.cameras.push(calibration));
    }
    out.ball = ball_hints(&data.ball);
    out
}

/// The limits are those of `io::convert::geometry`, which the same numbers pass through on
/// their way from a packet.
fn ball_hints(ball: &BallParams) -> BallHints {
    // The wire has decelerations negative, and so has the simulator.
    let deceleration = |acceleration: f64| {
        let mm = (acceleration * -MM_PER_M) as f32;
        (mm > 0.0 && mm < 1e6).then_some(mm)
    };
    let straight = (|| {
        Some(StraightModel {
            slide_deceleration: deceleration(ball.acc_slide)?,
            roll_deceleration: deceleration(ball.advertised_acc_roll())?,
            k_switch: Some(ball.k_switch() as f32).filter(|&k| k > 0.0 && k < 1.0)?,
        })
    })();
    let kept = |fraction: f64| (0.0..=1.0).contains(&fraction).then_some(fraction as f32);
    let chip = (|| {
        Some(ChipModel {
            damping_xy_first_hop: kept(ball.chip_damping_xy_first_hop)?,
            damping_xy_other_hops: kept(ball.chip_damping_xy_other_hops)?,
            damping_z: kept(ball.chip_damping_z)?,
        })
    })();
    let radius = Some((ball.radius * MM_PER_M) as f32).filter(|&mm| mm > 0.0 && mm < 1000.0);
    BallHints { radius, straight, chip }
}

/// The simulator's field in the stack's units. The stack's own fields that the simulator has
/// no counterpart for keep their defaults.
///
/// Lengths are rounded to whole millimetres, which is all a geometry packet can carry, so
/// that the field is the same in the process as over the network.
pub fn field_to_stack(field: &FieldGeometry) -> base::field::FieldGeometry {
    let mm = |m: f64| (m * MM_PER_M).round() as f32;
    base::field::FieldGeometry {
        length: mm(field.length),
        width: mm(field.width),
        goal_width: mm(field.goal_width),
        goal_depth: mm(field.goal_depth),
        penalty_area_depth: mm(field.penalty_area_depth),
        penalty_area_width: mm(field.penalty_area_width),
        boundary_width: mm(field.boundary_width),
        boundary_width_goal_line: mm(field.boundary_width),
        center_circle_radius: mm(field.center_circle_radius),
        line_thickness: mm(field.line_thickness),
        ..base::field::FieldGeometry::DIVISION_A
    }
}

/// A field of the stack for the simulator. `like` gives what the stack does not describe: the
/// height of the goals and the thickness of their walls.
///
/// The simulator has one boundary width, so it takes the one at the touch lines.
pub fn field_to_sim(field: &base::field::FieldGeometry, like: &FieldGeometry) -> FieldGeometry {
    let m = |mm: f32| f64::from(mm) / MM_PER_M;
    FieldGeometry {
        length: m(field.length),
        width: m(field.width),
        goal_width: m(field.goal_width),
        goal_depth: m(field.goal_depth),
        boundary_width: m(field.boundary_width),
        penalty_area_depth: m(field.penalty_area_depth),
        penalty_area_width: m(field.penalty_area_width),
        center_circle_radius: m(field.center_circle_radius),
        line_thickness: m(field.line_thickness),
        ..*like
    }
}

/// `None` for an event of a robot that the stack has no id for.
fn event(event: &CoreEvent) -> Option<Event> {
    Some(match *event {
        CoreEvent::Kick { robot, speed, angle_deg } => {
            let (team, robot) = robot_to_stack(robot)?;
            Event::Kick {
                team,
                robot,
                speed: (speed * MM_PER_M) as f32,
                angle: Angle::from_deg(angle_deg as f32),
            }
        }
        CoreEvent::Goal { conceding } => Event::Goal { conceding: team_to_stack(conceding) },
        CoreEvent::BallLeftField => Event::BallLeftField,
        CoreEvent::DribblerSlip { robot } => {
            let (team, robot) = robot_to_stack(robot)?;
            Event::DribblerSlip { team, robot }
        }
        CoreEvent::BallTouch { robot } => {
            let (team, robot) = robot_to_stack(robot)?;
            Event::Touch { team, robot }
        }
        CoreEvent::RobotCollision { a, b } => {
            Event::Collision { a: robot_to_stack(a)?, b: robot_to_stack(b)? }
        }
    })
}

/// The stack's colour as the simulator's.
pub fn team_to_sim(team: TeamColor) -> Team {
    match team {
        TeamColor::Yellow => Team::Yellow,
        TeamColor::Blue => Team::Blue,
    }
}

/// The simulator's colour as the stack's.
pub fn team_to_stack(team: Team) -> TeamColor {
    match team {
        Team::Yellow => TeamColor::Yellow,
        Team::Blue => TeamColor::Blue,
    }
}

/// The simulator's name for a robot of the stack.
pub fn robot_to_sim(team: TeamColor, id: base::RobotId) -> RobotId {
    RobotId::new(team_to_sim(team), id.get())
}

/// `None` for a number above 15. The simulation protocol can create such a robot; the stack
/// has no id for it.
pub fn robot_to_stack(robot: RobotId) -> Option<(TeamColor, base::RobotId)> {
    Some((team_to_stack(robot.team), base::RobotId::new(robot.number.into())?))
}

fn nanos(ns: u64) -> i64 {
    i64::try_from(ns).unwrap_or(i64::MAX)
}

fn mm2(m: crate::types::Vec2) -> base::Vec2 {
    base::Vec2::new((m.x * MM_PER_M) as f32, (m.y * MM_PER_M) as f32)
}

fn mm3(m: crate::types::Vec3) -> base::Vec3 {
    base::Vec3::new((m.x * MM_PER_M) as f32, (m.y * MM_PER_M) as f32, (m.z * MM_PER_M) as f32)
}

fn m2(mm: base::Vec2) -> crate::types::Vec2 {
    mm.as_dvec2() / MM_PER_M
}
