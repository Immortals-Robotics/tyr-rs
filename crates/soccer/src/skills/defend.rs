//! Skills that keep the ball or an opponent away from our goal.

use base::msg::Kick;
use base::{RobotId, Vec2};
use config::Config as ConfigDerive;
use nav::Move;
use nav::traj::Profile;

use crate::ctx::{Ctx, Me};
use crate::order::Order;

#[derive(ConfigDerive, Clone, PartialEq, Debug)]
pub struct Cfg {}

/// Stand between the ball and our goal at the distance their free kick asks for. At their
/// kickoff the wall keeps to a fixed angle.
pub fn defence_wall(_ctx: &Ctx<'_>, me: &Me, _kickoff: bool, order: &mut Order) {
    *order = Order::new(me);
}

/// Throw the robot into the ball's way at `target`, facing the ball, with the kicker armed
/// so that the ball is cleared when it arrives. The returned move is there to switch
/// obstacles off or on.
pub fn dive<'o>(
    ctx: &Ctx<'_>,
    me: &Me,
    target: Vec2,
    profile: Profile,
    kick: Kick,
    order: &'o mut Order,
) -> &'o mut Move {
    order.look_at(me, ctx.ball_pos());
    order.kick = kick;
    order.go(target, profile)
}

/// Stand `distance` mm from `opponent` on its way to the ball, to take a pass away.
pub fn mark_to_ball(_ctx: &Ctx<'_>, me: &Me, _opponent: RobotId, _distance: f32, order: &mut Order) {
    *order = Order::new(me);
}

/// Stand `distance` mm from `opponent` on its way to our goal, to take a shot away.
pub fn mark_to_goal(_ctx: &Ctx<'_>, me: &Me, _opponent: RobotId, _distance: f32, order: &mut Order) {
    *order = Order::new(me);
}
