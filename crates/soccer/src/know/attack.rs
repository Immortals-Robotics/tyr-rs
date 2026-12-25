//! What the robot on the ball should do with it, and how much it costs each robot to be
//! that robot.

use base::msg::Kick;
use base::{MAX_ROBOTS, Record, RobotId, Vec2};
use config::Config as ConfigDerive;

use crate::ctx::Ctx;

#[derive(ConfigDerive, Clone, PartialEq, Debug)]
pub struct Cfg {}

/// What to do with the ball.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Decision {
    /// Where the ball should go.
    pub target: Vec2,
    pub kick: Kick,
    /// The target is a team mate, not the goal.
    pub is_pass: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct Attack {
    /// Seconds for each of our robots to get to the ball, by id. `None` for a robot that is
    /// not on the field.
    pub costs: [Option<f32>; MAX_ROBOTS],
    /// What each of our robots would do with the ball, by id.
    pub decisions: [Decision; MAX_ROBOTS],
}

impl Attack {
    pub fn cost(&self, id: RobotId) -> Option<f32> {
        self.costs[id.index()]
    }

    pub fn decision(&self, id: RobotId) -> Decision {
        self.decisions[id.index()]
    }
}

/// What attack knowledge remembers between ticks.
#[derive(Record, Clone, Copy, PartialEq, Debug, Default)]
#[repr(C)]
pub struct Memory {}

pub fn update(_memory: &mut Memory, ctx: &Ctx<'_>) -> Attack {
    let shoot = Decision { target: ctx.field.opp_goal(), kick: Kick::None, is_pass: false };
    let mut costs = [None; MAX_ROBOTS];
    for (id, robot) in ctx.own().iter() {
        costs[id.index()] = Some(robot.position.distance(ctx.ball_pos()) / ctx.cfg.profiles.normal.speed);
    }
    Attack { costs, decisions: [shoot; MAX_ROBOTS] }
}
