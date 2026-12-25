//! Ports for the peers of the live driver.

#![allow(unreachable_pub, clippy::unwrap_used)]

use std::net::{Ipv4Addr, TcpListener, UdpSocket};
use std::sync::atomic::{AtomicU32, Ordering};

/// A port of this machine that is free now, for UDP and TCP, and that nobody else here gets.
///
/// A fake camera goes on sending for a while after the driver that listened to it has ended, and a
/// driver binds its ports some time after a test chose them. If such a port were one that the system
/// hands out to whoever asks for any port, the packets of one test could reach a socket of another.
/// So they come from below that range on every system, and none is given twice.
pub fn free_port() -> u16 {
    const FIRST: u32 = 20_000;
    const COUNT: u32 = 12_000;
    static GIVEN: AtomicU32 = AtomicU32::new(0);
    // Another test binary that runs at the same time starts elsewhere, further away than one binary
    // takes ports even when their process numbers are neighbours.
    let start = std::process::id().wrapping_mul(997);
    loop {
        let n = GIVEN.fetch_add(1, Ordering::Relaxed);
        assert!(n < COUNT, "no port is free");
        let port = (FIRST + start.wrapping_add(n) % COUNT) as u16;
        let udp = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, port)).is_ok();
        if udp && TcpListener::bind((Ipv4Addr::LOCALHOST, port)).is_ok() {
            return port;
        }
    }
}
