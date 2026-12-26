//! A client for the text messages of a WebSocket (RFC 6455), as the game controller serves its web page
//! with. No encryption, no extensions.

use std::io::{Read as _, Write as _};
use std::net::TcpStream;

use base::Duration;

use crate::net::{self, Error, is_timeout, os, wait};

/// The RFC wants a new key each time, so that a cache between the two cannot answer with an old reply.
/// We talk to a machine on the same network. With this key, the one of the RFC's own example, the right
/// answer is known without computing a SHA-1.
const KEY: &str = "dGhlIHNhbXBsZSBub25jZQ==";
const ACCEPT: &str = "s3pPLMBiTxaQ9kYGzzhZRbK+xOo=";
/// The RFC wants a new one for each frame, so that a page in a browser cannot choose the bytes that go
/// out on the wire. All that is sent here is our own.
const MASK: [u8; 4] = *b"tyr!";

const MAX_HEAD: usize = 16 * 1024;
/// The log of a long match, which comes in one message, takes a few megabytes.
const MAX_MESSAGE: usize = 64 << 20;

const TEXT: u8 = 1;
const CLOSE: u8 = 8;
const PING: u8 = 9;
const PONG: u8 = 10;

pub(crate) struct Client {
    stream: TcpStream,
    /// Received, and not yet a whole frame.
    buffer: Vec<u8>,
    /// The parts of a message so far, of which the last is still to come.
    message: Vec<u8>,
}

/// What came in.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Received {
    Text(String),
    /// The other end is there: it answered [`Client::ping`], or asked the same of us.
    Alive,
}

impl Client {
    /// Connects to `ws://host:port/path`. `timeout` is for each step of it, and later for sending.
    pub(crate) fn connect(host: &str, port: u16, path: &str, timeout: Duration) -> Result<Self, Error> {
        let stream = net::connect(host, port, timeout)?;
        let mut client = Self { stream, buffer: Vec::new(), message: Vec::new() };
        let request = format!(
            "GET {path} HTTP/1.1\r\nHost: {host}:{port}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
             Sec-WebSocket-Key: {KEY}\r\nSec-WebSocket-Version: 13\r\n\r\n"
        );
        client.stream.write_all(request.as_bytes()).map_err(os("ask for a WebSocket"))?;
        let end = loop {
            if let Some(at) = client.buffer.windows(4).position(|bytes| bytes == b"\r\n\r\n") {
                break at + 4;
            }
            if client.buffer.len() > MAX_HEAD {
                return Err(Error::Protocol("the answer to the WebSocket request does not end"));
            }
            if !client.read()? {
                return Err(Error::Protocol("nothing answers the WebSocket request"));
            }
        };
        let head: Vec<u8> = client.buffer.drain(..end).collect();
        if is_accepted(&String::from_utf8_lossy(&head)) {
            Ok(client)
        } else {
            Err(Error::Protocol("this is a web server, but not that of a game controller"))
        }
    }

    pub(crate) fn send(&mut self, text: &str) -> Result<(), Error> {
        self.frame(TEXT, text.as_bytes())
    }

    /// Asks for a sign of life.
    pub(crate) fn ping(&mut self) -> Result<(), Error> {
        self.frame(PING, &[])
    }

