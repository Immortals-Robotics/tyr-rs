//! For the tests that start a simulator on real sockets.

use std::net::UdpSocket;

/// Asks the OS for free UDP ports on loopback and releases them. All are held until the last
/// is chosen, so they differ. Another process can still take one before the simulator binds
/// it; the simulator then fails to start, and the test says so.
pub(crate) fn free_ports<const N: usize>() -> [u16; N] {
    let sockets: [UdpSocket; N] = core::array::from_fn(|_| UdpSocket::bind("127.0.0.1:0").expect("bind"));
    sockets.map(|socket| socket.local_addr().expect("local_addr").port())
}
