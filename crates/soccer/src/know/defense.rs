//! How dangerous the ball is to our goal, for the goalkeeper and the defenders.

use base::geom::Line;
use base::{Angle, Record, Vec2};
use config::Config as ConfigDerive;

use crate::ctx::Ctx;

#[derive(ConfigDerive, Clone, PartialEq, Debug)]
pub struct Cfg {}

/// What is known about the ball and our goal this tick.
#[derive(Clone, Copy, Debug)]
pub struct Defense {
    /// The ball is in our half, with hysteresis around the halfway line.
    pub is_defending: bool,
    /// The ball rolls towards our goal line and will cross it near the goal.
    pub ball_is_goaling: bool,
    /// Where it will cross the goal line, when it rolls towards it.
    pub goal_line_hit: Option<Vec2>,
    /// Seconds until the ball is at our goal at its present speed. `f32::MAX` for a ball at
    /// rest.
    pub goal_reach_time: f32,
    /// The game state lets the goalkeeper dive and clear.
    pub dive_allowed: bool,
    pub keeper_should_dive: bool,
    pub keeper_should_clear: bool,
    /// The ball a little into the future, kept between the goal lines. Defence positions
    /// are built on this point.
    pub ball_predicted: Vec2,
    /// `ball_predicted` is in our penalty area or just outside it.
    pub ball_in_extended_area: bool,
    /// From `ball_predicted` to the middle of our goal. `None` when the two coincide.
    pub ball_to_goal: Option<Line>,
    /// Along x, from `ball_predicted` to our goal line.
    pub ball_goal_distance_x: f32,
    /// From `ball_predicted` to the middle of our goal.
    pub ball_goal_distance: f32,
    /// The direction from the middle of our goal to `ball_predicted`: zero for a ball
    /// straight in front of the goal, positive for one on the +y side.
    pub ball_bearing: Angle,
}

/// What defence knowledge remembers between ticks.
#[derive(Record, Clone, Copy, PartialEq, Debug, Default)]
#[repr(C)]
pub struct Memory {
    pub is_defending: bool,
}

pub fn update(memory: &mut Memory, ctx: &Ctx<'_>) -> Defense {
    let ball_predicted = ctx.ball_pos();
    let goal = ctx.field.own_goal();
    Defense {
        is_defending: memory.is_defending,
        ball_is_goaling: false,
        goal_line_hit: None,
        goal_reach_time: f32::MAX,
        dive_allowed: false,
        keeper_should_dive: false,
        keeper_should_clear: false,
        ball_predicted,
        ball_in_extended_area: false,
        ball_to_goal: Line::through(ball_predicted, goal),
        ball_goal_distance_x: (ball_predicted.x - goal.x).abs(),
        ball_goal_distance: ball_predicted.distance(goal),
        ball_bearing: Angle::from_vec(ball_predicted - goal),
    }
}
