//! A ZeroMQ client for the newer robots: [`Push`] sends commands to one, [`Sub`] receives its
//! status. Both connect over TCP and speak ZMTP 3.0 with no encryption (the `NULL` mechanism).
//!
//! ZeroMQ libraries queue behind a dead peer and deliver the backlog when it returns. A robot must
//! not drive on old commands. We keep no queue, but TCP does: the OS holds what the robot has not
//! acknowledged and sends it again when the network returns. [`Push`] keeps that queue short in
//! bytes and in time, and closing a connection throws it away.
//!
//! One case is out of reach: a robot whose program hangs while its TCP stack still acknowledges
//! collects commands in its own receive buffer, and we cannot see that.
//!
//! Both types connect again by themselves after an error.

use std::io::{self, Read, Write};
use std::net::{SocketAddr, SocketAddrV4, TcpStream};
use std::time::Instant;

use base::{Duration, FixedVec, Timestamp};
use socket2::{SockRef, TcpKeepalive};

use crate::net::{Error, is_timeout, limit_unacknowledged, os, wait};

/// The most frames in one message. The robots use two: a topic byte and a payload.
pub const MAX_PARTS: usize = 16;

// Frame flags.
const MORE: u8 = 1;
const LONG: u8 = 2;
const COMMAND: u8 = 4;

const GREETING_LEN: usize = 64;

/// The limit for a whole incoming message with its frame headers. A robot's are below 1 KiB.
const MAX_BUFFERED: usize = 1 << 20;
const FIRST_BUFFER: usize = 16 * 1024;

/// What the OS may hold of our commands when a robot stops answering. Linux counts its own overhead,
/// so this is 10 to 14 commands of 45 bytes: 50 to 70 ms at two every 10 ms, which is the most that
/// `tyr::live` sends whatever its tick rate. At that rate it is enough for a round trip of 40 ms and
/// too little for one of 60 ms.
const SEND_QUEUE_BYTES: usize = 4096;

/// Sends messages to a peer's PULL socket.
///
/// Opening a connection blocks, so **every robot needs a thread of its own**, or one that is switched
/// off holds up the others. Before each send the thread takes the newest command from a latest-value
/// slot.
pub struct Push {
    link: Link,
    retry_at: Timestamp,
}

impl Push {
    /// Does not connect yet; the first send does. `timeout` is for opening a connection, all of it.
    ///
    /// `max_age` limits how long a message may wait in the OS for the robot to acknowledge it. After
    /// that the OS drops the connection and everything in it. This matters when the sends stop: while
    /// they go on, the short queue fills up first. The OS only looks when it is about to send again,
    /// which on Linux is after 200 ms at the earliest, so a message can arrive about that old even
    /// under a shorter limit. macOS and Windows count in whole seconds, rounded up here. To stop
    /// sending and be sure that nothing arrives any more, drop the `Push`.
    ///
    /// It is fixed for the life of the `Push`. The shell gives it `safety.commands_timeout` when a robot
    /// is discovered, so a later change of that value holds for the robots found after it.
    ///
    /// Dropping resets the connection, so a message sent just before may never arrive (a Windows
    /// peer even loses what it has received and not read). A last message that matters, such as
    /// the final halt, is sent several times over a while before the drop.
    pub fn new(addr: SocketAddrV4, timeout: Duration, max_age: Duration) -> Self {
        let link = Link::new(addr, timeout, Role::Push { max_age }, &[]);
        Self { link, retry_at: Timestamp::from_nanos(i64::MIN) }
    }

    /// Sends one message made of `parts`, at least one and at most [`MAX_PARTS`]. It is written at
    /// once or not at all, so it has to fit the send queue: keep it below 1 KiB.
    ///
    /// On an open connection this never waits. A write that does not fit means that the robot has
    /// stopped answering; it closes the connection, which discards the queue.
    ///
    /// Without a connection it opens one first, which blocks for at most `timeout`. If that took
    /// longer than `max_age`, the message is not sent and the result is [`Error::Stale`]. Attempts
    /// are at least twice the timeout apart, from the end of one to the start of the next, and sends
    /// in between return [`Error::NotConnected`] at once. So a dead robot blocks its thread for a
    /// third of the time, `timeout` at a stretch.
    ///
    /// After any error the message is lost.
    pub fn send(&mut self, now: Timestamp, parts: &[&[u8]]) -> Result<(), Error> {
        assert!((1..=MAX_PARTS).contains(&parts.len()));
        // A peer that restarted has closed the old connection. Writing would still succeed once,
        // into nothing, so look first.
        if let Some(conn) = &mut self.link.conn
            && conn.answer_pings().is_err()
        {
            self.link.conn = None;
        }
        if self.link.conn.is_none() {
            if now < self.retry_at {
                return Err(Error::NotConnected);
            }
            let start = Instant::now();
            let opened = self.link.connected().map(|_| ());
            let took = Duration::from_nanos(start.elapsed().as_nanos() as i64);
            // Also after a success, for a peer that accepts and then hangs up every time.
            self.retry_at = now + took + self.link.timeout * 2;
            opened?;
            if matches!(self.link.role, Role::Push { max_age } if took > max_age) {
                return Err(Error::Stale);
            }
        }
        let conn = self.link.connected()?;
        conn.out.clear();
        for (i, part) in parts.iter().enumerate() {
            put_frame(&mut conn.out, if i + 1 < parts.len() { MORE } else { 0 }, part);
        }
        conn.flush().inspect_err(|_| self.link.conn = None)
    }
}

/// Receives messages from a peer's PUB socket.
pub struct Sub {
    link: Link,
}

