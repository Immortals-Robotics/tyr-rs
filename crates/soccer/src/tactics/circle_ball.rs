//! Going round a ball at rest until the robot is behind it, then kicking: for kickoffs, free
//! kicks and ball placement, where nothing may disturb the ball before the kick.

use base::msg::Kick;
use base::{Angle, Record};
use config::Config as ConfigDerive;

use crate::ctx::{Ctx, Me};
use crate::order::Order;

#[derive(ConfigDerive, Clone, PartialEq, Debug)]
pub struct Cfg {}

#[derive(Record, Clone, Copy, PartialEq, Debug, Default)]
#[repr(C)]
pub struct State {}

/// `away_from` is the direction from the kick's target to the ball: the side of the ball the
/// robot ends up on. With `Kick::None` the robot gets into place and waits.
pub fn tick(_ctx: &Ctx<'_>, me: &Me, _away_from: Angle, _kick: Kick, _state: &mut State, order: &mut Order) {
    *order = Order::new(me);
}
