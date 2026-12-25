//! What the robots report about themselves.

use crate::Record;
use glam::Vec3;

use crate::containers::{FixedVec, RobotArray};
use crate::ids::TeamColor;
use crate::time::Timestamp;

/// Four wheels and the dribbler.
pub const MOTORS: usize = 5;

/// The newest report of every robot of one team. The link removes a robot that has stopped
/// reporting, simulated or real, so an old ball contact cannot linger.
#[derive(Record, Clone, Copy, Debug, Default, PartialEq)]
#[repr(C)]
pub struct Feedback {
    pub team: TeamColor,
    pub robots: RobotArray<RobotFeedback>,
}

/// One of our own robots reports every reading. A simulator reports `ball_contact` only, and
/// the rest is `None`.
#[derive(Record, Clone, Copy, Debug, Default, PartialEq)]
#[repr(C)]
pub struct RobotFeedback {
    /// When the newest packet of any kind arrived.
    pub time: Timestamp,
    /// The robot has the ball. The link decides this from the sensors a robot has: light
    /// barrier and dribbler force on ours, the simulator's own answer in simulation.
    pub ball_contact: bool,
    /// The light barrier in front of the kicker is interrupted.
    pub ir_blocked: Option<bool>,
    /// How hard the ball presses on the dribbler, in newtons.
    pub dribbler_force: Option<f32>,
    /// Volts.
    pub battery: Option<f32>,
    /// Of the electronics, °C.
    pub temperature: Option<f32>,
    pub imu: Option<Imu>,
    pub kicker: Option<Kicker>,
    pub motors: FixedVec<Motor, MOTORS>,
}

/// In the robot's own frame.
#[derive(Record, Clone, Copy, Debug, Default, PartialEq)]
#[repr(C)]
pub struct Imu {
    /// mm/s².
    pub acceleration: Vec3,
    /// rad/s.
    pub angular_velocity: Vec3,
}

/// rad/s. The first motor is the dribbler, the others are the wheels in the firmware's
/// numbering. For plotting one against the other.
#[derive(Record, Clone, Copy, Debug, Default, PartialEq)]
#[repr(C)]
pub struct Motor {
    pub target: f32,
    pub actual: f32,
}

/// The kicker's capacitor board.
#[derive(Record, Clone, Copy, Debug, Default, PartialEq)]
#[repr(C)]
pub struct Kicker {
    pub state: KickerState,
    /// Volts across the capacitor.
    pub voltage: f32,
    /// The board reports a fault. `faults` names it, if the board can.
    pub fault: bool,
    pub faults: KickerFaults,
}

#[derive(Record, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum KickerState {
    #[default]
    Idle,
    Charging,
    Charged,
    Discharging,
}

#[derive(Record, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(C)]
pub struct KickerFaults {
    pub invalid_command: bool,
    pub charge_timeout: bool,
    pub discharge_stuck: bool,
    /// The voltage did not drop after a kick with solenoid A.
    pub kick_a_no_drop: bool,
    /// The same for solenoid B.
    pub kick_b_no_drop: bool,
}