impl Sub {
    /// Subscribes to every message whose first part starts with one of `topics`. An empty topic is
    /// all messages. Does not connect yet; the first receive does.
    pub fn new(addr: SocketAddrV4, topics: &[&[u8]], timeout: Duration) -> Self {
        Self { link: Link::new(addr, timeout, Role::Sub, topics) }
    }

    /// Waits for one message. `None` means that none was complete within the timeout.
    ///
    /// Connects first when there is no connection. An error closes the connection and is returned
    /// only after waiting for the timeout, so a loop around this never spins. In the worst case a
    /// call takes three timeouts: to connect, to receive, and to wait after an error.
    pub fn recv(&mut self) -> Result<Option<Message<'_>>, Error> {
        let timeout = self.link.timeout;
        match self.link.connected().and_then(|conn| conn.receive(timeout)) {
            Ok(false) => Ok(None),
            Ok(true) => Ok(self.link.conn.as_ref().map(|conn| conn.inbox.message())),
            Err(error) => {
                self.link.conn = None;
                std::thread::sleep(wait(timeout));
                Err(error)
            }
        }
    }
}

/// A received message, valid until the next receive.
#[derive(Clone, Copy)]
pub struct Message<'a> {
    buf: &'a [u8],
    parts: &'a [(u32, u32)],
}

impl<'a> Message<'a> {
    /// The topic and the payload, when the message has exactly these two parts as a robot's do.
    pub fn pair(self) -> Option<(&'a [u8], &'a [u8])> {
        let &[topic, payload] = self.parts else { return None };
        Some((self.part(topic), self.part(payload)))
    }

    fn part(self, (start, end): (u32, u32)) -> &'a [u8] {
        &self.buf[start as usize..end as usize]
    }
}

/// Our socket type.
enum Role {
    Push { max_age: Duration },
    Sub,
}

/// A peer and the connection to it, if there is one.
struct Link {
    addr: SocketAddrV4,
    timeout: Duration,
    role: Role,
    subscriptions: Vec<u8>,
    conn: Option<Conn>,
}

impl Link {
    fn new(addr: SocketAddrV4, timeout: Duration, role: Role, topics: &[&[u8]]) -> Self {
        let mut subscriptions = Vec::new();
        for topic in topics {
            put_frame(&mut subscriptions, 0, &[b"\x01", *topic].concat());
        }
        Self { addr, timeout, role, subscriptions, conn: None }
    }

    fn connected(&mut self) -> Result<&mut Conn, Error> {
        let conn = match self.conn.take() {
            Some(conn) => conn,
            None => Conn::open(self)?,
        };
        Ok(self.conn.insert(conn))
    }
}

/// One open connection. After any error the byte stream may be cut inside a frame, so it has to be
/// dropped.
struct Conn {
    stream: TcpStream,
    inbox: Inbox,
    out: Vec<u8>,
}

impl Conn {
    /// Connects and shakes hands, both within the one timeout.
    fn open(link: &Link) -> Result<Self, Error> {
        let timeout = wait(link.timeout);
        let until = Instant::now() + timeout;
        let stream =
            TcpStream::connect_timeout(&SocketAddr::V4(link.addr), timeout).map_err(os("connect"))?;
        let set = os("set up the connection");
        stream.set_nodelay(true).map_err(&set)?;
        // For a receiver's answers to pings, should the peer never read them.
        stream.set_write_timeout(Some(timeout)).map_err(&set)?;

        let mut conn = Self { stream, inbox: Inbox::new(), out: Vec::with_capacity(256) };
        let (ours, theirs): (&[u8], &[&[u8]]) = match link.role {
            Role::Push { .. } => (b"PUSH", &[b"PULL"]),
            Role::Sub => (b"SUB", &[b"PUB", b"XPUB"]),
        };
        let hello = hello(ours);
        let (greeting, ready) = hello.split_at(GREETING_LEN);
        conn.say(greeting)?;
        let late = || Error::Protocol("the peer did not finish the handshake in time");
        while !conn.inbox.take_greeting()? {
            if !conn.fill(until)? {
                return Err(late());
            }
        }
        conn.say(ready)?;
        loop {
            match conn.inbox.next()? {
                Step::Incomplete => {}
                Step::Command(command) => {
                    let Some(metadata) = command.strip_prefix(b"\x05READY") else {
                        return Err(Error::Protocol("the peer refused the handshake"));
                    };
                    if !socket_type(metadata).is_some_and(|name| theirs.contains(&name)) {
                        return Err(Error::Protocol("the peer has the wrong socket type"));
                    }
                    break;
                }
                Step::Message => return Err(Error::Protocol("the peer refused the handshake")),
            }
            if !conn.fill(until)? {
                return Err(late());
            }
        }
        // Not before the peer's READY: only then does the handshake end.
        conn.say(&link.subscriptions)?;
        let socket = SockRef::from(&conn.stream);
        match link.role {
            // From here on no call waits, the OS queues little and not for long, and closing throws
            // the queue away instead of delivering it.
            Role::Push { max_age } => {
                socket.set_linger(Some(std::time::Duration::ZERO)).map_err(&set)?;
                socket.set_send_buffer_size(SEND_QUEUE_BYTES).map_err(&set)?;
                limit_unacknowledged(&conn.stream, wait(max_age)).map_err(&set)?;
                conn.stream.set_nonblocking(true).map_err(&set)?;
            }
            // A robot that loses power says nothing, and we would wait for it for ever.
            Role::Sub => {
                let second = std::time::Duration::from_secs(1);
                let probe = TcpKeepalive::new().with_time(second).with_interval(second).with_retries(3);
                socket.set_tcp_keepalive(&probe).map_err(&set)?;
            }
        }
        Ok(conn)
    }

