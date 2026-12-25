//! The SSL simulation protocol: robot control, simulator control and their replies, with
//! ER-Force's own settings, which travel in the `custom` fields.

pub use crate::generated::sim::*;
use crate::{Error, Message as _, check};
pub use robot_move_command::Command as MoveCommand;

/// Decodes a simulator's reply to [`RobotControl`]. A reply with no errors and no feedback has no
/// bytes, so an empty packet is a valid one.
///
/// grSim sometimes answers on the same socket with a [`SimulationSyncResponse`]. One that carries
/// detections or feedback fails to decode here.
pub fn decode_feedback(buf: &[u8]) -> Result<RobotControlResponse, Error> {
    let mut reply = RobotControlResponse::default();
    decode_feedback_into(buf, &mut reply)?;
    Ok(reply)
}

/// [`decode_feedback`] into a message that is used again and again, so that a reply without errors
/// and with no more robots than the ones before it allocates nothing. After an error `reply` holds
/// something unspecified.
pub fn decode_feedback_into(buf: &[u8], reply: &mut RobotControlResponse) -> Result<(), Error> {
    reply.clear();
    reply.merge(buf).map_err(Error::Protobuf)?;
    check::scan(buf, &check::SIM_FEEDBACK)
}
