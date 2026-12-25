//! Which of our own robots are on the network, and where.
//!
//! Robots announce themselves. [`discover`] keeps their addresses in a table, and the
//! [`Wire`](super::link::Wire) of the team that owns them sends to whoever is in it. A robot that is
//! taken out hears nothing more, and stops and discharges by its own timeouts.

use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::sync::atomic::{AtomicI64, AtomicU32, Ordering};

use ::io::discovery::{Robot, Sighting, expire, on_datagram};
use ::io::net::Error;
use ::io::udp;
use base::RobotArray;
use base::ids::{MAX_ROBOTS, RobotId};
use base::time::{Duration, Timestamp};

use super::{Count, Shared};
use crate::logging::Log;

/// The address of every robot that is there. Reading it never waits, because the team's thread
/// does so in every tick.
///
/// The other way the team's thread says when each robot last answered it, which shows that the
/// robot is there as well as a beacon does.
#[derive(Default)]
pub(super) struct Addresses {
    /// By robot id, an IPv4 address as a number, or 0.
    at: [AtomicU32; MAX_ROBOTS],
    /// By robot id, in nanoseconds, or 0.
    answered: [AtomicI64; MAX_ROBOTS],
}

impl Addresses {
    pub(super) fn get(&self, id: RobotId) -> Option<Ipv4Addr> {
        let address = self.at[id.index()].load(Ordering::Relaxed);
        (address != 0).then(|| Ipv4Addr::from_bits(address))
    }

    pub(super) fn set(&self, id: RobotId, address: Option<Ipv4Addr>) {
        self.at[id.index()].store(address.map_or(0, Ipv4Addr::to_bits), Ordering::Relaxed);
    }

    /// The robot at the address in the table has answered.
    pub(super) fn answered(&self, id: RobotId, now: Timestamp) {
        self.answered[id.index()].store(now.as_nanos(), Ordering::Relaxed);
    }

    fn last_answer(&self, id: RobotId) -> Timestamp {
        Timestamp::from_nanos(self.answered[id.index()].load(Ordering::Relaxed))
    }
}

/// What the discovery thread knows.
#[derive(Default)]
struct Known {
    robots: RobotArray<Robot>,
    /// By robot id: when a second address last claimed the id. Nobody knows which of the two is on
    /// the field, so neither is commanded. It outlasts the robot that had the id: the other one
    /// does not get it the moment the first one is not heard.
    contested: [Option<Timestamp>; MAX_ROBOTS],
}

impl Known {
    fn hear(&mut self, datagram: &[u8], from: SocketAddr, now: Timestamp) -> Result<Sighting, proto::Error> {
        let sighting = on_datagram(&mut self.robots, datagram, from, now);
        if let Ok(Sighting::Conflict(id)) = sighting {
            self.contested[id.index()] = Some(now);
        }
        sighting
    }

    /// Brings the table up to date with the robots that are known at `now`.
    fn publish(&mut self, addresses: &Addresses, now: Timestamp, silence: Duration, log: &Log) {
        // Beacons are broadcast, which Wi-Fi sends once and without asking whether it arrived.
        // What a robot answers to its commands is repeated until it arrives.
        for (id, robot) in self.robots.iter_mut() {
            robot.last_seen = robot.last_seen.max(addresses.last_answer(id));
        }
        let silent = expire(&mut self.robots, now, silence);
        for (id, contested) in RobotId::all().zip(&mut self.contested) {
            if silent & 1 << id.index() != 0 {
                log.warn(format_args!("robot {id} is gone"));
            }
            let robot = self.robots.get(id);
            if contested.is_some_and(|at| now - at > silence) {
                *contested = None;
                if let Some(robot) = robot {
                    log.info(format_args!("robot {id} at {} is the only one with its id again", robot.addr));
                }
            }
            addresses.set(id, robot.filter(|_| contested.is_none()).map(|robot| robot.addr));
        }
    }
}

