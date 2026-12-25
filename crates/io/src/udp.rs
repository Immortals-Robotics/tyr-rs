//! UDP: the league's multicast streams, and plain sockets for the simulator and the robots.
//!
//! Every function hands out a plain [`UdpSocket`] with a read timeout set, so the thread that
//! owns it can look at a stop flag. Send with [`UdpSocket::send_to`].

use std::io::ErrorKind;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};

use base::Duration;
use socket2::{Domain, InterfaceIndexOrAddress, Protocol, SockRef, Socket, Type};

use crate::net::{Error, is_timeout, os, wait};
use crate::netif::{Interface, interfaces};

/// How a membership names its interface. By number where the OS honours it, since a number
/// survives a change of address.
#[cfg(not(target_vendor = "apple"))]
fn member(interface: &Interface) -> InterfaceIndexOrAddress {
    InterfaceIndexOrAddress::Index(interface.index)
}

/// macOS ignores the number: a join by number succeeds and nothing arrives, and the second one
/// fails as a duplicate (seen on macOS 27 with `lo0` and `en0`). So there it is the address.
/// When an interface changes its address, the leave of the old one may fail and the join of the
/// new one be refused until the OS has dropped the old membership; nobody has tried.
#[cfg(target_vendor = "apple")]
fn member(interface: &Interface) -> InterfaceIndexOrAddress {
    InterfaceIndexOrAddress::Address(interface.addr)
}

/// A receive buffer of this size takes any IPv4 datagram, whose payload is at most 65,507 bytes.
pub const MAX_DATAGRAM: usize = 64 * 1024;

/// What we ask the OS to queue per shared socket. Several cameras send at the same moment, and a
/// receive thread can be scheduled late.
const QUEUE_BYTES: usize = 1 << 20;

/// Opens a socket that is the only one on its port, for a link with one peer. Port 0 takes a free
/// one.
pub fn bind(addr: SocketAddrV4, timeout: Duration) -> Result<UdpSocket, Error> {
    let socket = UdpSocket::bind(addr).map_err(os("bind"))?;
    socket.set_read_timeout(Some(wait(timeout))).map_err(os("set the read timeout"))?;
    Ok(socket)
}

/// Opens a socket on a port that other programs may listen to at the same time. Each of them gets
/// every broadcast and multicast datagram, but a unicast one reaches only one of them.
///
/// On macOS a program that sets only `SO_REUSEADDR` shares a multicast address with us and not
/// a unicast or wildcard one. A [`Receiver`] binds to its group on Unix, so it is not affected.
pub fn bind_shared(addr: SocketAddrV4, timeout: Duration) -> Result<UdpSocket, Error> {
    let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP)).map_err(os("open a socket"))?;
    socket.set_reuse_address(true).map_err(os("share the port"))?;
    // A program that sets only one of the two options shares only with sockets that set it too.
    #[cfg(unix)]
    socket.set_reuse_port(true).map_err(os("share the port"))?;
    // The OS may have a lower limit. A shorter queue still works.
    let _ = socket.set_recv_buffer_size(QUEUE_BYTES);
    socket.bind(&addr.into()).map_err(os("bind"))?;
    socket.set_read_timeout(Some(wait(timeout))).map_err(os("set the read timeout"))?;
    Ok(socket.into())
}

/// Sends this socket's multicast through the interface with this address, instead of the one the
/// OS picks. `127.0.0.1` keeps it on this machine and works without a network.
pub fn set_multicast_interface(socket: &UdpSocket, interface: Ipv4Addr) -> Result<(), Error> {
    SockRef::from(socket).set_multicast_if_v4(&interface).map_err(os("choose the multicast interface"))
}

/// Waits for one datagram and returns its length and sender, or `None` when the timeout ran out.
///
/// Windows also reports here that nobody listened to something we sent earlier. That says nothing
/// about what arrives, but it is a `None` as well, before the timeout: a socket that keeps sending to
/// a closed port could otherwise wait for ever.
///
/// [`Error::Truncated`] reports a datagram that filled `buf`. Only Windows says whether more
/// followed, so give a small buffer one byte more than the largest valid datagram. With
/// [`MAX_DATAGRAM`] bytes it cannot happen.
pub fn recv(socket: &UdpSocket, buf: &mut [u8]) -> Result<Option<(usize, SocketAddr)>, Error> {
    #[cfg(windows)]
    const TOO_LONG: i32 = windows_sys::Win32::Networking::WinSock::WSAEMSGSIZE;
    #[cfg(unix)]
    const TOO_LONG: i32 = libc::EMSGSIZE;
    match socket.recv_from(buf) {
        Ok((len, _)) if len == buf.len() => Err(Error::Truncated),
        Ok(received) => Ok(Some(received)),
        Err(error) if is_timeout(&error) || error.kind() == ErrorKind::ConnectionReset => Ok(None),
        Err(error) if error.raw_os_error() == Some(TOO_LONG) => Err(Error::Truncated),
        Err(error) => Err(Error::Os("receive", error)),
    }
}

