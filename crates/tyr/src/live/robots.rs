//! The newer robots, each on a connection of its own.
//!
//! Robots announce themselves. For each one [`discover`] starts a thread that sends and one that
//! receives, since opening a connection to a robot that is switched off blocks. The team's thread
//! only leaves its newest commands in a slot. The sending thread looks at their age and at the
//! emergency stop just before it sends, so robots halt also when the team's thread hangs.

use std::net::{Ipv4Addr, SocketAddrV4, UdpSocket};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;

use ::io::convert::{LinkCfg, robot_status, zmq_commands};
use ::io::discovery::{Robot, Sighting, expire, on_datagram};
use ::io::net::Error;
use ::io::udp;
use ::io::zmq::{Push, Sub};
use base::RobotArray;
use base::ids::{MAX_ROBOTS, RobotId, TeamColor};
use base::msg::{Commands, RobotFeedback};
use base::time::{Duration, Timestamp};
use proto::robot::zmq::{MikonaCommand, RobotCommand, Status};

use super::{Count, Shared};
use crate::os::{self, Priority};
use crate::safety::{StopLatch, check_at_link, halt_all};
use crate::shell_cfg::SafetyCfg;
use crate::sync::Slot;

/// Between the thread of the team that owns the robots and the threads of the robots.
pub(super) struct RobotLinks {
    team: TeamColor,
    pub(super) orders: Slot<Orders>,
    /// By robot id.
    pub(super) reports: [Slot<RobotFeedback>; MAX_ROBOTS],
}

/// What the team's thread wants from the robots.
#[derive(Clone, Copy)]
pub(super) struct Orders {
    /// Somebody plays the team. Otherwise the commands mean nothing.
    pub(super) playing: bool,
    pub(super) commands: Commands,
}

impl RobotLinks {
    pub(super) fn new(team: TeamColor) -> Self {
        Self {
            team,
            orders: Slot::new(Orders { playing: false, commands: Commands::default() }),
            reports: std::array::from_fn(|_| Slot::new(RobotFeedback::default())),
        }
    }
}

/// How long opening a connection may take. A robot on the same network answers in milliseconds.
const CONNECT: Duration = Duration::from_millis(300);

/// The two threads of a robot.
struct Connection {
    /// The robot is gone, so the threads have to end.
    gone: Arc<AtomicBool>,
    threads: [JoinHandle<()>; 2],
}

impl Connection {
    fn ended(&self) -> bool {
        self.threads.iter().all(JoinHandle::is_finished)
    }
}

/// The thread that knows which robots there are. It ends on a stop, after the threads it started,
/// and when one of those dies, which ends the run.
pub(super) fn discover(shared: &Arc<Shared>, links: &Arc<RobotLinks>) {
    const RETRY: Duration = Duration::from_secs(1);

    let port = shared.cfg.snapshot().value.shell.network.robots.discovery_port;
    let addr = SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, port);
    let mut fleet = Fleet::default();
    let mut failing = false;
    let mut alive = true;
    while alive && !shared.stopping() {
        // Another program may have the port for now, or the network may not be up.
        match udp::bind_shared(addr, Duration::from_millis(50)) {
            Ok(socket) => {
                shared.log.info(format_args!("listening for robots on port {port}"));
                failing = false;
                match fleet.follow(&socket, shared, links) {
                    Ok(on) => alive = on,
                    Err(error) => shared.log.error(format_args!("discovery: {error}; opening it again")),
                }
            }
            Err(error) => {
                if !failing {
                    shared.log.error(format_args!("discovery: cannot listen, trying on: {error}"));
                }
                failing = true;
            }
        }
        if alive {
            shared.pause(RETRY);
        }
    }
    for connection in fleet.connections.into_iter().flatten() {
        connection.gone.store(true, Ordering::Release);
        for thread in connection.threads {
            let _ = thread.join();
        }
    }
}

#[derive(Default)]
struct Fleet {
    robots: RobotArray<Robot>,
    connections: [Option<Connection>; MAX_ROBOTS],
}

