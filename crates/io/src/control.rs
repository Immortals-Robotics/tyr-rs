//! Both ends of the control socket. `base::msg::control` has the messages and says what the
//! socket is for.
//!
//! On the wire each side first sends `MAGIC` and `VERSION`, then the client sends requests and
//! the server replies. A request or reply is its `Record` encoding with nothing around it: both
//! have a fixed size, so one that does not decode leaves the stream in step. Every request gets
//! one reply, in order, and a client may send up to [`MAX_UNANSWERED`] before it reads.
//!
//! The magic also keeps web pages out: a browser can be made to connect to a local port, but it
//! starts with an HTTP request.

use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::time::Instant;

use base::containers::FixedStr;
use base::msg::control::{MAGIC, Reply, Request, VERSION};
use base::{Duration, Record, Timestamp};

use crate::net::{Error, is_timeout, os, wait};

/// The most clients at once. One more is closed as soon as it is accepted.
///
/// A client keeps its place for as long as its connection is open, also when it says nothing: to the
/// server an idle GUI and a forgotten one are the same. When eight of those are left, nobody else gets
/// in, not even to stop the robots, until one of them ends.
pub const MAX_CONNECTIONS: usize = 8;

/// The most requests one [`Server::poll`] handles per connection. The rest wait for the next.
pub const REQUESTS_PER_POLL: usize = 16;

/// The most replies kept for a client that does not read, on top of what the OS holds. A client
/// that falls further behind is dropped.
pub const MAX_QUEUED_REPLIES: usize = 64;

/// The most requests a [`Client`] may have outstanding: sent, and the reply not collected yet. About
/// a second of a GUI that sends one in every frame at 60 Hz.
///
/// A stack that hangs and comes back carries out what waits on an open connection. [`Arrived::time`]
/// tells it how old that can be.
pub const MAX_UNANSWERED: usize = 64;

/// How long a new connection may take to send its magic and version.
pub const HANDSHAKE_LIMIT: Duration = Duration::from_secs(1);

const HELLO: usize = 8;

/// Where a request came from, and since when it can have waited.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Arrived {
    /// Another number for each connection, never used again.
    pub connection: u64,
    /// The request cannot have arrived before this. It is the time of the last poll that left nothing
    /// unread on the connection, on the clock of [`Server::poll`]'s `now`: usually the poll before
    /// this one, but long ago when the owner has not polled for long. So something that must not be
    /// carried out late goes by this time and not by when it is handled.
    pub time: Timestamp,
}

/// The stack's end. It has no thread and never blocks; the owner polls it.
pub struct Server {
    listener: TcpListener,
    port: u16,
    conns: Vec<Conn>,
    /// The number of the next connection.
    next: u64,
    /// When there was last no client waiting to be accepted.
    no_queue: Timestamp,
}

