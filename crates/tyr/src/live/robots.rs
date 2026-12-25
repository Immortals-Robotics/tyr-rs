//! Which of our own robots are on the network, and where.
//!
//! Robots announce themselves. [`discover`] keeps their addresses in a table, and the
//! [`Wire`](super::link::Wire) of the team that owns them sends to whoever is in it. A robot that is
//! taken out hears nothing more, and stops by its own timeout.

use std::net::{Ipv4Addr, SocketAddrV4, UdpSocket};
use std::sync::atomic::{AtomicU32, Ordering};

use ::io::discovery::{Robot, Sighting, expire, on_datagram};
use ::io::net::Error;
use ::io::udp;
use base::RobotArray;
use base::ids::{MAX_ROBOTS, RobotId};
use base::time::{Duration, Timestamp};

use super::{Count, Shared};

/// The address of every robot that is there. Reading it never waits, because the team's thread
/// does so in every tick.
///
/// By robot id, an IPv4 address as a number, or 0.
#[derive(Default)]
pub(super) struct Addresses([AtomicU32; MAX_ROBOTS]);

impl Addresses {
    pub(super) fn get(&self, id: RobotId) -> Option<Ipv4Addr> {
        let address = self.0[id.index()].load(Ordering::Relaxed);
        (address != 0).then(|| Ipv4Addr::from_bits(address))
    }

    pub(super) fn set(&self, id: RobotId, address: Option<Ipv4Addr>) {
        self.0[id.index()].store(address.map_or(0, Ipv4Addr::to_bits), Ordering::Relaxed);
    }
}

/// The thread that keeps the table, until a stop.
pub(super) fn discover(shared: &Shared, addresses: &Addresses) {
    const RETRY: Duration = Duration::from_secs(1);

    let port = shared.cfg.snapshot().value.shell.network.robots.discovery_port;
    let addr = SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, port);
    let mut robots = RobotArray::new();
    let mut failing = false;
    while !shared.stopping() {
        // Another program may have the port for now, or the network may not be up.
        match udp::bind_shared(addr, Duration::from_millis(50)) {
            Ok(socket) => {
                shared.log.info(format_args!("listening for robots on port {port}"));
                failing = false;
                if let Err(error) = follow(&socket, &mut robots, shared, addresses) {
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
    robots: &mut RobotArray<Robot>,
    shared: &Shared,
    addresses: &Addresses,
) -> Result<(), Error> {
    /// 15 beacons.
    const SILENCE: Duration = Duration::from_secs(3);
    /// Between two warnings about robots with the same id.
    const QUIET: Duration = Duration::from_secs(5);

    let mut warned: Option<Timestamp> = None;
    let mut buf = [0; 64];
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
            match on_datagram(robots, &buf[..len], from, now) {
                Ok(Sighting::Known) => {}
                Ok(Sighting::New(id)) => {
                    if let Some(robot) = robots.get(id) {
                        shared.log.info(format_args!("robot {id} is at {}", robot.addr));
                        addresses.set(id, Some(robot.addr));
                    }
                }
                Ok(Sighting::Conflict(id)) => {
                    if warned.is_none_or(|last| now - last > QUIET) {
                        warned = Some(now);
                        shared.log.warn(format_args!(
                            "a second robot {id} at {}: two robots have the same id",
                            from.ip()
                        ));
                    }
                }
                Err(_) => shared.counts.add(Count::BadBeacons, 1),
            }
        }
        let silent = expire(robots, now, SILENCE);
        for id in RobotId::all().filter(|id| silent & 1 << id.index() != 0) {
            shared.log.warn(format_args!("robot {id} is gone"));
            addresses.set(id, None);
        }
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