/// A receiver of one league stream: vision, referee or tracker.
pub struct Receiver {
    pub socket: UdpSocket,
    group: Ipv4Addr,
    only: Option<String>,
    joined: Vec<Interface>,
    refused: bool,
}

impl Receiver {
    /// Listens to `addr`, a multicast group and port, on the interface called `only` or on every
    /// one including loopback. An `addr` that is not multicast is an error; for that there is
    /// [`bind_shared`].
    ///
    /// Having no usable interface is not an error, because one can appear later: see
    /// [`Receiver::joined`] and [`Receiver::follow`].
    pub fn open(addr: SocketAddrV4, only: Option<&str>, timeout: Duration) -> Result<Self, Error> {
        let mut receiver = Self::open_unjoined(addr, only, timeout)?;
        receiver.follow(&interfaces()?);
        Ok(receiver)
    }

    fn open_unjoined(addr: SocketAddrV4, only: Option<&str>, timeout: Duration) -> Result<Self, Error> {
        if !addr.ip().is_multicast() {
            return Err(Error::Os("join the multicast group", ErrorKind::InvalidInput.into()));
        }
        // A Unix socket bound to all addresses also gets the groups that other programs joined on
        // the same port. Binding to the group stops that. Windows cannot bind to a group, and does
        // not mix them.
        let local = if cfg!(windows) { Ipv4Addr::UNSPECIFIED } else { *addr.ip() };
        let socket = bind_shared(SocketAddrV4::new(local, addr.port()), timeout)?;
        // By default Linux delivers a group from every interface that any program joined it on, so
        // naming one interface would not keep the other field's vision out.
        #[cfg(target_os = "linux")]
        SockRef::from(&socket).set_multicast_all_v4(false).map_err(os("limit the multicast interfaces"))?;
        Ok(Self {
            socket,
            group: *addr.ip(),
            only: only.map(str::to_owned),
            joined: Vec::new(),
            refused: false,
        })
    }

    /// The interfaces on which the group is joined.
    pub fn joined(&self) -> &[Interface] {
        &self.joined
    }

    /// Whether the OS refused to join one of the interfaces in the last [`Receiver::follow`]. That
    /// is not final: another call with the same interfaces tries it again.
    pub fn refused(&self) -> bool {
        self.refused
    }

    /// Follows the machine's interfaces, of which `interfaces` is the newest list: joins the group on
    /// new ones and forgets those that went away. One whose cable was pulled or plugged in is left and
    /// joined again, which announces us to the switch. Returns whether [`Receiver::joined`] changed.
    ///
    /// It uses the heap and calls the OS for each change. Whoever owns the list, which takes even more
    /// (see [`interfaces`]), looks every second or so and calls this only when it is another one.
    pub fn follow(&mut self, interfaces: &[Interface]) -> bool {
        let usable = |i: &&Interface| {
            i.up && (i.multicast || i.loopback) && self.only.as_ref().is_none_or(|name| *name == i.name)
        };
        let mut now: Vec<_> = interfaces.iter().filter(usable).cloned().collect();
        // The OS joins an interface, not an address.
        now.sort_by_key(|i| i.index);
        now.dedup_by_key(|i| i.index);

        let socket = SockRef::from(&self.socket);
        let group = &self.group;
        let before = self.joined.len();
        self.joined.retain(|old| {
            let stays = now.contains(old);
            if !stays {
                // Fails when the interface is gone, which is what we want anyway.
                let _ = socket.leave_multicast_v4_n(group, &member(old));
            }
            stays
        });
        let mut changed = self.joined.len() != before;
        self.refused = false;
        for new in now {
            if self.joined.contains(&new) {
                continue;
            }
            match socket.join_multicast_v4_n(group, &member(&new)) {
                Ok(()) => {
                    self.joined.push(new);
                    changed = true;
                }
                Err(_) => self.refused = true,
            }
        }
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LONG: Duration = Duration::from_secs(5);
    const SHORT: Duration = Duration::from_millis(20);
    const LOCAL: SocketAddrV4 = SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0);

