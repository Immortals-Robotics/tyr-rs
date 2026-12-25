//! `io::zmq` against the real ZeroMQ library, through Python.
//!
//! Ignored by default because it needs `pyzmq`. To run it:
//! `pip install pyzmq && PYTHON=python3 cargo test -p io --test libzmq -- --ignored`
//!
//! The outage test also needs Linux, root and `iptables`: it drops the packets of its own port.

#![allow(clippy::unwrap_used)]

use std::net::{Ipv4Addr, SocketAddrV4, TcpListener};
use std::process::{Child, Command, Stdio};
use std::time::{Duration as StdDuration, Instant};

use base::{Duration, Timestamp};
use io::zmq::{Push, Sub};

const TIMEOUT: Duration = Duration::from_millis(200);

/// Both peers live twice, 2 s each with 0.5 s between, and send heartbeats that they expect an
/// answer to. Arguments: port.
const PULL: &str = r#"
import struct, sys, time, zmq
context = zmq.Context(); got = []; lives = []
for life in range(2):
    s = context.socket(zmq.PULL); s.linger = 0; s.heartbeat_ivl = 100; s.heartbeat_timeout = 300
    s.bind("tcp://127.0.0.1:" + sys.argv[1]); end = time.time() + 2; seen = len(got)
    while time.time() < end:
        if s.poll(50):
            topic, payload = s.recv_multipart()
            n, length = struct.unpack("<II", payload[:8])
            assert len(topic) == 1 and topic[0] == n % 7 and len(payload) == length, (n, len(payload))
            got.append(n)
    lives.append(len(got) - seen); s.close(); time.sleep(0.5)
assert got == sorted(set(got)), "lost order or duplicated"
print(lives[0], lives[1], got[0], got[-1])
"#;
const PUBLISH: &str = r#"
import struct, sys, time, zmq
context = zmq.Context(); n = 0
for life in range(2):
    s = context.socket(zmq.PUB); s.linger = 0; s.heartbeat_ivl = 100; s.heartbeat_timeout = 300
    s.bind("tcp://127.0.0.1:" + sys.argv[1]); end = time.time() + 2
    while time.time() < end:
        length = [8, 254, 255, 256, 3000, 200000][n // 8 % 6]
        s.send_multipart([bytes([n % 8]), struct.pack("<II", n, length).ljust(length, b"x")])
        n += 1; time.sleep(0.004)
    s.close(); time.sleep(0.5)
print(n)
"#;

fn start(script: &str) -> (Child, SocketAddrV4) {
    let port = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap().local_addr().unwrap().port();
    let python = std::env::var("PYTHON").unwrap_or_else(|_| "python3".into());
    let child = Command::new(python)
        .args(["-c", script, &port.to_string()])
        .stdout(Stdio::piped())
        .spawn()
        .expect("python starts");
    (child, SocketAddrV4::new(Ipv4Addr::LOCALHOST, port))
}

fn output(child: Child) -> Vec<usize> {
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "the Python side failed");
    let text = String::from_utf8(output.stdout).unwrap();
    text.split_whitespace().map(|word| word.parse().unwrap()).collect()
}

#[test]
#[ignore = "needs pyzmq"]
fn push_to_libzmq() {
    let (mut child, addr) = start(PULL);
    let mut push = Push::new(addr, TIMEOUT, TIMEOUT);
    let start = Instant::now();
    let (mut n, mut sent, mut failed) = (0u32, 0, 0);
    while child.try_wait().unwrap().is_none() {
        let length = [40, 300, 1000][n as usize % 3];
        let mut payload = vec![0; length];
        payload[..4].copy_from_slice(&n.to_le_bytes());
        payload[4..8].copy_from_slice(&(length as u32).to_le_bytes());
        let now = Timestamp::from_nanos(start.elapsed().as_nanos() as i64);
        match push.send(now, &[&[(n % 7) as u8], &payload]) {
            Ok(()) => sent += 1,
            Err(_) => failed += 1,
        }
        n += 1;
        std::thread::sleep(StdDuration::from_millis(5));
    }
    let got = output(child);
    println!("sent {sent}, failed {failed}, received per life and first and last number {got:?}");
    let received = got[0] + got[1];
    assert!(got[0] > 20 && got[1] > 20, "both lives of the peer were reached");
    // Only what was on the way when the peer closed may be missing.
    assert!(sent - received <= 5, "lost {}", sent - received);
}