impl Server {
    /// Listens on 127.0.0.1. Port 0 lets the OS choose one.
    pub fn bind(port: u16) -> Result<Self, Error> {
        let set = os("open the control socket");
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port)).map_err(&set)?;
        listener.set_nonblocking(true).map_err(&set)?;
        let port = listener.local_addr().map_err(&set)?.port();
        let conns = Vec::with_capacity(MAX_CONNECTIONS);
        Ok(Self { listener, port, conns, next: 0, no_queue: Timestamp::ZERO })
    }

    pub fn local_port(&self) -> u16 {
        self.port
    }

    /// Open connections, including those that have not finished the handshake.
    pub fn connections(&self) -> usize {
        self.conns.len()
    }

    /// Calls `handle` for each request that has arrived, in order per connection, and sends what it
    /// returns. Then accepts new clients, whose first requests are read by the next poll. Returns
    /// how many requests were handled.
    ///
    /// Everything is read before anything is handled. If there is a [`Request::Stop`] anywhere in it,
    /// `handle` gets that first, and once more in its turn, whose reply is the one that is sent. So a
    /// stop does not wait for other requests, some of which write files, and **`handle` has to take a
    /// second stop well**.
    ///
    /// Requests of a client that has closed its connection are dropped, not handled: nobody waits
    /// for them, and they can be old. The exception is a stop, which `handle` gets all the same: a
    /// GUI that gave up on a hanging stack and closed must not take the stop it sent with it.
    ///
    /// The poll looks for the end of the connection before it handles anything, but not again until
    /// the next poll, so at worst [`REQUESTS_PER_POLL`] are handled for a client that leaves
    /// meanwhile. Only a peer that has more than [`MAX_UNANSWERED`] outstanding, which [`Client`]
    /// never has, can hide its end behind them. Then as many are handled as it is over that.
    ///
    /// Only accepting and closing a connection use the heap. `now` is for [`Arrived::time`] and
    /// limits the time for a handshake. It may come from any clock that moves forward, and must not be
    /// later than the call.
    pub fn poll(&mut self, now: Timestamp, mut handle: impl FnMut(Arrived, &Request) -> Reply) -> usize {
        // An error is the end of the connection, and whatever came before it is dropped with it,
        // except a stop: the person who pressed it meant it, however long ago and whatever became
        // of their program since.
        let mut stop = None;
        self.conns.retain_mut(|conn| {
            let open = conn.receive(now).is_ok();
            if stop.is_none() && conn.has_stop() {
                stop = Some(conn.arrived);
            }
            open
        });
        if let Some(arrived) = stop {
            handle(arrived, &Request::Stop);
        }
        let mut handled = 0;
        let mut count = |arrived: Arrived, request: &Request| {
            handled += 1;
            handle(arrived, request)
        };
        // Before accepting, so that a client which left makes room for its successor.
        self.conns.retain_mut(|conn| conn.serve(&mut count).is_ok());
        self.accept(now);
        handled
    }

    fn accept(&mut self, now: Timestamp) {
        // Bounded, so that a program which connects in a loop cannot keep us here.
        for _ in 0..MAX_CONNECTIONS {
            match self.listener.accept() {
                Ok((stream, _)) => {
                    // It may have connected, and sent, long ago.
                    let arrived = Arrived { connection: self.next, time: self.no_queue };
                    if self.conns.len() < MAX_CONNECTIONS
                        && let Ok(conn) = Conn::open(stream, now, arrived)
                    {
                        self.next += 1;
                        self.conns.push(conn);
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    self.no_queue = now;
                    return;
                }
                // One client gave up while it waited, or the process is out of sockets. Others may
                // still be accepted, now or at the next poll.
                Err(_) => {}
            }
        }
    }
}

/// The server's side of one connection. After an error it has to be dropped.
struct Conn {
    stream: TcpStream,
    opened: Timestamp,
    greeted: bool,
    /// The last poll that left nothing unread in the OS.
    emptied: Timestamp,
    /// Of the oldest byte in the inbox. Those that came later count as just as old, which errs on the
    /// safe side and passes when the inbox is empty.
    arrived: Arrived,
    inbox: Inbox,
    /// Encoded replies that the OS has not taken yet.
    outbox: Vec<u8>,
}

impl Conn {
    fn open(stream: TcpStream, now: Timestamp, arrived: Arrived) -> Result<Self, Error> {
        let set = os("set up the connection");
        // Windows and macOS pass this on from the listener, Linux does not.
        stream.set_nonblocking(true).map_err(&set)?;
        stream.set_nodelay(true).map_err(&set)?;
        write_whole(&stream, &hello())?;
        Ok(Self {
            stream,
            opened: now,
            greeted: false,
            emptied: arrived.time,
            arrived,
            // Room for one more, so that behind all of them there is still a read that finds the end.
            inbox: Inbox::new((MAX_UNANSWERED + 1) * Request::SIZE),
            outbox: Vec::with_capacity((MAX_QUEUED_REPLIES + REQUESTS_PER_POLL) * Reply::SIZE),
        })
    }

    /// Reads all there is, up to the size of the inbox, and the handshake.
    fn receive(&mut self, now: Timestamp) -> Result<(), Error> {
        if self.inbox.unread().is_empty() {
            self.arrived.time = self.emptied;
        }
        let mut end = Ok(());
        while !self.inbox.is_full() {
            match self.inbox.fill(&self.stream) {
                Ok(true) => {}
                Ok(false) => {
                    self.emptied = now;
                    break;
                }
                Err(error) => {
                    end = Err(error);
                    break;
                }
            }
        }
        // Also at the end of the connection, so that a stop sent right behind the handshake by a
        // client that then left is still found.
        if !self.greeted {
            match self.inbox.take(HELLO) {
                Some(hello) => {
                    check_hello(hello)?;
                    self.greeted = true;
                }
                None if now - self.opened > HANDSHAKE_LIMIT => {
                    return Err(Error::Protocol("the client did not finish the handshake in time"));
                }
                None => {}
            }
        }
        end
    }

    fn has_stop(&self) -> bool {
        let (frames, _) = self.inbox.unread().as_chunks::<{ Request::SIZE }>();
        self.greeted && frames.iter().any(|frame| Request::read(frame) == Some(Request::Stop))
    }

