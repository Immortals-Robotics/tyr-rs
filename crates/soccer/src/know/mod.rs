//! What the AI works out about the game once per tick, before any play, role or tactic
//! looks at it.

pub mod attack;
pub mod defense;
pub mod intercept;
pub mod open_angle;
pub mod receive;
pub mod threats;
pub mod zones;

use base::geom::Segment;
use base::{FixedVec, MAX_ROBOTS, Record, RobotId, Vec2};
use config::Config as ConfigDerive;

use crate::ctx::Ctx;

#[derive(ConfigDerive, Clone, PartialEq, Debug)]
pub struct Cfg {
    pub zones: zones::Cfg,
    pub defense: defense::Cfg,
    pub intercept: intercept::Cfg,
    pub receive: receive::Cfg,
    pub attack: attack::Cfg,
}

/// One tick's knowledge. Built by [`update`] and read-only from then on.
#[derive(Clone, Copy, Debug)]
pub struct Know {
    /// How many of our robots the AI has to give roles to.
    pub own_count: usize,
    pub defense: defense::Defense,
    /// Opponents worth marking, the most dangerous first.
    pub threats: FixedVec<threats::Threat, MAX_ROBOTS>,
    pub zones: zones::Zones,
    pub attack: attack::Attack,
}

/// What knowledge remembers between ticks.
#[derive(Record, Clone, Copy, PartialEq, Debug, Default)]
#[repr(C)]
pub struct Memory {
    pub defense: defense::Memory,
    pub attack: attack::Memory,
}

/// `own_count` is the number of our robots that take roles this tick.
pub fn update(memory: &mut Memory, ctx: &Ctx<'_>, own_count: usize) -> Know {
    let defense = defense::update(&mut memory.defense, ctx);
    let threats = threats::update(ctx);
    let zones = zones::update(ctx);
    let attack = attack::update(&mut memory.attack, ctx, &zones);
    Know { own_count, defense, threats, zones, attack }
}

/// The opponent closest to the ball within `max_distance` of it: the one about to kick.
pub fn kicker_opp(ctx: &Ctx<'_>, max_distance: f32) -> Option<RobotId> {
    let ball = ctx.ball_pos();
    let near = ctx.opp().iter().map(|(id, robot)| (id, robot.position.distance(ball)));
    let (id, _) = near.filter(|(_, distance)| *distance < max_distance).min_by(|a, b| a.1.total_cmp(&b.1))?;
    Some(id)
}

/// The opponent on the field closest to `position`.
pub fn nearest_opp(ctx: &Ctx<'_>, position: Vec2) -> Option<RobotId> {
    let on_field = ctx.opp().iter().filter(|(_, robot)| ctx.field.playing_area(0.0).contains(robot.position));
    let (id, _) = on_field
        .map(|(id, robot)| (id, robot.position.distance_squared(position)))
        .min_by(|a, b| a.1.total_cmp(&b.1))?;
    Some(id)
}

/// The ball is inside one of the goals.
pub fn ball_in_goal(ctx: &Ctx<'_>) -> bool {
    let ball = ctx.ball_pos();
    let field = ctx.field;
    let behind_goal_line = ball.x.abs() > field.half_length()
        && ball.x.abs() <= field.half_length() + field.boundary_width_goal_line;
    behind_goal_line && ball.y.abs() <= field.goal_width / 2.0
}

/// An opponent within `max_distance` of `from` stands closer than `radius` to the straight
/// way from `from` to `to`.
pub fn shot_blocked(ctx: &Ctx<'_>, from: Vec2, to: Vec2, max_distance: f32, radius: f32) -> bool {
    let way = Segment::new(from, to);
    ctx.opp().iter().any(|(_, robot)| {
        robot.position.distance(from) <= max_distance && way.distance(robot.position) < radius
    })
}