    /// Waits up to `timeout` for a message. With zero it takes only what is there already, on every system
    /// at once. After an error the connection is of no use any more.
    pub(crate) fn receive(&mut self, timeout: Duration) -> Result<Option<Received>, Error> {
        let waits = timeout > Duration::ZERO;
        if waits {
            self.stream.set_read_timeout(Some(wait(timeout))).map_err(os("set the read timeout"))?;
        }
        loop {
            while let Some(frame) = take_frame(&mut self.buffer)? {
                match frame.kind {
                    // The first part says the kind and those after it 0. The other side sends only text.
                    0 | TEXT => {
                        if self.message.len() + frame.payload.len() > MAX_MESSAGE {
                            return Err(TOO_LONG);
                        }
                        self.message.extend(frame.payload);
                        if frame.last {
                            let text = String::from_utf8(std::mem::take(&mut self.message))
                                .map_err(|_| Error::Protocol("a WebSocket text is not UTF-8"))?;
                            return Ok(Some(Received::Text(text)));
                        }
                    }
                    PING => {
                        self.frame(PONG, &frame.payload)?;
                        return Ok(Some(Received::Alive));
                    }
                    PONG => return Ok(Some(Received::Alive)),
                    CLOSE => return Err(CLOSED),
                    _ => return Err(Error::Protocol("a WebSocket frame of an unknown kind")),
                }
            }
            // Only for reading: what is sent may wait until it is gone.
            self.stream.set_nonblocking(!waits).map_err(os("set up the connection"))?;
            let came = self.read();
            self.stream.set_nonblocking(false).map_err(os("set up the connection"))?;
            if !came? {
                return Ok(None);
            }
        }
    }

    fn frame(&mut self, kind: u8, payload: &[u8]) -> Result<(), Error> {
        let mut frame = vec![0x80 | kind];
        match payload.len() {
            len @ 0..126 => frame.push(0x80 | len as u8),
            len @ 126..0x1_0000 => {
                frame.push(0x80 | 126);
                frame.extend((len as u16).to_be_bytes());
            }
            len => {
                frame.push(0x80 | 127);
                frame.extend((len as u64).to_be_bytes());
            }
        }
        frame.extend(MASK);
        frame.extend(payload.iter().zip(MASK.iter().cycle()).map(|(byte, mask)| byte ^ mask));
        self.stream.write_all(&frame).map_err(os("send to the WebSocket"))
    }

    /// Takes in what has arrived. `false` if nothing did in time.
    fn read(&mut self) -> Result<bool, Error> {
        let mut bytes = [0; 16 * 1024];
        match self.stream.read(&mut bytes) {
            Ok(0) => Err(CLOSED),
            Ok(len) => {
                self.buffer.extend_from_slice(&bytes[..len]);
                Ok(true)
            }
            Err(error) if is_timeout(&error) => Ok(false),
            Err(error) => Err(Error::Os("receive from the WebSocket", error)),
        }
    }
}

const TOO_LONG: Error = Error::Protocol("a WebSocket message is too long");
const CLOSED: Error = Error::Protocol("the other end closed the connection");

fn is_accepted(head: &str) -> bool {
    let mut lines = head.split("\r\n");
    let switches = lines.next().is_some_and(|status| status.split(' ').nth(1) == Some("101"));
    let mut fields = lines.filter_map(|line| line.split_once(':'));
    switches
        && fields
            .any(|(name, value)| name.eq_ignore_ascii_case("Sec-WebSocket-Accept") && value.trim() == ACCEPT)
}

struct Frame {
    last: bool,
    kind: u8,
    payload: Vec<u8>,
}

/// Takes the first frame out of `buffer` when all of it is there.
fn take_frame(buffer: &mut Vec<u8>) -> Result<Option<Frame>, Error> {
    let [first, second, ..] = buffer[..] else { return Ok(None) };
    if first & 0x70 != 0 || second & 0x80 != 0 {
        return Err(Error::Protocol("a WebSocket frame that no server may send"));
    }
    let number = |len: usize| {
        buffer.get(2..2 + len).map(|bytes| bytes.iter().fold(0u64, |all, byte| all << 8 | u64::from(*byte)))
    };
    let (start, len) = match second {
        126 => (4, number(2)),
        127 => (10, number(8)),
        len => (2, Some(u64::from(len))),
    };
    let Some(len) = len else { return Ok(None) };
    let len = usize::try_from(len).ok().filter(|len| *len <= MAX_MESSAGE).ok_or(TOO_LONG)?;
    if buffer.len() < start + len {
        return Ok(None);
    }
    let payload = buffer[start..start + len].to_vec();
    buffer.drain(..start + len);
    Ok(Some(Frame { last: first & 0x80 != 0, kind: first & 0x0f, payload }))
}
