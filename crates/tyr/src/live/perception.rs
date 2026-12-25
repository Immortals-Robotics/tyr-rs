//! From the sockets to a published world.
//!
//! A packet travels in a buffer of its own. All of them are allocated at the start: a receive
//! thread fills one, perception uses it up and gives it back. So nothing is allocated per packet,
//! and only the buffer's address is copied.

use std::net::{SocketAddrV4, UdpSocket};

use ::io::net::Error;
use ::io::netif::Interface;
use ::io::udp::{self, MAX_DATAGRAM};
use base::time::{Duration, Timestamp};
use jobs::Jobs;
use record::recorder::Producer;

use super::{Count, Shared};
use crate::pipeline::{
    MAX_FRAMES, PacketCounts, Perception, World, perception_packet, perception_record, perception_step,
};
use crate::safety::PanicCount;
use crate::streams::Source;
use crate::sync::{Receiver, RecvTimeoutError, Sender, queue};

pub(super) struct Packet {
    source: Source,
    arrival: Timestamp,
    len: usize,
    bytes: Box<[u8]>,
}

/// Buffers per [`Source`], 64 KB each. For vision that is 200 ms of eight cameras at 80 Hz.
const BUFFERS: [usize; 2] = [128, 32];

/// The end of a receive thread.
pub(super) struct Inlet {
    pub(super) source: Source,
    packets: Sender<Packet>,
    /// Buffers that perception has given back.
    free: Receiver<Packet>,
}

/// The end of perception.
pub(super) struct Packets {
    arrived: Receiver<Packet>,
    /// By [`Source`].
    free: [Sender<Packet>; 2],
}

pub(super) fn packets() -> ([Inlet; 2], Packets) {
    // Has room for every buffer there is, so it is never full.
    let (packets, arrived) = queue(BUFFERS.iter().sum());
    let ends = Source::ALL.map(|source| {
        let count = BUFFERS[source as usize];
        let (give, free) = queue(count);
        for _ in 0..count {
            // Ones, so that the memory is there before a packet is.
            let bytes = vec![1; MAX_DATAGRAM].into();
            give.push(Packet { source, arrival: Timestamp::ZERO, len: 0, bytes });
        }
        (Inlet { source, packets: packets.clone(), free }, give)
    });
    let [(vision, free_vision), (referee, free_referee)] = ends;
    ([vision, referee], Packets { arrived, free: [free_vision, free_referee] })
}

enum Socket {
    Multicast(udp::Receiver),
    Unicast(UdpSocket),
}

impl Socket {
    fn open(addr: SocketAddrV4) -> Result<Self, Error> {
        // How soon the thread notices a stop.
        const TIMEOUT: Duration = Duration::from_millis(50);
        if addr.ip().is_multicast() {
            udp::Receiver::open(addr, None, TIMEOUT).map(Self::Multicast)
        } else {
            udp::bind_shared(addr, TIMEOUT).map(Self::Unicast)
        }
    }

    fn socket(&self) -> &UdpSocket {
        match self {
            Self::Multicast(receiver) => &receiver.socket,
            Self::Unicast(socket) => socket,
        }
    }

    /// Joins on the network interfaces that this machine has now.
    fn follow(&mut self, interfaces: &[Interface], name: &str, shared: &Shared) {
        let Self::Multicast(receiver) = self else { return };
        if receiver.follow(interfaces) {
            log_interfaces(receiver, name, shared);
        }
    }

    fn refused(&self) -> bool {
        matches!(self, Self::Multicast(receiver) if receiver.refused())
    }
}

fn log_interfaces(receiver: &udp::Receiver, name: &str, shared: &Shared) {
    let names: Vec<_> = receiver.joined().iter().map(|interface| interface.name.as_str()).collect();
    shared.log.info(format_args!("{name}: listening on interfaces [{}]", names.join(", ")));
}

/// The thread of one socket. Cameras, the game controller and the network itself may come up long
/// after us, so nothing that goes wrong here is final.
pub(super) fn receive(shared: &Shared, inlet: Inlet, addr: SocketAddrV4) {
    const RETRY: Duration = Duration::from_secs(1);

    let Inlet { source, packets, free } = inlet;
    let (name, dropped) = match source {
        Source::Vision => ("vision", Count::VisionDropped),
        Source::Referee => ("referee", Count::RefereeDropped),
    };
    // Always one in hand, so that the socket is emptied also while perception hangs.
    let Ok(mut spare) = free.pop(Duration::ZERO) else { return };
    let mut failing = false;
    while !shared.stopping() {
        let mut socket = match Socket::open(addr) {
            Ok(socket) => socket,
            Err(error) => {
                // Once, and not with every try.
                if !failing {
                    shared.log.error(format_args!("{name}: cannot listen to {addr}, trying on: {error}"));
                }
                failing = true;
                shared.pause(RETRY);
                continue;
            }
        };
        shared.log.info(format_args!("{name}: listening to {addr}"));
        if let Socket::Multicast(receiver) = &socket {
            log_interfaces(receiver, name, shared);
        }
        failing = false;
        // The main thread looks at them, since listing them takes the system and the heap a while.
        let (mut interfaces, mut interfaces_seen) = (vec![], 0);
        let mut retry_at = shared.clock.now();
        while !shared.stopping() {
            let received = udp::recv(socket.socket(), &mut spare.bytes);
            let now = shared.clock.now();
            match received {
                Ok(Some((len, _))) => match free.pop(Duration::ZERO) {
                    Ok(next) => {
                        let full = Packet { arrival: now, len, ..std::mem::replace(&mut spare, next) };
                        packets.push(full);
                    }
                    Err(_) => shared.counts.add(dropped, 1),
                },
                Ok(None) => {}
                Err(error) => {
                    shared.log.error(format_args!("{name}: {error}; opening the socket again"));
                    failing = true;
                    shared.pause(RETRY);
                    break;
                }
            }
            if let Some(newest) = shared.interfaces.refresh(&mut interfaces_seen) {
                interfaces = newest;
                socket.follow(&interfaces, name, shared);
                retry_at = now + RETRY;
            } else if interfaces_seen > 0 && socket.refused() && now >= retry_at {
                socket.follow(&interfaces, name, shared);
                retry_at = now + RETRY;
            }
        }
    }
}

