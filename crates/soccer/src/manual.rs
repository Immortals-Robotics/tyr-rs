//! Control by hand: a person picks the skill, and the AI's code carries it out.

use base::msg::{Aim, Facing, ManualOrder};
use base::{Angle, Record};
use nav::{BallKeepOut, Request};

use crate::ctx::{Ctx, Me};
use crate::know::open_angle::{self, CenterFilter};
use crate::order::Order;
use crate::skills::{self, receive::InterceptMem};

/// What the skills of a robot under manual control remember.
#[derive(Record, Clone, Copy, PartialEq, Debug, Default)]
#[repr(C)]
pub struct Memory {
    intercept: InterceptMem,
    aim: CenterFilter,
}

/// One tick of `me` carrying out `manual`. Whether the robot may move at all in this game
/// state is the driver's decision, not made here.
pub fn execute(ctx: &Ctx<'_>, me: &Me, manual: &ManualOrder, memory: &mut Memory, order: &mut Order) {
    let ball = ctx.ball_pos();
    let mut aim_angle = |aim: &Aim| match *aim {
        Aim::Point { point } => Angle::from_vec(point - ball),
        Aim::OpenGoal => memory.aim.add(open_angle::to_goal(ctx, ball, Some(me.id)).center),
    };
    match manual {
        ManualOrder::Hold => {}
        ManualOrder::GoTo { target, facing } => {
            match *facing {
                Facing::Angle { angle } => order.face = angle,
                Facing::Point { point } => order.look_at(me, point),
            }
            skills::go_to_point(*target, ctx.cfg.profiles.normal, order);
        }
        ManualOrder::KickBall { aim, kick } => {
            let angle = aim_angle(aim);
            skills::kick::kick_ball(ctx, me, angle, *kick, false, order);
        }
        ManualOrder::OneTouch { aim, kick } => {
            let target = match *aim {
                Aim::Point { point } => Some(point),
                Aim::OpenGoal => None,
            };
            skills::kick::one_touch(ctx, me, &mut memory.aim, target, *kick, order);
        }
        ManualOrder::TurnAndShoot { aim, kick } => {
            let angle = aim_angle(aim);
            skills::kick::turn_and_shoot(ctx, me, angle, *kick, order);
        }
        ManualOrder::WaitForBall { position } => skills::receive::wait_for_ball(ctx, me, *position, order),
        ManualOrder::Intercept => skills::receive::intercept(ctx, me, &mut memory.intercept, None, order),
        ManualOrder::Capture => skills::receive::capture_ball(ctx, me, order),
        ManualOrder::Dribble { target } => {
            skills::kick::dribble_to(ctx, me, Angle::from_vec(*target - ball), order);
        }
        // The driver sends a bench command as it is. The AI has nothing to add.
        ManualOrder::Bench { .. } => {}
    }
    if needs_the_ball(manual) {
        reach_the_ball(order);
    }
}

fn needs_the_ball(manual: &ManualOrder) -> bool {
    match manual {
        ManualOrder::Hold | ManualOrder::GoTo { .. } | ManualOrder::Bench { .. } => false,
        ManualOrder::KickBall { .. }
        | ManualOrder::OneTouch { .. }
        | ManualOrder::TurnAndShoot { .. }
        | ManualOrder::WaitForBall { .. }
        | ManualOrder::Intercept
        | ManualOrder::Capture
        | ManualOrder::Dribble { .. } => true,
    }
}

/// A person who sends a robot to the ball means it, whatever the game state: the distance the
/// rules would ask for is dropped, and what the skill itself keeps stays.
fn reach_the_ball(order: &mut Order) {
    if let Request::Move(drive) = &mut order.drive {
        drive.ball = match drive.ball {
            BallKeepOut::Rules => BallKeepOut::Never,
            BallKeepOut::AtLeast { radius } => BallKeepOut::Exactly { radius },
            asked @ (BallKeepOut::Never | BallKeepOut::Full | BallKeepOut::Exactly { .. }) => asked,
        };
    }
}
