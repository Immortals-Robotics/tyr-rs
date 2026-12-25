//! Ball placement: two robots bring the ball to the point the referee names.

use base::{Record, Vec2};
use config::Config as ConfigDerive;

use crate::ctx::{Ctx, Me};
use crate::know::Know;
use crate::order::Order;

#[derive(ConfigDerive, Clone, PartialEq, Debug)]
pub struct Cfg {}

#[derive(Record, Clone, Copy, PartialEq, Debug, Default)]
#[repr(C)]
pub struct State {}

/// Where placer `slot` (1 or 2) starts from, for the cost of the role: one on each side of
/// the ball on the line to the target.
pub fn start_position(ctx: &Ctx<'_>, slot: u8) -> Vec2 {
    let ball = ctx.ball_pos();
    let Some(target) = ctx.game.placement() else { return ball };
    let to_target = target - ball;
    if to_target.length() < 10.0 {
        return ball;
    }
    let side = if slot == 1 { 1.0 } else { -1.0 };
    ball + to_target.normalize() * (side * 2.0 * ctx.robot_radius())
}

pub fn tick(_ctx: &Ctx<'_>, _know: &Know, me: &Me, _slot: u8, _state: &mut State, order: &mut Order) {
    *order = Order::new(me);
}
