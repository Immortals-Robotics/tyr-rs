//! The connection to a simulator, by which a person moves the ball and the robots in it and changes
//! how fast time passes. Any simulator that takes the league's protocol answers, but the window
//! starts only our own `sim`.
//!
//! A thread owns the socket, so that no frame waits for an answer. It asks twice a second whether a
//! simulator is there.

use std::net::{Ipv4Addr, SocketAddrV4};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use io::sim_control::{Answer, Client, Order, PORT};

use crate::link::Refusal;

const PING: Duration = Duration::from_millis(500);
/// And after it was missed once this soon again, since one lost datagram is no reason to say that the
/// simulator is gone.
const AGAIN: Duration = Duration::from_millis(50);
/// As long as a simulator can take that is busy with a step.
const ANSWER: base::Duration = base::Duration::from_millis(300);

/// Where a simulator on this machine listens.
pub const HERE: SocketAddrV4 = SocketAddrV4::new(Ipv4Addr::LOCALHOST, PORT);

/// What the frame reads of the connection.
#[derive(Clone, Debug, PartialEq)]
pub struct View {
    pub addr: SocketAddrV4,
    /// A simulator is there.
    pub answers: bool,
    /// What is wrong with the network. That nobody answers is no problem.
    pub problem: String,
    /// The speed that the simulator took from this window since it was found. The protocol cannot ask
    /// for it, so it is not known before, nor if somebody else changes it.
    pub speed: Option<f32>,
}

impl Default for View {
    fn default() -> Self {
        Self { addr: HERE, answers: false, problem: String::new(), speed: None }
    }
}

enum Message {
    Order(Order),
    LookAt(SocketAddrV4),
}

#[derive(Default)]
struct Shared {
    view: View,
    refusals: Vec<Refusal>,
}

pub struct Link {
    shared: Arc<Mutex<Shared>>,
    /// The thread ends when this is gone.
    messages: Sender<Message>,
}

impl Link {
    /// Starts looking for a simulator at [`HERE`]. `changed` is called, from the link's thread, when
    /// [`Link::view`] or [`Link::take_refusals`] has something new.
    pub fn start(changed: impl Fn() + Send + 'static) -> std::io::Result<Self> {
        let shared = Arc::new(Mutex::new(Shared::default()));
        let (messages, inbox) = mpsc::channel();
        let for_thread = Arc::clone(&shared);
        std::thread::Builder::new()
            .name("simulator".into())
            .spawn(move || run(&for_thread, &inbox, &changed))?;
        Ok(Self { shared, messages })
    }

    pub fn view(&self) -> View {
        lock(&self.shared).view.clone()
    }

    /// The orders since the last call that were not carried out, oldest first.
    pub fn take_refusals(&self) -> Vec<Refusal> {
        std::mem::take(&mut lock(&self.shared).refusals)
    }

    pub fn send(&self, order: Order) {
        // The thread ends only with this.
        let _ = self.messages.send(Message::Order(order));
    }

    /// Looks for the simulator at `addr` from now on, and forgets the one before.
    pub fn look_at(&self, addr: SocketAddrV4) {
        let _ = self.messages.send(Message::LookAt(addr));
    }
}

fn lock(shared: &Mutex<Shared>) -> MutexGuard<'_, Shared> {
    // A thread that panicked holding it had finished nothing that the other one relies on.
    shared.lock().unwrap_or_else(PoisonError::into_inner)
}

fn run(shared: &Mutex<Shared>, inbox: &Receiver<Message>, changed: &impl Fn()) {
    let mut client: Option<Client> = None;
    let mut addr = HERE;
    let mut missed = 0u32;
    // Until the next ping.
    let mut wait = Duration::ZERO;
    loop {
        let order = match inbox.recv_timeout(wait) {
            Ok(Message::Order(order)) => order,
            Err(RecvTimeoutError::Timeout) => Order::Ping,
            Ok(Message::LookAt(at)) => {
                (addr, client, missed, wait) = (at, None, 0, Duration::ZERO);
                lock(shared).view = View { addr, ..View::default() };
                changed();
                continue;
            }
            Err(RecvTimeoutError::Disconnected) => return,
        };
        let told = match &mut client {
            Some(client) => client.tell(&order, ANSWER),
            None => Client::open(addr).and_then(|new| client.insert(new).tell(&order, ANSWER)),
        };
        if told.is_err() {
            // It is opened anew.
            client = None;
        }
        missed = if matches!(told, Ok(Answer::Nothing)) { missed.saturating_add(1) } else { 0 };
        wait = if missed == 1 { AGAIN } else { PING };
        let mut shared = lock(shared);
        let before = shared.view.clone();
        let refusal = take_in(&mut shared.view, &order, told, missed);
        let news = refusal.is_some() || shared.view != before;
        shared.refusals.extend(refusal);
        drop(shared);
        if news {
            changed();
        }
    }
}

