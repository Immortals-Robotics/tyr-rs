//! The connection to a running stack. Everything the GUI tells the stack goes through here,
//! and nothing else in the GUI touches the control socket.
//!
//! A thread owns the socket, so that no frame waits for the network. It connects, and tries
//! again once a second while there is no stack. While connected it sends what the frame asked
//! for at once, asks for the status a few times a second, and repeats the orders for robots
//! held by hand, which the stack takes as its sign that a person is still there.
//!
//! That sign must not outlive the person's view of the robots. The window says every frame
//! what it holds ([`Link::hold`]), and orders that were not renewed for [`HELD_FRESH`] are no
//! longer sent. So a window that hangs or is not drawn lets go, and the stack halts the
//! robots it held.

use std::collections::VecDeque;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use base::msg::Manual;
use base::msg::control::{Reply, Request, Status};
use io::control::Client;
use io::net::Error;

/// How long after a failed attempt the next one is made.
const RETRY: Duration = Duration::from_secs(1);
const CONNECT_TIMEOUT: base::Duration = base::Duration::from_millis(300);
const STATUS_PERIOD: Duration = Duration::from_millis(200);
/// The stack halts a held robot when it hears nothing for 200 ms by default, and for 50 ms at
/// the least it can be set to. This leaves room for a late frame or two at the default.
const MANUAL_PERIOD: Duration = Duration::from_millis(33);
/// Orders that the window has not renewed for this long are not repeated any more.
pub const HELD_FRESH: Duration = Duration::from_millis(150);
/// A stack that owes a reply for this long is taken for hung.
const SILENCE: Duration = Duration::from_secs(1);
/// How often the thread looks for replies. The socket does not wake it.
const POLL: Duration = Duration::from_millis(5);

/// What the frame reads of the connection.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct View {
    pub connected: bool,
    /// Counts the connections that were made. What was said to one stack is not said to the
    /// next, and this tells them apart also when the frames between them were not drawn.
    pub connection: u64,
    /// Why there is no connection. Empty while connected.
    pub problem: String,
    /// The newest status. `None` until the first one of a connection has come.
    pub status: Option<Status>,
}

/// A request the stack did not carry out.
#[derive(Clone, Debug, PartialEq)]
pub struct Refusal {
    /// What was asked, for a person to read.
    pub what: String,
    pub why: String,
}

#[derive(Default)]
struct Shared {
    view: View,
    refusals: Vec<Refusal>,
    held: Option<(Manual, Instant)>,
}

enum Order {
    Request(Box<Request>),
    Quit,
}

pub struct Link {
    pub port: u16,
    shared: Arc<Mutex<Shared>>,
    orders: Sender<Order>,
    thread: Option<JoinHandle<()>>,
}

impl Link {
    /// Starts looking for a stack on `port` of this machine. `changed` is called, from the
    /// link's thread, when [`Link::view`] or [`Link::take_refusals`] has something new.
    pub fn start(port: u16, changed: impl Fn() + Send + 'static) -> std::io::Result<Self> {
        let shared = Arc::new(Mutex::new(Shared::default()));
        let (orders, inbox) = mpsc::channel();
        let thread = {
            let shared = Arc::clone(&shared);
            std::thread::Builder::new()
                .name("link".into())
                .spawn(move || run(port, &shared, &inbox, changed))?
        };
        Ok(Self { port, shared, orders, thread: Some(thread) })
    }

    pub fn view(&self) -> View {
        lock(&self.shared).view.clone()
    }

    /// The refusals since the last call, oldest first.
    pub fn take_refusals(&self) -> Vec<Refusal> {
        std::mem::take(&mut lock(&self.shared).refusals)
    }

    /// Sends `request` as soon as possible. Without a stack it is refused.
    pub fn send(&self, request: Request) {
        // The thread ends only when the link is dropped.
        let _ = self.orders.send(Order::Request(Box::new(request)));
    }

    /// Says what the window holds by hand right now. To be called in every frame while any
    /// robot is held, and once more with none to give the last ones back.
    ///
    /// `connection` is the [`View::connection`] the window decided on. Orders for a stack
    /// that is gone by now are dropped.
    pub fn hold(&self, manual: &Manual, connection: u64) {
        let mut state = lock(&self.shared);
        if state.view.connected && state.view.connection == connection {
            state.held = Some((*manual, Instant::now()));
        }
    }
}

