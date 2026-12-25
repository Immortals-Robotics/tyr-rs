//! What a robot is told to do, in physical units. The robot link turns these into device
//! units with the calibration of each robot.

use crate::Record;
use glam::Vec2;

use crate::angle::Angle;
use crate::containers::RobotArray;
use crate::ids::TeamColor;
use crate::time::Timestamp;

/// One tick's commands for one team. A robot that is not present gets no command.
#[derive(Record, Clone, Copy, Debug, Default, PartialEq)]
#[repr(C)]
pub struct Commands {
    pub team: TeamColor,
    /// The tick that produced them. The link halts the robots when it gets too old.
    pub time: Timestamp,
    pub robots: RobotArray<RobotCommand>,
}

#[derive(Record, Clone, Copy, Debug, PartialEq)]
#[repr(C)]
pub struct RobotCommand {
    /// Stop. The other fields but `discharge` are then ignored.
    pub halt: bool,
    /// With `halt`: also empty the kicker's capacitors, because people may now handle the
    /// robot. The shell sets it when it halts a robot for the referee, the emergency stop, a
    /// team that is switched off or the end of the run. A module that tells a robot to stand still leaves it false, so the
    /// robot keeps its charge and can kick as soon as it plays on.
    pub discharge: bool,
    /// mm/s, in the frame that `angle` is measured in (not the robot's own).
    pub velocity: Vec2,
    /// Where the robot faces now, by the AI's estimate. The link needs it to turn `velocity`
    /// into the robot's own frame.
    pub angle: Angle,
    /// Where the robot should face.
    pub target_angle: Angle,
    /// Stays armed for as long as it is commanded, and fires when the ball is at the kicker.
    pub kick: Kick,
    /// `None` is off.
    pub dribbler: Option<Dribbler>,
}

#[derive(Record, Clone, Copy, Debug, Default, PartialEq)]
#[repr(u8)]
pub enum Kick {
    #[default]
    None,
    /// Along the ground, leaving the robot at `speed` mm/s.
    Flat { speed: f32 },
    /// Through the air, first touching the ground `distance` mm from the kick.
    Chip { distance: f32 },
}

#[derive(Record, Clone, Copy, Debug, Default, PartialEq)]
#[repr(C)]
pub struct Dribbler {
    /// Speed of the bar's surface, mm/s. Positive pulls the ball in.
    pub speed: f32,
    /// The force to hold the ball with, in newtons.
    pub force: f32,
}

impl RobotCommand {
    /// Stops and empties the kicker's capacitors.
    pub const HALT_DISCHARGE: Self = Self { discharge: true, ..Self::HALT };

    /// Stops and keeps the kicker's charge.
    pub const HALT: Self = Self {
        halt: true,
        discharge: false,
        velocity: Vec2::ZERO,
        angle: Angle::ZERO,
        target_angle: Angle::ZERO,
        kick: Kick::None,
        dribbler: None,
    };
}

/// Halted, so a command nobody filled in is safe to send.
impl Default for RobotCommand {
    fn default() -> Self {
        Self::HALT
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_is_safe() {
        assert_eq!(RobotCommand::default(), RobotCommand::HALT);
        const { assert!(RobotCommand::HALT.halt && !RobotCommand::HALT.discharge) };
        const { assert!(RobotCommand::HALT_DISCHARGE.halt && RobotCommand::HALT_DISCHARGE.discharge) };
        assert_eq!(Kick::default(), Kick::None);
        assert!(Commands::default().robots.is_empty());
        assert!(size_of::<Commands>() <= 768, "{}", size_of::<Commands>());
    }
}
