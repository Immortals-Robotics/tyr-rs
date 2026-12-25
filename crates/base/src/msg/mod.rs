//! The messages that flow between modules.
//!
//! Every message is a `Copy`, `repr(C)` struct of fixed size, so publishing one is a memcpy
//! and recording one needs no allocation. Distances are mm, speeds mm/s, and every
//! [`Timestamp`] is on the stack's clock: wire times are converted before they get here.
//!
//! Messages are in the league's world frame: origin at the field centre, x along the length,
//! y along the width, z up, angles counter-clockwise from +x. The soccer AI sees them
//! mirrored so that it always attacks +x; see [`WorldFrame::mirror`].

mod command;
pub mod control;
mod feedback;
mod manual;
mod mirror;
pub mod raw;
mod referee;
pub mod shell;
mod world;

pub use command::{Commands, Dribbler, Kick, RobotCommand};
pub use feedback::{Feedback, Imu, Kicker, KickerFaults, KickerState, MOTORS, Motor, RobotFeedback};
pub use manual::{Aim, CommandOwner, Facing, Manual, ManualOrder};
pub use referee::{GameState, PenaltyPhase, RefereeState};
pub use shell::{Arbitrated, HaltCause, Operator, Sites, Stop, StopLatch, StopReason};
pub use world::{BallModel, BallState, RobotState, WorldFrame};

use crate::Record;
use crate::time::{Duration, Timestamp};

/// What a module knows about time in one tick.
#[derive(Record, Clone, Copy, Debug, Default, PartialEq)]
#[repr(C)]
pub struct TickInfo {
    /// Counts up by one per tick of this module.
    pub index: u64,
    pub time: Timestamp,
    /// Time since the previous tick.
    pub dt: Duration,
}