/// Enters what became of `order` in what the window sees. `missed` is how many orders in a row nobody
/// answered, this one included.
fn take_in(
    view: &mut View,
    order: &Order,
    told: Result<Answer, io::net::Error>,
    missed: u32,
) -> Option<Refusal> {
    let why = match told {
        Ok(answer) => {
            view.problem.clear();
            view.answers = match answer {
                Answer::Nothing => view.answers && missed < 2,
                Answer::Done | Answer::Refused(_) => true,
            };
            match (answer, order) {
                (Answer::Done, Order::Speed(speed)) => {
                    view.speed = Some(*speed);
                    None
                }
                (Answer::Done, _) => None,
                (Answer::Nothing, _) => Some("the simulator did not answer".to_string()),
                (Answer::Refused(why), _) => Some(why),
            }
        }
        Err(error) => {
            view.problem = error.to_string();
            view.answers = false;
            Some(error.to_string())
        }
    };
    if !view.answers {
        view.speed = None;
    }
    // Nobody asked for a ping.
    let what = name(order)?;
    why.map(|why| Refusal { what, why })
}

fn name(order: &Order) -> Option<String> {
    Some(match order {
        Order::Ping => return None,
        Order::Ball(_) => "put the ball there".to_string(),
        Order::Robot { team, id, .. } => format!("put {team} {id} there"),
        Order::RemoveRobot { team, id } => format!("remove {team} {id}"),
        Order::Speed(_) => "change the speed of the simulation".to_string(),
        Order::VisionPort(port) => format!("send the simulator's vision to port {port}"),
    })
}

#[cfg(test)]
mod tests {
    use std::net::UdpSocket;
    use std::time::Instant;

    use super::*;

    fn wait(link: &Link, what: &str, until: impl Fn(&View) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !until(&link.view()) {
            assert!(Instant::now() < deadline, "not {what}: {:?}", link.view());
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn a_simulator_is_found_told_and_missed_when_it_is_gone() {
        let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr = SocketAddrV4::new(Ipv4Addr::LOCALHOST, socket.local_addr().unwrap().port());
        let (quit, told_to_quit) = mpsc::channel::<()>();
        socket.set_read_timeout(Some(Duration::from_millis(20))).unwrap();
        let simulator = std::thread::spawn(move || {
            let mut buffer = [0; 1024];
            while told_to_quit.try_recv().is_err() {
                if let Ok((_, from)) = socket.recv_from(&mut buffer) {
                    socket.send_to(&[], from).unwrap();
                }
            }
        });
        let link = Link::start(|| {}).unwrap();
        link.look_at(addr);
        wait(&link, "found", |view| view.answers && view.addr == addr);
        assert_eq!(link.view().speed, None);
        link.send(Order::Speed(0.5));
        wait(&link, "slowed down", |view| view.speed == Some(0.5));
        assert_eq!(link.take_refusals(), []);

        quit.send(()).unwrap();
        simulator.join().unwrap();
        wait(&link, "missed", |view| !view.answers);
        assert_eq!(link.view().speed, None, "the next simulator has a speed of its own");
        link.send(Order::Speed(2.0));
        let deadline = Instant::now() + Duration::from_secs(10);
        let refusals = loop {
            let refusals = link.take_refusals();
            if !refusals.is_empty() {
                break refusals;
            }
            assert!(Instant::now() < deadline, "nothing was said about the order");
            std::thread::sleep(Duration::from_millis(5));
        };
        assert_eq!(refusals[0].what, "change the speed of the simulation");
    }

    #[test]
    fn one_lost_datagram_does_not_make_a_simulator_gone() {
        let mut view = View { answers: true, speed: Some(1.0), ..View::default() };
        assert_eq!(take_in(&mut view, &Order::Ping, Ok(Answer::Nothing), 1), None);
        assert!(view.answers);
        assert_eq!(take_in(&mut view, &Order::Ping, Ok(Answer::Nothing), 2), None);
        assert_eq!((view.answers, view.speed), (false, None));
    }
}
