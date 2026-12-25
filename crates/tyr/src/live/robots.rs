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

/// The least time between two sends to a robot when the team ticks faster than this. The send queue
/// of [`Push`] (`SEND_QUEUE_BYTES` in `io::zmq`) holds 10 to 14 messages, and a send is up to two: at
/// one send per 10 ms that is 50 to 70 ms, enough for the network to hesitate. At a tick rate of
/// 1000 Hz it would be full after 5 to 7 ms, and the connection would close again and again.
///
/// A team that ticks at 100 Hz or slower sets the pace itself. With this limit on top every late
/// wake-up would put the sends further behind the ticks, by up to a whole tick.
const SEND_PERIOD: Duration = Duration::from_millis(10);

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
        if orders.playing && !ending {
            return Some(check_at_link(&orders.commands, latch, now, cfg));
        }
        // The run ends, or the team is switched off and nobody holds a robot. People may come.
        (orders.playing || self.moving).then(|| halt_all(team, now, true))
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
    let pace = if period < SEND_PERIOD { SEND_PERIOD } else { Duration::ZERO };
    let mut push = Push::new(addr, CONNECT, cfg.value.shell.safety.commands_timeout);
    let mut orders = Orders { playing: false, commands: Commands { team: links.team, ..Default::default() } };
    let (mut seen, mut pilot) = (0, Pilot::default());
    let mut end = None;
    let mut reachable = None;
    let mut next_send = Timestamp::ZERO;
    loop {
        // Before the wait below, which then returns the newest commands. Nothing else is waited for
        // here, so a stop or a halt is at most this much later.
        os::sleep_until(&shared.clock, next_send);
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
        next_send = now + pace;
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

#[cfg(test)]
#[path = "../../tests/common/robot.rs"]
mod fake;

#[cfg(test)]
mod tests {
    use base::Vec2;
    use base::msg;

    use super::super::tests::{shared, wait_until};
    use super::fake::{FakeRobot, Heard};
    use super::*;
    use crate::shell_cfg::Cfg;

    const ROBOT: RobotId = RobotId::from_index(4);
    const NOW: Timestamp = Timestamp::from_nanos(1_700_000_000_000_000_000);

    fn driving(time: Timestamp) -> Orders {
        let mut commands = Commands { team: TeamColor::Yellow, time, ..Commands::default() };
        let velocity = Vec2::new(1000.0, 0.0);
        commands.robots.insert(ROBOT, msg::RobotCommand { halt: false, velocity, ..msg::RobotCommand::HALT });
        Orders { playing: true, commands }
    }

    fn after(ms: i64) -> Timestamp {
        NOW + Duration::from_millis(ms)
    }

    /// What the pilot has the robot told, as (halt, discharge).
    fn told(pilot: &Pilot, orders: &Orders, ending: bool, now: Timestamp) -> Option<(bool, bool)> {
        let commands = pilot.next(orders, ending, StopLatch::default(), now, &SafetyCfg::default())?;
        commands.robots.get(ROBOT).map(|command| (command.halt, command.discharge))
    }

    #[test]
    fn old_commands_become_halts_when_they_are_sent() {
        let (orders, pilot) = (driving(NOW), Pilot::default());
        assert_eq!(told(&pilot, &orders, false, after(100)), Some((false, false)));
        assert_eq!(told(&pilot, &orders, false, after(101)), Some((true, false)));
        assert_eq!(told(&pilot, &orders, true, after(0)), Some((true, true)), "the final halt");
    }

    /// Prevents: the network is down while the team stops, and the robot, which heard none of the
    /// halts, drives on when it is back.
    #[test]
    fn a_robot_is_left_alone_only_after_it_has_heard_the_halt() {
        let cfg = SafetyCfg::default();
        let mut pilot = Pilot::default();
        let quiet = Orders { playing: false, ..driving(NOW) };
        assert_eq!(told(&pilot, &quiet, false, NOW), None, "we never moved it");
        assert_eq!(told(&pilot, &quiet, true, NOW), None);

        pilot.sent(false, true, after(0), &cfg);
        pilot.sent(true, true, after(10), &cfg);
        pilot.sent(true, false, after(20), &cfg);
        for ms in (30..5000).step_by(10) {
            assert_eq!(told(&pilot, &quiet, false, after(ms)), Some((true, true)), "{ms}");
            pilot.sent(true, false, after(ms), &cfg);
        }
        for ms in (5000..5300).step_by(10) {
            assert_eq!(told(&pilot, &quiet, false, after(ms)), Some((true, true)), "{ms}");
            pilot.sent(true, true, after(ms), &cfg);
        }
        pilot.sent(true, true, after(5300), &cfg);
        assert_eq!(told(&pilot, &quiet, false, after(5310)), None);
        // A command that failed to leave may still have arrived.
        pilot.sent(false, false, after(5320), &cfg);
        assert_eq!(told(&pilot, &quiet, false, after(5330)), Some((true, true)));
    }

    /// Prevents: at a tick rate of 1000 Hz a robot that answers a little late fills the send queue
    /// within a few ticks, and its connection is closed for that.
    #[test]
    fn a_robot_hears_the_newest_command_at_most_100_times_a_second() {
        let mut cfg = Cfg::default();
        cfg.shell.tick_rate = 1000;
        let (shared, robot) = (Arc::new(shared()), FakeRobot::start());
        shared.cfg.publish(cfg);
        let links = Arc::new(RobotLinks::new(TeamColor::Yellow));
        let gone = Arc::new(AtomicBool::new(false));
        let speeds = || -> Vec<f32> {
            let heard = robot.heard();
            let moves = heard.iter().filter_map(|heard| match heard {
                Heard::Robot(command) if !command.halted => Some(command.vx),
                _ => None,
            });
            moves.collect()
        };
        let sends = || robot.heard().iter().filter(|heard| matches!(heard, Heard::Robot(_))).count();
        let start = std::time::Instant::now();
        // One at the start and one at the end of the time.
        let most = || start.elapsed().as_millis() as usize / 10 + 2;
        let thread = std::thread::spawn({
            let (shared, links, gone, addr) = (shared.clone(), links.clone(), gone.clone(), robot.commands);
            move || command(&shared, &links, ROBOT, addr, &gone)
        });
        let mut published = 0;
        wait_until("half a second of commands", || {
            let mut orders = driving(shared.clock.now());
            published += 1;
            orders.commands.robots.get_mut(ROBOT).unwrap().velocity.x = published as f32;
            links.orders.publish(&orders);
            sends() >= 50
        });
        let heard = sends();
        assert!(heard <= most(), "{heard} in {:?}", start.elapsed());
        let speeds = speeds();
        assert!(speeds.is_sorted(), "never an older one again: {speeds:?}");

        // The team's thread hangs, and then the robot is gone.
        wait_until("it halts", || robot.newest().is_some_and(|command| command.halted));
        let halts = sends();
        gone.store(true, Ordering::Release);
        thread.join().unwrap();
        wait_until("the connection is closed", || robot.heard().last() == Some(&Heard::Closed));
        // 0.3 s of the final halt, on a machine that may be busy.
        assert!(sends() >= halts + 10, "{} after {halts}", sends());
        assert!(sends() <= most(), "{} in {:?}", sends(), start.elapsed());
        let last = robot.heard();
        assert!(last.iter().rev().take(4).any(|heard| matches!(heard, Heard::Kicker(k) if k.discharge)));
    }

    /// The team's thread delivers one command to move and then hangs.
    #[test]
    fn a_robot_halts_when_nobody_commands_it_any_more() {
        let (shared, robot) = (Arc::new(shared()), FakeRobot::start());
        let links = Arc::new(RobotLinks::new(TeamColor::Yellow));
        let gone = Arc::new(AtomicBool::new(false));
        let thread = std::thread::spawn({
            let (shared, links, gone, addr) = (shared.clone(), links.clone(), gone.clone(), robot.commands);
            move || command(&shared, &links, ROBOT, addr, &gone)
        });
        let moves = || robot.newest().is_some_and(|command| !command.halted);
        wait_until("it moves", || {
            links.orders.publish(&driving(shared.clock.now()));
            moves()
        });
        wait_until("it halts", || !moves());
        let halted = robot.heard().len();
        wait_until("it is told again and again", || robot.heard().len() > halted + 10);
        let halt = |heard: &Heard| matches!(heard, Heard::Robot(command) if command.halted);
        assert!(robot.heard()[halted..].iter().all(halt), "and keeps its charge: {:?}", robot.heard());

        // The emergency stop needs nothing from the team's thread either.
        shared.latch.trip(crate::safety::StopReason::Operator, shared.clock.now());
        let discharge = |heard: &Heard| matches!(heard, Heard::Kicker(kicker) if kicker.discharge);
        wait_until("it discharges", || {
            links.orders.publish(&driving(shared.clock.now()));
            robot.heard().iter().any(discharge)
        });
        assert!(!moves());

        gone.store(true, Ordering::Release);
        thread.join().unwrap();
        wait_until("the connection is closed", || robot.heard().last() == Some(&Heard::Closed));
        assert!(!moves());
    }
}