impl Fleet {
    /// Until a stop, or until a thread of a robot died, which is false.
    fn follow(
        &mut self,
        socket: &UdpSocket,
        shared: &Arc<Shared>,
        links: &Arc<RobotLinks>,
    ) -> Result<bool, Error> {
        /// TyrSharp's.
        const SILENCE: Duration = Duration::from_secs(3);
        /// Between two warnings about robots with the same id.
        const QUIET: Duration = Duration::from_secs(5);

        let mut warned: Option<Timestamp> = None;
        let mut buf = [0; 64];
        while !shared.stopping() {
            let received = match udp::recv(socket, &mut buf) {
                Err(Error::Truncated) => {
                    shared.counts.add(Count::BadBeacons, 1);
                    None
                }
                received => received?,
            };
            let now = shared.clock.now();
            if let Some((len, from)) = received {
                match on_datagram(&mut self.robots, &buf[..len], from, now) {
                    Ok(Sighting::Known) => {}
                    Ok(Sighting::New(id)) => self.connect(id, shared, links),
                    Ok(Sighting::Conflict(id)) => {
                        if warned.is_none_or(|last| now - last > QUIET) {
                            warned = Some(now);
                            shared.log.warn(format_args!(
                                "a second robot {id} at {}: two robots have the same id",
                                from.ip()
                            ));
                        }
                    }
                    Err(_) => shared.counts.add(Count::BadBeacons, 1),
                }
            }
            let silent = expire(&mut self.robots, now, SILENCE);
            for id in RobotId::all().filter(|id| silent & 1 << id.index() != 0) {
                shared.log.warn(format_args!("robot {id} is gone"));
                if let Some(connection) = &self.connections[id.index()] {
                    connection.gone.store(true, Ordering::Release);
                }
            }
            for (id, connection) in RobotId::all().zip(&mut self.connections) {
                let Some(open) = connection else { continue };
                if open.gone.load(Ordering::Acquire) {
                    if open.ended() {
                        *connection = None;
                    }
                } else if open.threads.iter().any(JoinHandle::is_finished) && !shared.stopping() {
                    shared.log.error(format_args!("a thread of robot {id} died"));
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }

    fn connect(&mut self, id: RobotId, shared: &Arc<Shared>, links: &Arc<RobotLinks>) {
        let Some(robot) = self.robots.get(id).copied() else { return };
        if self.connections[id.index()].is_some() {
            // Its old threads are still ending, and two must not command one robot. Forgotten, it
            // is new again with its next beacon.
            self.robots.remove(id);
            return;
        }
        let ports = shared.cfg.snapshot().value.shell.network.robots;
        let gone = Arc::new(AtomicBool::new(false));
        let thread = |name: &str, priority, port, body: fn(&Shared, &RobotLinks, RobotId, _, &AtomicBool)| {
            let (shared, links, gone) = (shared.clone(), links.clone(), gone.clone());
            let (log, addr) = (shared.log.clone(), SocketAddrV4::new(robot.addr, port));
            let body = move || body(&shared, &links, id, addr, &gone);
            os::spawn(&format!("{name}-{id}"), priority, log, body)
        };
        let send = thread("robot", Priority::Realtime, ports.command_port, command);
        let receive = thread("status", Priority::Normal, ports.status_port, listen);
        match (send, receive) {
            (Ok(send), Ok(receive)) => {
                shared.log.info(format_args!("robot {id} is at {}", robot.addr));
                self.connections[id.index()] = Some(Connection { gone, threads: [send, receive] });
            }
            (send, receive) => {
                // The one that did start ends.
                gone.store(true, Ordering::Release);
                self.robots.remove(id);
                if let Some(error) = send.err().or(receive.err()) {
                    shared.log.error(format_args!("robot {id}: cannot start its threads: {error}"));
                }
            }
        }
    }
}

/// What one robot has been told, and so what it still has to hear.
///
/// While the team is played it gets every command. Afterwards it gets halts, until enough of them
/// got through to be sure: the network may have been down just when the team stopped.
#[derive(Default)]
struct Pilot {
    /// It may be moving because of us.
    moving: bool,
    /// Since when everything that got through was a halt.
    halted: Option<Timestamp>,
}

impl Pilot {
    /// The commands to send now, if any.
    fn next(
        &self,
        orders: &Orders,
        ending: bool,
        latch: StopLatch,
        now: Timestamp,
        cfg: &SafetyCfg,
    ) -> Option<Commands> {
        let team = orders.commands.team;
        if ending && (orders.playing || self.moving) {
            Some(halt_all(team, now, true))
        } else if orders.playing {
            Some(check_at_link(&orders.commands, latch, now, cfg))
        } else {
            self.moving.then(|| halt_all(team, now, latch.is_set()))
        }
    }

    /// Takes note of what became of them.
    fn sent(&mut self, halt: bool, arrived: bool, now: Timestamp, cfg: &SafetyCfg) {
        self.moving |= !halt;
        // After an error the connection is closed, and what was on its way is lost.
        self.halted = if halt && arrived { self.halted.or(Some(now)) } else { None };
        if self.halted.is_some_and(|since| now - since >= cfg.final_halt) {
            self.moving = false;
        }
    }
}

/// The thread that sends to one robot. It ends when the robot is gone or everything stops, after
/// the final halt.
fn command(shared: &Shared, links: &RobotLinks, id: RobotId, addr: SocketAddrV4, gone: &AtomicBool) {
    let mut cfg = shared.cfg.snapshot();
    let period = cfg.value.shell.tick_period();
    let mut push = Push::new(addr, CONNECT, cfg.value.shell.safety.commands_timeout);
    let mut orders = Orders { playing: false, commands: Commands { team: links.team, ..Default::default() } };
    let (mut seen, mut pilot) = (0, Pilot::default());
    let mut end = None;
    let mut reachable = None;
    loop {
        let ending = gone.load(Ordering::Acquire) || shared.stopping();
        // Not sooner than it takes a tick that is a little late, which would send commands twice.
        // At the end there are no more ticks to wait for.
        links.orders.wait(&mut seen, &mut orders, if ending { period } else { period * 2 });
        shared.cfg.refresh(&mut cfg);
        let safety = &cfg.value.shell.safety;
        let now = shared.clock.now();
        if ending && now >= *end.get_or_insert(now + safety.final_halt) {
            return;
        }
        let Some(commands) = pilot.next(&orders, ending, shared.latch.get(), now, safety) else {
            if ending {
                return;
            }
            continue;
        };
        let result = send(&mut push, now, &commands, id, &cfg.value.link);
        let halt = commands.robots.get(id).is_none_or(|command| command.halt);
        pilot.sent(halt, result.is_ok(), now, safety);
        match result {
            Ok(()) if reachable != Some(true) => {
                shared.log.info(format_args!("robot {id} takes commands"));
                reachable = Some(true);
            }
            // The next try is not due yet.
            Ok(()) | Err(Error::NotConnected) => {}
            Err(error) => {
                if reachable != Some(false) {
                    shared.log.warn(format_args!("robot {id} takes no commands: {error}"));
                }
                reachable = Some(false);
            }
        }
    }
}

fn send(
    push: &mut Push,
    now: Timestamp,
    commands: &Commands,
    id: RobotId,
    cfg: &LinkCfg,
) -> Result<(), Error> {
    let (kicker, robot) = zmq_commands(commands, id, cfg);
    if let Some(kicker) = kicker {
        let mut payload = [0; MikonaCommand::MAX_LEN];
        let len = kicker.encode(&mut payload);
        push.send(now, &[&[MikonaCommand::TOPIC], &payload[..len]])?;
    }
    let mut payload = [0; RobotCommand::MAX_LEN];
    let len = robot.encode(&mut payload);
    push.send(now, &[&[RobotCommand::TOPIC], &payload[..len]])
}

/// The thread that receives what one robot reports.
fn listen(shared: &Shared, links: &RobotLinks, id: RobotId, addr: SocketAddrV4, gone: &AtomicBool) {
    let mut cfg = shared.cfg.snapshot();
    let mut sub = Sub::new(addr, &[b""], Duration::from_millis(200));
    let mut report = RobotFeedback::default();
    let mut reachable = None;
    while !gone.load(Ordering::Acquire) && !shared.stopping() {
        let received = sub.recv();
        let now = shared.clock.now();
        match received {
            Ok(None) => {}
            Ok(Some(message)) => {
                if reachable != Some(true) {
                    shared.log.info(format_args!("robot {id} reports its status"));
                    reachable = Some(true);
                }
                shared.cfg.refresh(&mut cfg);
                let status = message.pair().and_then(|(topic, payload)| Status::decode(topic, payload).ok());
                let entered =
                    status.map(|status| robot_status(&status, now, &cfg.value.link.zmq, &mut report));
                if matches!(entered, Some(Ok(()))) {
                    links.reports[id.index()].publish(&report);
                } else {
                    shared.counts.add(Count::BadStatus, 1);
                }
            }
            Err(error) => {
                if reachable != Some(false) {
                    shared.log.warn(format_args!("robot {id} reports nothing: {error}"));
                }
                reachable = Some(false);
                // It may have restarted, and its old readings say nothing any more.
                report = RobotFeedback::default();
            }
        }
    }
}