/// The thread that perceives.
pub(super) fn run(shared: &Shared, packets: Packets, mut rec: Option<Producer>) {
    /// Silence is news too: the referee module must notice that nothing comes.
    const SILENCE: Duration = Duration::from_millis(20);
    /// The most packets in one step, so that a flood cannot keep a world from being published.
    const MOST: usize = MAX_FRAMES;

    let mut cfg = shared.cfg.snapshot();
    // One frame at a time has nothing to share out. The filter may want workers one day.
    let mut jobs = Jobs::inline();
    let mut perception = Perception::new(rec.as_ref(), shared.modules);
    let mut world = World::default();
    let mut panics = PanicCount::default();
    let mut counted = PacketCounts::default();
    let mut filter_seen = 0;
    while !shared.stopping() {
        let mut wait = SILENCE;
        for _ in 0..MOST {
            match packets.arrived.pop(wait) {
                Ok(packet) => {
                    let Packet { source, arrival, len, ref bytes } = packet;
                    perception_packet(&mut perception, source, arrival, &bytes[..len], rec.as_mut());
                    packets.free[source as usize].push(packet);
                }
                Err(RecvTimeoutError::Timeout) => break,
                // Both receive threads are gone, which ends the run.
                Err(RecvTimeoutError::Disconnected) => return,
            }
            wait = Duration::ZERO;
        }
        shared.cfg.refresh(&mut cfg);
        if let Some(filter) = shared.filters.refresh(&mut filter_seen) {
            perception.debug.vision.filter = filter.clone();
            perception.debug.referee.filter = filter;
        }
        // After the packets, so that none of them arrives in the future.
        let now = shared.clock.now();
        match perception_step(&mut perception, now, now, &cfg.value, cfg.version, &mut jobs, &mut world) {
            Ok(()) => {
                world.published = Some(shared.clock.now());
                shared.world.publish(&world);
            }
            Err(panic) => {
                // Of the two it is vision's that is reported.
                let who = if perception.panicked[0] { "vision" } else { "the referee" };
                shared.tick_panicked(who, &panic, &mut panics, &cfg.value.shell.safety);
            }
        }
        perception_record(&mut perception, shared.clock.now(), rec.as_mut());
        count(shared, &perception.counts, &mut counted);
    }
}

fn count(shared: &Shared, now: &PacketCounts, before: &mut PacketCounts) {
    let kinds = [
        (now.undecodable, before.undecodable, [Count::VisionUndecodable, Count::RefereeUndecodable]),
        (now.overflow, before.overflow, [Count::VisionOverflow, Count::RefereeOverflow]),
    ];
    for (now, before, counts) in kinds {
        for source in Source::ALL {
            let i = source as usize;
            shared.counts.add(counts[i], now[i] - before[i]);
        }
    }
    *before = *now;
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;
    use std::sync::Arc;
    use std::sync::atomic::Ordering;

    use super::super::tests::{Page, shared_with_log, wait_until};
    use super::*;

    /// Prevents: a real-time thread lists the interfaces of the machine every second. It only goes by
    /// what the main thread has published.
    #[test]
    fn a_receive_thread_joins_on_what_the_main_thread_found() {
        let page = Page::default();
        let shared = Arc::new(shared_with_log(page.clone()));
        let addr = SocketAddrV4::new(Ipv4Addr::new(239, 83, 3, 1), 0);
        let ([inlet, _], _packets) = packets();
        let thread = std::thread::spawn({
            let shared = shared.clone();
            move || receive(&shared, inlet, addr)
        });
        let lines = || page.text().matches("listening on interfaces [").count();
        wait_until("it opens the socket", || lines() == 1);
        shared.interfaces.publish(vec![]);
        wait_until("it follows", || page.text().contains("listening on interfaces []"));
        let all = ::io::netif::interfaces().unwrap();
        let name = all.iter().find(|interface| interface.loopback).unwrap().name.clone();
        shared.interfaces.publish(all);
        wait_until("it follows again", || lines() == 3);
        let last = page.text().lines().rfind(|line| line.contains("listening on")).unwrap().to_string();
        assert!(last.contains(&name), "{last}");
        shared.stop.store(true, Ordering::Release);
        thread.join().unwrap();
    }
}