#[test]
#[ignore = "needs pyzmq"]
fn sub_from_libzmq() {
    let (mut child, addr) = start(PUBLISH);
    let mut sub = Sub::new(addr, &[b"\x02", b"\x05"], TIMEOUT);
    let (mut numbers, mut errors) = (Vec::new(), 0);
    while child.try_wait().unwrap().is_none() {
        match sub.recv() {
            Ok(Some(message)) => {
                let (topic, payload) = message.pair().unwrap();
                let n = u32::from_le_bytes(payload[..4].try_into().unwrap());
                let length = u32::from_le_bytes(payload[4..8].try_into().unwrap());
                assert_eq!((topic, payload.len()), (&[(n % 8) as u8][..], length as usize));
                assert!(n % 8 == 2 || n % 8 == 5, "not subscribed to {}", n % 8);
                numbers.push(n);
            }
            Ok(None) => {}
            Err(_) => errors += 1,
        }
    }
    let published = output(child)[0];
    // Within one connection every message must arrive: the numbers go 2, 5, 10, 13, 18, ...
    let gaps = numbers.windows(2).filter(|pair| pair[1] - pair[0] > 5).count();
    println!("published {published}, received {} of 2 topics, {gaps} gaps, {errors} errors", numbers.len());
    assert!(numbers.is_sorted());
    assert!(errors > 0 && gaps == 1, "both lives of the peer were seen");
    assert!(numbers.len() > 40);
}

#[cfg(target_os = "linux")]
mod outage {
    use std::time::SystemTime;

    use super::*;

    /// Prints how many messages arrived, and the age of the oldest on arrival in ms.
    const AGES: &str = r#"
import struct, sys, time, zmq
s = zmq.Context().socket(zmq.PULL); s.linger = 0; s.bind("tcp://127.0.0.1:" + sys.argv[1])
end = time.time() + 4; ages = []
while time.time() < end:
    if s.poll(50): ages.append(time.time() - struct.unpack("<d", s.recv_multipart()[1][:8])[0])
print(len(ages), round(max(ages) * 1000))
"#;

    /// Drops everything to and from a port while it lives.
    struct Outage(u16);

    impl Outage {
        fn begin(port: u16) -> Self {
            Self::rules("-I", port);
            Self(port)
        }

        fn rules(action: &str, port: u16) {
            for side in ["--dport", "--sport"] {
                let args = [action, "INPUT", "-p", "tcp", side, &port.to_string(), "-j", "DROP"];
                assert!(Command::new("iptables").args(args).status().unwrap().success());
            }
        }
    }

    impl Drop for Outage {
        fn drop(&mut self) {
            Self::rules("-D", self.0);
        }
    }

    /// What the shell does to its `Push` when an outage starts.
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Then {
        GoesOn,
        Stops,
        Drops,
    }

    #[test]
    #[ignore = "needs pyzmq, root and iptables"]
    fn an_outage_delivers_nothing_late() {
        let ms = StdDuration::from_millis;
        for length in [50, 150, 190, 300, 500, 1000] {
            for then in [Then::GoesOn, Then::Stops, Then::Drops] {
                let (mut child, addr) = start(AGES);
                let mut push = Some(Push::new(addr, TIMEOUT, Duration::from_millis(100)));
                let start = Instant::now();
                let (mut outage, mut slowest) = (None, StdDuration::ZERO);
                while child.try_wait().unwrap().is_none() {
                    let time = start.elapsed();
                    // The first commands of the outage are on their way when the sends stop.
                    let quiet = time > ms(2030) && then != Then::GoesOn;
                    if quiet && then == Then::Drops {
                        push = None;
                    }
                    if let Some(push) = push.as_mut().filter(|_| !quiet) {
                        let now = Timestamp::from_nanos(time.as_nanos() as i64);
                        for topic in [1, 5] {
                            let wall = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap();
                            let mut payload = [0; 45];
                            payload[..8].copy_from_slice(&wall.as_secs_f64().to_le_bytes());
                            let before = Instant::now();
                            let _ = push.send(now, &[&[topic], &payload]);
                            slowest = slowest.max(before.elapsed());
                        }
                    }
                    if time > ms(2000 + length) {
                        outage = None;
                    } else if time > ms(2000) && outage.is_none() {
                        outage = Some(Outage::begin(addr.port()));
                    }
                    std::thread::sleep(ms(10));
                }
                let got = output(child);
                println!(
                    "{length} ms, {then:?}: {} arrived, the oldest {} ms old, longest send {slowest:?}",
                    got[0], got[1]
                );
                // 100 ms is the limit, but Linux first looks after 200.
                let limit = if then == Then::Stops { 250 } else { 120 };
                assert!(got[0] > 50 && got[1] <= limit, "{length} ms, {then:?}: {got:?}");
                assert!(slowest < ms(250));
            }
        }
    }
}
