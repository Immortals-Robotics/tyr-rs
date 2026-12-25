//! What the socket modules share: the error type and the conversion of timeouts.

use std::fmt;
use std::io;
use std::net::TcpStream;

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
    /// Connected, but it took so long that the message was too old to send.
    Stale,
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
            Self::Stale => f.write_str("connected too late for this message"),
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

/// Makes the OS drop a TCP connection whose peer has not acknowledged something for `limit`.
#[cfg(target_os = "linux")]
pub(crate) fn limit_unacknowledged(stream: &TcpStream, limit: std::time::Duration) -> io::Result<()> {
    socket2::SockRef::from(stream).set_tcp_user_timeout(Some(limit))
}

/// Makes the OS drop a TCP connection whose peer has not acknowledged something for `limit`, in
/// whole seconds.
#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
pub(crate) fn limit_unacknowledged(stream: &TcpStream, limit: std::time::Duration) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    // From Apple's `netinet/tcp.h`; `libc` does not have it.
    const TCP_RXT_CONNDROPTIME: libc::c_int = 0x80;
    let seconds = limit.as_nanos().div_ceil(1_000_000_000) as libc::c_int;
    // SAFETY: the socket is open, and the option takes the `c_int` that the pointer and length name.
    let status = unsafe {
        libc::setsockopt(
            stream.as_raw_fd(),
            libc::IPPROTO_TCP,
            TCP_RXT_CONNDROPTIME,
            (&raw const seconds).cast(),
            size_of_val(&seconds) as libc::socklen_t,
        )
    };
    if status == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
}

/// Makes the OS drop a TCP connection whose peer has not acknowledged something for `limit`, in
/// whole seconds.
#[cfg(windows)]
#[allow(unsafe_code)]
pub(crate) fn limit_unacknowledged(stream: &TcpStream, limit: std::time::Duration) -> io::Result<()> {
    use std::os::windows::io::AsRawSocket;
    use windows_sys::Win32::Networking::WinSock::{IPPROTO_TCP, SOCKET, TCP_MAXRT, setsockopt};
    let seconds = limit.as_nanos().div_ceil(1_000_000_000) as i32;
    // SAFETY: the socket is open, and the option takes the `i32` that the pointer and length name.
    let status = unsafe {
        setsockopt(
            stream.as_raw_socket() as SOCKET,
            IPPROTO_TCP,
            TCP_MAXRT,
            (&raw const seconds).cast(),
            size_of_val(&seconds) as i32,
        )
    };
    if status == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
}
