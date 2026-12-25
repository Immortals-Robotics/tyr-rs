//! Both ends of the control socket over real loopback connections. `Raw` is a peer that is
//! written out byte by byte and does not use the code under test.

#![allow(clippy::unwrap_used)]

use std::io::{ErrorKind, Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::thread;
use std::time::Instant;

use base::containers::FixedStr;
use base::msg::Manual;
use base::msg::control::{Holder, Reply, Request, Status, VERSION};
use base::rng::Rng;
use base::schema::to_bytes;
use base::{Duration, Record, TeamColor, Timestamp};
use io::control::{
    Arrived, Client, HANDSHAKE_LIMIT, MAX_CONNECTIONS, MAX_QUEUED_REPLIES, MAX_UNANSWERED, REQUESTS_PER_POLL,
    Server,
};
use io::net::Error;
use testkit::{assert_no_alloc, for_seeds};

#[global_allocator]
static ALLOC: testkit::CountingAlloc = testkit::CountingAlloc;

/// Only a broken test waits this long.
const LONG: Duration = Duration::from_secs(10);
const NOW: Timestamp = Timestamp::ZERO;

fn pause() {
    thread::sleep(std::time::Duration::from_millis(1));
}

fn wait_until(mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed().as_secs() < 10, "nothing happened for 10 s");
        pause();
    }
}

fn site(id: u32) -> Request {
    Request::Site { id, on: None }
}

/// A reply that says which request it belongs to.
fn answer(request: &Request) -> Reply {
    match request {
        Request::Status => {
            let status = Status { held: 0b10_0100, holder: Holder::Gone, ..Status::default() };
            Reply::Status { status: Status { held_team: TeamColor::Blue, config_version: 77, ..status } }
        }
        Request::Site { id, .. } => Reply::Refused { why: FixedStr::from_str_truncated(&id.to_string()) },
        _ => Reply::Done,
    }
}

fn reply(_: Arrived, request: &Request) -> Reply {
    answer(request)
}

fn hello(version: u32) -> Vec<u8> {
    [&b"TYRC"[..], &version.to_le_bytes()].concat()
}

/// Polls until `client` is connected.
fn connect(server: &mut Server) -> Client {
    let port = server.local_port();
    let client = thread::spawn(move || Client::connect(port, LONG));
    wait_until(|| {
        server.poll(NOW, reply);
        client.is_finished()
    });
    client.join().unwrap().unwrap()
}

/// Polls until `count` requests were handled.
fn poll_for(server: &mut Server, count: usize) {
    let mut handled = 0;
    wait_until(|| {
        handled += server.poll(NOW, reply);
        handled >= count
    });
    assert_eq!(handled, count);
}

/// Waits for `count` replies without polling the server.
fn collect(client: &mut Client, count: usize) -> Vec<Reply> {
    let mut got = Vec::new();
    wait_until(|| {
        client.replies(|reply| got.push(reply)).unwrap();
        got.len() >= count
    });
    assert_eq!(got.len(), count);
    got
}

struct Raw(TcpStream);

impl Raw {
    fn connect(server: &Server) -> Self {
        let stream = TcpStream::connect((Ipv4Addr::LOCALHOST, server.local_port())).unwrap();
        stream.set_nodelay(true).unwrap();
        stream.set_read_timeout(Some(std::time::Duration::from_secs(10))).unwrap();
        Self(stream)
    }

    fn say(&mut self, bytes: &[u8]) {
        self.0.write_all(bytes).unwrap();
    }

    fn expect(&mut self, bytes: &[u8]) {
        let mut got = vec![0; bytes.len()];
        self.0.read_exact(&mut got).unwrap();
        assert_eq!(got, bytes);
    }

    /// Reads until the server closes.
    fn expect_end(mut self) {
        match self.0.read(&mut [0; 64]) {
            Ok(0) => {}
            // Which one it is depends on the system.
            Err(error)
                if matches!(error.kind(), ErrorKind::ConnectionReset | ErrorKind::ConnectionAborted) => {}
            other => panic!("not closed: {other:?}"),
        }
    }
}

/// A raw peer that has shaken hands.
fn greeted(server: &mut Server) -> Raw {
    let mut raw = Raw::connect(server);
    raw.say(&hello(VERSION));
    accept(server, 1);
    raw.expect(&hello(VERSION));
    raw
}

/// Polls until there are `more` connections than now.
fn accept(server: &mut Server, more: usize) {
    let want = server.connections() + more;
    wait_until(|| {
        server.poll(NOW, reply);
        server.connections() == want
    });
}

