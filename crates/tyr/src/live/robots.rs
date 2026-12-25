//! The newer robots, each on a connection of its own.
//!
//! Robots announce themselves. For each one [`discover`] starts a thread that sends and one that
//! receives, since opening a connection to a robot that is switched off blocks. The team's thread
//! only leaves its newest commands in a slot. The sending thread looks at their age and at the
//! emergency stop just before it sends, so robots halt also when the team's thread hangs.

use std::net::{Ipv4Addr, SocketAddrV4, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;

use ::io::convert::{LinkCfg, robot_status, zmq_commands};
use ::io::discovery::{Robot, Sighting, expire, on_datagram};
use ::io::net::Error;
use ::io::udp;
use ::io::zmq::{Push, Sub};
use base::RobotArray;
use base::ids::{MAX_ROBOTS, RobotId, TeamColor};
use base::msg::shell::StopLatch;
use base::msg::{Commands, RobotCommand, RobotFeedback};
use base::time::{Duration, Timestamp};
use proto::robot::zmq::{self, MikonaCommand, Status};

use super::{Count, Shared};
use crate::os::{self, Priority};
use crate::safety::{check_at_link, halt_all, hold_still};
use crate::shell_cfg::SafetyCfg;
use crate::sync::Slot;

/// Between the thread of the team that owns the robots and the threads of the robots.
pub(super) struct RobotLinks {
    team: TeamColor,
    pub(super) orders: Slot<Orders>,
    /// By robot id.
    pub(super) reports: [Slot<RobotFeedback>; MAX_ROBOTS],
    /// By robot id. The thread that sends to the robot has its lock for as long as it runs. It
    /// outlasts the thread, because a robot that was out of reach comes back as we left it.
    pilots: [Mutex<Pilot>; MAX_ROBOTS],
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
            pilots: Default::default(),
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
    finish(fleet, alive, shared);
}

fn finish(fleet: Fleet, alive: bool, shared: &Shared) {
    if !alive {
        // The threads of the other robots go on, and give them the final halt when everybody stops.
        shared.broken.store(true, Ordering::Release);
        while !shared.stopping() {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }
    fleet.end();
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

    /// Ends the threads of every robot at the same time, so that the last one does not halt later
    /// than the first by all the final halts between them.
    fn end(self) {
        for connection in self.connections.iter().flatten() {
            connection.gone.store(true, Ordering::Release);
        }
        for thread in self.connections.into_iter().flatten().flat_map(|connection| connection.threads) {
            // A panic is reported by the panic hook.
            let _ = thread.join();
        }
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
/// While the team is played it gets every command. Afterwards it gets halts that discharge, until
/// enough of them got through to be sure: the network may have been down just when the team stopped.
#[derive(Default)]
struct Pilot {
    /// It may be moving because of us.
    moving: bool,
    /// Its kicker may be charged. Only a halt that discharges says anything else: with any other
    /// command the capacitors stay as they were, and we do not know how that is.
    charged: bool,
    /// Since when everything that got through was a halt.
    halted: Option<Timestamp>,
    /// Since when everything that got through was a halt that discharges.
    discharging: Option<Timestamp>,
}

/// Why the thread of a robot has to end.
#[derive(Clone, Copy, PartialEq, Eq)]
enum End {
    /// Its beacons have stopped. That may be a moment of bad radio in the middle of play, so it
    /// halts and keeps its charge.
    Gone,
    /// The run ends, and people come to pick it up.
    Stopping,
}

impl Pilot {
    /// The commands to send now, if any. `alone` says that the housekeeping thread hangs, so that
    /// nobody could stop the robot.
    fn next(
        &self,
        orders: &Orders,
        end: Option<End>,
        latch: StopLatch,
        alone: bool,
        now: Timestamp,
        cfg: &SafetyCfg,
    ) -> Option<Commands> {
        if !orders.playing || end == Some(End::Stopping) {
            // The run ends, or the team is switched off and nobody holds a robot. People may come.
            let more = orders.playing || self.moving || self.charged;
            return more.then(|| halt_all(orders.commands.team, now, true));
        }
        let commands = if end.is_some() || alone { hold_still(&orders.commands) } else { orders.commands };
        Some(check_at_link(&commands, latch, now, cfg))
    }

    /// Takes note of what became of the `command` for the robot.
    fn sent(&mut self, command: &RobotCommand, arrived: bool, now: Timestamp, cfg: &SafetyCfg) {
        let (halt, discharge) = (command.halt, command.halt && command.discharge);
        self.moving |= !halt;
        self.charged |= !discharge;
        // After an error the connection is closed, and what was on its way is lost.
        let since = |before: Option<Timestamp>, what| (what && arrived).then(|| before.unwrap_or(now));
        self.halted = since(self.halted, halt);
        self.discharging = since(self.discharging, discharge);
        let enough = |since: Option<Timestamp>| since.is_some_and(|since| now - since >= cfg.final_halt);
        self.moving &= !enough(self.halted);
        self.charged &= !enough(self.discharging);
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
    let mut pilot = links.pilots[id.index()].lock().unwrap_or_else(PoisonError::into_inner);
    // On this connection nothing has got through yet.
    (pilot.halted, pilot.discharging) = (None, None);
    let mut seen = 0;
    let mut ending: Option<(End, Timestamp)> = None;
    let mut reachable = None;
    let mut next_send = Timestamp::ZERO;
    loop {
        // Before the wait below, which then returns the newest commands. Nothing else is waited for
        // here, so a stop or a halt is at most this much later.
        os::sleep_until(&shared.clock, next_send);
        let end = if shared.stopping() {
            Some(End::Stopping)
        } else {
            gone.load(Ordering::Acquire).then_some(End::Gone)
        };
        // Not sooner than it takes a tick that is a little late, which would send commands twice.
        // At the end there are no more ticks to wait for.
        links.orders.wait(&mut seen, &mut orders, if end.is_some() { period } else { period * 2 });
        shared.cfg.refresh(&mut cfg);
        let safety = &cfg.value.shell.safety;
        let now = shared.clock.now();
        if let Some(end) = end {
            // When the run ends while a robot that is gone gets its halts, the last ones start anew,
            // because only those discharge.
            if ending.is_none_or(|(before, _)| before != end) {
                ending = Some((end, now + safety.final_halt));
            }
            if ending.is_some_and(|(_, until)| now >= until) {
                return;
            }
        }
        let alone = shared.housekeeping_hangs(now, safety);
        let Some(commands) = pilot.next(&orders, end, shared.latch.get(), alone, now, safety) else {
            if end.is_some() {
                return;
            }
            continue;
        };
        next_send = now + pace;
        let result = send(&mut push, now, &commands, id, &cfg.value.link);
        let command = commands.robots.get(id).unwrap_or(&RobotCommand::HALT);
        pilot.sent(command, result.is_ok(), now, safety);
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
    let mut payload = [0; zmq::RobotCommand::MAX_LEN];
    let len = robot.encode(&mut payload);
    push.send(now, &[&[zmq::RobotCommand::TOPIC], &payload[..len]])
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
    use base::msg::shell::StopReason;

    use super::super::tests::{shared, shared_with, test_cfg, wait_until};
    use super::fake::{FakeRobot, Heard};
    use super::*;
    use crate::safety::SharedLatch;

    const ROBOT: RobotId = RobotId::from_index(4);
    const NOW: Timestamp = Timestamp::from_nanos(1_700_000_000_000_000_000);

    fn driving(time: Timestamp) -> Orders {
        let mut commands = Commands { team: TeamColor::Yellow, time, ..Commands::default() };
        let velocity = Vec2::new(1000.0, 0.0);
        commands.robots.insert(ROBOT, RobotCommand { velocity, ..DRIVE });
        Orders { playing: true, commands }
    }

    fn after(ms: i64) -> Timestamp {
        NOW + Duration::from_millis(ms)
    }

    const DRIVE: RobotCommand = RobotCommand { halt: false, ..RobotCommand::HALT };

    fn told_with(
        pilot: &Pilot,
        orders: &Orders,
        end: Option<End>,
        latch: StopLatch,
        now: Timestamp,
    ) -> Option<(bool, bool)> {
        let commands = pilot.next(orders, end, latch, false, now, &SafetyCfg::default())?;
        commands.robots.get(ROBOT).map(|command| (command.halt, command.discharge))
    }

    /// What the pilot has the robot told, as (halt, discharge).
    fn told(pilot: &Pilot, orders: &Orders, end: Option<End>, now: Timestamp) -> Option<(bool, bool)> {
        told_with(pilot, orders, end, StopLatch::default(), now)
    }

    #[test]
    fn old_commands_become_halts_when_they_are_sent() {
        let (orders, pilot) = (driving(NOW), Pilot::default());
        assert_eq!(told(&pilot, &orders, None, after(100)), Some((false, false)));
        assert_eq!(told(&pilot, &orders, None, after(101)), Some((true, false)));
        assert_eq!(
            told(&pilot, &orders, Some(End::Stopping), after(0)),
            Some((true, true)),
            "the final halt"
        );
    }

    /// Prevents: the thread that hears the stop button hangs in a file, and the robot drives on.
    #[test]
    fn a_robot_that_nobody_could_stop_halts() {
        let (mut orders, pilot, cfg) = (driving(NOW), Pilot::default(), SafetyCfg::default());
        let mut told = |command, alone| {
            orders.commands.robots.insert(ROBOT, command);
            let commands = pilot.next(&orders, None, StopLatch::default(), alone, NOW, &cfg).unwrap();
            *commands.robots.get(ROBOT).unwrap()
        };
        assert_eq!(told(DRIVE, true), RobotCommand::HALT, "and keeps its charge");
        assert_eq!(told(RobotCommand::HALT_DISCHARGE, true), RobotCommand::HALT_DISCHARGE);
        assert_eq!(told(DRIVE, false), DRIVE);
    }

    /// Prevents: three seconds without a beacon in the middle of play, while the commands still
    /// arrive, empty the kicker.
    #[test]
    fn a_robot_that_is_gone_halts_and_keeps_its_charge() {
        let (mut orders, pilot, gone) = (driving(NOW), Pilot::default(), Some(End::Gone));
        for ms in [0, 100, 101, 5000] {
            assert_eq!(told(&pilot, &orders, gone, after(ms)), Some((true, false)), "{ms}");
        }
        let latch = SharedLatch::default();
        latch.trip(StopReason::Operator, NOW);
        assert_eq!(told_with(&pilot, &orders, gone, latch.get(), NOW), Some((true, true)), "people come");
        // The referee's halt, which the arbiter has turned into this command.
        orders.commands.robots.insert(ROBOT, RobotCommand::HALT_DISCHARGE);
        assert_eq!(told(&pilot, &orders, gone, NOW), Some((true, true)));
    }

    /// Prevents: the network is down while the team stops, and the robot, which heard none of the
    /// halts, drives on when it is back.
    #[test]
    fn a_robot_is_left_alone_only_after_it_has_heard_the_halt() {
        let cfg = SafetyCfg::default();
        let mut pilot = Pilot::default();
        let quiet = Orders { playing: false, ..driving(NOW) };
        assert_eq!(told(&pilot, &quiet, None, NOW), None, "we never moved it");
        assert_eq!(told(&pilot, &quiet, Some(End::Stopping), NOW), None);

        let halt = RobotCommand::HALT_DISCHARGE;
        pilot.sent(&DRIVE, true, after(0), &cfg);
        pilot.sent(&halt, true, after(10), &cfg);
        pilot.sent(&halt, false, after(20), &cfg);
        for ms in (30..5000).step_by(10) {
            assert_eq!(told(&pilot, &quiet, None, after(ms)), Some((true, true)), "{ms}");
            pilot.sent(&halt, false, after(ms), &cfg);
        }
        for ms in (5000..5300).step_by(10) {
            assert_eq!(told(&pilot, &quiet, None, after(ms)), Some((true, true)), "{ms}");
            pilot.sent(&halt, true, after(ms), &cfg);
        }
        pilot.sent(&halt, true, after(5300), &cfg);
        assert_eq!(told(&pilot, &quiet, None, after(5310)), None);
        // A command that failed to leave may still have arrived.
        pilot.sent(&DRIVE, false, after(5320), &cfg);
        assert_eq!(told(&pilot, &quiet, None, after(5330)), Some((true, true)));
    }

    /// Prevents: a robot stands still on halts that keep its charge, then the team is switched off,
    /// or the run ends, and it hears nothing more.
    #[test]
    fn a_robot_that_stood_still_is_discharged_before_it_is_left_alone() {
        let cfg = SafetyCfg::default();
        let playing = driving(NOW);
        let quiet = Orders { playing: false, ..playing };
        let mut pilot = Pilot::default();
        // The last one alone would do: the robot may have been charged when we found it.
        for (ms, command) in [(0, DRIVE), (10, RobotCommand::HALT), (400, RobotCommand::HALT)] {
            pilot.sent(&command, true, after(ms), &cfg);
        }
        assert!(!pilot.moving);
        let latch = SharedLatch::default();
        latch.trip(StopReason::Operator, NOW);
        let now = after(410);
        assert_eq!(told(&pilot, &quiet, None, now), Some((true, true)), "team off");
        assert_eq!(told(&pilot, &quiet, Some(End::Gone), now), Some((true, true)), "team off, robot gone");
        assert_eq!(told_with(&pilot, &quiet, None, latch.get(), now), Some((true, true)), "stop, team off");
        assert_eq!(told_with(&pilot, &playing, None, latch.get(), now), Some((true, true)), "stop");
        assert_eq!(told(&pilot, &quiet, Some(End::Stopping), now), Some((true, true)), "shutdown");
        assert_eq!(told(&pilot, &playing, Some(End::Stopping), now), Some((true, true)), "shutdown");

        // Until it was told for long enough.
        for ms in (410..=710).step_by(10) {
            assert_eq!(told(&pilot, &quiet, None, after(ms)), Some((true, true)), "{ms}");
            pilot.sent(&RobotCommand::HALT_DISCHARGE, true, after(ms), &cfg);
        }
        assert_eq!(told(&pilot, &quiet, None, after(720)), None);
    }

    /// Prevents: a robot is out of reach when the team is switched off, and when it is back it is
    /// taken for one that we never commanded.
    #[test]
    fn a_robot_that_comes_back_is_discharged_too() {
        let (shared, robot) = (Arc::new(shared()), FakeRobot::start());
        let links = Arc::new(RobotLinks::new(TeamColor::Yellow));
        links.pilots[ROBOT.index()].lock().unwrap().charged = true;
        links.orders.publish(&Orders { playing: false, ..driving(shared.clock.now()) });
        let gone = Arc::new(AtomicBool::new(false));
        let thread = std::thread::spawn({
            let (shared, links, gone, addr) = (shared.clone(), links.clone(), gone.clone(), robot.commands);
            move || command(&shared, &links, ROBOT, addr, &gone)
        });
        wait_until("it discharges", || {
            robot.heard().iter().any(|heard| matches!(heard, Heard::Kicker(kicker) if kicker.discharge))
        });
        gone.store(true, Ordering::Release);
        thread.join().unwrap();
    }

    /// Prevents: at a tick rate of 1000 Hz a robot that answers a little late fills the send queue
    /// within a few ticks, and its connection is closed for that.
    #[test]
    fn a_robot_hears_the_newest_command_at_most_100_times_a_second() {
        let mut cfg = test_cfg();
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
        let discharged = |heard: &Heard| matches!(heard, Heard::Kicker(kicker) if kicker.discharge);
        assert!(!robot.heard().iter().any(discharged), "it is only out of sight");
    }

    /// A robot that ends only when all of them have been told to.
    #[test]
    fn all_robots_are_told_to_end_at_the_same_time() {
        let flags = [(); 3].map(|()| Arc::new(AtomicBool::new(false)));
        let (report, reports) = std::sync::mpsc::channel();
        let mut fleet = Fleet::default();
        for (flag, slot) in flags.iter().zip(&mut fleet.connections) {
            let thread = || {
                let (own, all, report) = (flag.clone(), flags.clone(), report.clone());
                std::thread::spawn(move || {
                    let set = |flag: &Arc<AtomicBool>| flag.load(Ordering::Acquire);
                    wait_until("its own end", || set(&own));
                    let start = std::time::Instant::now();
                    while !all.iter().all(set) && start.elapsed().as_secs() < 5 {
                        std::thread::yield_now();
                    }
                    report.send(all.iter().all(set)).unwrap();
                })
            };
            *slot = Some(Connection { gone: flag.clone(), threads: [thread(), thread()] });
        }
        fleet.end();
        assert_eq!(reports.try_iter().collect::<Vec<_>>(), [true; 6]);
    }

    /// A robot thread that dies ends the run, and the other robots then get the final halt that
    /// discharges, not the one of a robot that is gone.
    #[test]
    fn a_thread_that_dies_is_reported_before_the_others_end() {
        let shared = Arc::new(shared());
        let mut fleet = Fleet::default();
        let dead = || {
            let thread = std::thread::spawn(|| {});
            wait_until("it ends", || thread.is_finished());
            thread
        };
        let others = Arc::new(AtomicBool::new(false));
        fleet.connections[0] = Some(Connection { gone: Arc::default(), threads: [dead(), dead()] });
        fleet.connections[1] = Some(Connection {
            gone: others.clone(),
            threads: [(); 2].map(|()| {
                let shared = shared.clone();
                std::thread::spawn(move || wait_until("the stop", || shared.stopping()))
            }),
        });
        let socket = udp::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0), Duration::from_millis(1)).unwrap();
        let links = Arc::new(RobotLinks::new(TeamColor::Yellow));
        assert!(!fleet.follow(&socket, &shared, &links).unwrap());
        let discovery = std::thread::spawn({
            let shared = shared.clone();
            move || finish(fleet, false, &shared)
        });
        wait_until("it is reported", || shared.broken.load(Ordering::Acquire));
        assert!(!others.load(Ordering::Acquire) && !discovery.is_finished());
        shared.stop.store(true, Ordering::Release);
        discovery.join().unwrap();
    }

    /// Prevents: the thread that hears the stop button hangs, and a robot on the radio drives on,
    /// because only the team's thread looked at the sign of life.
    #[test]
    fn a_robot_halts_while_housekeeping_hangs() {
        let shared = Arc::new(shared_with(crate::shell_cfg::Cfg::default(), std::io::sink()));
        let robot = FakeRobot::start();
        let links = Arc::new(RobotLinks::new(TeamColor::Yellow));
        let gone = Arc::new(AtomicBool::new(false));
        let thread = std::thread::spawn({
            let (shared, links, gone, addr) = (shared.clone(), links.clone(), gone.clone(), robot.commands);
            move || command(&shared, &links, ROBOT, addr, &gone)
        });
        let moves = || robot.newest().is_some_and(|command| !command.halted);
        // The team's thread goes on with fresh commands all the time.
        let tick = |house_keeps: bool| {
            let now = shared.clock.now();
            if house_keeps {
                shared.keep_alive(now);
            }
            links.orders.publish(&driving(now));
        };
        wait_until("it moves", || {
            tick(true);
            moves()
        });
        wait_until("it halts", || {
            tick(false);
            !moves()
        });
        let halted = robot.heard().len();
        wait_until("it is told again and again", || {
            tick(false);
            robot.heard().len() > halted + 10
        });
        let halt = |heard: &Heard| matches!(heard, Heard::Robot(command) if command.halted);
        assert!(robot.heard()[halted..].iter().all(halt), "and keeps its charge: {:?}", robot.heard());
        wait_until("it moves again", || {
            tick(true);
            moves()
        });
        gone.store(true, Ordering::Release);
        thread.join().unwrap();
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
        shared.latch.trip(StopReason::Operator, shared.clock.now());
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
