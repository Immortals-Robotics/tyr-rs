//! Where and when a robot can meet a moving ball.

use base::geom::Rect;
use base::msg::BallState;
use base::{Angle, Record, Vec2};
use config::Config as ConfigDerive;
use nav::traj::Profile;

use crate::ctx::{Ctx, Me};

#[derive(ConfigDerive, Clone, PartialEq, Debug)]
pub struct Cfg {}

/// A way to meet the ball.
#[derive(Record, Clone, Copy, PartialEq, Debug, Default)]
#[repr(C)]
pub struct Plan {
    /// Seconds from now until the ball is there.
    pub time: f32,
    /// How good the plan is; higher is better.
    pub objective: f32,
    /// Seconds the robot is there before the ball. Negative when it would be late.
    pub slack: f32,
    /// The ball at the meeting.
    pub ball: BallState,
    /// Where the centre of the robot has to be.
    pub destination: Vec2,
    pub facing: Angle,
}

/// Whether the ball counts as moving, given whether it did last tick: it starts to above
/// one speed and stops below a lower one.
pub fn ball_moving(_cfg: &Cfg, _was_moving: bool, _ball_speed: f32) -> bool {
    false
}

/// The best way for `me` to meet the ball with its dribbler, driving with `profile`.
/// `fallback_facing` is where to face when the ball's motion does not say. A plan close to
/// `previous` is preferred, so that the robot does not waver between two.
pub fn find_plan(
    _ctx: &Ctx<'_>,
    _me: &Me,
    _fallback_facing: Angle,
    _profile: Profile,
    _previous: Option<&Plan>,
) -> Option<Plan> {
    None
}

/// The best way for the goalkeeper to get its body into the ball's way without leaving
/// `allowed`.
pub fn find_goalie_plan(
    _ctx: &Ctx<'_>,
    _me: &Me,
    _profile: Profile,
    _allowed: Rect,
    _previous: Option<&Plan>,
) -> Option<Plan> {
    None
}