fn refused(why: &str) -> Reply {
    Reply::Refused { why: FixedStr::from_str_truncated(why) }
}

#[test]
fn every_request_is_answered() {
    let path = FixedStr::from_str_truncated("soccer.attacker.kick_speed");
    let value = FixedStr::from_str_truncated(&"9".repeat(360));
    let requests = [
        Request::Status,
        Request::Stop,
        Request::Rearm { stop: Timestamp::from_nanos(3) },
        Request::Manual { manual: Manual { team: TeamColor::Blue, ..Manual::default() } },
        Request::Release,
        Request::Team { team: TeamColor::Blue, run: true },
        Request::ConfigSet { path, value },
        Request::ConfigReset { path, to_default: true },
        Request::ConfigRevert { path },
        Request::ConfigSave { path, per_machine: true },
        Request::Site { id: 5, on: Some(true) },
    ];
    // A new variant has to be added above.
    let base::schema::Kind::Enum(variants) = Request::DESC.kind else { unreachable!() };
    assert_eq!(variants.len(), requests.len());

    let mut server = Server::bind(0).unwrap();
    let mut client = connect(&mut server);
    let asking = thread::spawn(move || requests.map(|request| client.request(&request, LONG).unwrap()));
    let mut seen = Vec::new();
    wait_until(|| {
        server.poll(NOW, |_, request| {
            seen.push(*request);
            answer(request)
        });
        asking.is_finished()
    });
    // A stop comes once ahead of its turn.
    seen.dedup();
    assert_eq!(seen, requests);
    assert_eq!(asking.join().unwrap(), requests.map(|request| answer(&request)));
}

#[test]
fn pipelined_requests_are_answered_in_order_and_to_their_client() {
    let mut server = Server::bind(0).unwrap();
    let mut clients = [connect(&mut server), connect(&mut server)];
    for id in 0..30 {
        clients[0].send(&site(id)).unwrap();
        clients[1].send(&site(1000 + id)).unwrap();
    }
    poll_for(&mut server, 60);
    for (client, first) in clients.iter_mut().zip([0, 1000]) {
        let want: Vec<Reply> = (first..first + 30).map(|id| answer(&site(id))).collect();
        assert_eq!(collect(client, 30), want);
    }
    assert_eq!(clients[0].replies(|_| panic!("nothing is left")).unwrap(), 0);
}

#[test]
fn a_request_after_sends_gets_its_own_reply() {
    let mut server = Server::bind(0).unwrap();
    let mut client = connect(&mut server);
    let asking = thread::spawn(move || {
        client.send(&site(1)).unwrap();
        client.send(&site(2)).unwrap();
        let reply = client.request(&site(3), LONG).unwrap();
        // The socket does not wait again afterwards.
        assert_eq!(client.replies(|_| panic!("nothing is left")).unwrap(), 0);
        reply
    });
    wait_until(|| {
        server.poll(NOW, reply);
        asking.is_finished()
    });
    assert_eq!(asking.join().unwrap(), refused("3"));
}

#[test]
fn a_client_with_the_wrong_magic_or_version_is_closed() {
    let mut server = Server::bind(0).unwrap();
    for bytes in [b"GET / HTTP/1.1\r\n\r\n".to_vec(), hello(VERSION + 1)] {
        let mut raw = Raw::connect(&server);
        raw.say(&bytes);
        accept(&mut server, 1);
        // Before the close, so that the client can say which versions met.
        raw.expect(&hello(VERSION));
        wait_until(|| {
            assert_eq!(server.poll(NOW, reply), 0);
            server.connections() == 0
        });
        raw.expect_end();
    }
}

/// What `Client::connect` returns when the other side says `bytes`.
fn connect_to(bytes: &[u8], timeout: Duration) -> Result<Client, Error> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let client = thread::spawn(move || Client::connect(port, timeout));
    let (mut stream, _) = listener.accept().unwrap();
    stream.write_all(bytes).unwrap();
    client.join().unwrap()
}

#[test]
fn the_client_says_what_is_wrong_with_the_server() {
    let error = connect_to(&hello(41), LONG).err().unwrap();
    assert!(matches!(error, Error::Version { ours: VERSION, theirs: 41 }), "{error:?}");
    let text = error.to_string();
    assert!(text.contains("version 41") && text.contains(&format!("speak {VERSION}")), "{text}");

    let error = connect_to(b"SSH-2.0-x", LONG).err().unwrap();
    assert!(matches!(error, Error::Protocol(_)), "{error:?}");

    let error = connect_to(b"TYRC\x01", Duration::from_millis(50)).err().unwrap();
    assert!(matches!(&error, Error::Os(_, os) if os.kind() == ErrorKind::TimedOut), "{error:?}");
}

