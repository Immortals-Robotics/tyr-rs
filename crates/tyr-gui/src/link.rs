//! The connection to a running stack. Everything the GUI tells the stack goes through here,
//! and nothing else in the GUI touches the control socket.
//!
//! A thread owns the socket, so that no frame waits for the network. It connects, and tries
//! again once a second while there is no stack. While connected it sends what the frame asked
//! for, asks for the status a few times a second, and repeats the orders for robots held by
//! hand, which the stack takes as its sign that a person is still there.
//!
//! That sign must not outlive the person's view of the robots. The window says every frame
//! what it holds ([`Link::hold`]), and orders that were not renewed for [`HELD_FRESH`] are no
//! longer sent. So a window that hangs or is not drawn lets go, and the stack halts the
//! robots it held. Such orders do not come back by themselves either: the next
//! [`Link::hold`] is told that they [lapsed](Hold::Lapsed), and the window decides anew.
//!
//! From the last frame that was drawn to the halt it takes at most [`HELD_FRESH`], then the
//! stack's `shell.safety.manual_timeout` (200 ms unless it was changed), then one tick of
//! the stack.
//!
//! A stop is the one request that is not given up when the connection fails or there is
//! none. It goes ahead of everything else, and to the next connection too if this one ends
//! before the stack has answered it, for [`STOP_KEPT`]. A stack that hangs is the case a stop
//! is most needed in: its connection is kept beside the attempts at a new one, and the stop
//! is written to it, where the stack finds it first when it wakes.
//! A stop that was asked for as the window closes is still sent.

use std::collections::VecDeque;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use base::TeamColor;
use base::msg::Manual;
use base::msg::control::{Holder, Reply, Request, Status};
use io::control::{Client, MAX_UNANSWERED};
use io::net::Error;

/// How long after a failed attempt the next one is made.
const RETRY: Duration = Duration::from_secs(1);
const CONNECT_TIMEOUT: base::Duration = base::Duration::from_millis(300);
const STATUS_PERIOD: Duration = Duration::from_millis(200);
/// The stack halts a held robot when it hears nothing for 200 ms by default, and for 50 ms at
/// the least it can be set to. This leaves room for a late frame or two at the default.
const MANUAL_PERIOD: Duration = Duration::from_millis(33);
/// Orders that the window has not renewed for this long are not repeated any more, and are
/// not taken up again. Three frames of a window that holds robots.
pub const HELD_FRESH: Duration = Duration::from_millis(100);
/// A machine that slept did not count the time on the clock [`HELD_FRESH`] is measured
/// with, and neither did the stack. The clock on the wall did: orders that are this much
/// older by it have lapsed too. Longer than any step that keeps a clock in time.
const SLEPT: Duration = Duration::from_secs(1);
/// A stack that owes a reply for this long is taken for hung.
const SILENCE: Duration = Duration::from_secs(1);
/// How often the thread looks for replies. The socket does not wake it.
const POLL: Duration = Duration::from_millis(5);
/// How long a stop that no stack has answered is still tried.
pub const STOP_KEPT: Duration = Duration::from_secs(5);
/// What a pane asks for is sent only while fewer requests than this are unanswered. A pane
/// can ask for hundreds in one frame, and the stack ends a connection that is owed
/// [`MAX_UNANSWERED`].
const ASKED_AT_ONCE: usize = MAX_UNANSWERED / 2;
/// The status and the orders by hand, which the thread sends by itself, stay below this. The
/// rest is for the stop.
const OWN_AT_ONCE: usize = MAX_UNANSWERED - 8;
/// More requests than this are not kept waiting.
const MOST_WAITING: usize = 4096;

/// What the frame reads of the connection.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct View {
    pub connected: bool,
    /// Counts what ended every hold without the window's doing: a new connection, and the
    /// stack refusing the orders by hand. Orders are held only for the epoch they were
    /// decided in, which also covers a window that saw nothing of the time between.
    pub epoch: u64,
    /// Why there is no connection. Empty while connected.
    pub problem: String,
    /// The newest status. `None` until the first one of a connection has come.
    pub status: Option<Status>,
    /// A stop was asked for and no stack has answered it yet.
    pub stop_unanswered: bool,
    /// Who is held by hand. `None` until the stack has said it.
    pub held: Option<HeldByHand>,
}

/// The robots that the stack has as held by hand, in this window or anywhere else: from its last
/// status, or from its answer to this window's orders if that came later.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HeldByHand {
    pub team: TeamColor,
    /// A bit for each.
    pub robots: u16,
    pub holder: Holder,
}

