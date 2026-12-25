//! The robot link: everything that goes to or comes from a real robot.
//!
//! Two generations of robot are in use, and each has its own protocol.
//!
//! - [`nrf`]: older robots. One UDP datagram of fixed frames goes to a radio base station
//!   (`224.5.92.5:60005`). Nothing comes back. The format was read out of TyrSharp and C++ Tyr,
//!   so where a unit is not certain the field says so.
//! - [`udp`]: newer robots. Each one broadcasts a beacon, takes a command datagram of its own
//!   and answers with status datagrams. `docs/robot-link.md` specifies it.
//!
//! All fields are in wire units. `encode` writes to the front of `out` and returns the number of
//! bytes written. `out` must have room for the type's longest encoding; a shorter one can panic. A
//! motion command that holds a NaN or an infinity is sent as a halt: the robot must not act on it.
//! `decode` never panics.

pub mod nrf;
pub mod udp;

use crate::Error;

/// Robots are numbered 0 to 15 on both links.
pub const MAX_ROBOTS: usize = 16;

fn robot_id(id: u8) -> Result<u8, Error> {
    if usize::from(id) < MAX_ROBOTS { Ok(id) } else { Err(Error::Value("robot id")) }
}