impl Drop for Link {
    fn drop(&mut self) {
        let _ = self.orders.send(Order::Quit);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn lock(shared: &Mutex<Shared>) -> MutexGuard<'_, Shared> {
    // Whoever panicked with the lock held had no half-done change in it.
    shared.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What a request is called in a refusal.
pub fn describe(request: &Request) -> String {
    let below = |path: &str| if path.is_empty() { "everything".to_string() } else { path.to_string() };
    match request {
        Request::Status => "status".into(),
        Request::Stop => "stop".into(),
        Request::Rearm { .. } => "re-arm".into(),
        Request::Manual { .. } => "orders by hand".into(),
        Request::Team { team, run } => format!("switch the AI of {team} {}", if *run { "on" } else { "off" }),
        Request::ConfigSet { path, value } => format!("set {} = {}", path.as_str(), value.as_str()),
        Request::ConfigReset { path, to_default: true } => format!("reset {} to the defaults", below(path)),
        Request::ConfigReset { path, to_default: false } => {
            format!("reset {} to the project file", below(path))
        }
        Request::ConfigRevert { path } => format!("drop the edits of {}", below(path)),
        Request::ConfigSave { path, per_machine: false } => format!("save {}", below(path)),
        Request::ConfigSave { path, per_machine: true } => format!("save {} for this machine", below(path)),
        Request::Site { id, on } => format!("switch debug site {id:#010x} {on:?}"),
    }
}

/// An open connection and what is owed on it.
struct Conn {
    client: Client,
    /// One entry per request without a reply, oldest first: what to call it if it is
    /// refused, or `None` for one the thread sent by itself.
    owed: VecDeque<Option<String>>,
    /// When the oldest entry of `owed` became the oldest.
    waiting_since: Instant,
    next_status: Instant,
    next_manual: Instant,
    /// The robots in the last orders by hand that were sent.
    sent_mask: u16,
}

impl Conn {
    fn send(&mut self, request: &Request, what: Option<String>) -> Result<(), Error> {
        self.client.send(request)?;
        if self.owed.is_empty() {
            self.waiting_since = Instant::now();
        }
        self.owed.push_back(what);
        Ok(())
    }
}

fn run(port: u16, shared: &Mutex<Shared>, orders: &Receiver<Order>, changed: impl Fn()) {
    let mut connection = 0;
    loop {
        let mut conn = match Client::connect(port, CONNECT_TIMEOUT) {
            Ok(client) => {
                let now = Instant::now();
                let mut state = lock(shared);
                connection += 1;
                state.view = View { connected: true, connection, problem: String::new(), status: None };
                // What was held for a stack before this one is not this one's business.
                state.held = None;
                drop(state);
                changed();
                Conn {
                    client,
                    owed: VecDeque::new(),
                    waiting_since: now,
                    next_status: now,
                    next_manual: now,
                    sent_mask: 0,
                }
            }
            Err(error) => {
                let problem = error.to_string();
                let mut state = lock(shared);
                let new = state.view.problem != problem;
                state.view = View { connected: false, connection, problem, status: None };
                drop(state);
                if new {
                    changed();
                }
                if !refuse_for(RETRY, shared, orders, &changed) {
                    return;
                }
                continue;
            }
        };
        let ended = loop {
            match orders.recv_timeout(POLL) {
                Ok(Order::Quit) | Err(RecvTimeoutError::Disconnected) => return,
                Ok(Order::Request(request)) => {
                    if let Err(error) = conn.send(&request, Some(describe(&request))) {
                        break error.to_string();
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
            }
            if let Err(error) = step(&mut conn, shared, &changed) {
                break error;
            }
        };
        let mut state = lock(shared);
        state.view = View { connected: false, connection, problem: ended.clone(), status: None };
        state.held = None;
        let lost = conn.owed.into_iter().flatten();
        state
            .refusals
            .extend(lost.map(|what| Refusal { what, why: format!("the connection ended: {ended}") }));
        drop(state);
        changed();
    }
}

/// Refuses what is asked for while there is no stack, for `time`. `false` when the link
/// is to end.
fn refuse_for(time: Duration, shared: &Mutex<Shared>, orders: &Receiver<Order>, changed: &impl Fn()) -> bool {
    let until = Instant::now() + time;
    loop {
        match orders.recv_timeout(until.saturating_duration_since(Instant::now())) {
            Ok(Order::Quit) | Err(RecvTimeoutError::Disconnected) => return false,
            Err(RecvTimeoutError::Timeout) => return true,
            Ok(Order::Request(request)) => {
                let refusal = Refusal { what: describe(&request), why: "no stack is connected".into() };
                lock(shared).refusals.push(refusal);
                changed();
            }
        }
    }
}

/// Sends what is due and takes in the replies.
fn step(conn: &mut Conn, shared: &Mutex<Shared>, changed: &impl Fn()) -> Result<(), String> {
    let now = Instant::now();
    let failed = |error: Error| error.to_string();
    if now >= conn.next_manual {
        conn.next_manual = now + MANUAL_PERIOD;
        let held = lock(shared).held.filter(|(_, at)| now.duration_since(*at) < HELD_FRESH);
        if let Some((manual, _)) = held {
            let mask = manual.orders.mask();
            // The first one with nobody in it gives the last robots back. After it there is
            // nothing to say.
            if mask | conn.sent_mask != 0 {
                conn.send(&Request::Manual { manual }, None).map_err(failed)?;
                conn.sent_mask = mask;
            }
        }
    }
    if now >= conn.next_status {
        conn.next_status = now + STATUS_PERIOD;
        conn.send(&Request::Status, None).map_err(failed)?;
    }

    let (mut statuses, mut refusals) = (None, Vec::new());
    let owed = &mut conn.owed;
    let mut answered = 0;
    let result = conn.client.replies(|reply| {
        answered += 1;
        let what = owed.pop_front().flatten();
        match reply {
            Reply::Done => {}
            Reply::Status { status } => statuses = Some(status),
            Reply::Refused { why } => refusals.push(Refusal {
                what: what.unwrap_or_else(|| "orders by hand".into()),
                why: why.as_str().to_string(),
            }),
        }
    });
    if answered > 0 {
        conn.waiting_since = now;
    }
    let news = {
        let mut state = lock(shared);
        let before = state.view.status;
        if let Some(status) = statuses {
            state.view.status = Some(status);
        }
        let same = |a: Option<Status>, b: Option<Status>| match (a, b) {
            (Some(a), Some(b)) => Status { time: b.time, ..a } == b,
            (a, b) => a.is_none() && b.is_none(),
        };
        let news = !refusals.is_empty() || !same(before, state.view.status);
        state.refusals.append(&mut refusals);
        news
    };
    if news {
        changed();
    }
    result.map_err(failed)?;
    if !conn.owed.is_empty() && now.duration_since(conn.waiting_since) > SILENCE {
        return Err("the stack does not answer".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use base::containers::FixedStr;
    use base::msg::ManualOrder;
    use base::{RobotId, TeamColor, Timestamp};
    use io::control::Server;

    /// A stack's end of the socket, polled by the test, that notes what it is asked.
    struct Stack {
        server: Server,
        asked: Vec<Request>,
        refuse_config: bool,
    }

    impl Stack {
        fn new() -> Self {
            Self { server: Server::bind(0).unwrap(), asked: vec![], refuse_config: false }
        }

        /// Answers for `time`, or until `done` says so.
        fn serve(&mut self, time: Duration, mut done: impl FnMut(&[Request]) -> bool) -> bool {
            let until = Instant::now() + time;
            while Instant::now() < until {
                let (asked, refuse) = (&mut self.asked, self.refuse_config);
                self.server.poll(Timestamp::from_nanos(0), |_, request| {
                    if !matches!(request, Request::Status) {
                        asked.push(*request);
                    }
                    match request {
                        Request::Status => {
                            Reply::Status { status: Status { config_version: 7, ..Status::default() } }
                        }
                        Request::ConfigSet { .. } if refuse => {
                            Reply::Refused { why: FixedStr::from_str_truncated("out of range") }
                        }
                        _ => Reply::Done,
                    }
                });
                if done(&self.asked) {
                    return true;
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            false
        }
    }

    const LONG: Duration = Duration::from_secs(5);

    fn holding(robot: usize) -> Manual {
        let mut manual = Manual { team: TeamColor::Blue, ..Manual::default() };
        manual.orders.insert(RobotId::from_index(robot), ManualOrder::Hold);
        manual
    }

    fn manuals(asked: &[Request]) -> Vec<u16> {
        let masks = asked.iter().filter_map(|request| match request {
            Request::Manual { manual } => Some(manual.orders.mask()),
            _ => None,
        });
        masks.collect()
    }

    #[test]
    fn a_stack_is_found_and_its_status_read() {
        let mut stack = Stack::new();
        let link = Link::start(stack.server.local_port(), || {}).unwrap();
        assert!(stack.serve(LONG, |_| link.view().status.is_some()));
        let view = link.view();
        assert!(view.connected && view.problem.is_empty());
        assert_eq!(view.status.unwrap().config_version, 7);
    }

    #[test]
    fn an_order_reaches_the_stack_once() {
        let mut stack = Stack::new();
        let link = Link::start(stack.server.local_port(), || {}).unwrap();
        assert!(stack.serve(LONG, |_| link.view().connected));
        // Not a stop: the server hands that one over twice, ahead of its turn and in it.
        let orders = [
            Request::Team { team: TeamColor::Yellow, run: false },
            Request::Rearm { stop: Timestamp::from_nanos(3) },
        ];
        orders.iter().for_each(|order| link.send(*order));
        assert!(stack.serve(LONG, |asked| asked.len() == 2));
        stack.serve(Duration::from_millis(100), |_| false);
        assert_eq!(stack.asked, orders);
        assert_eq!(link.take_refusals(), []);
    }

    #[test]
    fn a_refusal_names_the_request_and_the_reason() {
        let mut stack = Stack::new();
        stack.refuse_config = true;
        let link = Link::start(stack.server.local_port(), || {}).unwrap();
        assert!(stack.serve(LONG, |_| link.view().connected));
        let path = FixedStr::from_str_truncated("soccer.goalie.box_notch");
        link.send(Request::ConfigSet { path, value: FixedStr::from_str_truncated("-5.0") });
        let mut refusals = vec![];
        assert!(stack.serve(LONG, |_| {
            refusals.extend(link.take_refusals());
            !refusals.is_empty()
        }));
        let expected =
            Refusal { what: "set soccer.goalie.box_notch = -5.0".into(), why: "out of range".into() };
        assert_eq!(refusals, [expected]);
    }

    #[test]
    fn held_robots_are_repeated_only_while_the_window_renews_them() {
        let mut stack = Stack::new();
        let link = Link::start(stack.server.local_port(), || {}).unwrap();
        assert!(stack.serve(LONG, |_| link.view().connected));

        // A window that draws: the orders keep coming, faster than the stack's timeout.
        let began = Instant::now();
        assert!(stack.serve(LONG, |asked| {
            link.hold(&holding(3), 1);
            manuals(asked).len() >= 10
        }));
        let took = began.elapsed();
        assert!(took < Duration::from_millis(1500), "ten orders took {took:?}");
        assert!(manuals(&stack.asked).iter().all(|mask| *mask == 1 << 3));

        // A window that hangs: after a moment nothing is sent on its behalf.
        stack.serve(HELD_FRESH + MANUAL_PERIOD * 2, |_| false);
        let before = manuals(&stack.asked).len();
        stack.serve(Duration::from_millis(300), |_| false);
        assert_eq!(manuals(&stack.asked).len(), before, "orders went on without the window");

        // It draws again and lets go: one order with nobody in it, then silence.
        link.hold(&Manual { team: TeamColor::Blue, ..Manual::default() }, 1);
        assert!(stack.serve(LONG, |asked| manuals(asked).last() == Some(&0)));
        let before = manuals(&stack.asked).len();
        stack.serve(Duration::from_millis(200), |asked| {
            link.hold(&Manual::default(), 1);
            manuals(asked).len() > before
        });
        assert_eq!(manuals(&stack.asked).len(), before, "nothing held, and still orders by hand");
    }

    #[test]
    fn without_a_stack_an_order_is_refused_and_a_new_stack_is_found() {
        let port = {
            // A port that was free a moment ago.
            let stack = Stack::new();
            stack.server.local_port()
        };
        let link = Link::start(port, || {}).unwrap();
        let until = Instant::now() + LONG;
        while link.view().problem.is_empty() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!link.view().connected);
        link.send(Request::Rearm { stop: Timestamp::from_nanos(1) });
        let mut refusals = vec![];
        while refusals.is_empty() && Instant::now() < until {
            refusals.extend(link.take_refusals());
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(refusals, [Refusal { what: "re-arm".into(), why: "no stack is connected".into() }]);

        let Ok(server) = Server::bind(port) else {
            // Somebody else took the port meanwhile. Nothing more to learn here.
            return;
        };
        let mut stack = Stack { server, asked: vec![], refuse_config: false };
        assert!(stack.serve(LONG, |_| link.view().status.is_some()));
    }

    #[test]
    fn a_stack_that_goes_away_is_noticed_and_what_was_held_is_dropped() {
        let mut stack = Stack::new();
        let link = Link::start(stack.server.local_port(), || {}).unwrap();
        assert!(stack.serve(LONG, |asked| {
            link.hold(&holding(1), 1);
            !manuals(asked).is_empty()
        }));
        drop(stack);
        let until = Instant::now() + LONG;
        while link.view().connected && Instant::now() < until {
            link.hold(&holding(1), 1);
            std::thread::sleep(Duration::from_millis(5));
        }
        let view = link.view();
        assert!(!view.connected && !view.problem.is_empty(), "{view:?}");
        assert_eq!(view.connection, 1);

        // The next stack on the port is another connection, also for a window that saw
        // nothing of the time between them.
        let Ok(server) = Server::bind(link.port) else { return };
        let mut stack = Stack { server, asked: vec![], refuse_config: false };
        assert!(stack.serve(LONG, |_| link.view().connected));
        assert_eq!(link.view().connection, 2);
        stack.serve(MANUAL_PERIOD * 4, |_| false);
        assert_eq!(manuals(&stack.asked), [], "what was held for the stack before is not this one's");
    }
}