#[test]
fn a_stalled_handshake_is_dropped_and_an_idle_client_is_not() {
    let mut server = Server::bind(0).unwrap();
    let mut client = connect(&mut server);
    let mut stalled = Raw::connect(&server);
    stalled.say(&hello(VERSION)[..5]);
    accept(&mut server, 1);
    server.poll(NOW + HANDSHAKE_LIMIT, reply);
    assert_eq!(server.connections(), 2);
    server.poll(NOW + HANDSHAKE_LIMIT + Duration::from_nanos(1), reply);
    assert_eq!(server.connections(), 1);
    stalled.expect(&hello(VERSION));
    stalled.expect_end();

    server.poll(NOW + Duration::from_secs(3600), reply);
    client.send(&site(1)).unwrap();
    poll_for(&mut server, 1);
    assert_eq!(collect(&mut client, 1), [refused("1")]);
}

#[test]
fn a_connection_that_ends_inside_a_frame_handles_only_whole_ones() {
    let mut server = Server::bind(0).unwrap();
    let mut raw = greeted(&mut server);
    let frame = to_bytes(&Request::Stop);
    raw.say(&frame);
    raw.say(&frame[..frame.len() - 1]);
    poll_for(&mut server, 1);
    raw.expect(&to_bytes(&Reply::Done));
    drop(raw);
    wait_until(|| {
        assert_eq!(server.poll(NOW, reply), 0);
        server.connections() == 0
    });
}

#[test]
fn garbage_is_refused_and_the_connection_goes_on() {
    let mut server = Server::bind(0).unwrap();
    let mut raw = greeted(&mut server);
    raw.say(&vec![0xff; Request::SIZE]);
    raw.say(&to_bytes(&site(4)));
    // The garbage does not count and does not reach the handler.
    poll_for(&mut server, 1);
    raw.expect(&to_bytes(&refused("not a valid request")));
    raw.expect(&to_bytes(&refused("4")));
    assert_eq!(server.connections(), 1);
}

#[test]
fn a_client_that_does_not_read_is_dropped() {
    let mut server = Server::bind(0).unwrap();
    let mut good = connect(&mut server);
    let mut raw = greeted(&mut server);
    raw.0.set_nonblocking(true).unwrap();
    let frame = to_bytes(&Request::Status);
    // What a write that did not fit left over.
    let mut rest = 0..0;
    let mut handled = 0;
    let start = Instant::now();
    while server.connections() == 2 {
        assert!(start.elapsed().as_secs() < 30, "still connected after {handled} requests");
        for _ in 0..REQUESTS_PER_POLL {
            if rest.is_empty() {
                rest = 0..frame.len();
            }
            match raw.0.write(&frame[rest.clone()]) {
                Ok(len) => rest.start += len,
                Err(_) => break,
            }
        }
        handled += server.poll(NOW, reply);
    }
    assert!(handled > MAX_QUEUED_REPLIES, "{handled}");
    // The other client did not notice.
    good.send(&site(1)).unwrap();
    poll_for(&mut server, 1);
    assert_eq!(collect(&mut good, 1), [refused("1")]);
}

#[test]
fn a_flood_does_not_starve_the_others() {
    let mut server = Server::bind(0).unwrap();
    let mut flood = connect(&mut server);
    let mut good = connect(&mut server);
    let sent = 2 * REQUESTS_PER_POLL + 5;
    for _ in 0..sent {
        flood.send(&site(1)).unwrap();
    }
    good.send(&Request::Stop).unwrap();
    // Let everything arrive.
    thread::sleep(std::time::Duration::from_millis(50));
    let mut stops = 0;
    let first = server.poll(NOW, |_, request| {
        stops += usize::from(*request == Request::Stop);
        Reply::Done
    });
    assert!(stops >= 1);
    assert!(first <= REQUESTS_PER_POLL + 1, "{first}");
    poll_for(&mut server, sent + 1 - first);
}

