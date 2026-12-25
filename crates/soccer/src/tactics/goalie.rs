//! The goalkeeper: stands in the ball's way to the goal, dives into a shot, and clears a
//! ball that lies in our penalty area.

use base::Record;
use config::Config as ConfigDerive;

use crate::ctx::{Ctx, Me};
use crate::know::Know;
use crate::order::Order;

#[derive(ConfigDerive, Clone, PartialEq, Debug)]
pub struct Cfg {}

#[derive(Record, Clone, Copy, PartialEq, Debug, Default)]
#[repr(C)]
pub struct State {}

pub fn tick(_ctx: &Ctx<'_>, _know: &Know, me: &Me, _state: &mut State, order: &mut Order) {
    *order = Order::new(me);
}
