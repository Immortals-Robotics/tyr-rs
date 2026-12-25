//! One of the newer robots, as the stack sees it, and a network that treats its datagrams badly.
//! The robot follows the rules of `docs/robot-link.md`, by `proto`'s `Firmware`.

// Not every test binary uses all of it.
#![allow(dead_code, unreachable_pub, clippy::unwrap_used, clippy::print_stderr)]

use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use base::rng::Rng;
use proto::robot::udp::{
    BEACON_PERIOD_MS, Beacon, Capacitors, Command, Firmware, Kick, STATUS_PERIOD_MS, Status,
};

/// The volts it reports.
pub const BATTERY: f32 = 24.5;

/// A thread that ends with the test.
struct Worker {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Worker {
    fn start(body: impl FnOnce(&AtomicBool) + Send + 'static) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let thread = thread::spawn({
            let stop = stop.clone();
            move || body(&stop)
        });
        Self { stop, thread: Some(thread) }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let result = thread.join();
            assert!(result.is_ok() || thread::panicking(), "a fake peer panicked");
        }
    }
}

/// A command that the robot obeyed.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Accepted {
    /// Milliseconds on the robot's clock.
    pub at: u64,
    pub command: Command,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Fired {
    /// Milliseconds on the robot's clock.
    pub at: u64,
    pub id: u8,
    pub kick: Kick,
}

struct State {
    id: u8,
    start: Instant,
    firmware: Firmware,
    report_to: Option<SocketAddr>,
    beacons_to: Option<u16>,
    /// Switched off: it hears and says nothing.
    off: bool,
    ball: bool,
    battery: f32,
    accepted: Vec<Accepted>,
    refused: usize,
    fired: Vec<Fired>,
    /// Since it was started.
    statuses: u32,
}

impl State {
    fn now(&self) -> u64 {
        self.start.elapsed().as_millis() as u64
    }
}

pub struct FakeRobot {
    /// Where it takes commands, on this machine.
    pub port: u16,
    state: Arc<Mutex<State>>,
    _worker: Worker,
}

impl FakeRobot {
    pub fn start(id: u8) -> Self {
        let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        socket.set_read_timeout(Some(Duration::from_millis(1))).unwrap();
        let port = socket.local_addr().unwrap().port();
        let state = Arc::new(Mutex::new(State {
            id,
            start: Instant::now(),
            firmware: Firmware::new(id),
            report_to: None,
            beacons_to: None,
            off: false,
            ball: false,
            battery: BATTERY,
            accepted: vec![],
            refused: 0,
            fired: vec![],
            statuses: 0,
        }));
        let worker = Worker::start({
            let state = state.clone();
            move |stop| run(&socket, &state, stop)
        });
        Self { port, state, _worker: worker }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        lock(&self.state)
    }

    /// Sends beacons to this port from now on, or none.
    pub fn announce(&self, to: Option<u16>) {
        self.state().beacons_to = to;
    }

    /// Whether the ball is at the kicker.
    pub fn ball(&self, there: bool) {
        self.state().ball = there;
    }

    /// What it reports from now on.
    pub fn battery(&self, volts: f32) {
        self.state().battery = volts;
    }

    /// Switches it off and on. Returns how many statuses it had sent.
    pub fn restart(&self) -> u32 {
        let mut state = self.state();
        state.firmware = Firmware::new(state.id);
        state.report_to = None;
        state.off = false;
        std::mem::take(&mut state.statuses)
    }

    /// Until [`restart`](Self::restart).
    pub fn switch_off(&self) {
        self.state().off = true;
    }

    /// The commands it obeyed, in the order in which it did, also from before a restart.
    pub fn accepted(&self) -> Vec<Accepted> {
        self.state().accepted.clone()
    }

    pub fn count(&self) -> usize {
        self.state().accepted.len()
    }

    /// The last command it obeyed, however old.
    pub fn newest(&self) -> Option<Command> {
        self.state().accepted.last().map(|accepted| accepted.command)
    }

    /// Datagrams that it did not obey.
    pub fn refused(&self) -> usize {
        self.state().refused
    }

    pub fn fired(&self) -> Vec<Fired> {
        self.state().fired.clone()
    }

    /// Statuses since it was started.
    pub fn statuses(&self) -> u32 {
        self.state().statuses
    }

    /// What it does now. `None` is that it stands still.
    pub fn driven(&self) -> Option<Command> {
        let state = self.state();
        state.firmware.command(state.now()).copied()
    }