/// Prevents: a stop waits until the files are written that others asked for before.
#[test]
fn a_stop_is_handled_before_everything_else() {
    let mut server = Server::bind(0).unwrap();
    let mut others = [connect(&mut server), connect(&mut server)];
    let mut person = connect(&mut server);
    for id in 0..MAX_UNANSWERED as u32 {
        others.iter_mut().for_each(|client| client.send(&site(id)).unwrap());
    }
    // Behind more of its own than one poll handles.
    for id in 0..20 {
        person.send(&site(100 + id)).unwrap();
    }
    person.send(&Request::Stop).unwrap();
    thread::sleep(std::time::Duration::from_millis(50));

    let mut seen = Vec::new();
    let handled = server.poll(NOW, |_, request| {
        seen.push(*request);
        // Not the reply that the client gets, which would come too early.
        if seen.len() == 1 { refused("early") } else { answer(request) }
    });
    assert_eq!(seen[0], Request::Stop);
    assert_eq!((handled, seen.len()), (3 * REQUESTS_PER_POLL, 3 * REQUESTS_PER_POLL + 1));
    poll_for(&mut server, 2 * MAX_UNANSWERED + 21 - handled);
    let want: Vec<Reply> = (0..20).map(|id| answer(&site(100 + id))).chain([Reply::Done]).collect();
    assert_eq!(collect(&mut person, 21), want, "in the order of the requests");
}

/// Prevents: orders by hand that waited while the stack hung are taken for new when it comes back,
/// and a robot drives on although its GUI has died.
#[test]
fn a_request_is_as_old_as_the_last_time_nothing_waited() {
    let at = |ms| NOW + Duration::from_millis(ms);
    let settle = || thread::sleep(std::time::Duration::from_millis(50));
    let mut server = Server::bind(0).unwrap();
    let mut clients = [connect(&mut server), connect(&mut server)];
    let mut poll = |ms: i64| {
        let mut seen = Vec::new();
        server.poll(at(ms), |arrived, request| {
            let Request::Site { id, .. } = request else { panic!("{request:?}") };
            seen.push((arrived.connection, *id, arrived.time));
            Reply::Done
        });
        seen
    };
    assert_eq!(poll(100), []);
    clients[0].send(&site(1)).unwrap();
    settle();
    let first = poll(105);
    let number = first[0].0;
    assert_eq!(first, [(number, 1, at(100))], "one poll ago at the most");

    // The stack hangs for three seconds.
    for id in 0..40 {
        clients[0].send(&site(id)).unwrap();
    }
    clients[1].send(&site(7)).unwrap();
    settle();
    let mut late = poll(3105);
    let other = late.pop().unwrap();
    assert!(other.0 != number && other.1 == 7 && other.2 == at(105), "{other:?}");
    // What stays in the inbox does not get younger there, nor does what comes behind it.
    clients[0].send(&site(40)).unwrap();
    settle();
    late.extend(poll(3110));
    late.extend(poll(3115));
    assert_eq!(late, (0..41).map(|id| (number, id, at(105))).collect::<Vec<_>>());

    clients[0].send(&site(9)).unwrap();
    settle();
    assert_eq!(poll(3120), [(number, 9, at(3115))], "as before");
}

/// A peer can send before it is accepted, and wait there for as long as the stack hangs.
#[test]
fn a_connection_that_waited_to_be_accepted_brings_nothing_new() {
    let at = |ms| NOW + Duration::from_millis(ms);
    let mut server = Server::bind(0).unwrap();
    server.poll(at(10), reply);
    let mut raw = Raw::connect(&server);
    raw.say(&hello(VERSION));
    raw.say(&to_bytes(&site(1)));
    thread::sleep(std::time::Duration::from_millis(50));
    assert_eq!(server.poll(at(3000), reply), 0, "only accepted");
    let mut times = Vec::new();
    server.poll(at(3005), |arrived, request| {
        times.push(arrived.time);
        answer(request)
    });
    assert_eq!(times, [at(10)]);
}

#[test]
fn connections_are_limited_and_a_free_place_is_used_again() {
    let mut server = Server::bind(0).unwrap();
    let mut clients: Vec<Client> = (0..MAX_CONNECTIONS).map(|_| connect(&mut server)).collect();
    let raw = Raw::connect(&server);
    let port = server.local_port();
    let refused = thread::spawn(move || Client::connect(port, LONG));
    wait_until(|| {
        server.poll(NOW, reply);
        refused.is_finished()
    });
    assert_eq!(server.connections(), MAX_CONNECTIONS);
    raw.expect_end();
    let error = refused.join().unwrap().err().unwrap();
    assert!(matches!(&error, Error::Os(_, os) if os.kind() != ErrorKind::TimedOut), "{error:?}");

    drop(clients.pop());
    wait_until(|| {
        server.poll(NOW, reply);
        server.connections() < MAX_CONNECTIONS
    });
    let mut last = connect(&mut server);
    last.send(&site(9)).unwrap();
    poll_for(&mut server, 1);
    assert_eq!(collect(&mut last, 1), [answer(&site(9))]);
}

