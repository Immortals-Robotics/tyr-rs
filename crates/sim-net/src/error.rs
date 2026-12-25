//! Why the runner could not start.

use core::fmt;
use std::io;
use std::net::SocketAddr;

use crate::endpoints::EndpointKind;

/// Why [`Runner::run`](crate::Runner::run) failed. All of these happen before the first step.
#[derive(Debug)]
pub enum Error {
    /// A port the simulator listens on could not be opened.
    Endpoint {
        /// Which of the ports.
        kind: EndpointKind,
        /// The local address it was to be bound to.
        addr: SocketAddr,
        /// What the system said.
        error: io::Error,
    },
    /// The thread that reads a port could not be started.
    Receiver {
        /// The port it was for.
        kind: EndpointKind,
        /// What the system said.
        error: io::Error,
    },
    /// The socket that sends vision could not be opened.
    Vision {
        /// Where the packets were to go.
        addr: SocketAddr,
        /// What the system said.
        error: io::Error,
    },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Endpoint { kind, addr, error } => {
                write!(f, "cannot listen on the {} port {addr}: {error}", kind.name())
            }
            Error::Receiver { kind, error } => {
                write!(f, "cannot start the thread that reads the {} port: {error}", kind.name())
            }
            Error::Vision { addr, error } => {
                write!(f, "cannot open the socket that sends vision to {addr}: {error}")
            }
        }
    }
}

impl core::error::Error for Error {}