    fn serve(&mut self, handle: &mut impl FnMut(Arrived, &Request) -> Reply) -> Result<(), Error> {
        if !self.greeted {
            return Ok(());
        }
        for _ in 0..REQUESTS_PER_POLL {
            let Some(frame) = self.inbox.take(Request::SIZE) else { break };
            let reply = match Request::read(frame) {
                Some(request) => handle(self.arrived, &request),
                None => Reply::Refused { why: FixedStr::from_str_truncated("not a valid request") },
            };
            let start = self.outbox.len();
            self.outbox.resize(start + Reply::SIZE, 0);
            reply.write(&mut self.outbox[start..]);
        }
        self.flush()
    }

    /// Hands the OS as many replies as it takes.
    fn flush(&mut self) -> Result<(), Error> {
        if self.outbox.is_empty() {
            return Ok(());
        }
        match (&self.stream).write(&self.outbox) {
            Ok(len) => drop(self.outbox.drain(..len)),
            Err(error) if is_timeout(&error) => {}
            Err(error) => return Err(Error::Os("send", error)),
        }
        if self.outbox.len() > MAX_QUEUED_REPLIES * Reply::SIZE {
            return Err(Error::Protocol("the client does not read its replies"));
        }
        Ok(())
    }
}

/// The end of the GUI and of tools.
///
/// Any error closes the connection, because the stream may be cut inside a frame. Every later call
/// returns [`Error::NotConnected`]; connect again to go on. What was sent and not yet answered may
/// or may not have been carried out. If the stack has not begun with it, it never will, unless it
/// is a [`Request::Stop`]: a stop that reached the stack's socket is carried out even when the
/// connection has ended since.
///
/// The same holds for dropping a client: only a reply proves that a request was carried out. A tool
/// that sends one order and exits uses [`Client::request`], also for [`Request::Stop`], since a stop
/// that is still in this process when it exits reaches nobody.
pub struct Client {
    link: Option<Link>,
}

impl Client {
    /// Connects to the stack on this machine and shakes hands, both within `timeout`. Blocks that
    /// long at worst, so a GUI does not call it from its frame.
    ///
    /// A server with no free place closes the connection, which is an [`Error::Os`] here.
    pub fn connect(port: u16, timeout: Duration) -> Result<Self, Error> {
        let timeout = wait(timeout);
        let until = Instant::now() + timeout;
        let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
        let stream = TcpStream::connect_timeout(&addr, timeout).map_err(os("connect"))?;
        Self::greet(stream, until)
    }

    fn greet(stream: TcpStream, until: Instant) -> Result<Self, Error> {
        let set = os("set up the connection");
        // When nobody listens, the OS may pick the very port we connect to as our own, and TCP then
        // connects the socket with itself. It would echo a perfect handshake.
        if stream.local_addr().map_err(&set)? == stream.peer_addr().map_err(&set)? {
            return Err(Error::Os("connect", io::ErrorKind::ConnectionRefused.into()));
        }
        stream.set_nodelay(true).map_err(&set)?;
        write_whole(&stream, &hello())?;
        let mut inbox = Inbox::new(MAX_QUEUED_REPLIES * Reply::SIZE);
        loop {
            if let Some(hello) = inbox.take(HELLO) {
                check_hello(hello)?;
                break;
            }
            inbox.fill_by(&stream, until)?;
        }
        stream.set_nonblocking(true).map_err(&set)?;
        Ok(Self { link: Some(Link { stream, inbox, unanswered: 0 }) })
    }

    /// Sends one request and waits for its reply. No reply within `timeout` is an error like any
    /// other and closes the connection.
    ///
    /// Replies to earlier [`Client::send`]s that were not collected are thrown away.
    pub fn request(&mut self, request: &Request, timeout: Duration) -> Result<Reply, Error> {
        let until = Instant::now() + wait(timeout);
        self.run(|link| {
            link.send(request)?;
            link.last_reply(until)
        })
    }

    /// Sends one request without waiting. [`Client::replies`] collects the reply.
    ///
    /// With [`MAX_UNANSWERED`] requests outstanding the stack hangs, and that is an error too. A
    /// reply counts from when `replies` hands it out, so a caller that sends also collects.
    pub fn send(&mut self, request: &Request) -> Result<(), Error> {
        self.run(|link| link.send(request))
    }

    /// Calls `each` for the replies that have arrived, oldest first, without waiting. Returns how
    /// many there were. When the connection has ended, `each` still gets the replies from before
    /// and the result is the error.
    pub fn replies(&mut self, mut each: impl FnMut(Reply)) -> Result<usize, Error> {
        self.run(|link| {
            let mut count = 0;
            while link.inbox.fill(&link.stream)? {
                while let Some(reply) = link.next_reply()? {
                    each(reply);
                    count += 1;
                }
            }
            Ok(count)
        })
    }

