//! Which of the newer robots are on the network, from the beacons they broadcast.
//!
//! The shell receives on the discovery port with [`udp::bind_shared`](crate::udp::bind_shared)
//! and feeds each datagram to [`on_datagram`]. A small buffer does: a beacon is five bytes.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use base::{Duration, RobotArray, RobotId, Timestamp};
use proto::robot::udp::Beacon;

/// Where a robot is and when it last said so.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Robot {
    pub addr: Ipv4Addr,
    pub last_seen: Timestamp,
    /// When a sender at another address last claimed the id of this robot.
    pub contested: Option<Timestamp>,
}

impl Default for Robot {
    fn default() -> Self {
        Self { addr: Ipv4Addr::UNSPECIFIED, last_seen: Timestamp::ZERO, contested: None }
    }
}

impl Robot {
    /// No other address has claimed its id within `timeout`. Of two robots with one id nobody
    /// knows which is on the field, so neither is to be commanded.
    pub fn alone(&self, now: Timestamp, timeout: Duration) -> bool {
        self.contested.is_none_or(|at| now - at > timeout)
    }
}

/// What a beacon says that was not known before.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sighting {
    /// The robot is still where it was.
    Known,
    /// This robot can be commanded from now on.
    New(RobotId),
    /// The sender claims the id of a robot that is alive at another address. The robot keeps the
    /// id, and is [contested](Robot::contested).
    Conflict(RobotId),
}

/// Takes in one datagram.
///
/// An address keeps its id until [`expire`] removes the robot. So two robots set to one id do not take
/// the commands from each other, and one that really has a new address waits for the old one to
/// expire.
pub fn on_datagram(
    robots: &mut RobotArray<Robot>,
    datagram: &[u8],
    from: SocketAddr,
    now: Timestamp,
) -> Result<Sighting, proto::Error> {
    let beacon = Beacon::decode(datagram)?;
    let id = RobotId::new(beacon.robot.into()).ok_or(proto::Error::Value("robot id"))?;
    let IpAddr::V4(addr) = from.ip() else {
        return Err(proto::Error::Value("beacon sender"));
    };
    match robots.get_mut(id) {
        Some(robot) if robot.addr != addr => {
            robot.contested = Some(now);
            Ok(Sighting::Conflict(id))
        }
        Some(robot) => {
            robot.last_seen = now;
            Ok(Sighting::Known)
        }
        None => {
            robots.insert(id, Robot { addr, last_seen: now, contested: None });
            Ok(Sighting::New(id))
        }
    }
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
    fn a_robot_is_new_once_and_keeps_its_id() {
        let mut robots = RobotArray::new();
        let mut hear = |datagram: &[u8], from, ms| on_datagram(&mut robots, datagram, from, at(ms)).unwrap();
        assert_eq!(hear(b"IM\x01\x01\x03", from(1), 0), Sighting::New(robot(3)));
        assert_eq!(hear(b"IM\x01\x01\x03", from(1), 500), Sighting::Known);
        assert_eq!(hear(b"IM\x01\x01\x07", from(2), 600), Sighting::New(robot(7)));
        // The port a beacon is sent from says nothing: a rebooted robot picks another one.
        assert_eq!(hear(b"IM\x01\x01\x03", SocketAddr::from(([10, 0, 0, 1], 1)), 700), Sighting::Known);

        // Another robot with the same id, however often it calls.
        for ms in 0..100 {
            assert_eq!(hear(b"IM\x01\x01\x03", from(9), 800 + ms), Sighting::Conflict(robot(3)));
        }
        let first = Robot { addr: Ipv4Addr::new(10, 0, 0, 1), last_seen: at(700), contested: Some(at(899)) };
        assert_eq!(robots.get(robot(3)), Some(&first));
        assert_eq!(robots.len(), 2);
        // Neither of the two is to be commanded until one of them has gone.
        assert!(!first.alone(at(899), TIMEOUT) && !first.alone(at(3899), TIMEOUT));
        assert!(first.alone(at(3900), TIMEOUT), "the second one is silent");
        assert!(robots.get(robot(7)).unwrap().alone(at(900), TIMEOUT));

        // Once the first is silent for long enough, the other one gets the id.
        assert_eq!(expire(&mut robots, at(3701), TIMEOUT), 1 << 3 | 1 << 7);
        let sighting = on_datagram(&mut robots, b"IM\x01\x01\x03", from(9), at(3702)).unwrap();
        assert_eq!(sighting, Sighting::New(robot(3)));
    }

    #[test]
    fn a_silent_robot_expires_and_can_return() {
        let mut robots = RobotArray::new();
        on_datagram(&mut robots, b"IM\x01\x01\x00", from(1), at(0)).unwrap();
        on_datagram(&mut robots, b"IM\x01\x01\x0f", from(2), at(0)).unwrap();
        on_datagram(&mut robots, b"IM\x01\x01\x0f", from(2), at(2000)).unwrap();
        assert_eq!(expire(&mut robots, at(3000), TIMEOUT), 0, "exactly the timeout is still in time");
        assert_eq!(expire(&mut robots, at(3001), TIMEOUT), 1);
        assert_eq!(expire(&mut robots, at(3001), TIMEOUT), 0, "reported once");
        assert_eq!(expire(&mut robots, at(5001), TIMEOUT), 1 << 15);
        assert!(robots.is_empty());
        assert_eq!(
            on_datagram(&mut robots, b"IM\x01\x01\x00", from(1), at(9000)).unwrap(),
            Sighting::New(robot(0))
        );
    }

    #[test]
    fn a_bad_beacon_changes_nothing() {
        let mut robots = RobotArray::new();
        on_datagram(&mut robots, b"IM\x01\x01\x01", from(1), at(0)).unwrap();
        for bad in [&b""[..], b"IM\x01\x01", b"XM\x01\x01\x01", b"IM\x01\x01\x10", b"IM\x01\x01\xff"] {
            assert!(on_datagram(&mut robots, bad, from(2), at(1)).is_err(), "{bad:?}");
        }
        let v6 = "[::1]:5669".parse().unwrap();
        assert!(on_datagram(&mut robots, b"IM\x01\x01\x01", v6, at(1)).is_err());
        assert_eq!(robots.len(), 1);
        assert_eq!(robots.get(robot(1)).unwrap().last_seen, at(0));
    }

    #[test]
    fn a_beacon_over_a_socket() {
        let listener = udp::bind_shared("127.0.0.1:0".parse().unwrap(), Duration::from_secs(5)).unwrap();
        let sender = udp::bind("127.0.0.1:0".parse().unwrap(), TIMEOUT).unwrap();
        let mut beacon = [0; Beacon::LEN];
        Beacon { robot: 4 }.encode(&mut beacon);
        sender.send_to(&beacon, listener.local_addr().unwrap()).unwrap();
        let mut buf = [0; 64];
        let (len, source) = udp::recv(&listener, &mut buf).unwrap().unwrap();
        let mut robots = RobotArray::new();
        assert_eq!(on_datagram(&mut robots, &buf[..len], source, at(0)).unwrap(), Sighting::New(robot(4)));
        assert_eq!(robots.get(robot(4)).unwrap().addr, Ipv4Addr::LOCALHOST);
    }
}