    pub fn capacitors(&self) -> Capacitors {
        let state = self.state();
        state.firmware.capacitors(state.now())
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn run(socket: &UdpSocket, state: &Mutex<State>, stop: &AtomicBool) {
    let mut buf = [0; 2048];
    let (mut status_due, mut beacon_due) = (0, 0);
    while !stop.load(Ordering::Relaxed) {
        let received = socket.recv_from(&mut buf);
        let mut state = lock(state);
        if state.off {
            continue;
        }
        let now = state.now();
        if let Ok((len, from)) = received {
            if state.firmware.on_datagram(now, &buf[..len]) {
                state.report_to = Some(from);
                let command = Command::decode(&buf[..len]).unwrap();
                state.accepted.push(Accepted { at: now, command });
            } else {
                state.refused += 1;
            }
        }
        if state.ball
            && let Some(kick) = state.firmware.kick(now)
        {
            let id = state.accepted.last().unwrap().command.kick_id;
            state.fired.push(Fired { at: now, id, kick });
        }
        if now >= status_due {
            status_due = now + STATUS_PERIOD_MS;
            let readings = Status {
                ball: state.ball,
                battery: state.battery,
                acceleration: [0.0, 0.0, 9.81],
                ..Status::default()
            };
            if let Some(status) = state.firmware.status(now, &readings) {
                state.statuses += 1;
                let mut datagram = [0; Status::LEN];
                let len = status.encode(&mut datagram);
                if let Some(to) = state.report_to {
                    let _ = socket.send_to(&datagram[..len], to);
                }
            }
        }
        if let Some(port) = state.beacons_to
            && now >= beacon_due
        {
            beacon_due = now + BEACON_PERIOD_MS;
            let mut datagram = [0; Beacon::LEN];
            let len = Beacon { robot: state.id }.encode(&mut datagram);
            let _ = socket.send_to(&datagram[..len], (Ipv4Addr::LOCALHOST, port));
        }
    }
}

/// What a [`BadNetwork`] did to the datagrams, those of both directions together.
#[derive(Clone, Copy, Debug, Default)]
pub struct Damage {
    pub lost: usize,
    pub copied: usize,
    /// Delivered after one that was sent later in the same direction.
    pub overtaken: usize,
}

/// Stands between the stack and a robot. It loses three datagrams of ten, copies one of ten, and
/// delays each by up to 40 ms on its own, so that they overtake each other.
pub struct BadNetwork {
    /// The robot's port, as far as the stack knows.
    pub port: u16,
    seed: u64,
    damage: Arc<Mutex<Damage>>,
    _worker: Worker,
}

struct InFlight {
    due: Instant,
    down: bool,
    number: usize,
    bytes: Vec<u8>,
}

impl BadNetwork {
    pub fn start(robot: u16, seed: u64) -> Self {
        let socket = || {
            let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
            socket.set_nonblocking(true).unwrap();
            socket
        };
        let (stack_side, robot_side) = (socket(), socket());
        let port = stack_side.local_addr().unwrap().port();
        let damage = Arc::new(Mutex::new(Damage::default()));
        let worker = Worker::start({
            let damage = damage.clone();
            move |stop| relay(&stack_side, &robot_side, robot, Rng::new(seed), &damage, stop)
        });
        Self { port, seed, damage, _worker: worker }
    }

    pub fn damage(&self) -> Damage {
        *lock(&self.damage)
    }
}

impl Drop for BadNetwork {
    fn drop(&mut self) {
        if thread::panicking() {
            eprintln!("the seed of the bad network is {}, and it did {:?}", self.seed, self.damage());
        }
    }
}

fn relay(
    stack_side: &UdpSocket,
    robot_side: &UdpSocket,
    robot: u16,
    mut rng: Rng,
    damage: &Mutex<Damage>,
    stop: &AtomicBool,
) {
    let mut stack = None;
    let mut queue: Vec<InFlight> = vec![];
    // By direction: how many came in, and the last that went out.
    let (mut numbers, mut newest) = ([0; 2], [0; 2]);
    let mut buf = [0; 2048];
    while !stop.load(Ordering::Relaxed) {
        for (down, socket) in [(true, stack_side), (false, robot_side)] {
            // The errors but this one are about datagrams that nobody took.
            loop {
                let (len, from) = match socket.recv_from(&mut buf) {
                    Ok(received) => received,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => break,
                    Err(_) if stop.load(Ordering::Relaxed) => break,
                    Err(_) => continue,
                };
                if down {
                    stack = Some(from);
                }
                numbers[usize::from(down)] += 1;
                if rng.f32() < 0.3 {
                    lock(damage).lost += 1;
                    continue;
                }
                let copies = if rng.f32() < 0.1 { 2 } else { 1 };
                lock(damage).copied += copies - 1;
                for _ in 0..copies {
                    let due = Instant::now() + Duration::from_micros(rng.next_u64() % 40_000);
                    let number = numbers[usize::from(down)];
                    queue.push(InFlight { due, down, number, bytes: buf[..len].to_vec() });
                }
            }
        }
        queue.sort_by_key(|datagram| datagram.due);
        let now = Instant::now();
        let due = queue.partition_point(|datagram| datagram.due <= now);
        for datagram in queue.drain(..due) {
            let newest = &mut newest[usize::from(datagram.down)];
            lock(damage).overtaken += usize::from(datagram.number < *newest);
            *newest = datagram.number.max(*newest);
            if datagram.down {
                let _ = robot_side.send_to(&datagram.bytes, (Ipv4Addr::LOCALHOST, robot));
            } else if let Some(stack) = stack {
                let _ = stack_side.send_to(&datagram.bytes, stack);
            }
        }
        thread::sleep(Duration::from_millis(1));
    }
}