    fn run<R>(&mut self, call: impl FnOnce(&mut Link) -> Result<R, Error>) -> Result<R, Error> {
        let link = self.link.as_mut().ok_or(Error::NotConnected)?;
        call(link).inspect_err(|_| self.link = None)
    }
}

/// The client's side of an open connection. After an error it has to be dropped.
struct Link {
    /// Non-blocking, except inside [`Link::last_reply`].
    stream: TcpStream,
    inbox: Inbox,
    /// Requests sent whose reply has not been taken out of the inbox.
    unanswered: usize,
}

impl Drop for Link {
    /// Closes so that what was sent still arrives. A socket that is closed with replies unread
    /// resets the connection, and on Windows the stack then loses what it has received and not yet
    /// read, which is a stop when the stack hung. So the replies are read first. A reply that arrives
    /// right after that still resets, which a stack that hangs does not send.
    fn drop(&mut self) {
        let _ = self.stream.shutdown(Shutdown::Write);
        let _ = self.stream.set_nonblocking(true);
        let mut unread = [0; 4096];
        // More than the stack queues for one client.
        for _ in 0..MAX_QUEUED_REPLIES * Reply::SIZE / unread.len() + 2 {
            if !matches!((&self.stream).read(&mut unread), Ok(1..)) {
                break;
            }
        }
    }
}

impl Link {
    fn send(&mut self, request: &Request) -> Result<(), Error> {
        if self.unanswered >= MAX_UNANSWERED {
            return Err(Error::Os("the stack does not answer", io::ErrorKind::TimedOut.into()));
        }
        let mut frame = [0; Request::SIZE];
        request.write(&mut frame);
        write_whole(&self.stream, &frame)?;
        self.unanswered += 1;
        Ok(())
    }

    fn next_reply(&mut self) -> Result<Option<Reply>, Error> {
        let Some(frame) = self.inbox.take(Reply::SIZE) else { return Ok(None) };
        let reply = Reply::read(frame).ok_or(Error::Protocol("the stack sent an invalid reply"))?;
        self.unanswered =
            self.unanswered.checked_sub(1).ok_or(Error::Protocol("the stack sent a reply to no request"))?;
        Ok(Some(reply))
    }

    /// Waits for the reply to the newest request and drops those before it.
    fn last_reply(&mut self, until: Instant) -> Result<Reply, Error> {
        let set = os("switch the socket between waiting and not");
        self.stream.set_nonblocking(false).map_err(&set)?;
        let reply = loop {
            match self.next_reply()? {
                Some(reply) if self.unanswered == 0 => break reply,
                Some(_) => {}
                None => self.inbox.fill_by(&self.stream, until)?,
            }
        };
        self.stream.set_nonblocking(true).map_err(&set)?;
        Ok(reply)
    }
}

/// Received bytes: `buf[start..end]` is not used up yet. The buffer never grows. The caller takes
/// every whole frame out before it fills again, or asks whether there is room.
struct Inbox {
    buf: Box<[u8]>,
    start: usize,
    end: usize,
}

impl Inbox {
    fn new(size: usize) -> Self {
        Self { buf: vec![0; size].into(), start: 0, end: 0 }
    }

    fn unread(&self) -> &[u8] {
        &self.buf[self.start..self.end]
    }

    fn is_full(&self) -> bool {
        self.unread().len() == self.buf.len()
    }

    /// Reads once. `false` when nothing came. The end of the stream is an error.
    fn fill(&mut self, mut stream: &TcpStream) -> Result<bool, Error> {
        self.buf.copy_within(self.start..self.end, 0);
        self.end -= self.start;
        self.start = 0;
        match stream.read(&mut self.buf[self.end..]) {
            Ok(0) => Err(Error::Os("receive", io::ErrorKind::UnexpectedEof.into())),
            Ok(len) => {
                self.end += len;
                Ok(true)
            }
            Err(error) if is_timeout(&error) => Ok(false),
            Err(error) => Err(Error::Os("receive", error)),
        }
    }

    /// Waits for more on a blocking socket. Nothing by `until` is an error.
    fn fill_by(&mut self, stream: &TcpStream, until: Instant) -> Result<(), Error> {
        loop {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(Error::Os("wait for the stack", io::ErrorKind::TimedOut.into()));
            }
            // `std` refuses zero, and the OS counts in microseconds or milliseconds.
            let left = left.max(std::time::Duration::from_millis(1));
            stream.set_read_timeout(Some(left)).map_err(os("set the read timeout"))?;
            if self.fill(stream)? {
                return Ok(());
            }
        }
    }

    /// The next `len` bytes, if all of them are here.
    fn take(&mut self, len: usize) -> Option<&[u8]> {
        let bytes = self.buf[self.start..self.end].get(..len)?;
        self.start += len;
        Some(bytes)
    }
}

