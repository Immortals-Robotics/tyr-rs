//! The robot link: everything that goes to or comes from a real robot.
//!
//! Two generations of robot are in use, and each has its own protocol.
//!
//! - [`nrf`]: older robots. One UDP datagram of fixed frames goes to a radio base station
//!   (`224.5.92.5:60005`). Nothing comes back.
//! - [`zmq`]: newer robots. Each one broadcasts a [`Beacon`] over UDP (port 5669), publishes its
//!   status on TCP port 5670 (ZeroMQ PUB) and takes commands on TCP port 5671 (ZeroMQ PULL).
//!
//! The formats were read out of TyrSharp and C++ Tyr. The firmware source was not available, so
//! where a unit is not certain the field says so. All fields are in device units.
//!
//! `encode` writes to the front of `out` and returns the number of bytes written. `out` must have
//! room for the type's `MAX_LEN`; a shorter one can panic. A motion command that holds a NaN or an
//! infinity is sent as a halt: the robot must not act on it. `decode` never panics.

pub mod nrf;
pub mod zmq;

use crate::Error;

/// Robots are numbered 0 to 15 on both links.
pub const MAX_ROBOTS: usize = 16;

fn robot_id(id: u8) -> Result<u8, Error> {
    if usize::from(id) < MAX_ROBOTS { Ok(id) } else { Err(Error::Value("robot id")) }
}

/// The UDP broadcast by which a newer robot announces itself. The sender's address is the robot's.
///
/// | Bytes | Content |
/// |---|---|
/// | 0..4 | `"RBCN"` |
/// | 4 | robot id, 0 to 15 |
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Beacon {
    pub robot: u8,
}

impl Beacon {
    pub const MAX_LEN: usize = 5;
    const MAGIC: [u8; 4] = *b"RBCN";

    pub fn encode(&self, out: &mut [u8]) -> usize {
        out[..4].copy_from_slice(&Self::MAGIC);
        out[4] = self.robot;
        Self::MAX_LEN
    }

    /// Bytes after the fifth are ignored, as TyrSharp does: we do not know that no firmware sends
    /// any, and a rejected beacon is a robot that never connects.
    pub fn decode(buf: &[u8]) -> Result<Self, Error> {
        let Some((magic, &[robot, ..])) = buf.split_first_chunk() else {
            return Err(Error::Length("beacon"));
        };
        if *magic != Self::MAGIC {
            return Err(Error::Value("beacon magic"));
        }
        Ok(Self { robot: robot_id(robot)? })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn beacon_layout() {
        let mut out = [0; Beacon::MAX_LEN];
        assert_eq!(Beacon { robot: 7 }.encode(&mut out), 5);
        // `BeaconMagic = 0x5242434E`, big-endian, in `RobotDiscovery.cs`.
        assert_eq!(out, [0x52, 0x42, 0x43, 0x4e, 7]);
        assert_eq!(Beacon::decode(&out), Ok(Beacon { robot: 7 }));
    }

    #[test]
    fn beacon_rejects_bad_input() {
        assert_eq!(Beacon::decode(b""), Err(Error::Length("beacon")));
        assert_eq!(Beacon::decode(b"RBCN"), Err(Error::Length("beacon")));
        assert_eq!(Beacon::decode(b"NCBR\x01"), Err(Error::Value("beacon magic")));
        assert_eq!(Beacon::decode(b"RBCN\x10"), Err(Error::Value("robot id")));
        assert_eq!(Beacon::decode(b"RBCN\x0fmore"), Ok(Beacon { robot: 15 }));
    }
}
