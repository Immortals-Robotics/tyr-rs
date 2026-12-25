//! The two defenders on the edge of our penalty area: each covers one half of the goal, and
//! one of them dives into a shot.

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

/// Where defender `slot` (1 or 2) stands while nothing is shot at the goal.
pub fn static_position(ctx: &Ctx<'_>, _know: &Know, slot: u8) -> Vec2 {
    let side = if slot == 1 { 1.0 } else { -1.0 };
    let area = ctx.field.own_penalty_area(ctx.robot_radius() * 2.0, 0.0);
    Vec2::new(area.max.x, side * ctx.robot_radius() * 1.5)
}

pub fn tick(_ctx: &Ctx<'_>, _know: &Know, me: &Me, _slot: u8, _state: &mut State, order: &mut Order) {
    *order = Order::new(me);
}