    fn addr_of(socket: &UdpSocket) -> SocketAddr {
        socket.local_addr().unwrap()
    }

    fn loopback_sender() -> UdpSocket {
        let socket = bind(LOCAL, LONG).unwrap();
        set_multicast_interface(&socket, Ipv4Addr::LOCALHOST).unwrap();
        socket
    }

    /// A port that is free now. Every test has its own group, which keeps them apart if the OS hands
    /// the same port to two of them.
    fn free_port() -> u16 {
        addr_of(&UdpSocket::bind(("0.0.0.0", 0)).unwrap()).port()
    }

    fn loopback() -> Vec<Interface> {
        interfaces().unwrap().into_iter().filter(|i| i.loopback).collect()
    }

    /// Whether this machine does not hand multicast sent on loopback back to a listener, found
    /// out with plain `std` sockets and none of our code. Linux always does. A macOS machine
    /// may not (the hosted CI runners do not), and the tests that need it then say so and pass,
    /// so that they fail only where the plain way works and ours does not.
    fn no_multicast() -> bool {
        static WORKS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        let works = *WORKS.get_or_init(|| {
            let group = Ipv4Addr::new(239, 83, 1, 250);
            let listener = UdpSocket::bind(("0.0.0.0", 0)).unwrap();
            listener.set_read_timeout(Some(std::time::Duration::from_secs(1))).unwrap();
            if listener.join_multicast_v4(&group, &Ipv4Addr::LOCALHOST).is_err() {
                return false;
            }
            let to = SocketAddrV4::new(group, addr_of(&listener).port());
            loopback_sender().send_to(b"probe", to).is_ok() && listener.recv_from(&mut [0; 8]).is_ok()
        });
        assert!(works || !cfg!(target_os = "linux"), "Linux lost a multicast datagram on loopback");
        if !works {
            eprintln!("skipped: this machine does not deliver multicast on loopback");
        }
        !works
    }

    fn receive(socket: &UdpSocket) -> Option<Vec<u8>> {
        let mut buf = vec![0; MAX_DATAGRAM];
        recv(socket, &mut buf).unwrap().map(|(len, _)| buf[..len].to_vec())
    }

    #[test]
    fn two_receivers_share_a_group_and_port() {
        if no_multicast() {
            return;
        }
        let to = SocketAddrV4::new(Ipv4Addr::new(239, 83, 1, 1), free_port());
        let a = Receiver::open(to, None, LONG).unwrap();
        let b = Receiver::open(to, None, LONG).unwrap();
        assert!(a.joined().iter().any(|i| i.loopback));
        let sender = loopback_sender();
        sender.send_to(b"frame", to).unwrap();
        for receiver in [&a, &b] {
            let mut buf = [0; 64];
            let got = recv(&receiver.socket, &mut buf).unwrap();
            assert_eq!(got, Some((5, addr_of(&sender))));
            assert_eq!(&buf[..5], b"frame");
        }
        // Joined on several interfaces, a datagram still arrives once.
        a.socket.set_read_timeout(Some(wait(SHORT))).unwrap();
        assert_eq!(receive(&a.socket), None);
    }

    #[test]
    fn one_named_interface() {
        if no_multicast() {
            return;
        }
        let to = SocketAddrV4::new(Ipv4Addr::new(239, 83, 1, 2), free_port());
        let name = &loopback()[0].name;
        let receiver = Receiver::open(to, Some(name), LONG).unwrap();
        assert_eq!(receiver.joined(), &loopback()[..1]);
        loopback_sender().send_to(b"x", to).unwrap();
        assert_eq!(receive(&receiver.socket).unwrap(), b"x");

        let mut receiver = Receiver::open(to, Some("no such card"), SHORT).unwrap();
        assert!(receiver.joined().is_empty());
        assert!(!receiver.follow(&interfaces().unwrap()));
    }