#[test]
fn a_client_is_dead_after_an_error() {
    let mut server = Server::bind(0).unwrap();

    // Nobody polls, so there is no reply. A late one must not be taken for the next request's.
    let mut client = connect(&mut server);
    let error = client.request(&site(1), Duration::from_millis(20)).unwrap_err();
    assert!(matches!(&error, Error::Os(_, os) if os.kind() == ErrorKind::TimedOut), "{error:?}");
    assert!(matches!(client.request(&site(2), LONG), Err(Error::NotConnected)));
    assert!(matches!(client.send(&site(2)), Err(Error::NotConnected)));
    assert!(matches!(client.replies(|_| ()), Err(Error::NotConnected)));

    let mut client = connect(&mut server);
    drop(server);
    wait_until(|| client.replies(|_| panic!("no reply was due")).is_err());
    assert!(matches!(client.send(&site(2)), Err(Error::NotConnected)));
}

/// Prevents: a GUI goes on sending orders by hand while the stack hangs, and the stack carries out
/// thousands of them when it comes back, each as if it were new.
#[test]
fn a_stack_that_hangs_gets_no_backlog() {
    let mut server = Server::bind(0).unwrap();
    let mut client = connect(&mut server);
    // Neither call blocks, or this would hang.
    for id in 0..MAX_UNANSWERED as u32 {
        client.send(&site(id)).unwrap();
    }
    let error = client.send(&site(999)).unwrap_err();
    assert!(error.to_string().contains("the stack does not answer"), "{error}");
    assert!(matches!(client.send(&site(999)), Err(Error::NotConnected)));
    assert!(matches!(client.replies(|_| ()), Err(Error::NotConnected)));

    // Let the end of the connection arrive.
    thread::sleep(std::time::Duration::from_millis(50));
    let port = server.local_port();
    let next = thread::spawn(move || {
        let mut client = Client::connect(port, LONG).unwrap();
        client.request(&site(1000), LONG).unwrap()
    });
    let mut seen = Vec::new();
    wait_until(|| {
        server.poll(NOW, |_, request| {
            seen.push(*request);
            answer(request)
        });
        next.is_finished()
    });
    assert_eq!(next.join().unwrap(), refused("1000"));
    assert_eq!(seen, [site(1000)], "nothing from the old connection");
}

/// The bound counts what is outstanding, not what was sent, and a stack that comes back in time
/// answers everything.
#[test]
fn a_client_that_collects_can_go_on_at_the_bound() {
    let mut server = Server::bind(0).unwrap();
    let mut client = connect(&mut server);
    for _ in 0..3 {
        for id in 0..MAX_UNANSWERED as u32 {
            client.send(&site(id)).unwrap();
        }
        poll_for(&mut server, MAX_UNANSWERED);
        assert_eq!(collect(&mut client, MAX_UNANSWERED).last(), Some(&refused("63")));
    }
}

/// The requests that a poll left for later are dropped too.
#[test]
fn a_client_that_leaves_takes_its_requests_along() {
    let mut server = Server::bind(0).unwrap();
    let mut raw = greeted(&mut server);
    for id in 0..MAX_UNANSWERED as u32 {
        raw.say(&to_bytes(&site(id)));
    }
    thread::sleep(std::time::Duration::from_millis(50));
    assert_eq!(server.poll(NOW, reply), REQUESTS_PER_POLL);
    drop(raw);
    thread::sleep(std::time::Duration::from_millis(50));
    assert_eq!(server.poll(NOW, reply), 0);
    assert_eq!(server.connections(), 0);
}

/// Prevents: a person stops the robots while the stack hangs, their GUI gives up on the silent
/// stack and closes, and the stack comes back, throws the stop away with the connection and plays on.
#[test]
fn a_stop_outlives_its_connection() {
    let mut server = Server::bind(0).unwrap();
    let mut raw = greeted(&mut server);
    for request in [site(1), Request::Stop, site(2)] {
        raw.say(&to_bytes(&request));
    }
    drop(raw);
    thread::sleep(std::time::Duration::from_millis(50));
    let mut seen = Vec::new();
    let handled = server.poll(NOW, |_, request| {
        seen.push(*request);
        answer(request)
    });
    assert_eq!(seen, [Request::Stop], "the stop and nothing else of a client that left");
    assert_eq!((handled, server.connections()), (0, 0));
}