    fn say(&mut self, bytes: &[u8]) -> Result<(), Error> {
        self.out.clear();
        self.out.extend_from_slice(bytes);
        self.flush()
    }

    /// Writes `out` with one call to the OS. A part of it is as good as nothing.
    fn flush(&mut self) -> Result<(), Error> {
        match self.stream.write(&self.out) {
            Ok(len) if len == self.out.len() => Ok(()),
            Ok(_) => Err(Error::Os("send", io::ErrorKind::WouldBlock.into())),
            Err(error) => Err(Error::Os("send", error)),
        }
    }

    /// Reads once. `false` when nothing came.
    fn read(&mut self) -> Result<bool, Error> {
        match self.stream.read(self.inbox.room()?) {
            Ok(0) => Err(Error::Os("receive", io::ErrorKind::UnexpectedEof.into())),
            Ok(len) => {
                self.inbox.end += len;
                Ok(true)
            }
            Err(error) if is_timeout(&error) => Ok(false),
            Err(error) => Err(Error::Os("receive", error)),
        }
    }

    /// Reads what has arrived, waiting until `until`. `false` when nothing came by then.
    fn fill(&mut self, until: Instant) -> Result<bool, Error> {
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Ok(false);
        }
        // `std` refuses zero, and the OS counts in microseconds or milliseconds.
        let left = left.max(std::time::Duration::from_millis(1));
        self.stream.set_read_timeout(Some(left)).map_err(os("set the read timeout"))?;
        self.read()
    }

    /// Waits until the inbox holds a whole message. `false` when it did not get there in time; what
    /// has arrived is kept.
    fn receive(&mut self, timeout: Duration) -> Result<bool, Error> {
        let until = Instant::now() + wait(timeout);
        while !self.next_message()? {
            if !self.fill(until)? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// For a sender: answers what the peer sent, without waiting. An error means that the
    /// connection is gone.
    fn answer_pings(&mut self) -> Result<(), Error> {
        if self.read()? && self.next_message()? {
            return Err(Error::Protocol("a PULL socket sent a message"));
        }
        Ok(())
    }

    /// Goes through the frames in the inbox up to the end of a message, answering pings.
    fn next_message(&mut self) -> Result<bool, Error> {
        loop {
            match self.inbox.next()? {
                Step::Message => return Ok(true),
                Step::Incomplete => return Ok(false),
                Step::Command(command) => {
                    // A ping holds a 2-byte time to live and up to 16 bytes that the answer repeats.
                    if let Some(context) = command.strip_prefix(b"\x04PING").and_then(|body| body.get(2..)) {
                        let mut pong = [0; 21];
                        let len = 5 + context.len().min(16);
                        pong[..5].copy_from_slice(b"\x04PONG");
                        pong[5..len].copy_from_slice(&context[..len - 5]);
                        self.out.clear();
                        put_frame(&mut self.out, COMMAND, &pong[..len]);
                        self.flush()?;
                    }
                }
            }
        }
    }
}

/// Everything a socket type says before its first message: 64 bytes of greeting, then READY.
fn hello(socket_type: &[u8]) -> Vec<u8> {
    let mut out = vec![0; GREETING_LEN];
    out[0] = 0xff;
    out[9] = 0x7f;
    out[10] = 3; // Version 3.0. A newer peer adapts to it.
    out[12..16].copy_from_slice(b"NULL");
    let len = (socket_type.len() as u32).to_be_bytes();
    put_frame(&mut out, COMMAND, &[b"\x05READY\x0bSocket-Type", &len[..], socket_type].concat());
    out
}

/// Finds the peer's socket type in the metadata of its READY: names with a 1-byte length, each
/// followed by a value with a 4-byte length.
fn socket_type(mut metadata: &[u8]) -> Option<&[u8]> {
    loop {
        let (&len, rest) = metadata.split_first()?;
        let (name, rest) = rest.split_at_checked(len.into())?;
        let (len, rest) = rest.split_first_chunk()?;
        let (value, rest) = rest.split_at_checked(u32::from_be_bytes(*len) as usize)?;
        if name.eq_ignore_ascii_case(b"Socket-Type") {
            return Some(value);
        }
        metadata = rest;
    }
}

fn put_frame(out: &mut Vec<u8>, flags: u8, body: &[u8]) {
    if let Ok(len) = u8::try_from(body.len()) {
        out.extend([flags, len]);
    } else {
        out.push(flags | LONG);
        out.extend((body.len() as u64).to_be_bytes());
    }
    out.extend_from_slice(body);
}

/// Received bytes and how far they have been taken apart. Knows nothing of sockets.
///
/// `buf[start..end]` is received and not used up, and frames before `scan` have been looked at.
struct Inbox {
    buf: Vec<u8>,
    start: usize,
    scan: usize,
    end: usize,
    /// Where the parts of the message at `start` are, relative to it.
    parts: FixedVec<(u32, u32), MAX_PARTS>,
    /// `parts` is a whole message.
    complete: bool,
}

enum Step<'a> {
    Command(&'a [u8]),
    Message,
    Incomplete,
}

impl Inbox {
    fn new() -> Self {
        let buf = vec![0; FIRST_BUFFER];
        Self { buf, start: 0, scan: 0, end: 0, parts: FixedVec::new(), complete: false }
    }

    /// Free space to receive into. The buffer grows only when it is full of received bytes, so a
    /// large length in a frame header reserves nothing.
    fn room(&mut self) -> Result<&mut [u8], Error> {
        self.buf.copy_within(self.start..self.end, 0);
        self.scan -= self.start;
        self.end -= self.start;
        self.start = 0;
        if self.end == self.buf.len() {
            if self.end >= MAX_BUFFERED {
                return Err(Error::Protocol("message too long"));
            }
            self.buf.resize(self.end * 2, 0);
        }
        Ok(&mut self.buf[self.end..])
    }

    /// Uses up the peer's greeting. `false` while it is incomplete.
    fn take_greeting(&mut self) -> Result<bool, Error> {
        let got = &self.buf[self.start..self.end];
        if got.first().is_some_and(|&first| first != 0xff) {
            return Err(Error::Protocol("the peer does not speak ZMTP 3"));
        }
        let Some(greeting) = got.first_chunk::<GREETING_LEN>() else { return Ok(false) };
        if greeting[9] & 1 != 1 || greeting[10] < 3 {
            return Err(Error::Protocol("the peer does not speak ZMTP 3"));
        }
        if greeting[12..32] != *b"NULL\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0" {
            return Err(Error::Protocol("the peer wants a login"));
        }
        self.start += GREETING_LEN;
        self.scan = self.start;
        Ok(true)
    }

    /// Moves on to the next command or the end of the next message. The previous message is gone.
    fn next(&mut self) -> Result<Step<'_>, Error> {
        if self.complete {
            self.complete = false;
            self.parts.clear();
            self.start = self.scan;
        }
        loop {
            let rest = &self.buf[self.scan..self.end];
            let Some(&flags) = rest.first() else { return Ok(Step::Incomplete) };
            if flags & !(MORE | LONG | COMMAND) != 0 || flags & (MORE | COMMAND) == MORE | COMMAND {
                return Err(Error::Protocol("bad frame flags"));
            }
            let (head, len) = if flags & LONG == 0 {
                let Some(&len) = rest.get(1) else { return Ok(Step::Incomplete) };
                (2, u64::from(len))
            } else {
                let Some(len) = rest[1..].first_chunk() else { return Ok(Step::Incomplete) };
                (9, u64::from_be_bytes(*len))
            };
            if len > MAX_BUFFERED as u64 {
                return Err(Error::Protocol("message too long"));
            }
            let body = self.scan + head;
            let end = body + len as usize;
            if end > self.end {
                return Ok(Step::Incomplete);
            }
            self.scan = end;
            if flags & COMMAND != 0 {
                // libzmq sends pings from a timer, which can fall between two parts of a message.
                if self.parts.is_empty() {
                    self.start = end;
                }
                return Ok(Step::Command(&self.buf[body..end]));
            }
            if !self.parts.push(((body - self.start) as u32, (end - self.start) as u32)) {
                return Err(Error::Protocol("too many parts in a message"));
            }
            if flags & MORE == 0 {
                self.complete = true;
                return Ok(Step::Message);
            }
        }
    }

    /// The message that [`Inbox::next`] stopped at.
    fn message(&self) -> Message<'_> {
        Message { buf: &self.buf[self.start..self.scan], parts: self.parts.as_slice() }
    }
}

