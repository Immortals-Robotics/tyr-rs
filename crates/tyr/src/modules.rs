//! The one place where the shell calls module code.
//!
//! **What is here now are stand-ins.** They filter nothing and play nothing: they exist so that
//! the pipeline, the drivers and the recording could be built and tested before the modules.
//! The `vision` crate replaces [`see`], `referee` replaces [`obey`], and `soccer` with `nav` replaces
//! [`think`]. The types that the drivers see have the shape the real modules need, so only this
//! file changes then. (With hot reload, `think` becomes the call through the function table.)
//!
//! Like the real ones they are pure: the same calls give the same results, on any number of
//! workers. And what a driver hands them shows in what they make, the step, the index and the
//! feedback too, so that a replay that gets one of them wrong gives other outputs.

use base::ids::{RobotId, TeamColor};
use base::msg::raw::{self, Command};
use base::msg::{
    BallState, Commands, Dribbler, Facing, Feedback, GameState, Manual, ManualOrder, RefereeState,
    RobotCommand, RobotState, TickInfo, WorldFrame,
};
use base::time::{Duration, Timestamp};
use base::{Angle, RobotArray, Vec2};
use bumpalo::Bump;
use jobs::Jobs;
use record::buffer::Buffer;
use record::{Color, draw, log, plot};

use crate::shell_cfg::Cfg;

/// The stand-in for vision panics when this camera sends a frame, so that tests can see what a
/// panic does. The real modules have nothing like it.
pub const PANIC_CAMERA: u32 = u32::MAX;
/// The same for the referee, on a packet with this `command_counter`.
pub const PANIC_COUNTER: u32 = u32::MAX;

#[derive(Default)]
pub struct Vision {
    world: WorldFrame,
}

pub struct VisionInput<'a> {
    pub tick: TickInfo,
    /// Oldest first.
    pub frames: &'a [raw::CameraFrame],
    /// The newest in this step, if there was one.
    pub geometry: Option<&'a raw::Geometry>,
}

/// Two modules run in perception, and each has a tick record with its own debug items.
pub struct PerceptionDebug {
    pub vision: Buffer,
    pub referee: Buffer,
}

/// Every robot and the ball are where they were last detected, and a robot moves as fast as that
/// changed over the step. Everything in `out` is overwritten but the `id`, which the pipeline
/// counts, and the referee's state, which [`obey`] makes.
pub fn see(state: &mut Vision, input: &VisionInput<'_>, _cfg: &Cfg, _jobs: &mut Jobs, out: &mut WorldFrame) {
    let world = &mut state.world;
    let before = world.robots;
    // Half of it on odd ticks, for the index to show.
    let quality = if input.tick.index.is_multiple_of(2) { 1.0 } else { 0.5 };
    if let Some(geometry) = input.geometry {
        world.field = geometry.field;
    }
    for frame in input.frames {
        assert!(frame.camera != PANIC_CAMERA, "a test asked vision to panic");
        // As if the packet took no time to get here.
        let age = frame.sent - frame.captured;
        let captured = (frame.arrival - age).min(frame.arrival);
        world.time = world.time.max(captured);
        if let Some(ball) = frame.balls.first() {
            world.ball = Some(BallState {
                position: ball.position.extend(0.0),
                last_seen: captured,
                ..BallState::default()
            });
        }
        for (robots, detections) in world.robots.iter_mut().zip(&frame.robots) {
            for seen in detections {
                let angle = seen.angle.or(robots.get(seen.id).map(|robot| robot.angle));
                let robot = RobotState {
                    position: seen.position,
                    angle: angle.unwrap_or_default(),
                    last_seen: captured,
                    quality,
                    ..RobotState::default()
                };
                robots.insert(seen.id, robot);
            }
        }
    }
    let dt = input.tick.dt.as_secs_f32();
    for (robots, before) in world.robots.iter_mut().zip(&before) {
        for (id, robot) in robots.iter_mut() {
            if let Some(before) = before.get(id)
                && dt > 0.0
            {
                robot.velocity = (robot.position - before.position) / dt;
            }
        }
    }
    log::info!("{} frames", input.frames.len());
    let ball = world.ball.map_or(Vec2::ZERO, |ball| ball.position.truncate());
    draw::circle(ball, world.ball_model.radius, Color::ORANGE);
    *out = WorldFrame { id: out.id, referee: out.referee, ..*world };
}

#[derive(Default)]
pub struct Referee {
    state: RefereeState,
    /// Arrival of the newest packet.
    heard: Option<Timestamp>,
}

pub struct RefereeInput<'a> {
    pub tick: TickInfo,
    /// Oldest first.
    pub packets: &'a [raw::Referee],
    /// Where vision sees the ball in this step, or saw it before when it panicked in this one.
    pub ball: Option<BallState>,
}