/// A request that was not carried out.
#[derive(Clone, Debug, PartialEq)]
pub struct Refusal {
    /// What was asked, for a person to read.
    pub what: String,
    pub why: String,
}

/// What became of orders given to [`Link::hold`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hold {
    /// They are repeated to the stack from now on.
    Taken,
    /// There is no stack, or it is not the one they were decided for. Nothing is sent.
    Dropped,
    /// The orders before these were not renewed in time, so the stack has halted those
    /// robots or is about to. Neither they nor these were taken: a person has to say again
    /// what the robots do.
    Lapsed,
}

#[derive(Default)]
struct Shared {
    view: View,
    refusals: Vec<Refusal>,
    held: Option<Held>,
}

/// The orders by hand as the window last said them, and when.
#[derive(Clone, Copy)]
struct Held {
    manual: Manual,
    at: Instant,
    wall: SystemTime,
}

impl Held {
    /// Whether the window has said them again in time.
    fn is_fresh(&self, now: Instant, wall: SystemTime) -> bool {
        let slept = wall.duration_since(self.wall).is_ok_and(|passed| passed >= SLEPT);
        now.duration_since(self.at) < HELD_FRESH && !slept
    }
}

enum Order {
    Request(Box<Request>),
    Quit,
}

pub struct Link {
    pub port: u16,
    shared: Arc<Mutex<Shared>>,
    orders: Sender<Order>,
    /// Ends when the thread does.
    running: Receiver<()>,
}

/// Sends the emergency stop without the window, from any thread.
#[derive(Clone)]
pub struct Stopper {
    shared: Arc<Mutex<Shared>>,
    orders: Sender<Order>,
}

impl Stopper {
    /// The same as [`Link::send`] with a stop. Does nothing once the link is gone.
    pub fn stop(&self) {
        lock(&self.shared).view.stop_unanswered = true;
        let _ = self.orders.send(Order::Request(Box::new(Request::Stop)));
    }
}

/// How long a link that is dropped waits for its thread, which may have been handed a stop
/// just now.
const LAST_WORDS: Duration = Duration::from_millis(100);
/// The same while a stop is known to wait. The thread can be in the middle of a connection
/// attempt to a stack that hangs, and writes the stop to it after that.
const LAST_STOP: Duration = Duration::from_millis(400);

impl Link {
    /// Starts looking for a stack on `port` of this machine. `changed` is called, from the
    /// link's thread, when [`Link::view`] or [`Link::take_refusals`] has something new.
    pub fn start(port: u16, changed: impl Fn() + Send + 'static) -> std::io::Result<Self> {
        let shared = Arc::new(Mutex::new(Shared::default()));
        let (orders, inbox) = mpsc::channel();
        let for_thread = Arc::clone(&shared);
        let (alive, running) = mpsc::channel();
        std::thread::Builder::new().name("link".into()).spawn(move || {
            run(port, &for_thread, &inbox, changed);
            drop(alive);
        })?;
        Ok(Self { port, shared, orders, running })
    }

    pub fn view(&self) -> View {
        lock(&self.shared).view.clone()
    }

    /// The refusals since the last call, oldest first.
    pub fn take_refusals(&self) -> Vec<Refusal> {
        std::mem::take(&mut lock(&self.shared).refusals)
    }

    /// Sends `request` as soon as possible. Without a stack it is refused, unless it is a
    /// stop, which waits for one.
    pub fn send(&self, request: Request) {
        if request == Request::Stop {
            return self.stopper().stop();
        }
        if request == Request::Release {
            // Repeated once more after it, they would take the robots back.
            lock(&self.shared).held = None;
        }
        // The thread ends only when the link is dropped.
        let _ = self.orders.send(Order::Request(Box::new(request)));
    }

    pub fn stopper(&self) -> Stopper {
        Stopper { shared: Arc::clone(&self.shared), orders: self.orders.clone() }
    }

    /// Says what the window holds by hand right now. To be called in every frame while any
    /// robot is held, and once more with none to give the last ones back.
    ///
    /// `epoch` is the [`View::epoch`] the window decided in.
    pub fn hold(&self, manual: &Manual, epoch: u64) -> Hold {
        let mut state = lock(&self.shared);
        if !state.view.connected || state.view.epoch != epoch {
            return Hold::Dropped;
        }
        let (now, wall) = (Instant::now(), SystemTime::now());
        let lapsed = |before: &Held| !before.manual.orders.is_empty() && !before.is_fresh(now, wall);
        if state.held.as_ref().is_some_and(lapsed) {
            state.held = None;
            return Hold::Lapsed;
        }
        state.held = Some(Held { manual: *manual, at: now, wall });
        Hold::Taken
    }
}

