//! The SSL simulation protocol: robot control, simulator control and their replies, with
//! ER-Force's own settings, which travel in the `custom` fields.

pub use crate::generated::sim::*;
use crate::{Error, check};
pub use robot_move_command::Command as MoveCommand;

/// Decodes a simulator's reply to [`RobotControl`]. A reply with no errors and no feedback has no
/// bytes, so an empty packet is a valid one.
///
/// grSim sometimes answers on the same socket with a [`SimulationSyncResponse`]. One that carries
/// detections or feedback fails to decode here.
pub fn decode_feedback(buf: &[u8]) -> Result<RobotControlResponse, Error> {
    if buf.is_empty() {
        return Ok(RobotControlResponse::default());
    }
    check::decode(buf, &check::SIM_FEEDBACK)
}