fn hello() -> [u8; HELLO] {
    let mut out = [0; HELLO];
    out[..4].copy_from_slice(&MAGIC);
    out[4..].copy_from_slice(&VERSION.to_le_bytes());
    out
}

fn check_hello(hello: &[u8]) -> Result<(), Error> {
    let Some(version) = hello.strip_prefix(&MAGIC).and_then(u32::read) else {
        return Err(Error::Protocol("the peer is not a Tyr control socket"));
    };
    if version != VERSION {
        return Err(Error::Version { ours: VERSION, theirs: version });
    }
    Ok(())
}

/// Writes with one call to the OS. A part of a frame is an error, as the rest would have to wait.
fn write_whole(mut stream: &TcpStream, bytes: &[u8]) -> Result<(), Error> {
    match stream.write(bytes) {
        Ok(len) if len == bytes.len() => Ok(()),
        Ok(_) => Err(Error::Os("send", io::ErrorKind::WouldBlock.into())),
        Err(error) => Err(Error::Os("send", error)),
    }
}

// The other tests use only the public functions and are in `tests/control.rs`.
#[cfg(test)]
mod tests {
    use base::schema::to_bytes;
    use socket2::SockRef;

    use super::*;

    /// Prevents: a GUI that waits for a stack to start connects to itself and shows a stack that never
    /// answers. It also keeps the port from the stack.
    // Whether a program can force it differs elsewhere.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_client_does_not_connect_to_itself() {
        let socket = socket2::Socket::new(socket2::Domain::IPV4, socket2::Type::STREAM, None).unwrap();
        socket.bind(&SocketAddr::from((Ipv4Addr::LOCALHOST, 0)).into()).unwrap();
        // What the OS does by chance when it picks the port.
        socket.connect(&socket.local_addr().unwrap()).unwrap();
        let until = Instant::now() + std::time::Duration::from_secs(10);
        let error = Client::greet(socket.into(), until).err().unwrap();
        assert!(matches!(&error, Error::Os("connect", os) if os.kind() == io::ErrorKind::ConnectionRefused));
    }

    #[test]
    fn a_client_that_reads_late_gets_every_reply() {
        const COUNT: u32 = 2000;
        let mut server = Server::bind(0).unwrap();
        let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, server.port)).unwrap();
        let start = Instant::now();
        while server.conns.is_empty() {
            assert!(start.elapsed().as_secs() < 30);
            server.accept(Timestamp::ZERO);
        }
        // Otherwise it takes a hundred thousand replies to fill the OS.
        SockRef::from(&stream).set_recv_buffer_size(65536).unwrap();
        SockRef::from(&server.conns[0].stream).set_send_buffer_size(65536).unwrap();
        stream.set_nonblocking(true).unwrap();

        let mut requests = hello().to_vec();
        requests.extend((0..COUNT).flat_map(|id| to_bytes(&Request::Site { id, on: None })));
        let mut unsent = &requests[..];
        let mut replies = Vec::new();
        let mut late = false;
        while replies.len() < HELLO + COUNT as usize * Reply::SIZE {
            assert!(start.elapsed().as_secs() < 30, "late: {late}, {} bytes", replies.len());
            if let Ok(len) = stream.write(unsent) {
                unsent = &unsent[len..];
            }
            // New requests only when the queue is empty, or it reaches the limit: with buffers this
            // small the client reads less per turn than a poll answers.
            if server.conns[0].outbox.is_empty() {
                server.poll(Timestamp::ZERO, |_, request| {
                    let Request::Site { id, .. } = request else { unreachable!() };
                    let status = base::msg::control::Status { config_pending: *id, ..Default::default() };
                    Reply::Status { status }
                });
            } else {
                server.conns[0].flush().unwrap();
            }
            // The client reads nothing until the OS has refused a reply.
            late |= !server.conns[0].outbox.is_empty();
            let mut buf = [0; 4096];
            if late && let Ok(len) = stream.read(&mut buf) {
                replies.extend_from_slice(&buf[..len]);
            }
        }
        for (id, frame) in (0..COUNT).zip(replies[HELLO..].chunks(Reply::SIZE)) {
            let Some(Reply::Status { status }) = Reply::read(frame) else { panic!("reply {id}") };
            assert_eq!(status.config_pending, id);
        }
    }
}