/// Prevents: the GUI has replies that it has not read when it gives up, closing with them unread
/// resets the connection, and Windows then throws away the stop that the stack had not read yet.
#[test]
fn a_client_that_leaves_with_unread_replies_still_delivers_its_stop() {
    let mut server = Server::bind(0).unwrap();
    let mut client = connect(&mut server);
    for id in 0..8 {
        client.send(&site(id)).unwrap();
    }
    poll_for(&mut server, 8);
    // The replies are on their way or there, and nobody collects them.
    thread::sleep(std::time::Duration::from_millis(50));
    client.send(&Request::Stop).unwrap();
    drop(client);
    thread::sleep(std::time::Duration::from_millis(50));
    let mut seen = Vec::new();
    server.poll(NOW, |_, request| {
        seen.push(*request);
        answer(request)
    });
    assert_eq!(seen, [Request::Stop]);
}

/// The same for a tool that connects, sends a stop and exits, all before the stack has read the
/// tool's half of the handshake. The tool has the stack's half by then, as [`Client::connect`]
/// waits for it: one that left sooner would, on Windows, take along what it sent.
#[test]
fn a_stop_right_behind_the_handshake_outlives_its_connection() {
    let mut server = Server::bind(0).unwrap();
    // Accepted by the last poll in here, which has not read from it yet.
    let mut raw = greeted(&mut server);
    raw.say(&to_bytes(&site(1)));
    raw.say(&to_bytes(&Request::Stop));
    drop(raw);
    thread::sleep(std::time::Duration::from_millis(50));
    let mut seen = Vec::new();
    server.poll(NOW, |_, request| {
        seen.push(*request);
        answer(request)
    });
    assert_eq!(seen, [Request::Stop]);
    assert_eq!(server.connections(), 0);
}

#[test]
fn an_open_connection_does_not_use_the_heap() {
    let mut server = Server::bind(0).unwrap();
    let mut client = connect(&mut server);
    let done = |_: Arrived, _: &Request| Reply::Done;
    assert_no_alloc(|| {
        for _ in 0..10 {
            assert_eq!(server.poll(NOW, done), 0);
        }
    });
    for _ in 0..3 {
        // More than one poll takes, so that both paths through the buffers run.
        let count = REQUESTS_PER_POLL + 3;
        let mut handled = 0;
        let mut replies = 0;
        assert_no_alloc(|| {
            for id in 0..count {
                client.send(&site(id as u32)).unwrap();
            }
            wait_until(|| {
                handled += server.poll(NOW, done);
                replies += client.replies(|reply| assert_eq!(reply, Reply::Done)).unwrap();
                replies == count
            });
        });
        assert_eq!(handled, count);
    }
}

#[test]
fn frames_may_arrive_in_any_pieces() {
    for_seeds(40, |seed| {
        let mut rng = Rng::new(seed);
        let mut server = Server::bind(0).unwrap();
        let mut raw = Raw::connect(&server);
        let count = 1 + rng.below(40);
        let mut stream = hello(VERSION);
        for id in 0..count {
            stream.extend(to_bytes(&site(id)));
        }
        let mut seen = Vec::new();
        let mut handle = |_: Arrived, request: &Request| {
            seen.push(*request);
            answer(request)
        };
        let mut rest = &stream[..];
        while !rest.is_empty() {
            // Single bytes at times, several frames at others.
            let limit = [2, 64, Request::SIZE as u32, 6 * Request::SIZE as u32][rng.below(4) as usize];
            let (piece, after) = rest.split_at((1 + rng.below(limit) as usize).min(rest.len()));
            raw.say(piece);
            rest = after;
            if rng.below(3) > 0 {
                server.poll(NOW, &mut handle);
            }
        }
        let mut replies = Vec::new();
        raw.0.set_nonblocking(true).unwrap();
        wait_until(|| {
            server.poll(NOW, &mut handle);
            let mut buf = [0; 700];
            while let Ok(len @ 1..) = raw.0.read(&mut buf) {
                replies.extend_from_slice(&buf[..len]);
            }
            replies.len() >= hello(VERSION).len() + count as usize * Reply::SIZE
        });
        assert_eq!(seen, (0..count).map(site).collect::<Vec<_>>());
        let mut want = hello(VERSION);
        want.extend((0..count).flat_map(|id| to_bytes(&answer(&site(id)))));
        assert!(replies == want);
    });
}
