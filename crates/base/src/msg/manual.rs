//! Control by hand, as data.

use glam::Vec2;

use super::command::{Kick, RobotCommand};
use crate::angle::Angle;
use crate::containers::RobotArray;
use crate::ids::{RobotId, TeamColor};
use crate::time::Timestamp;

/// Which robots of one team a person controls, and what they are told to do.
///
/// The GUI sends this repeatedly while it holds any robot. When `time` gets too old the
/// robots in `orders` halt; they do not go back to the AI, because a person was near them.
/// Leaving a robot out of `orders` is what gives it back.
// + Record
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[repr(C)]
pub struct Manual {
    pub team: TeamColor,
    /// When the stack received this, for the dead-man timeout.
    pub time: Timestamp,
    pub orders: RobotArray<ManualOrder>,
}

/// Points are mm.
// + Record
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[repr(u8)]
pub enum ManualOrder {
    /// Stay still.
    #[default]
    Hold,
    GoTo {
        target: Vec2,
        facing: Facing,
    },
    /// Drive to the ball and kick it.
    KickBall {
        aim: Aim,
        kick: Kick,
    },
    /// Redirect a moving ball.
    OneTouch {
        aim: Aim,
        kick: Kick,
    },
    /// Take the ball, turn with it, then kick.
    TurnAndShoot {
        aim: Aim,
        kick: Kick,
    },
    /// Receive a pass at `position`.
    WaitForBall {
        position: Vec2,
    },
    Intercept,
    Capture,
    /// Dribble the ball towards `target`.
    Dribble {
        target: Vec2,
    },
    /// Sent to the robot as it is, without the AI, so it works with no vision. With `angle`
    /// zero, `velocity` is in the robot's own frame (x forward, y left) and `target_angle`
    /// is relative to where the robot faces.
    Bench {
        command: RobotCommand,
    },
}

// + Record
#[derive(Clone, Copy, Debug, PartialEq)]
#[repr(u8)]
pub enum Facing {
    Angle { angle: Angle },
    Point { point: Vec2 },
}

// + Record
#[derive(Clone, Copy, Debug, PartialEq)]
#[repr(u8)]
pub enum Aim {
    Point {
        point: Vec2,
    },
    /// The widest gap in the opponent's goal.
    OpenGoal,
}

/// The one source that commands a robot.
// + Record
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum CommandOwner {
    #[default]
    Ai,
    /// A person picks the skill and the AI's code executes it.
    Manual,
    /// A person commands the robot directly.
    Bench,
}

impl Manual {
    /// Derived from the orders, so the owner and the order cannot disagree.
    pub fn owner(&self, id: RobotId) -> CommandOwner {
        match self.orders.get(id) {
            None => CommandOwner::Ai,
            Some(ManualOrder::Bench { .. }) => CommandOwner::Bench,
            Some(_) => CommandOwner::Manual,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_robot_has_one_owner() {
        let mut manual = Manual::default();
        assert!(RobotId::all().all(|id| manual.owner(id) == CommandOwner::Ai));
        manual.orders.insert(RobotId::from_index(2), ManualOrder::Hold);
        manual.orders.insert(RobotId::from_index(5), ManualOrder::Bench { command: RobotCommand::HALT });
        assert_eq!(manual.owner(RobotId::from_index(2)), CommandOwner::Manual);
        assert_eq!(manual.owner(RobotId::from_index(5)), CommandOwner::Bench);
        assert_eq!(manual.owner(RobotId::from_index(3)), CommandOwner::Ai);
    }
}
