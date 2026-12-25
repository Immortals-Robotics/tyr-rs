//! Skills: what one robot does this tick, written into its [`Order`]. A skill is a function.
//! The few that remember something take their memory as an argument, and whoever calls them
//! keeps it.

pub mod defend;
pub mod kick;
pub mod receive;

use base::Vec2;
use config::Config as ConfigDerive;
use nav::Move;
use nav::traj::Profile;

use crate::ctx::Me;
use crate::order::Order;

#[derive(ConfigDerive, Clone, Copy, PartialEq, Debug)]
pub struct Cfg {
    pub kick: kick::Cfg,
    pub receive: receive::Cfg,
    pub defend: defend::Cfg,
}

/// A commanded speed below this is as good as standing, mm/s.
const STANDING_SPEED: f32 = 100.0;

/// Drive to `target`. The returned move is there to switch obstacles off or on; where to
/// face is the caller's to set.
pub fn go_to_point(target: Vec2, profile: Profile, order: &mut Order) -> &mut Move {
    order.go(target, profile)
}

/// Come to rest and switch the motors off: brake first while still moving, so that the
/// robot does not coast.
pub fn halt(me: &Me, brake: Profile, order: &mut Order) {
    if me.commanded.length() > STANDING_SPEED {
        *order = Order::new(me);
        order.brake(brake.accel);
    } else {
        order.halt(me);
    }
}