#[cfg(test)]
mod tests {
    use std::net::{Ipv4Addr, TcpListener};
    use std::thread;
    use std::time::Instant;

    use base::rng::Rng;
    use testkit::for_seeds;

    use super::*;

    const LONG: Duration = Duration::from_secs(5);
    const SHORT: Duration = Duration::from_millis(30);
    const NOW: Timestamp = Timestamp::ZERO;

    fn listen() -> (TcpListener, SocketAddrV4) {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let SocketAddr::V4(addr) = listener.local_addr().unwrap() else { unreachable!() };
        (listener, addr)
    }

    /// Accepts, or panics when nobody connects within a while: a test whose other side has
    /// failed must end too. The listener stays non-blocking.
    fn accept(listener: &TcpListener) -> TcpStream {
        listener.set_nonblocking(true).unwrap();
        let until = Instant::now() + std::time::Duration::from_secs(20);
        let stream = loop {
            match listener.accept() {
                Ok((stream, _)) => break stream,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    assert!(Instant::now() < until, "nobody connected");
                    thread::sleep(std::time::Duration::from_millis(1));
                }
                Err(error) => panic!("accept: {error}"),
            }
        };
        // Some systems hand the listener's mode on to the connection.
        stream.set_nonblocking(false).unwrap();
        stream
    }

    const PUSH_READY: &[u8] = b"\x04\x1a\x05READY\x0bSocket-Type\0\0\0\x04PUSH";
    const SUB_READY: &[u8] = b"\x04\x19\x05READY\x0bSocket-Type\0\0\0\x03SUB";

    /// The other side of a connection, written out byte by byte and not with the code under test.
    struct Peer(TcpStream);

    impl Peer {
        /// Accepts and shakes hands as libzmq does: the greeting comes in two pieces and claims 3.1.
        fn accept(listener: &TcpListener, ready: &[u8], socket_type: &[u8]) -> Self {
            let mut peer = Self(accept(listener));
            peer.0.set_read_timeout(Some(wait(LONG))).unwrap();
            peer.0.set_nodelay(true).unwrap();
            peer.say(b"\xff\0\0\0\0\0\0\0\x01\x7f");
            peer.expect(b"\xff\0\0\0\0\0\0\0\0\x7f\x03\0NULL");
            peer.expect(&[0; 48]);
            peer.say(b"\x03\x01NULL");
            peer.say(&[0; 48]);
            peer.expect(ready);
            // Nothing may follow our READY before we have theirs.
            peer.0.set_nonblocking(true).unwrap();
            thread::sleep(wait(Duration::from_millis(5)));
            let early = peer.0.read(&mut [0]);
            assert_eq!(early.unwrap_err().kind(), io::ErrorKind::WouldBlock);
            peer.0.set_nonblocking(false).unwrap();
            // libzmq also names itself; the socket type need not come first.
            let len = socket_type.len() as u8;
            let property = [b"\x08Identity\0\0\0\0\x0bSocket-Type\0\0\0", &[len][..], socket_type].concat();
            peer.say(&[&[4, 6 + property.len() as u8], &b"\x05READY"[..], &property].concat());
            peer
        }

        fn pull(listener: &TcpListener) -> Self {
            Self::accept(listener, PUSH_READY, b"PULL")
        }

        fn publish(listener: &TcpListener) -> Self {
            Self::accept(listener, SUB_READY, b"PUB")
        }

        fn say(&mut self, bytes: &[u8]) {
            self.0.write_all(bytes).unwrap();
        }

        fn expect(&mut self, bytes: &[u8]) {
            let mut got = vec![0; bytes.len()];
            self.0.read_exact(&mut got).unwrap();
            assert_eq!(got, bytes);
        }

        /// Waits until the other side closes.
        fn expect_end(mut self) {
            let mut rest = Vec::new();
            let _ = self.0.read_to_end(&mut rest);
            assert!(rest.is_empty(), "{rest:?}");
        }
    }

    fn collect(message: Message<'_>) -> Vec<Vec<u8>> {
        message.parts.iter().map(|&range| message.part(range).to_vec()).collect()
    }

    #[test]
    fn push_puts_the_right_bytes_on_the_wire() {
        let (listener, addr) = listen();
        let large = [7; 1000];
        let (all_read, wait_for_peer) = std::sync::mpsc::channel();
        thread::scope(|scope| {
            scope.spawn(move || {
                let mut peer = Peer::pull(&listener);
                peer.expect(b"\x01\x01\x05\0\x05hello");
                peer.expect(b"\0\0");
                peer.expect(&[&b"\0\xff"[..], &[7; 255]].concat());
                peer.expect(&[&b"\x02\0\0\0\0\0\0\x01\0"[..], &[7; 256]].concat());
                peer.expect(&[&b"\x01\x01a\x01\x01b\x02\0\0\0\0\0\0\x03\xe8"[..], &large].concat());
                all_read.send(()).unwrap();
                peer.expect_end();
            });
            let mut push = Push::new(addr, LONG, LONG);
            push.send(NOW, &[b"\x05", b"hello"]).unwrap();
            push.send(NOW, &[b""]).unwrap();
            push.send(NOW, &[&large[..255]]).unwrap();
            push.send(NOW, &[&large[..256]]).unwrap();
            push.send(NOW, &[b"a", b"b", &large]).unwrap();
            // Dropping a push resets the connection, and on Windows a reset also throws away
            // what the peer has received and not yet read.
            wait_for_peer.recv().unwrap();
        });
    }

    #[test]
    fn sub_receives_messages_however_they_are_cut() {
        let (listener, addr) = listen();
        let large = vec![9; 200_000];
        thread::scope(|scope| {
            scope.spawn(|| {
                let mut peer = Peer::publish(&listener);
                peer.expect(b"\0\x02\x01\x07\0\x03\x01ab");
                peer.say(b"\x01\x01\x07\0\x02hi\x01\x01\x07\0\0"); // Two messages at once.
                peer.say(&[&b"\x01\x01\x07\x02\0\0\0\0\0\x03\x0d\x40"[..], &large].concat());
                for byte in b"\x01\x01\x07\0\x04slow" {
                    peer.say(&[*byte]);
                }
                peer.expect_end();
            });
            let mut sub = Sub::new(addr, &[b"\x07", b"ab"], LONG);
            // `None` only says that a call ended before the message did.
            let mut next = || {
                loop {
                    if let Some(message) = sub.recv().unwrap() {
                        break collect(message);
                    }
                }
            };
            assert_eq!(next(), [&b"\x07"[..], b"hi"]);
            assert_eq!(next(), [&b"\x07"[..], b""]);
            assert_eq!(next(), [&b"\x07"[..], &large]);
            assert_eq!(next(), [&b"\x07"[..], b"slow"]);
        });
    }

    #[test]
    fn a_message_cut_by_a_timeout_is_completed_later() {
        let (listener, addr) = listen();
        thread::scope(|scope| {
            let peer = scope.spawn(|| Peer::publish(&listener));
            let mut sub = Sub::new(addr, &[b""], LONG);
            // Short only now: a loaded machine must have time for the handshake.
            sub.link.connected().unwrap();
            sub.link.timeout = SHORT;
            assert!(sub.recv().unwrap().is_none());
            let mut peer = peer.join().unwrap();
            peer.expect(b"\0\x01\x01");
            peer.say(b"\x01\x01\x07\0\x05he");
            assert!(sub.recv().unwrap().is_none());
            peer.say(b"llo");
            assert_eq!(sub.recv().unwrap().unwrap().pair(), Some((&b"\x07"[..], &b"hello"[..])));
        });
    }

    #[test]
    fn pings_are_answered_even_between_the_parts_of_a_message() {
        let (listener, addr) = listen();
        thread::scope(|scope| {
            scope.spawn(|| {
                let mut peer = Peer::publish(&listener);
                peer.expect(b"\0\x01\x01");
                peer.say(b"\x04\x07\x04PING\0\x05\x01\x01\x07\x04\x0a\x04PING\0\x05ctx\0\x02hi");
                peer.expect(b"\x04\x05\x04PONG\x04\x08\x04PONGctx");
                peer.expect_end();
            });
            let mut sub = Sub::new(addr, &[b""], LONG);
            assert_eq!(collect(sub.recv().unwrap().unwrap()), [&b"\x07"[..], b"hi"]);
        });

        let (listener, addr) = listen();
        thread::scope(|scope| {
            let peer = scope.spawn(|| Peer::pull(&listener));
            let mut push = Push::new(addr, LONG, LONG);
            push.send(NOW, &[b"a"]).unwrap();
            let mut peer = peer.join().unwrap();
            peer.expect(b"\0\x01a");
            peer.say(b"\x04\x07\x04PING\0\x05");
            thread::sleep(wait(SHORT)); // For the ping to arrive: a send does not wait for one.
            push.send(NOW, &[b"b"]).unwrap();
            peer.expect(b"\x04\x05\x04PONG\0\x01b");
        });
    }

    #[test]
    fn push_reconnects_to_a_restarted_peer_without_losing_a_message() {
        let (listener, addr) = listen();
        let mut push = Push::new(addr, LONG, LONG);
        for n in 0..5u8 {
            // Lives at least as long as the pause between two attempts.
            let now = NOW + Duration::from_secs(60) * i64::from(n);
            thread::scope(|scope| {
                scope.spawn(|| Peer::pull(&listener).expect(&[0, 1, n]));
                push.send(now, &[&[n]]).unwrap();
            });
            // The peer is gone. Give its goodbye time to arrive, as two ticks would.
            thread::sleep(wait(SHORT));
        }
    }

    #[test]
    fn sub_reconnects_to_a_restarted_peer() {
        let (listener, addr) = listen();
        let mut sub = Sub::new(addr, &[b""], LONG);
        thread::scope(|scope| {
            scope.spawn(|| {
                for n in 0..5u8 {
                    let mut peer = Peer::publish(&listener);
                    peer.expect(b"\0\x01\x01");
                    peer.say(&[0, 1, n, 0]); // The last byte starts a message that never comes.
                }
            });
            for n in 0..5u8 {
                assert_eq!(collect(sub.recv().unwrap().unwrap()), [[n]]);
                sub.link.timeout = SHORT; // How long the error is held back.
                assert!(matches!(sub.recv(), Err(Error::Os("receive", _))));
                sub.link.timeout = LONG;
            }
        });
    }

    #[test]
    fn a_robot_that_is_off_fails_fast() {
        // Bound but not listening, so the port refuses and nobody else gets it.
        let socket = socket2::Socket::new(socket2::Domain::IPV4, socket2::Type::STREAM, None).unwrap();
        socket.bind(&SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0).into()).unwrap();
        let addr = socket.local_addr().unwrap().as_socket_ipv4().unwrap();

        let mut push = Push::new(addr, LONG, LONG);
        assert!(matches!(push.send(NOW, &[b"old"]), Err(Error::Os("connect", _))));
        let start = Instant::now();
        for tick in 0..500 {
            let now = NOW + Duration::from_millis(10) * tick;
            assert!(matches!(push.send(now, &[b"old"]), Err(Error::NotConnected)));
        }
        assert!(start.elapsed() < std::time::Duration::from_secs(1));

        // It comes up. The first message it sees is the newest one.
        socket.listen(1).unwrap();
        let listener = TcpListener::from(socket);
        thread::scope(|scope| {
            let peer = scope.spawn(|| Peer::pull(&listener));
            push.send(NOW + LONG * 3, &[b"new"]).unwrap();
            peer.join().unwrap().expect(b"\0\x03new");
        });
    }

    /// A listener whose connections take in little when nobody reads.
    fn listen_narrow() -> (TcpListener, SocketAddrV4) {
        let (listener, addr) = listen();
        SockRef::from(&listener).set_recv_buffer_size(1024).unwrap();
        (listener, addr)
    }

    /// Large enough that the peer's window closes after a few and the rest stays with us.
    fn numbered(n: u32) -> Vec<u8> {
        [&n.to_be_bytes()[..], &[0; 396]].concat()
    }

    /// Connects, and sends `limit` numbered messages or as many as go out. Returns how many did.
    fn fill_up(listener: &TcpListener, push: &mut Push, limit: u32) -> (Peer, u32) {
        thread::scope(|scope| {
            let peer = scope.spawn(|| Peer::pull(listener));
            let mut sent = 0;
            while sent < limit && push.send(NOW, &[&numbered(sent)]).is_ok() {
                sent += 1;
            }
            (peer.join().unwrap(), sent)
        })
    }

    /// Reads numbered messages until the connection ends, and returns how many there were.
    fn drain(mut peer: Peer) -> u32 {
        let mut got = Vec::new();
        let _ = peer.0.read_to_end(&mut got); // Ends in a reset.
        let messages = got.as_chunks::<409>().0;
        for (n, message) in messages.iter().enumerate() {
            assert_eq!(message[9..], numbered(n as u32));
        }
        messages.len() as u32
    }

    #[test]
    fn a_peer_that_stops_reading_ends_in_an_error_at_once() {
        let (listener, addr) = listen_narrow();
        let mut push = Push::new(addr, LONG, LONG);
        let start = Instant::now();
        let (peer, sent) = fill_up(&listener, &mut push, u32::MAX);
        assert!(start.elapsed() < wait(LONG) / 2, "a send waited");
        assert!(matches!(push.send(NOW, &[b"a"]), Err(Error::NotConnected)));
        let got = drain(peer);
        assert!(got < sent, "the queue was delivered: {got} of {sent}");
    }

    #[test]
    fn dropping_a_push_discards_the_queue() {
        let (listener, addr) = listen_narrow();
        let (_, most) = fill_up(&listener, &mut Push::new(addr, LONG, LONG), u32::MAX);
        let mut push = Push::new(addr, LONG, LONG);
        let (peer, sent) = fill_up(&listener, &mut push, most - 1);
        assert_eq!(sent, most - 1);
        drop(push);
        let got = drain(peer);
        assert!(got < sent, "the queue was delivered: {got} of {sent}");
    }

    // The other systems count in whole seconds, and nobody has tried them.
    #[cfg(target_os = "linux")]
    #[test]
    fn an_idle_push_does_not_deliver_its_queue_late() {
        let (listener, addr) = listen_narrow();
        let (_, most) = fill_up(&listener, &mut Push::new(addr, LONG, LONG), u32::MAX);
        let mut push = Push::new(addr, LONG, Duration::from_millis(100));
        let (peer, sent) = fill_up(&listener, &mut push, most - 1);
        assert_eq!(sent, most - 1);
        thread::sleep(std::time::Duration::from_secs(1));
        let got = drain(peer);
        assert!(got < sent, "the queue was delivered: {got} of {sent}");
        assert!(push.send(NOW, &[b"a"]).is_err());
    }

    #[test]
    fn the_pause_starts_when_the_attempt_has_ended() {
        let (_listener, addr) = listen(); // The OS accepts for it, and nobody answers.
        let timeout = Duration::from_millis(50);
        let mut push = Push::new(addr, timeout, LONG);
        assert!(matches!(push.send(NOW, &[b"a"]), Err(Error::Protocol(_))));
        // The call took one timeout of these three.
        let almost = NOW + timeout * 3 - Duration::from_millis(1);
        assert!(matches!(push.send(almost, &[b"a"]), Err(Error::NotConnected)));
        assert!(matches!(push.send(NOW + LONG, &[b"a"]), Err(Error::Protocol(_))));
        assert!(matches!(Sub::new(addr, &[b""], timeout).recv(), Err(Error::Protocol(_))));
    }

    #[test]
    fn a_peer_that_hangs_up_after_the_handshake_is_not_called_at_every_send() {
        let (listener, addr) = listen();
        let mut push = Push::new(addr, LONG, LONG);
        let mut send = |now| {
            thread::scope(|scope| {
                scope.spawn(|| Peer::pull(&listener).expect(b"\0\x01a"));
                push.send(now, &[b"a"]).unwrap();
            });
            thread::sleep(wait(SHORT)); // For its goodbye to arrive.
            assert!(matches!(push.send(now + LONG, &[b"a"]), Err(Error::NotConnected)));
        };
        send(NOW);
        send(NOW + LONG * 4);
    }

    #[test]
    fn a_message_that_waited_for_the_connection_is_not_sent() {
        let (listener, addr) = listen();
        thread::scope(|scope| {
            scope.spawn(|| {
                thread::sleep(wait(SHORT));
                let mut peer = Peer::pull(&listener);
                peer.expect(b"\0\x03new");
                peer.expect_end();
            });
            let mut push = Push::new(addr, LONG, SHORT);
            assert!(matches!(push.send(NOW, &[b"old"]), Err(Error::Stale)));
            push.send(NOW, &[b"new"]).unwrap();
        });
    }

    #[test]
    fn the_wrong_socket_type_is_refused() {
        for (theirs, for_sub) in [(b"PUB", true), (b"REP", false)] {
            let (listener, addr) = listen();
            let results = thread::scope(|scope| {
                scope.spawn(|| {
                    Peer::accept(&listener, PUSH_READY, theirs);
                    Peer::accept(&listener, SUB_READY, theirs);
                });
                let mut push = Push::new(addr, LONG, LONG);
                let first = push.send(NOW, &[b"a"]);
                let mut sub = Sub::new(addr, &[], LONG);
                (first, push.send(NOW, &[b"a"]), sub.link.connected().is_ok())
            });
            assert!(matches!(results.0, Err(Error::Protocol(_))), "{results:?}");
            assert!(matches!(results.1, Err(Error::NotConnected)), "{results:?}");
            assert_eq!(results.2, for_sub);
        }
        // Names compare without case, and damaged metadata names nothing.
        assert_eq!(socket_type(b"\x01x\0\0\0\x01y\x0bsocket-TYPE\0\0\0\x04PULL"), Some(&b"PULL"[..]));
        for bad in
            [&b""[..], b"\x0bSocket-Type", b"\x0bSocket-Type\0\0\0\x05PULL", b"\xffx", b"\0\xff\xff\xff\xff"]
        {
            assert_eq!(socket_type(bad), None);
        }
    }

    #[test]
    fn a_peer_that_sends_a_byte_at_a_time_holds_the_caller_for_one_timeout() {
        let (listener, addr) = listen();
        let timeout = Duration::from_millis(200);
        let (push, sub, took) = thread::scope(|scope| {
            for _ in 0..2 {
                scope.spawn(|| {
                    let mut stream = accept(&listener);
                    stream.set_nodelay(true).unwrap();
                    stream.write_all(&hello(b"PUB")[..GREETING_LEN]).unwrap();
                    stream.write_all(b"\x06\0\0\0\0\0\x0f\0\0").unwrap(); // A command of almost 1 MiB.
                    for _ in 0..30 {
                        let _ = stream.write_all(b"x");
                        thread::sleep(std::time::Duration::from_millis(50));
                    }
                });
            }
            // Every read gets a byte well within the timeout, so only the sum can end the call.
            let start = Instant::now();
            let push = Push::new(addr, timeout, LONG).send(NOW, &[b"a"]);
            let sub = Sub::new(addr, &[b""], timeout).link.connected().map(|_| ());
            (push, sub, start.elapsed())
        });
        assert!(matches!(push, Err(Error::Protocol(_))), "{push:?}");
        assert!(matches!(sub, Err(Error::Protocol(_))), "{sub:?}");
        assert!(took < std::time::Duration::from_secs(1), "{took:?}");
    }

    #[test]
    fn a_hostile_handshake_is_an_error() {
        let good = hello(b"PULL");
        let changed = |at: usize, value: u8| {
            let mut bytes = good.clone();
            bytes[at] = value;
            bytes
        };
        let after_greeting = |bytes: &[u8]| [&good[..GREETING_LEN], bytes].concat();
        for bytes in [
            b"HTTP/1.1 400 Bad Request\r\n\r\n".to_vec(),
            changed(9, 0),                // Before version 2.
            changed(10, 2),               // Version 2.
            changed(12, b'P'),            // Another mechanism.
            changed(16, b'X'),            // One whose name starts the same.
            changed(GREETING_LEN, 0),     // A message before READY.
            changed(GREETING_LEN, 0x80),  // Undefined flags.
            changed(GREETING_LEN + 3, 0), // An unknown command.
            after_greeting(b"\x04\x07\x05ERROR\0"),
            after_greeting(b"\x06\xff\xff\xff\xff\xff\xff\xff\xff"),
            good[..70].to_vec(),
            Vec::new(),
        ] {
            let (listener, addr) = listen();
            thread::scope(|scope| {
                scope.spawn(|| {
                    let mut stream = accept(&listener);
                    let _ = stream.write_all(&bytes);
                    let _ = stream.shutdown(std::net::Shutdown::Write);
                    let _ = stream.read_to_end(&mut Vec::new());
                });
                let mut push = Push::new(addr, LONG, LONG);
                assert!(push.send(NOW, &[b"a"]).is_err(), "{bytes:?}");
            });
        }
    }

    /// Feeds `bytes` to an inbox in random pieces and returns the messages before the first error.
    fn parse(rng: &mut Rng, mut bytes: &[u8]) -> (Vec<Vec<Vec<u8>>>, usize, Option<Error>) {
        let mut inbox = Inbox::new();
        let (mut messages, mut commands) = (Vec::new(), 0);
        loop {
            loop {
                match inbox.next() {
                    Ok(Step::Message) => messages.push(collect(inbox.message())),
                    Ok(Step::Command(_)) => commands += 1,
                    Ok(Step::Incomplete) => break,
                    Err(error) => return (messages, commands, Some(error)),
                }
            }
            assert!(inbox.buf.len() <= MAX_BUFFERED);
            if bytes.is_empty() {
                return (messages, commands, None);
            }
            let room = match inbox.room() {
                Ok(room) => room,
                Err(error) => return (messages, commands, Some(error)),
            };
            let limit = [3, 300, 100_000][rng.below(3) as usize];
            let len = bytes.len().min(room.len()).min(1 + rng.below(limit) as usize);
            room[..len].copy_from_slice(&bytes[..len]);
            inbox.end += len;
            bytes = &bytes[len..];
        }
    }

    fn random_stream(rng: &mut Rng) -> (Vec<u8>, Vec<Vec<Vec<u8>>>, usize) {
        let (mut bytes, mut messages, mut commands) = (Vec::new(), Vec::new(), 0);
        for _ in 0..rng.below(20) {
            let count = 1 + rng.below(MAX_PARTS as u32) as usize;
            let mut parts = Vec::new();
            for i in 0..count {
                if rng.below(4) == 0 {
                    put_frame(&mut bytes, COMMAND, b"\x04PING\0\0");
                    commands += 1;
                }
                let limit = [2, 300, 5000][rng.below(3) as usize];
                let part: Vec<u8> = (0..rng.below(limit)).map(|_| rng.below(256) as u8).collect();
                put_frame(&mut bytes, if i + 1 < count { MORE } else { 0 }, &part);
                parts.push(part);
            }
            messages.push(parts);
        }
        (bytes, messages, commands)
    }

    #[test]
    fn any_stream_in_any_pieces_gives_the_same_messages() {
        for_seeds(200, |seed| {
            let mut rng = Rng::new(seed);
            let (bytes, messages, commands) = random_stream(&mut rng);
            let (got, got_commands, error) = parse(&mut rng, &bytes);
            assert!(error.is_none(), "{error:?}");
            assert_eq!(got_commands, commands);
            assert!(got == messages, "messages differ");
        });
    }

    #[test]
    fn damaged_streams_never_panic() {
        for_seeds(500, |seed| {
            let mut rng = Rng::new(seed);
            let (mut bytes, ..) = random_stream(&mut rng);
            bytes.extend((0..50).map(|_| rng.next_u64() as u8));
            for _ in 0..1 + rng.below(20) {
                let at = rng.below(bytes.len() as u32) as usize;
                bytes[at] = rng.next_u64() as u8;
            }
            parse(&mut rng, &bytes);
        });
    }

    #[test]
    fn what_a_peer_can_make_us_store_is_limited() {
        let mut rng = Rng::new(1);
        let error = |bytes: &[u8], rng: &mut Rng| match parse(rng, bytes).2 {
            Some(Error::Protocol(what)) => what,
            other => panic!("{other:?}"),
        };
        // A claimed length of 2^63 and one just above the limit reserve nothing.
        assert_eq!(error(b"\x02\x80\0\0\0\0\0\0\0", &mut rng), "message too long");
        assert_eq!(error(b"\x02\0\0\0\0\0\x10\0\x01", &mut rng), "message too long");
        // A message that never ends, of parts and of commands between two parts.
        assert_eq!(error(&b"\x01\0".repeat(MAX_PARTS + 1), &mut rng), "too many parts in a message");
        let mut endless = b"\x01\0".to_vec();
        endless.resize(2 * MAX_BUFFERED, 0);
        for ping in endless[2..].as_chunks_mut::<257>().0 {
            ping[..2].copy_from_slice(b"\x04\xff");
        }
        assert_eq!(error(&endless, &mut rng), "message too long");
        // The most parts allowed are fine.
        let most = [b"\x01\0".repeat(MAX_PARTS - 1), b"\0\0".to_vec()].concat();
        assert_eq!(parse(&mut rng, &most).0[0].len(), MAX_PARTS);
    }
}