/// The thread that keeps the table, until a stop.
pub(super) fn discover(shared: &Shared, addresses: &Addresses) {
    const RETRY: Duration = Duration::from_secs(1);

    let port = shared.cfg.snapshot().value.shell.network.robots.discovery_port;
    let addr = SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, port);
    let mut known = Known::default();
    let mut failing = false;
    while !shared.stopping() {
        // Another program may have the port for now, or the network may not be up.
        match udp::bind_shared(addr, Duration::from_millis(50)) {
            Ok(socket) => {
                shared.log.info(format_args!("listening for robots on port {port}"));
                failing = false;
                if let Err(error) = follow(&socket, &mut known, shared, addresses) {
                    shared.log.error(format_args!("discovery: {error}; opening it again"));
                }
            }
            Err(error) => {
                if !failing {
                    shared.log.error(format_args!("discovery: cannot listen, trying on: {error}"));
                }
                failing = true;
            }
        }
        shared.pause(RETRY);
    }
}

/// Until a stop.
fn follow(
    socket: &UdpSocket,
    known: &mut Known,
    shared: &Shared,
    addresses: &Addresses,
) -> Result<(), Error> {
    /// 15 beacons.
    const SILENCE: Duration = Duration::from_secs(3);
    /// Between two complaints about robots with the same id.
    const QUIET: Duration = Duration::from_secs(5);

    let mut complained: Option<Timestamp> = None;
    // No datagram of the robots is as long as this, so one that fills it is none of theirs.
    let mut buf = [0; 1024];
    while !shared.stopping() {
        let received = match udp::recv(socket, &mut buf) {
            Err(Error::Truncated) => {
                shared.counts.add(Count::BadBeacons, 1);
                None
            }
            received => received?,
        };
        let now = shared.clock.now();
        if let Some((len, from)) = received {
            match known.hear(&buf[..len], from, now) {
                Ok(Sighting::Known) => {}
                Ok(Sighting::New(id)) => {
                    if let Some(robot) = known.robots.get(id) {
                        shared.log.info(format_args!("robot {id} is at {}", robot.addr));
                    }
                }
                Ok(Sighting::Conflict(id)) => {
                    if complained.is_none_or(|last| now - last > QUIET) {
                        complained = Some(now);
                        let first = known.robots.get(id).map_or(Ipv4Addr::UNSPECIFIED, |robot| robot.addr);
                        shared.log.error(format_args!(
                            "two robots have the id {id}, at {first} and {}: neither is commanded \
                             until one of them is switched off",
                            from.ip()
                        ));
                    }
                }
                Err(_) => shared.counts.add(Count::BadBeacons, 1),
            }
        }
        known.publish(addresses, now, SILENCE, &shared.log);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::thread;

    use super::super::fake::FakeRobot;
    use super::super::tests::{shared, wait_until};
    use super::*;
    use crate::shell_cfg::Cfg;

    #[test]
    fn an_address_comes_back_as_it_was() {
        let addresses = Addresses::default();
        assert!(RobotId::all().all(|id| addresses.get(id).is_none()));
        let (id, address) = (RobotId::from_index(15), Ipv4Addr::new(192, 168, 4, 250));
        addresses.set(id, Some(address));
        assert_eq!(RobotId::all().filter_map(|id| addresses.get(id)).collect::<Vec<_>>(), [address]);
        assert_eq!(addresses.get(id), Some(address));
        addresses.set(id, None);
        assert_eq!(addresses.get(id), None);
    }

    const SILENCE: Duration = Duration::from_secs(3);

    fn at(ms: i64) -> Timestamp {
        Timestamp::from_nanos(1_700_000_000_000_000_000) + Duration::from_millis(ms)
    }

    /// The table after a beacon of robot 4 from each of the `senders` (the last byte of their
    /// addresses), and then some time.
    fn after(known: &mut Known, addresses: &Addresses, senders: &[u8], ms: i64) -> Option<u8> {
        let log = shared().log;
        for &sender in senders {
            let from = (Ipv4Addr::new(10, 0, 0, sender), 5669).into();
            known.hear(b"IM\x01\x01\x04", from, at(ms)).unwrap();
        }
        known.publish(addresses, at(ms), SILENCE, &log);
        addresses.get(RobotId::from_index(4)).map(|address| address.octets()[3])
    }

    /// Prevents: of two robots that are set to one id, the one that was switched on first is
    /// driven, and nobody knows whether that is the one on the field.
    #[test]
    fn two_robots_with_one_id_are_both_left_alone() {
        let (mut known, addresses) = (Known::default(), Addresses::default());
        assert_eq!(after(&mut known, &addresses, &[1], 0), Some(1));
        assert_eq!(after(&mut known, &addresses, &[1, 2], 200), None, "a second one");
        for ms in (400..5000).step_by(200) {
            assert_eq!(after(&mut known, &addresses, &[2, 1], ms), None, "{ms}");
        }
        // The second one is switched off.
        for ms in (5000..7800).step_by(200) {
            assert_eq!(after(&mut known, &addresses, &[1], ms), None, "{ms}: it may still be there");
        }
        assert_eq!(after(&mut known, &addresses, &[1], 7801), Some(1));

        // The other way round: the one that had the id goes, and the second gets it. Not at
        // once: the first may be the one on the field, with its beacons lost for a while.
        assert_eq!(after(&mut known, &addresses, &[1, 2], 8000), None);
        for ms in (8200..11_000).step_by(200) {
            assert_eq!(after(&mut known, &addresses, &[2], ms), None, "{ms}");
        }
        assert_eq!(after(&mut known, &addresses, &[], 11_001), None, "the first one is forgotten");
        for ms in (11_200..13_800).step_by(200) {
            assert_eq!(after(&mut known, &addresses, &[2], ms), None, "{ms}");
        }
        assert_eq!(after(&mut known, &addresses, &[2], 13_801), Some(2));
        // Had the first one come back in that time, they would be two again.
        assert_eq!(after(&mut known, &addresses, &[1], 14_000), None);
    }

    /// Prevents: a crowded network loses 15 beacons in a row, and a robot that plays and answers
    /// is halted in the middle of the game.
    #[test]
    fn a_robot_that_answers_is_there() {
        let (mut known, addresses) = (Known::default(), Addresses::default());
        let id = RobotId::from_index(4);
        assert_eq!(after(&mut known, &addresses, &[1], 0), Some(1));
        for ms in (10..10_000).step_by(10) {
            addresses.answered(id, at(ms));
            assert_eq!(after(&mut known, &addresses, &[], ms), Some(1), "{ms}");
        }
        assert_eq!(after(&mut known, &addresses, &[], 12_990), Some(1));
        assert_eq!(after(&mut known, &addresses, &[], 12_991), None, "3 s after its last answer");
    }

    #[test]
    fn the_table_follows_the_beacons() {
        let mut cfg = Cfg::default();
        let free = UdpSocket::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        cfg.shell.network.robots.discovery_port = free;
        let (shared, addresses) = (Arc::new(shared()), Arc::new(Addresses::default()));
        shared.cfg.publish(cfg);
        let thread = thread::spawn({
            let (shared, addresses) = (shared.clone(), addresses.clone());
            move || discover(&shared, &addresses)
        });
        let ids = [4, 11].map(RobotId::from_index);
        let robots = ids.map(|id| FakeRobot::start(id.get()));
        let there = || ids.map(|id| addresses.get(id));
        let here = Some(Ipv4Addr::LOCALHOST);
        robots[0].announce(Some(free));
        wait_until("the first is there", || there() == [here, None]);
        robots[1].announce(Some(free));
        wait_until("both are there", || there() == [here, here]);
        robots[0].announce(None);
        wait_until("the first is gone", || there() == [None, here]);
        robots[0].announce(Some(free));
        wait_until("it is back", || there() == [here, here]);
        assert_eq!(RobotId::all().filter(|&id| addresses.get(id).is_some()).count(), 2);

        let bad = shared.counts.0[Count::BadBeacons as usize].load(Ordering::Relaxed);
        assert_eq!(bad, 0);
        let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        for datagram in [&b"RBCN\x03"[..], b"IM\x01\x01\x10", &[1; 200]] {
            socket.send_to(datagram, (Ipv4Addr::LOCALHOST, free)).unwrap();
        }
        wait_until("they are counted", || {
            shared.counts.0[Count::BadBeacons as usize].load(Ordering::Relaxed) == 3
        });
        assert_eq!(there(), [here, here]);
        shared.stop.store(true, Ordering::Release);
        thread.join().unwrap();
    }
}