    #[test]
    fn an_interface_that_appears_later_is_joined() {
        if no_multicast() {
            return;
        }
        let to = SocketAddrV4::new(Ipv4Addr::new(239, 83, 1, 3), free_port());
        let mut receiver = Receiver::open_unjoined(to, None, LONG).unwrap();
        assert!(receiver.follow(&loopback()));
        assert!(!receiver.follow(&loopback()), "nothing new");
        let sender = loopback_sender();
        sender.send_to(b"one", to).unwrap();
        assert_eq!(receive(&receiver.socket).unwrap(), b"one");

        assert!(receiver.follow(&[]), "unplugged");
        assert!(receiver.joined().is_empty());
        assert!(receiver.follow(&loopback()), "plugged in again");
        sender.send_to(b"two", to).unwrap();
        assert_eq!(receive(&receiver.socket).unwrap(), b"two");
    }

    /// A simulator on this machine sends through the card with the default route, plugged in or not.
    #[test]
    fn a_card_without_a_cable_is_joined_and_joined_again_when_it_gets_one() {
        if no_multicast() {
            return;
        }
        let to = SocketAddrV4::new(Ipv4Addr::new(239, 83, 1, 8), free_port());
        let mut receiver = Receiver::open_unjoined(to, None, LONG).unwrap();
        let unplugged: Vec<_> = loopback().into_iter().map(|i| Interface { carrier: false, ..i }).collect();
        assert!(receiver.follow(&unplugged));
        assert!(!receiver.follow(&unplugged));
        let sender = loopback_sender();
        sender.send_to(b"one", to).unwrap();
        assert_eq!(receive(&receiver.socket).unwrap(), b"one");
        assert!(receiver.follow(&loopback()), "plugged in");
        sender.send_to(b"two", to).unwrap();
        assert_eq!(receive(&receiver.socket).unwrap(), b"two");
    }

    #[test]
    fn an_interface_that_is_switched_off_is_not_joined() {
        let to = SocketAddrV4::new(Ipv4Addr::new(239, 83, 1, 4), free_port());
        let mut receiver = Receiver::open_unjoined(to, None, SHORT).unwrap();
        let down: Vec<_> = loopback().into_iter().map(|i| Interface { up: false, ..i }).collect();
        assert!(!receiver.follow(&down));
        assert!(receiver.joined().is_empty());
    }

    /// Prevents: one refusal, as while an interface is coming up, keeps the stream out until the next
    /// time a cable moves.
    #[test]
    fn a_refused_interface_is_reported() {
        let to = SocketAddrV4::new(Ipv4Addr::new(239, 83, 1, 9), free_port());
        let mut receiver = Receiver::open_unjoined(to, None, SHORT).unwrap();
        // Listed and already gone again: a number that Linux and Windows refuse, and an address that
        // macOS, which goes by the address, refuses.
        let nowhere = Ipv4Addr::new(192, 0, 2, 1);
        let ghost: Vec<_> =
            loopback().into_iter().map(|i| Interface { index: 1 << 20, addr: nowhere, ..i }).collect();
        assert!(!receiver.follow(&ghost) && receiver.refused());
        receiver.follow(&[]);
        assert!(!receiver.refused());
    }

    #[test]
    fn another_group_on_the_same_port_is_not_heard() {
        if no_multicast() {
            return;
        }
        let port = free_port();
        let ours = SocketAddrV4::new(Ipv4Addr::new(239, 83, 1, 5), port);
        let theirs = SocketAddrV4::new(Ipv4Addr::new(239, 83, 1, 6), port);
        let a = Receiver::open(ours, None, LONG).unwrap();
        let b = Receiver::open(theirs, None, LONG).unwrap();
        let sender = loopback_sender();
        sender.send_to(b"theirs", theirs).unwrap();
        sender.send_to(b"ours", ours).unwrap();
        assert_eq!(receive(&a.socket).unwrap(), b"ours");
        assert_eq!(receive(&b.socket).unwrap(), b"theirs");
    }

    #[test]
    fn the_group_on_another_interface_is_not_heard() {
        if no_multicast() {
            return;
        }
        let to = SocketAddrV4::new(Ipv4Addr::new(239, 83, 1, 7), free_port());
        let elsewhere = Receiver::open(to, Some("no such card"), SHORT).unwrap();
        let here = Receiver::open(to, None, LONG).unwrap();
        loopback_sender().send_to(b"x", to).unwrap();
        assert_eq!(receive(&here.socket).unwrap(), b"x");
        assert_eq!(receive(&elsewhere.socket), None);
    }

    #[test]
    fn a_unicast_address_is_refused() {
        assert!(matches!(Receiver::open(LOCAL, None, LONG), Err(Error::Os(_, _))));
    }

