//! Which of the newer robots are on the network, from the beacons they broadcast.
//!
//! The shell receives on [`PORT`] with [`udp::bind_shared`](crate::udp::bind_shared) and feeds
//! each datagram to [`on_datagram`]. A small buffer does: a beacon is five bytes.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use base::{Duration, RobotArray, RobotId, Timestamp};
use proto::robot::Beacon;

/// The UDP port of the beacons.
pub const PORT: u16 = 5669;

/// Where a robot is and when it last said so.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Robot {
    pub addr: Ipv4Addr,
    pub last_seen: Timestamp,
}

impl Default for Robot {
    fn default() -> Self {
        Self { addr: Ipv4Addr::UNSPECIFIED, last_seen: Timestamp::ZERO }
    }
}

/// Takes in one datagram. Returns the robot when it is new or has moved to another address, which
/// is when a connection to it has to be opened.
///
/// Two robots set to the same id take turns here, so the caller sees one robot moving all the time.
pub fn on_datagram(
    robots: &mut RobotArray<Robot>,
    datagram: &[u8],
    from: SocketAddr,
    now: Timestamp,
) -> Result<Option<RobotId>, proto::Error> {
    let beacon = Beacon::decode(datagram)?;
    let id = RobotId::new(beacon.robot.into()).ok_or(proto::Error::Value("robot id"))?;
    let IpAddr::V4(addr) = from.ip() else {
        return Err(proto::Error::Value("beacon sender"));
    };
    let old = robots.insert(id, Robot { addr, last_seen: now });
    Ok(old.is_none_or(|old| old.addr != addr).then_some(id))
}

/// Removes the robots that have been silent for longer than `timeout` and returns them as a mask,
/// bit `i` for robot `i`. TyrSharp waits 3 s.
pub fn expire(robots: &mut RobotArray<Robot>, now: Timestamp, timeout: Duration) -> u16 {
    let before = robots.mask();
    for id in RobotId::all() {
        if robots.get(id).is_some_and(|robot| now - robot.last_seen > timeout) {
            robots.remove(id);
        }
    }
    before & !robots.mask()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::udp;

    const TIMEOUT: Duration = Duration::from_secs(3);

    fn at(ms: i64) -> Timestamp {
        Timestamp::ZERO + Duration::from_millis(ms)
    }

    fn from(last: u8) -> SocketAddr {
        SocketAddr::from(([10, 0, 0, last], 40_000 + u16::from(last)))
    }

    fn robot(id: u32) -> RobotId {
        RobotId::new(id).unwrap()
    }

    #[test]
    fn a_robot_is_new_once_and_again_when_it_moves() {
        let mut robots = RobotArray::new();
        assert_eq!(on_datagram(&mut robots, b"RBCN\x03", from(1), at(0)).unwrap(), Some(robot(3)));
        assert_eq!(on_datagram(&mut robots, b"RBCN\x03", from(1), at(500)).unwrap(), None);
        assert_eq!(on_datagram(&mut robots, b"RBCN\x07", from(2), at(600)).unwrap(), Some(robot(7)));
        assert_eq!(on_datagram(&mut robots, b"RBCN\x03", from(9), at(700)).unwrap(), Some(robot(3)));
        let expected = Robot { addr: Ipv4Addr::new(10, 0, 0, 9), last_seen: at(700) };
        assert_eq!(robots.get(robot(3)), Some(&expected));
        assert_eq!(robots.len(), 2);

        // The port a beacon is sent from says nothing: a rebooted robot picks another one.
        let other_port = SocketAddr::from(([10, 0, 0, 9], 1));
        assert_eq!(on_datagram(&mut robots, b"RBCN\x03", other_port, at(800)).unwrap(), None);
    }

    #[test]
    fn a_silent_robot_expires_and_can_return() {
        let mut robots = RobotArray::new();
        on_datagram(&mut robots, b"RBCN\x00", from(1), at(0)).unwrap();
        on_datagram(&mut robots, b"RBCN\x0f", from(2), at(0)).unwrap();
        on_datagram(&mut robots, b"RBCN\x0f", from(2), at(2000)).unwrap();
        assert_eq!(expire(&mut robots, at(3000), TIMEOUT), 0, "exactly the timeout is still in time");
        assert_eq!(expire(&mut robots, at(3001), TIMEOUT), 1);
        assert_eq!(expire(&mut robots, at(3001), TIMEOUT), 0, "reported once");
        assert_eq!(expire(&mut robots, at(5001), TIMEOUT), 1 << 15);
        assert!(robots.is_empty());
        assert_eq!(on_datagram(&mut robots, b"RBCN\x00", from(1), at(9000)).unwrap(), Some(robot(0)));
    }

    #[test]
    fn a_bad_beacon_changes_nothing() {
        let mut robots = RobotArray::new();
        on_datagram(&mut robots, b"RBCN\x01", from(1), at(0)).unwrap();
        for bad in [&b""[..], b"RBCN", b"XBCN\x01", b"RBCN\x10", b"RBCN\xff"] {
            assert!(on_datagram(&mut robots, bad, from(2), at(1)).is_err(), "{bad:?}");
        }
        let v6 = "[::1]:5669".parse().unwrap();
        assert!(on_datagram(&mut robots, b"RBCN\x01", v6, at(1)).is_err());
        assert_eq!(robots.len(), 1);
        assert_eq!(robots.get(robot(1)).unwrap().last_seen, at(0));
    }

    #[test]
    fn a_beacon_over_a_socket() {
        let listener = udp::bind_shared("127.0.0.1:0".parse().unwrap(), Duration::from_secs(5)).unwrap();
        let sender = udp::bind("127.0.0.1:0".parse().unwrap(), TIMEOUT).unwrap();
        let mut beacon = [0; Beacon::MAX_LEN];
        Beacon { robot: 4 }.encode(&mut beacon);
        sender.send_to(&beacon, listener.local_addr().unwrap()).unwrap();
        let mut buf = [0; 64];
        let (len, source) = udp::recv(&listener, &mut buf).unwrap().unwrap();
        let mut robots = RobotArray::new();
        assert_eq!(on_datagram(&mut robots, &buf[..len], source, at(0)).unwrap(), Some(robot(4)));
        assert_eq!(robots.get(robot(4)).unwrap().addr, Ipv4Addr::LOCALHOST);
    }
}
