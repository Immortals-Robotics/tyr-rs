//! Skills that meet a moving ball: intercept it, wait for a pass, or take a slow ball onto
//! the dribbler.

use base::{Angle, Record, Vec2};
use config::Config as ConfigDerive;

use crate::ctx::{Ctx, Me};
use crate::order::Order;

#[derive(ConfigDerive, Clone, PartialEq, Debug)]
pub struct Cfg {}

/// What [`intercept`] remembers between ticks, so that it keeps to one plan.
#[derive(Record, Clone, Copy, PartialEq, Debug, Default)]
#[repr(C)]
pub struct InterceptMem {}

/// Drive to where the ball can be met soonest and take it on the dribbler. With no way to
/// meet it, go to `fallback`, or to a point between the ball and our goal.
pub fn intercept(
    _ctx: &Ctx<'_>,
    me: &Me,
    _mem: &mut InterceptMem,
    _fallback: Option<Vec2>,
    order: &mut Order,
) {
    *order = Order::new(me);
}

/// Wait at `position` for a pass, and step into the ball's way once it comes.
pub fn wait_for_ball(_ctx: &Ctx<'_>, me: &Me, _position: Vec2, order: &mut Order) {
    *order = Order::new(me);
}

/// Take a ball that is at rest or slow onto the dribbler and hold it.
pub fn capture_ball(_ctx: &Ctx<'_>, me: &Me, order: &mut Order) {
    *order = Order::new(me);
}

/// The ball is about to hit the robot's kicker: too late to plan, time to hold the line.
/// `facing` is where the robot will face, by default where it was last told to.
pub fn has_imminent_impact(_ctx: &Ctx<'_>, _me: &Me, _facing: Option<Angle>) -> bool {
    false
}
