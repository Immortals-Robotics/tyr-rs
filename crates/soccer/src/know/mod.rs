//! What the AI works out about the game once per tick, before any play, role or tactic
//! looks at it.

pub mod attack;
pub mod defense;
pub mod intercept;
pub mod open_angle;
pub mod receive;
pub mod threats;
pub mod zones;

use base::{FixedVec, MAX_ROBOTS, Record, RobotId};
use config::Config as ConfigDerive;

use crate::ctx::Ctx;

#[derive(ConfigDerive, Clone, Copy, PartialEq, Debug)]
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
    /// The robot the referee names as our goalkeeper is one of them.
    pub keeper_plays: bool,
    pub defense: defense::Defense,
    /// Opponents worth marking, the most dangerous first.
    pub threats: FixedVec<threats::Threat, MAX_ROBOTS>,
    pub zones: zones::Zones,
    pub attack: attack::Attack,
}

impl Know {
    /// How many robots a play can be made for. Only the robot the referee names can keep the goal.
    /// Without it the goalkeeper's role stays empty, and must not cost a field robot its role.
    pub fn team_size(&self) -> usize {
        self.own_count + usize::from(!self.keeper_plays)
    }
}

/// What knowledge remembers between ticks.
#[derive(Record, Clone, Copy, PartialEq, Debug, Default)]
#[repr(C)]
pub struct Memory {
    pub defense: defense::Memory,
    pub attack: attack::Memory,
}

/// `own_count` is the number of our robots that take roles this tick, and `keeper_plays`
/// whether the goalkeeper is one of them.
pub fn update(memory: &mut Memory, ctx: &Ctx<'_>, own_count: usize, keeper_plays: bool) -> Know {
    let defense = defense::update(&mut memory.defense, ctx);
    let threats = threats::update(ctx);
    let zones = zones::update(ctx);
    let attack = attack::update(&mut memory.attack, ctx, &zones);
    Know { own_count, keeper_plays, defense, threats, zones, attack }
}

/// The opponent closest to the ball within `max_distance` of it: the one about to kick.
pub fn kicker_opp(ctx: &Ctx<'_>, max_distance: f32) -> Option<RobotId> {
    let ball = ctx.ball_pos();
    let near = ctx.opp().iter().map(|(id, robot)| (id, robot.position.distance(ball)));
    let (id, _) = near.filter(|(_, distance)| *distance < max_distance).min_by(|a, b| a.1.total_cmp(&b.1))?;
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
