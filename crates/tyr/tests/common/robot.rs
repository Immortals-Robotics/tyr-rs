//! One of the newer robots, as the stack sees it: a PULL socket that takes commands and a PUB
//! socket that reports, both over ZMTP 3.0. Written out here and not with the code under test.

// Not every test binary uses all of it.
#![allow(dead_code, unreachable_pub, clippy::unwrap_used)]

use std::io::{Read as _, Write as _};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use proto::robot::zmq::{MikonaCommand, RobotCommand};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Heard {
    /// Somebody connected.
    Connected,
    Kicker(MikonaCommand),
    Robot(RobotCommand),
    /// The connection ended.
    Closed,
}

pub struct FakeRobot {
    pub commands: SocketAddrV4,
    pub status: SocketAddrV4,
    pub heard: Arc<Mutex<Vec<Heard>>>,
    stop: Arc<AtomicBool>,
    threads: Vec<JoinHandle<()>>,
}

impl FakeRobot {
    pub fn start() -> Self {
        let heard = Arc::new(Mutex::new(vec![]));
        let stop = Arc::new(AtomicBool::new(false));
        let (puller, commands) = listen();
        let (publisher, status) = listen();
        let threads = vec![
            thread::spawn({
                let (heard, stop) = (heard.clone(), stop.clone());
                move || serve(&puller, &stop, b"PULL", |stream| take_commands(stream, &heard, &stop))
            }),
            thread::spawn({
                let stop = stop.clone();
                move || serve(&publisher, &stop, b"PUB", |stream| report(stream, &stop))
            }),
        ];
        Self { commands, status, heard, stop, threads }
    }

    pub fn heard(&self) -> Vec<Heard> {
        self.heard.lock().unwrap().clone()
    }

    pub fn newest(&self) -> Option<RobotCommand> {
        self.heard.lock().unwrap().iter().rev().find_map(|heard| match heard {
            Heard::Robot(command) => Some(*command),
            _ => None,
        })
    }
}

impl Drop for FakeRobot {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        for thread in self.threads.drain(..) {
            let _ = thread.join();
        }
    }
}

fn listen() -> (TcpListener, SocketAddrV4) {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let SocketAddr::V4(addr) = listener.local_addr().unwrap() else { unreachable!() };
    (listener, addr)
}

/// One connection after the other.
fn serve(listener: &TcpListener, stop: &AtomicBool, socket_type: &[u8], each: impl Fn(&mut TcpStream)) {
    while !stop.load(Ordering::Relaxed) {
        let Ok((mut stream, _)) = listener.accept() else {
            thread::sleep(Duration::from_millis(2));
            continue;
        };
        stream.set_nonblocking(false).unwrap();
        stream.set_read_timeout(Some(Duration::from_millis(20))).unwrap();
        if greet(&mut stream, stop, socket_type).is_some() {
            each(&mut stream);
        }
    }
}

/// `None` when the other end is gone, or on a stop.
fn read(stream: &mut TcpStream, stop: &AtomicBool, len: usize) -> Option<Vec<u8>> {
    let mut bytes = vec![0; len];
    let mut got = 0;
    while got < len {
        match stream.read(&mut bytes[got..]) {
            Ok(0) => return None,
            Ok(more) => got += more,
            Err(error)
                if matches!(error.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) =>
            {
                if stop.load(Ordering::Relaxed) {
                    return None;
                }
            }
            Err(_) => return None,
        }
    }
    Some(bytes)
}

/// The flags and the body of the next frame, of which all are short here.
fn frame(stream: &mut TcpStream, stop: &AtomicBool) -> Option<(u8, Vec<u8>)> {
    let head = read(stream, stop, 2)?;
    Some((head[0], read(stream, stop, head[1].into())?))
}

fn greet(stream: &mut TcpStream, stop: &AtomicBool, socket_type: &[u8]) -> Option<()> {
    let mut hello = vec![0; 64];
    hello[0] = 0xff;
    hello[9] = 0x7f;
    hello[10] = 3;
    hello[12..16].copy_from_slice(b"NULL");
    let mut ready = b"\x05READY\x0bSocket-Type\0\0\0".to_vec();
    ready.push(socket_type.len() as u8);
    ready.extend_from_slice(socket_type);
    hello.extend([4, ready.len() as u8]);
    hello.extend(ready);
    stream.write_all(&hello).ok()?;
    assert_eq!(read(stream, stop, 64)?[12..16], *b"NULL");
    let (flags, body) = frame(stream, stop)?;
    assert!(flags == 4 && body.starts_with(b"\x05READY"));
    Some(())
}

fn take_commands(stream: &mut TcpStream, heard: &Mutex<Vec<Heard>>, stop: &AtomicBool) {
    let hear = |what| heard.lock().unwrap().push(what);
    hear(Heard::Connected);
    while let Some((flags, topic)) = frame(stream, stop) {
        assert_eq!((flags, topic.len()), (1, 1), "a topic with a payload after it");
        let Some((flags, payload)) = frame(stream, stop) else { break };
        assert_eq!(flags, 0, "the payload is the last part");
        hear(match topic[0] {
            MikonaCommand::TOPIC => Heard::Kicker(MikonaCommand::decode(&payload).unwrap()),
            RobotCommand::TOPIC => Heard::Robot(RobotCommand::decode(&payload).unwrap()),
            other => panic!("topic {other}"),
        });
    }
    hear(Heard::Closed);
}

/// The volts it reports.
pub const BATTERY: f32 = 24.5;

fn report(stream: &mut TcpStream, stop: &AtomicBool) {
    let subscription = frame(stream, stop);
    assert!(subscription.is_none_or(|(flags, body)| flags == 0 && body == [1]), "all topics");
    // Topic 2 is the power board; its field 4 is the battery's voltage.
    let mut message = vec![1, 1, 2, 0, 5, 0x25];
    message.extend(BATTERY.to_le_bytes());
    while !stop.load(Ordering::Relaxed) && stream.write_all(&message).is_ok() {
        thread::sleep(Duration::from_millis(20));
    }
}