/// The newest command is the state of the game.
pub fn obey(referee: &mut Referee, input: &RefereeInput<'_>, _cfg: &Cfg, out: &mut RefereeState) {
    const SILENCE: Duration = Duration::from_secs(1);
    let Referee { state, heard } = referee;
    let now = input.tick.time;
    if let Some(packet) = input.packets.last() {
        assert!(packet.command_counter != PANIC_COUNTER, "a test asked the referee to panic");
        let game = match packet.command {
            Command::Halt => GameState::Halt,
            Command::NormalStart | Command::ForceStart => GameState::Running,
            _ => GameState::Stop,
        };
        state.set_game(game, now);
        state.positive_half = packet.positive_half.unwrap_or(state.positive_half);
        state.action_time_left = packet.action_time_left;
        state.goalkeepers = packet.goalkeepers;
        state.max_robots = packet.max_robots;
        *heard = Some(packet.arrival);
    }
    if heard.is_some_and(|heard| now - heard > SILENCE) {
        state.set_game(GameState::Lost, now);
    }
    log::info!("{} packets, {:?}, ball {}", input.packets.len(), state.game, input.ball.is_some());
    *out = *state;
}

/// The state of soccer and nav for one team.
#[derive(Default)]
pub struct Ai {
    ticks: u64,
}

pub struct AiInput<'a> {
    pub tick: TickInfo,
    pub team: TeamColor,
    /// Turned so that `team` attacks +x.
    pub world: &'a WorldFrame,
    /// Turned the same way.
    pub manual: &'a Manual,
    /// Whether to play. When false the AI is switched off and only carries out the orders in
    /// `manual`: it gives the robots without one neither a role nor a command, and the arbiter
    /// halts them. `false` comes only with an order to carry out.
    pub play: bool,
    pub feedback: &'a Feedback,
}

/// One tick. `commands` comes in empty. `arena` was reset and is only for this tick.
///
/// Robots with a `GoTo` drive straight there and all others halt. Without `play` the robots that
/// nobody holds get no command. The dribbler, also that of a robot that halts, tells what the tick
/// was given; it is far too slow and weak to move anything.
///
/// # Panics
/// On a `GoTo` to a place that is not finite, so that tests can see what a panic does. The real
/// AI must ignore such an order. (The arbiter halts that robot either way.)
pub fn think(
    state: &mut Ai,
    input: &AiInput<'_>,
    _cfg: &Cfg,
    jobs: &mut Jobs,
    arena: &Bump,
    commands: &mut Commands,
) {
    #[derive(Clone, Copy)]
    struct Plan {
        id: RobotId,
        robot: RobotState,
        command: RobotCommand,
    }
    state.ticks += 1;
    let robots: &RobotArray<RobotState> = input.world.team(input.team);
    let ours = robots.iter().filter(|(id, _)| input.play || input.manual.orders.get(*id).is_some());
    let plans = ours.map(|(id, &robot)| Plan { id, robot, command: RobotCommand::HALT });
    // A `Vec` that is dropped gives its memory back. Most of what a real tick puts here does not.
    let plans = bumpalo::collections::Vec::from_iter_in(plans, arena).into_bump_slice_mut();
    jobs.for_each(plans, |_, plan| {
        if let Some(ManualOrder::GoTo { target, facing }) = input.manual.orders.get(plan.id) {
            assert!(target.is_finite(), "robot {} was sent to {target}", plan.id);
            plan.command = go_to(&plan.robot, *target, *facing);
        }
        let contact = input.feedback.robots.get(plan.id).is_some_and(|robot| robot.ball_contact);
        let odd = !input.tick.index.is_multiple_of(2);
        plan.command.dribbler = Some(Dribbler {
            speed: input.tick.dt.as_millis_f32(),
            force: f32::from(u8::from(contact)) + 0.5 * f32::from(u8::from(odd)),
        });
    });
    for plan in &*plans {
        commands.robots.insert(plan.id, plan.command);
        if let Some(ManualOrder::GoTo { target, .. }) = input.manual.orders.get(plan.id) {
            draw::arrow(plan.robot.position, *target, Color::GREEN);
        }
    }
    plot!("commanded robots", commands.robots.len() as f32);
    log::info!("tick {} with {} robots", state.ticks, plans.len());
}

fn go_to(robot: &RobotState, target: Vec2, facing: Facing) -> RobotCommand {
    /// mm/s.
    const MAX_SPEED: f32 = 1000.0;
    /// 1/s.
    const GAIN: f32 = 2.0;
    let way = target - robot.position;
    let target_angle = match facing {
        Facing::Angle { angle } => angle,
        Facing::Point { point } if point == robot.position => robot.angle,
        Facing::Point { point } => Angle::from_vec(point - robot.position),
    };
    RobotCommand {
        halt: false,
        velocity: (way * GAIN).clamp_length_max(MAX_SPEED),
        angle: robot.angle,
        target_angle,
        ..RobotCommand::HALT
    }
}
