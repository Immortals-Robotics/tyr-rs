//! UDP endpoints: one blocking receiver thread per socket, all forwarding
//! `(bytes, from, kind)` into a single channel consumed by the sim
//! thread. Replies always go to the exact `from` address of the datagram that
//! caused them, never to a "last sender".

use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crate::error::Error;
use crate::log::Log;

/// Default control port (`SimulatorCommand` / `SimulationSyncRequest`).
pub const CONTROL_PORT: u16 = 10300;
/// Default blue `RobotControl` port.
pub const BLUE_PORT: u16 = 10301;
/// Default yellow `RobotControl` port.
pub const YELLOW_PORT: u16 = 10302;

/// Maximum UDP payload we are willing to receive.
const RECV_BUF: usize = 65_536;

/// Poll interval for the shutdown flag; also the socket read timeout.
const POLL: Duration = Duration::from_millis(200);

/// Which socket a datagram arrived on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EndpointKind {
    /// Simulation control port.
    Control,
    /// Blue team robot control port.
    Blue,
    /// Yellow team robot control port.
    Yellow,
    /// Legacy grSim packet port.
    Legacy,
}

impl EndpointKind {
    /// Human readable name used in logs.
    pub fn name(self) -> &'static str {
        match self {
            EndpointKind::Control => "control",
            EndpointKind::Blue => "blue",
            EndpointKind::Yellow => "yellow",
            EndpointKind::Legacy => "legacy",
        }
    }
}

/// One received datagram.
#[derive(Debug, Clone)]
pub struct Datagram {
    /// Raw payload.
    pub bytes: Vec<u8>,
    /// Exact sender address; replies go here.
    pub from: SocketAddr,
    /// Socket the datagram arrived on.
    pub kind: EndpointKind,
}

/// Ports to bind. `legacy` is `None` when the grSim adapter is disabled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EndpointPorts {
    /// Control port.
    pub control: u16,
    /// Blue robot control port.
    pub blue: u16,
    /// Yellow robot control port.
    pub yellow: u16,
    /// Legacy grSim port, or `None` to disable it.
    pub legacy: Option<u16>,
    /// Bind to `127.0.0.1` instead of `0.0.0.0`.
    pub localhost: bool,
}

impl Default for EndpointPorts {
    fn default() -> Self {
        Self {
            control: CONTROL_PORT,
            blue: BLUE_PORT,
            yellow: YELLOW_PORT,
            legacy: Some(crate::legacy::LEGACY_COMMAND_PORT),
            localhost: false,
        }
    }
}

/// The bound sockets and their receiver threads.
#[derive(Debug)]
pub struct Endpoints {
    sockets: Vec<(EndpointKind, Arc<UdpSocket>)>,
    running: Arc<AtomicBool>,
    threads: Vec<JoinHandle<()>>,
}

impl Endpoints {
    /// Bind every configured port and spawn one receiver thread each. A thread
    /// that has to give up says so in `log`.
    pub fn bind(ports: EndpointPorts, tx: Sender<Datagram>, log: Log) -> Result<Self, Error> {
        let host = if ports.localhost { Ipv4Addr::LOCALHOST } else { Ipv4Addr::UNSPECIFIED };
        let running = Arc::new(AtomicBool::new(true));
        let mut sockets = Vec::new();
        let mut threads = Vec::new();

        let mut wanted = vec![
            (EndpointKind::Control, ports.control),
            (EndpointKind::Blue, ports.blue),
            (EndpointKind::Yellow, ports.yellow),
        ];
        if let Some(p) = ports.legacy {
            wanted.push((EndpointKind::Legacy, p));
        }

        for (kind, port) in wanted {
            let addr = SocketAddr::new(IpAddr::V4(host), port);
            let failed = |error| Error::Endpoint { kind, addr, error };
            let socket = Arc::new(UdpSocket::bind(addr).map_err(failed)?);
            socket.set_read_timeout(Some(POLL)).map_err(failed)?;
            sockets.push((kind, Arc::clone(&socket)));
            let tx = tx.clone();
            let running = Arc::clone(&running);
            let handle = thread::Builder::new()
                .name(format!("sim-{}", kind.name()))
                .spawn(move || receive_loop(kind, socket, tx, running, log))
                .map_err(|error| Error::Receiver { kind, error })?;
            threads.push(handle);
        }

        Ok(Self { sockets, running, threads })
    }

    /// The local address a socket is bound to (useful when port 0 was asked for).
    pub fn local_addr(&self, kind: EndpointKind) -> Option<SocketAddr> {
        self.socket(kind).and_then(|s| s.local_addr().ok())
    }

    fn socket(&self, kind: EndpointKind) -> Option<&Arc<UdpSocket>> {
        self.sockets.iter().find(|(k, _)| *k == kind).map(|(_, s)| s)
    }

    /// Send `bytes` from the socket of `kind` to the exact address `to`.
    pub fn reply(&self, kind: EndpointKind, to: SocketAddr, bytes: &[u8]) -> std::io::Result<()> {
        match self.socket(kind) {
            Some(s) => s.send_to(bytes, to).map(|_| ()),
            None => Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!("no {} socket bound", kind.name()),
            )),
        }
    }

    /// Stop the receiver threads and join them.
    pub fn shutdown(&mut self) {
        self.running.store(false, Ordering::Relaxed);
        for handle in self.threads.drain(..) {
            let _ = handle.join();
        }
    }
}

impl Drop for Endpoints {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn receive_loop(
    kind: EndpointKind,
    socket: Arc<UdpSocket>,
    tx: Sender<Datagram>,
    running: Arc<AtomicBool>,
    log: Log,
) {
    let mut buf = vec![0u8; RECV_BUF];
    while running.load(Ordering::Relaxed) {
        match socket.recv_from(&mut buf) {
            Ok((n, from)) => {
                let datagram = Datagram { bytes: buf[..n].to_vec(), from, kind };
                if tx.send(datagram).is_err() {
                    return;
                }
            }
            Err(e) => match e.kind() {
                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut => continue,
                // By a signal, such as the one that lets a stopped process go on.
                std::io::ErrorKind::Interrupted => continue,
                // Windows reports ICMP port-unreachable from a previous send as
                // ConnectionReset on the next recv; it is not fatal.
                std::io::ErrorKind::ConnectionReset => continue,
                _ => {
                    log.warn(format_args!("receiving on the {} port failed: {e}", kind.name()));
                    return;
                }
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_taken_port_is_named_in_the_error() {
        let taken = UdpSocket::bind("127.0.0.1:0").expect("a free port");
        let port = taken.local_addr().expect("the address").port();
        let ports = EndpointPorts { control: port, blue: 0, yellow: 0, legacy: None, localhost: true };
        let (tx, _rx) = std::sync::mpsc::channel();
        let error = Endpoints::bind(ports, tx, Log::none()).expect_err("the port is taken");
        let text = error.to_string();
        assert!(text.contains(&format!("control port 127.0.0.1:{port}")), "{text}");
    }
}
