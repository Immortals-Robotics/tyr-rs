//! What the socket modules share: the error type and the conversion of timeouts.

use std::fmt;
use std::io;

use base::Duration;

/// Why a socket call failed. A timeout while waiting for data is not an error: receive
/// functions return `None` for it.
#[derive(Debug)]
pub enum Error {
    /// The OS refused; the text says what we were doing.
    Os(&'static str, io::Error),
    /// The datagram filled the whole buffer, so its end may be missing.
    Truncated,
    /// The peer sent bytes that its protocol does not allow, or refused the handshake.
    Protocol(&'static str),
    /// The other end of a control socket is from a build with another protocol version.
    Version { ours: u32, theirs: u32 },
    /// No connection, and the next attempt is not due yet.
    NotConnected,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Os(what, error) => write!(f, "{what}: {error}"),
            Self::Truncated => f.write_str("the datagram is larger than the buffer"),
            Self::Protocol(what) => write!(f, "protocol error: {what}"),
            Self::Version { ours, theirs } => {
                write!(f, "the peer speaks version {theirs} of the control protocol, and we speak {ours}")
            }
            Self::NotConnected => f.write_str("not connected"),
        }
    }
}

impl std::error::Error for Error {}

/// For `map_err`: names the step that failed.
pub(crate) fn os(what: &'static str) -> impl Fn(io::Error) -> Error {
    move |error| Error::Os(what, error)
}

/// A timeout as `std` takes it. Zero means "for ever" to the OS and an error to `std`, so the
/// shortest wait is 1 ms.
pub(crate) fn wait(timeout: Duration) -> std::time::Duration {
    std::time::Duration::from_nanos(timeout.max(Duration::from_millis(1)).as_nanos() as u64)
}

/// Whether a read ended because its timeout ran out. Unix reports `WouldBlock` for that and
/// Windows `TimedOut`; on Unix `TimedOut` is a dead TCP connection. A signal also counts,
/// because the caller is about to look at its stop flag.
pub(crate) fn is_timeout(error: &io::Error) -> bool {
    let kind = error.kind();
    matches!(kind, io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted)
        || (cfg!(windows) && kind == io::ErrorKind::TimedOut)
}
