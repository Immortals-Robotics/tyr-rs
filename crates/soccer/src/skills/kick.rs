//! Skills that put the robot behind the ball and kick it.

use base::msg::Kick;
use base::{Angle, Vec2};
use config::Config as ConfigDerive;

use crate::ctx::{Ctx, Me};
use crate::know::open_angle::CenterFilter;
use crate::order::Order;

#[derive(ConfigDerive, Clone, PartialEq, Debug)]
pub struct Cfg {}

/// Get behind the ball and kick it in the direction `angle`. `keeper` is for the
/// goalkeeper, which may enter our penalty area and stays closer to the ball.
pub fn kick_ball(_ctx: &Ctx<'_>, me: &Me, _angle: Angle, _kick: Kick, _keeper: bool, order: &mut Order) {
    *order = Order::new(me);
}

/// Redirect a ball that is rolling towards the robot without stopping it. With a `target`
/// the ball is sent there; without one it goes into the widest gap of the opponent's goal,
/// and `filter` smooths where that is.
pub fn one_touch(
    _ctx: &Ctx<'_>,
    me: &Me,
    _filter: &mut CenterFilter,
    _target: Option<Vec2>,
    _kick: Kick,
    order: &mut Order,
) {
    *order = Order::new(me);
}

/// Take the ball on the dribbler, turn with it until the robot faces `angle`, then kick.
pub fn turn_and_shoot(_ctx: &Ctx<'_>, me: &Me, _angle: Angle, _kick: Kick, order: &mut Order) {
    *order = Order::new(me);
}

/// Push the ball in the direction `direction` with the dribbler.
pub fn dribble_to(_ctx: &Ctx<'_>, me: &Me, _direction: Angle, order: &mut Order) {
    *order = Order::new(me);
}

/// The last step of circling the ball: drive into it and kick. `away_from` is the direction
/// from the kick's target to the ball, so the robot faces the opposite way.
pub fn circle_kick(_ctx: &Ctx<'_>, me: &Me, _away_from: Angle, _kick: Kick, order: &mut Order) {
    *order = Order::new(me);
}