    #[cfg(unix)]
    #[test]
    fn a_port_is_shared_with_programs_that_set_either_option() {
        for port_option in [false, true] {
            let other = Socket::new(Domain::IPV4, Type::DGRAM, None).unwrap();
            if port_option {
                other.set_reuse_port(true).unwrap();
            } else {
                other.set_reuse_address(true).unwrap();
            }
            // A group, as a receiver binds to: macOS shares no other address on `SO_REUSEADDR` alone.
            other.bind(&SocketAddrV4::new(Ipv4Addr::new(239, 83, 1, 9), 0).into()).unwrap();
            let addr = other.local_addr().unwrap().as_socket_ipv4().unwrap();
            assert!(bind_shared(addr, SHORT).is_ok(), "SO_REUSEPORT: {port_option}");
        }
    }

    #[test]
    fn unicast_both_ways() {
        let (a, b) = (bind(LOCAL, LONG).unwrap(), bind(LOCAL, LONG).unwrap());
        a.send_to(b"command", addr_of(&b)).unwrap();
        assert_eq!(receive(&b).unwrap(), b"command");
        b.send_to(b"", addr_of(&a)).unwrap();
        assert_eq!(receive(&a).unwrap(), b"", "an empty datagram is not a timeout");
    }

    #[test]
    fn a_plain_socket_does_not_share_its_port() {
        let a = bind(LOCAL, SHORT).unwrap();
        let SocketAddr::V4(taken) = addr_of(&a) else { unreachable!() };
        assert!(matches!(bind(taken, SHORT), Err(Error::Os("bind", _))));
    }

    #[test]
    fn silence_is_none() {
        let socket = bind(LOCAL, SHORT).unwrap();
        assert_eq!(recv(&socket, &mut [0; 16]).unwrap(), None);
        // `std` refuses a zero timeout and the OS takes it as "for ever".
        let socket = bind(LOCAL, Duration::ZERO).unwrap();
        assert_eq!(recv(&socket, &mut [0; 16]).unwrap(), None);
    }

    #[test]
    fn a_datagram_larger_than_the_buffer_is_reported() {
        let (a, b) = (bind(LOCAL, LONG).unwrap(), bind(LOCAL, LONG).unwrap());
        for len in [15, 16, 17, 1000] {
            a.send_to(&vec![7; len], addr_of(&b)).unwrap();
            let got = recv(&b, &mut [0; 16]);
            if len < 16 {
                assert_eq!(got.unwrap(), Some((len, addr_of(&a))));
            } else {
                assert!(matches!(got, Err(Error::Truncated)), "{len}: {got:?}");
            }
        }
        // What did not fit is gone, not left for the next call.
        a.send_to(b"next", addr_of(&b)).unwrap();
        assert_eq!(receive(&b).unwrap(), b"next");
    }

    // macOS sends at most 9216 bytes unless it is configured otherwise.
    #[cfg(not(target_os = "macos"))]
    #[test]
    fn the_largest_datagram_fits() {
        let (a, b) = (bind(LOCAL, LONG).unwrap(), bind(LOCAL, LONG).unwrap());
        a.send_to(&[7; 65_507], addr_of(&b)).unwrap();
        assert_eq!(receive(&b).unwrap().len(), 65_507);
    }

    #[test]
    fn sending_to_a_closed_port_does_not_break_receiving() {
        let (a, b) = (bind(LOCAL, LONG).unwrap(), bind(LOCAL, LONG).unwrap());
        let gone = addr_of(&bind(LOCAL, SHORT).unwrap());
        a.send_to(b"anyone?", gone).unwrap();
        b.send_to(b"here", addr_of(&a)).unwrap();
        // Windows reports the closed port first.
        assert_eq!(receive(&a).or_else(|| receive(&a)).unwrap(), b"here");
    }

    #[test]
    fn a_socket_that_keeps_sending_to_a_closed_port_still_times_out() {
        let socket = bind(LOCAL, Duration::from_millis(200)).unwrap();
        let gone = addr_of(&bind(LOCAL, SHORT).unwrap());
        let done = std::sync::atomic::AtomicBool::new(false);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                let start = std::time::Instant::now();
                while !done.load(std::sync::atomic::Ordering::Relaxed) {
                    assert!(start.elapsed() < wait(LONG), "a receive never returned");
                    let _ = socket.send_to(b"anyone?", gone);
                    std::thread::sleep(wait(Duration::from_millis(1)));
                }
            });
            assert_eq!(receive(&socket), None);
            done.store(true, std::sync::atomic::Ordering::Relaxed);
        });
    }
}
