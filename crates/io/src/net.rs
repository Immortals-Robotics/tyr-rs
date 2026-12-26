//! What the socket modules share: the error type and the conversion of timeouts.

use std::fmt;
use std::io;
use std::net::{TcpStream, ToSocketAddrs as _};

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
    /// The peer understood what we want and does not do it. The text is its reason.
    Refused(String),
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
            Self::Refused(why) => f.write_str(why),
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

/// Connects to `host`, a name or an address. `timeout` is for each address of the name, and after that
/// for each read and write. Looking up the name takes as long as the OS wants.
pub(crate) fn connect(host: &str, port: u16, timeout: Duration) -> Result<TcpStream, Error> {
    let mut last = io::Error::from(io::ErrorKind::NotFound);
    for addr in (host, port).to_socket_addrs().map_err(os("look up the host"))? {
        match TcpStream::connect_timeout(&addr, wait(timeout)) {
            Ok(stream) => {
                // What a person clicked goes out at once.
                stream.set_nodelay(true).map_err(os("set up the connection"))?;
                stream.set_read_timeout(Some(wait(timeout))).map_err(os("set the read timeout"))?;
                stream.set_write_timeout(Some(wait(timeout))).map_err(os("set the write timeout"))?;
                return Ok(stream);
            }
            Err(error) => last = error,
        }
    }
    Err(Error::Os("connect", last))
}

/// Whether a read ended because its timeout ran out. Unix reports `WouldBlock` for that and
/// Windows `TimedOut`; on Unix `TimedOut` is a dead TCP connection. A signal also counts,
/// because the caller is about to look at its stop flag.
pub(crate) fn is_timeout(error: &io::Error) -> bool {
    let kind = error.kind();
    matches!(kind, io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted)
        || (cfg!(windows) && kind == io::ErrorKind::TimedOut)
}