impl Drop for Link {
    fn drop(&mut self) {
        let _ = self.orders.send(Order::Quit);
        let stop = lock(&self.shared).view.stop_unanswered;
        let _ = self.running.recv_timeout(if stop { LAST_STOP } else { LAST_WORDS });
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
        Request::Stop => STOP.into(),
        Request::Rearm { .. } => "re-arm".into(),
        Request::Release => GIVE_BACK.into(),
        Request::Manual { .. } => BY_HAND.into(),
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

const STOP: &str = "stop";
const GIVE_BACK: &str = "give the held robots back to the AI";
const BY_HAND: &str = "orders by hand";

/// A request without its reply.
enum Owed {
    /// What a pane asked for, as [`describe`] calls it.
    Asked(String),
    /// [`Request::Release`], after which nobody is held.
    GiveBack,
    Stop,
    Status,
    /// The held orders, repeated: the team, and a bit for each robot.
    Manual(TeamColor, u16),
}

/// An open connection and what is owed on it.
struct Conn {
    client: Client,
    /// Oldest first.
    owed: VecDeque<Owed>,
    /// When the oldest entry of `owed` became the oldest.
    waiting_since: Instant,
    next_status: Instant,
    next_manual: Instant,
    /// The robots in the last orders by hand that were sent.
    sent_mask: u16,
    /// The waiting stop was sent on this connection.
    stop_sent: bool,
}

impl Conn {
    fn send(&mut self, request: &Request, owed: Owed) -> Result<(), Error> {
        self.client.send(request)?;
        if self.owed.is_empty() {
            self.waiting_since = Instant::now();
        }
        self.owed.push_back(owed);
        Ok(())
    }
}

/// What the thread was asked and has not sent, or not got an answer for in the case of the
/// stop. It outlives a connection.
#[derive(Default)]
struct Waiting {
    asked: VecDeque<Request>,
    /// When a stop was asked for that no stack has answered.
    stop: Option<Instant>,
}

impl Waiting {
    fn take(&mut self, request: Request, shared: &Mutex<Shared>) {
        if request == Request::Stop {
            // The first one counts: a stop that is asked for again and again is given up
            // as late as one that was asked for once.
            self.stop.get_or_insert_with(Instant::now);
            lock(shared).view.stop_unanswered = true;
        } else if self.asked.len() < MOST_WAITING {
            self.asked.push_back(request);
        } else {
            let why = "too many requests wait for the stack".into();
            lock(shared).refusals.push(Refusal { what: describe(&request), why });
        }
    }

    /// Refuses everything but the stop, because of `why`.
    fn refuse(&mut self, why: &str, shared: &Mutex<Shared>) {
        let refusals =
            self.asked.drain(..).map(|request| Refusal { what: describe(&request), why: why.into() });
        lock(shared).refusals.extend(refusals);
    }

    /// Gives up a stop that waited for [`STOP_KEPT`]. `written` says that it is in the line
    /// to a stack that hangs.
    fn expire_stop(&mut self, written: bool, shared: &Mutex<Shared>, changed: &impl Fn()) {
        if self.stop.is_none_or(|asked| asked.elapsed() < STOP_KEPT) {
            return;
        }
        self.stop = None;
        let mut state = lock(shared);
        state.view.stop_unanswered = false;
        let kept = STOP_KEPT.as_secs();
        state.refusals.push(if written {
            let why = format!(
                "the stack has not answered for {kept} s; if it only hangs, the stop takes effect when it wakes"
            );
            Refusal { what: "confirm the stop".into(), why }
        } else {
            Refusal { what: STOP.into(), why: format!("no stack answered it within {kept} s") }
        });
        drop(state);
        changed();
    }
}

/// The connection to a stack that stopped answering. It may only hang, and then it reads
/// what is written here when it wakes, before anything a new connection brings.
struct Silent {
    client: Client,
    /// The waiting stop was written to it.
    stop_sent: bool,
}

/// Writes the waiting stop to the stack that hangs, once.
fn stop_the_silent(silent: &mut Option<Silent>, waiting: &Waiting) {
    let Some(Silent { client, stop_sent }) = silent else { return };
    if waiting.stop.is_none() {
        *stop_sent = false;
    } else if !*stop_sent {
        match client.send(&Request::Stop) {
            Ok(()) => *stop_sent = true,
            // It did not hang, it is gone.
            Err(_) => *silent = None,
        }
    }
}

/// Why a connection ended.
enum Ended {
    Failed(String),
    /// The stack owes a reply for [`SILENCE`].
    Silent,
}

fn run(port: u16, shared: &Mutex<Shared>, orders: &Receiver<Order>, changed: impl Fn()) {
    let mut waiting = Waiting::default();
    let mut silent: Option<Silent> = None;
    loop {
        waiting.expire_stop(silent.as_ref().is_some_and(|silent| silent.stop_sent), shared, &changed);
        let mut conn = match Client::connect(port, CONNECT_TIMEOUT) {
            Ok(client) => {
                // Whatever was written to the old connection, this one says it again.
                silent = None;
                let now = Instant::now();
                let mut state = lock(shared);
                let (epoch, stop_unanswered) = (state.view.epoch + 1, state.view.stop_unanswered);
                state.view = View {
                    connected: true,
                    epoch,
                    problem: String::new(),
                    status: None,
                    stop_unanswered,
                    held: None,
                };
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
                    stop_sent: false,
                }
            }
            Err(error) => {
                let problem = error.to_string();
                let mut state = lock(shared);
                let new = state.view.problem != problem;
                state.view =
                    View { connected: false, problem, status: None, held: None, ..state.view.clone() };
                drop(state);
                if new {
                    changed();
                }
                if !refuse_for(RETRY, shared, orders, &mut waiting, &mut silent, &changed) {
                    return;
                }
                continue;
            }
        };
        let ended = loop {
            let mut order = orders.recv_timeout(POLL);
            // Everything that was asked for in one frame, so that a stop among it goes first.
            loop {
                match order {
                    Ok(Order::Quit) | Err(RecvTimeoutError::Disconnected) => {
                        return last_words(&mut conn, &waiting);
                    }
                    Ok(Order::Request(request)) => waiting.take(*request, shared),
                    Err(RecvTimeoutError::Timeout) => break,
                }
                order = orders.try_recv().map_err(|_| RecvTimeoutError::Timeout);
            }
            if let Err(ended) = step(&mut conn, &mut waiting, shared, &changed) {
                break ended;
            }
        };
        let Conn { client, owed, stop_sent, .. } = conn;
        let problem = match ended {
            Ended::Failed(problem) => problem,
            Ended::Silent => {
                silent = Some(Silent { client, stop_sent });
                "the stack does not answer".into()
            }
        };
        let why = format!("the connection ended: {problem}");
        let mut state = lock(shared);
        state.view = View { connected: false, problem, status: None, held: None, ..state.view.clone() };
        state.held = None;
        // The stack may have done these and not come to say so.
        let unsaid = format!("the connection ended before the stack answered: {}", state.view.problem);
        let lost = owed.into_iter().filter_map(|owed| match owed {
            Owed::Asked(what) => Some(Refusal { what, why: unsaid.clone() }),
            Owed::GiveBack => Some(Refusal { what: GIVE_BACK.into(), why: unsaid.clone() }),
            // The stop is tried again; the others were the thread's own.
            Owed::Stop | Owed::Status | Owed::Manual(..) => None,
        });
        state.refusals.extend(lost);
        drop(state);
        waiting.refuse(&why, shared);
        changed();
    }
}

/// Sends a stop that has not gone out, as the link ends: a window that is closed right
/// after a stop has still stopped the robots. Nothing else is worth sending, because the
/// stack carries out only the stop of a client that has left.
fn last_words(conn: &mut Conn, waiting: &Waiting) {
    if waiting.stop.is_some() && !conn.stop_sent {
        let _ = conn.send(&Request::Stop, Owed::Stop);
    }
}

/// Refuses what is asked for while there is no stack, for `time`, except a stop: that
/// waits for a stack, and is written to one that hangs. `false` when the link is to end.
fn refuse_for(
    time: Duration,
    shared: &Mutex<Shared>,
    orders: &Receiver<Order>,
    waiting: &mut Waiting,
    silent: &mut Option<Silent>,
    changed: &impl Fn(),
) -> bool {
    let until = Instant::now() + time;
    loop {
        stop_the_silent(silent, waiting);
        match orders.recv_timeout(until.saturating_duration_since(Instant::now())) {
            Ok(Order::Quit) | Err(RecvTimeoutError::Disconnected) => return false,
            Err(RecvTimeoutError::Timeout) => return true,
            Ok(Order::Request(request)) => {
                waiting.take(*request, shared);
                waiting.refuse("no stack is connected", shared);
                changed();
            }
        }
    }
}

/// Takes in the replies and sends what is due. In this order, because a send that fails
/// takes the replies with it, and what the stack has done would be reported as lost.
fn step(
    conn: &mut Conn,
    waiting: &mut Waiting,
    shared: &Mutex<Shared>,
    changed: &impl Fn(),
) -> Result<(), Ended> {
    let now = Instant::now();
    let failed = |error: Error| Ended::Failed(error.to_string());
    take_replies(conn, waiting, shared, changed).map_err(failed)?;
    if !conn.owed.is_empty() && now.duration_since(conn.waiting_since) > SILENCE {
        return Err(Ended::Silent);
    }
    if waiting.stop.is_some() && !conn.stop_sent {
        conn.send(&Request::Stop, Owed::Stop).map_err(failed)?;
        conn.stop_sent = true;
        conn.next_status = now;
    }
    while conn.owed.len() < ASKED_AT_ONCE
        && let Some(request) = waiting.asked.pop_front()
    {
        let what = describe(&request);
        let gives_back = matches!(request, Request::Release);
        let owed = if gives_back { Owed::GiveBack } else { Owed::Asked(what.clone()) };
        if let Err(error) = conn.send(&request, owed) {
            let why = format!("the connection ended: {error}");
            lock(shared).refusals.push(Refusal { what, why });
            return Err(failed(error));
        }
        if gives_back {
            // Nobody is left to be given back by orders without robots.
            conn.sent_mask = 0;
        }
        if matches!(request, Request::Rearm { .. } | Request::Team { .. }) {
            // The bottom row shows these from the status.
            conn.next_status = now;
        }
    }
    let room = conn.owed.len() < OWN_AT_ONCE;
    if room && now >= conn.next_manual {
        conn.next_manual = now + MANUAL_PERIOD;
        let held = lock(shared).held.filter(|held| held.is_fresh(now, SystemTime::now()));
        if let Some(Held { manual, .. }) = held {
            let mask = manual.orders.mask();
            // The first one with nobody in it gives the last robots back. After it there is
            // nothing to say.
            if mask | conn.sent_mask != 0 {
                conn.send(&Request::Manual { manual }, Owed::Manual(manual.team, mask)).map_err(failed)?;
                conn.sent_mask = mask;
            }
        }
    }
    if room && now >= conn.next_status {
        conn.next_status = now + STATUS_PERIOD;
        conn.send(&Request::Status, Owed::Status).map_err(failed)?;
    }
    Ok(())
}

/// Takes in what the stack has answered, also when the connection ended after that.
fn take_replies(
    conn: &mut Conn,
    waiting: &mut Waiting,
    shared: &Mutex<Shared>,
    changed: &impl Fn(),
) -> Result<(), Error> {
    let mut news = false;
    let mut replies = Vec::new();
    let owed = &mut conn.owed;
    let result = conn.client.replies(|reply| replies.extend(owed.pop_front().map(|owed| (owed, reply))));
    if !replies.is_empty() {
        conn.waiting_since = Instant::now();
        let mut state = lock(shared);
        let before = (state.view.status, state.view.held);
        for (owed, reply) in replies {
            match (owed, reply) {
                (Owed::Stop, _) => {
                    // Refused or not, it was heard, and the status says what came of it.
                    waiting.stop = None;
                    conn.stop_sent = false;
                    state.view.stop_unanswered = false;
                    news = true;
                }
                (_, Reply::Status { status }) => {
                    let Status { held_team: team, held: robots, holder, .. } = status;
                    state.view.held = Some(HeldByHand { team, robots, holder });
                    state.view.status = Some(status);
                }
                (Owed::GiveBack, Reply::Done) => state.view.held = Some(HeldByHand::default()),
                (Owed::Manual(team, robots), Reply::Done) => {
                    let holder = if robots == 0 { Holder::Nobody } else { Holder::You };
                    state.view.held = Some(HeldByHand { team, robots, holder });
                }
                (Owed::GiveBack, Reply::Refused { why }) => {
                    state.refusals.push(Refusal { what: GIVE_BACK.into(), why: why.as_str().into() });
                    news = true;
                }
                (_, Reply::Done) => {}
                (Owed::Manual(..), Reply::Refused { why }) => {
                    // Orders that reach the stack later than this are of the old epoch, and
                    // their refusals say nothing new.
                    if state.held.take().is_some() {
                        state.view.epoch += 1;
                        state.refusals.push(Refusal { what: BY_HAND.into(), why: why.as_str().into() });
                        news = true;
                    }
                }
                (Owed::Asked(what), Reply::Refused { why }) => {
                    state.refusals.push(Refusal { what, why: why.as_str().into() });
                    news = true;
                }
                (Owed::Status, Reply::Refused { .. }) => {}
            }
        }
        let same = |a: Option<Status>, b: Option<Status>| match (a, b) {
            (Some(a), Some(b)) => Status { time: b.time, ..a } == b,
            (a, b) => a.is_none() && b.is_none(),
        };
        news |= !same(before.0, state.view.status) || before.1 != state.view.held;
    }
    if news {
        changed();
    }
    result.map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;
    use base::containers::FixedStr;
    use base::msg::ManualOrder;
    use base::{RobotId, Timestamp};
    use io::control::Server;

    /// A stack's end of the socket, polled by the test, that notes what it is asked.
    struct Stack {
        server: Server,
        asked: Vec<Request>,
        /// The connection each entry of `asked` came on.
        on: Vec<u64>,
        /// Why a request is refused, if it is.
        refuse: fn(&Request) -> Option<&'static str>,
        /// What its status says of robots held by hand.
        held: (TeamColor, u16, Holder),
    }

    impl Stack {
        fn new() -> Self {
            Self::on(Server::bind(0).unwrap())
        }

        fn on(server: Server) -> Self {
            Self { server, asked: vec![], on: vec![], refuse: |_| None, held: Default::default() }
        }

        /// Answers for `time`, or until `done` says so.
        fn serve(&mut self, time: Duration, mut done: impl FnMut(&[Request]) -> bool) -> bool {
            let until = Instant::now() + time;
            while Instant::now() < until {
                let (asked, on, refuse) = (&mut self.asked, &mut self.on, self.refuse);
                let (held_team, held, holder) = self.held;
                self.server.poll(Timestamp::from_nanos(0), |arrived, request| {
                    if !matches!(request, Request::Status) {
                        asked.push(*request);
                        on.push(arrived.connection);
                    }
                    match (request, refuse(request)) {
                        (Request::Status, _) => {
                            let status =
                                Status { config_version: 7, held_team, held, holder, ..Status::default() };
                            Reply::Status { status }
                        }
                        (_, Some(why)) => Reply::Refused { why: FixedStr::from_str_truncated(why) },
                        (_, None) => Reply::Done,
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
        stack.refuse = |request| matches!(request, Request::ConfigSet { .. }).then_some("out of range");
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
            assert_eq!(link.hold(&holding(3), 1), Hold::Taken);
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

        // It draws again. What it held is not taken up: the stack has halted those robots,
        // and nothing but a new decision makes them move.
        assert_eq!(link.hold(&holding(3), 1), Hold::Lapsed);
        stack.serve(MANUAL_PERIOD * 3, |_| false);
        assert_eq!(manuals(&stack.asked).len(), before, "orders came back by themselves");

        // That decision is to hold the robot still, and then to let it go: one order with
        // nobody in it, then silence.
        assert_eq!(link.hold(&holding(3), 1), Hold::Taken);
        assert!(stack.serve(LONG, |asked| manuals(asked).len() > before));
        assert_eq!(link.hold(&Manual { team: TeamColor::Blue, ..Manual::default() }, 1), Hold::Taken);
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
        let mut stack = Stack::on(server);
        assert!(stack.serve(LONG, |_| link.view().status.is_some()));
    }

    #[test]
    fn orders_the_stack_refuses_are_not_held_any_more() {
        let mut stack = Stack::new();
        stack.refuse = |request| {
            matches!(request, Request::Manual { .. }).then_some("another client holds robots by hand")
        };
        let link = Link::start(stack.server.local_port(), || {}).unwrap();
        assert!(stack.serve(LONG, |_| link.view().connected));
        // A window that goes on drawing with what it decided before it heard of the refusal.
        assert!(stack.serve(LONG, |_| {
            link.hold(&holding(3), 1);
            link.view().epoch == 2
        }));
        assert_eq!(link.hold(&holding(3), 1), Hold::Dropped);
        let before = manuals(&stack.asked).len();
        stack.serve(MANUAL_PERIOD * 4, |_| {
            link.hold(&holding(3), 1);
            false
        });
        assert_eq!(manuals(&stack.asked).len(), before, "the refused orders were sent again");
        let why = "another client holds robots by hand".into();
        assert_eq!(link.take_refusals(), [Refusal { what: "orders by hand".into(), why }]);
    }

    #[test]
    fn more_requests_than_the_stack_takes_at_once_all_arrive() {
        let mut stack = Stack::new();
        let link = Link::start(stack.server.local_port(), || {}).unwrap();
        assert!(stack.serve(LONG, |_| link.view().connected));
        // As the filter pane does for a group of many debug sites.
        (0..300).for_each(|id| link.send(Request::Site { id, on: Some(false) }));
        assert!(stack.serve(LONG, |asked| asked.len() == 300));
        let ids = stack.asked.iter().map(|request| match request {
            Request::Site { id, .. } => *id,
            other => panic!("{other:?}"),
        });
        assert!(ids.eq(0..300), "not each of them once and in order");
        let view = link.view();
        assert!(view.connected && view.epoch == 1, "the connection did not last: {view:?}");
        assert_eq!(link.take_refusals(), []);
    }

    #[test]
    fn a_stop_goes_ahead_of_what_waits() {
        let mut stack = Stack::new();
        let link = Link::start(stack.server.local_port(), || {}).unwrap();
        assert!(stack.serve(LONG, |_| link.view().connected));
        (0..200).for_each(|id| link.send(Request::Site { id, on: None }));
        link.send(Request::Stop);
        assert!(stack.serve(LONG, |asked| asked.contains(&Request::Stop)));
        assert!(stack.asked.len() < 100, "the stop waited behind {} requests", stack.asked.len());
        assert!(stack.serve(LONG, |_| !link.view().stop_unanswered));
    }

    #[test]
    fn a_stop_without_a_stack_waits_for_one() {
        let port = Stack::new().server.local_port();
        let link = Link::start(port, || {}).unwrap();
        let until = Instant::now() + LONG;
        while link.view().problem.is_empty() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(5));
        }
        link.send(Request::Stop);
        link.send(Request::Team { team: TeamColor::Blue, run: true });
        while !link.view().stop_unanswered && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(link.view().stop_unanswered);

        let Ok(server) = Server::bind(port) else { return };
        let mut stack = Stack::on(server);
        assert!(stack.serve(LONG, |_| !link.view().stop_unanswered));
        // Only the stop: switching a team on is not something to do late.
        assert!(stack.asked.iter().all(|request| *request == Request::Stop), "{:?}", stack.asked);
        assert!(stack.asked.contains(&Request::Stop));
        let refused =
            Refusal { what: "switch the AI of blue on".into(), why: "no stack is connected".into() };
        assert_eq!(link.take_refusals(), [refused]);
    }

    #[test]
    fn the_window_knows_who_is_held_from_the_last_answer() {
        let mut stack = Stack::new();
        stack.held = (TeamColor::Yellow, 0b110, Holder::Gone);
        let link = Link::start(stack.server.local_port(), || {}).unwrap();
        assert_eq!(link.view().held, None);
        assert!(stack.serve(LONG, |_| link.view().held.is_some()));
        let left = HeldByHand { team: TeamColor::Yellow, robots: 0b110, holder: Holder::Gone };
        assert_eq!(link.view().held, Some(left));
        link.send(Request::Release);
        stack.held = (TeamColor::Yellow, 0, Holder::Nobody);
        assert!(stack.serve(LONG, |_| link.view().held.is_some_and(|held| held.robots == 0)));
        assert_eq!(link.take_refusals(), []);

        // Its own orders count as soon as they are answered, before the next status.
        let epoch = link.view().epoch;
        let mine = HeldByHand { team: TeamColor::Blue, robots: 1 << 4, holder: Holder::You };
        assert!(stack.serve(STATUS_PERIOD, |_| {
            link.hold(&holding(4), epoch);
            link.view().held == Some(mine)
        }));

        // A stack that still has a holder says no, and then nothing was given back.
        let mut stack = Stack::new();
        stack.refuse = |request| matches!(request, Request::Release).then_some("another holds");
        stack.held = (TeamColor::Blue, 0b1, Holder::Other);
        let link = Link::start(stack.server.local_port(), || {}).unwrap();
        assert!(stack.serve(LONG, |_| link.view().status.is_some()));
        link.send(Request::Release);
        let mut refusals = vec![];
        assert!(stack.serve(LONG, |_| {
            refusals.extend(link.take_refusals());
            !refusals.is_empty()
        }));
        let what = "give the held robots back to the AI".into();
        assert_eq!(refusals, [Refusal { what, why: "another holds".into() }]);
        let other = HeldByHand { team: TeamColor::Blue, robots: 0b1, holder: Holder::Other };
        assert_eq!(link.view().held, Some(other));

        // Without a stack nobody knows.
        drop(stack);
        let until = Instant::now() + LONG;
        while link.view().connected {
            assert!(Instant::now() < until, "the link still takes the stack for there");
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(link.view().held, None);
    }

    #[test]
    fn robots_that_are_given_back_are_not_held_again_by_orders_from_before() {
        let mut stack = Stack::new();
        let link = Link::start(stack.server.local_port(), || {}).unwrap();
        assert!(stack.serve(LONG, |_| link.view().connected));
        let epoch = link.view().epoch;
        for _ in 0..20 {
            assert!(stack.serve(LONG, |asked| {
                link.hold(&holding(3), epoch);
                matches!(asked.last(), Some(Request::Manual { .. }))
            }));
            // The frame goes on for a while before it says that it holds nobody.
            link.send(Request::Release);
            stack.serve(MANUAL_PERIOD * 2, |_| false);
            assert_eq!(link.hold(&Manual::default(), epoch), Hold::Taken);
            stack.serve(MANUAL_PERIOD * 2, |_| false);
            assert_eq!(stack.asked.last(), Some(&Request::Release), "nothing comes after it");
        }
    }

    #[test]
    fn a_stop_is_written_to_a_stack_that_hangs() {
        let mut stack = Stack::new();
        let link = Link::start(stack.server.local_port(), || {}).unwrap();
        link.send(Request::Team { team: TeamColor::Blue, run: false });
        assert!(stack.serve(LONG, |asked| !asked.is_empty()));
        // The stack hangs: it reads nothing, and the link gives it up.
        let until = Instant::now() + LONG;
        while link.view().connected && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(link.view().problem, "the stack does not answer");
        link.send(Request::Stop);
        link.send(Request::Team { team: TeamColor::Blue, run: true });
        while !link.view().stop_unanswered && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(5));
        }
        // The window closes, wherever the link is in its attempts to connect. The stop is
        // written by then.
        drop(link);

        // It wakes, and finds the stop where it left off, before any new connection.
        stack.serve(Duration::from_millis(20), |asked| asked.len() > 1);
        assert_eq!(stack.asked[1], Request::Stop, "{:?}", stack.asked);
        assert_eq!(stack.on[1], stack.on[0], "the stop came on another connection");
        stack.serve(Duration::from_millis(100), |_| false);
        // Only the stop: switching a team on is not something to do late.
        assert!(stack.asked[1..].iter().all(|request| *request == Request::Stop), "{:?}", stack.asked);
    }

    #[test]
    fn a_stop_asked_for_as_the_window_closes_is_still_sent() {
        let mut stack = Stack::new();
        let link = Link::start(stack.server.local_port(), || {}).unwrap();
        assert!(stack.serve(LONG, |_| link.view().connected));
        link.send(Request::Stop);
        drop(link);
        assert!(stack.serve(LONG, |asked| asked.contains(&Request::Stop)));
    }

    #[test]
    fn a_stack_that_goes_away_is_noticed_and_what_was_held_is_dropped() {
        let mut stack = Stack::new();
        let link = Link::start(stack.server.local_port(), || {}).unwrap();
        link.send(Request::Rearm { stop: Timestamp::from_nanos(1) });
        assert!(stack.serve(LONG, |asked| {
            link.hold(&holding(1), 1);
            !manuals(asked).is_empty() && asked.len() > 1
        }));
        // Many times what the link needs to read that the first request was carried out.
        stack.serve(Duration::from_millis(100), |_| {
            link.hold(&holding(1), 1);
            false
        });
        // Asked of a stack that will never answer it.
        link.send(Request::Team { team: TeamColor::Yellow, run: true });
        drop(stack);
        let until = Instant::now() + LONG;
        while link.view().connected && Instant::now() < until {
            link.hold(&holding(1), 1);
            std::thread::sleep(Duration::from_millis(5));
        }
        let view = link.view();
        assert!(!view.connected && !view.problem.is_empty(), "{view:?}");
        assert_eq!(view.epoch, 1);
        let lost = link.take_refusals();
        assert!(
            lost.len() <= 1 && lost.iter().all(|refusal| refusal.what == "switch the AI of yellow on"),
            "{lost:?}"
        );

        // The next stack on the port is another connection, also for a window that saw
        // nothing of the time between them.
        let Ok(server) = Server::bind(link.port) else { return };
        let mut stack = Stack::on(server);
        assert!(stack.serve(LONG, |_| link.view().connected));
        assert_eq!(link.view().epoch, 2);
        stack.serve(MANUAL_PERIOD * 4, |_| false);
        assert_eq!(manuals(&stack.asked), [], "what was held for the stack before is not this one's");
    }
}
