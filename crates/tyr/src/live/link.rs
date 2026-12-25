//! The datagrams between a team's thread and what moves its robots: a simulator, or our own robots
//! and the radio base station of the older ones.

use std::io::ErrorKind;
use std::net::{IpAddr, Ipv4Addr, SocketAddrV4, UdpSocket};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use ::io::convert::{self, LinkCfg};
use ::io::net::Error;
use ::io::robots::Peer;
use ::io::udp;
use base::ids::{MAX_ROBOTS, RobotId, TeamColor};
use base::msg::{Commands, Feedback};
use base::rng::Rng;
use base::time::{Duration, Timestamp};
use proto::Message as _;
use proto::robot::{nrf, udp as robot};
use proto::sim::{RobotControl, RobotControlResponse, decode_feedback_into};

use super::robots::Addresses;
use crate::logging::Log;
use crate::shell_cfg::{Link, NetworkCfg};

/// How the commands of one team leave its thread. Sending never blocks.
pub(super) enum Wire {
    None,
    // Both hold buffers, and there are four of them in the process.
    Simulator(Box<Simulator>),
    Robots(Box<Robots>),
}

/// The system did not take a datagram.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct NotSent;

impl Wire {
    /// The robots are where `addresses` says at the moment of sending. `now` names this run to
    /// them, so it has to be another one in every run.
    pub(super) fn open(
        network: &NetworkCfg,
        team: TeamColor,
        addresses: &Arc<Addresses>,
        now: Timestamp,
    ) -> Result<Self, Error> {
        let to = match team {
            TeamColor::Yellow => network.simulator.yellow,
            TeamColor::Blue => network.simulator.blue,
        };
        Ok(match network.link {
            Link::Simulator => Self::Simulator(Box::new(Simulator::new(socket()?, to))),
            Link::Robots if network.robots.team == team => {
                let to = network.robots.radio_address;
                let radio = if network.robots.radio { Some(Radio::new(socket()?, to)) } else { None };
                let session = Arc::new(Session::new(now));
                let port = network.robots.command_port;
                Self::Robots(Box::new(Robots::new(socket()?, port, addresses.clone(), session, radio)))
            }
            Link::None | Link::Robots => Self::None,
        })
    }

    /// A second one on the same socket, for another thread. For robots it is only good for halts:
    /// it does not hear which kicks they have fired.
    pub(super) fn try_clone(&self) -> Result<Self, Error> {
        let clone = |socket: &UdpSocket| {
            socket.try_clone().map_err(|error| Error::Os("share the socket with another thread", error))
        };
        Ok(match self {
            Self::None => Self::None,
            Self::Simulator(sim) => Self::Simulator(Box::new(Simulator::new(clone(&sim.socket)?, sim.to))),
            Self::Robots(robots) => {
                let radio = match &robots.radio {
                    Some(radio) => Some(Radio::new(clone(&radio.socket)?, radio.to)),
                    None => None,
                };
                let (addresses, session) = (robots.addresses.clone(), robots.session.clone());
                let socket = clone(&robots.socket)?;
                Self::Robots(Box::new(Robots::new(socket, robots.port, addresses, session, radio)))
            }
        })
    }

    /// Sends commands. A simulator gets those for the robots in the mask `robots`. Of our own
    /// robots each one that is on the network gets its command, or a halt if there is none, and
    /// the radio always addresses all 16. Returns whether anything was sent.
    pub(super) fn send(
        &mut self,
        commands: &Commands,
        robots: u16,
        now: Timestamp,
        cfg: &LinkCfg,
    ) -> Result<bool, NotSent> {
        match self {
            Self::None => Ok(false),
            // Before vision sees the first robot. An empty packet would say nothing.
            Self::Simulator(_) if robots == 0 => Ok(false),
            Self::Simulator(sim) => {
                convert::sim_control(commands, robots, cfg, &mut sim.control);
                sim.datagram.clear();
                // A `Vec` grows, so there is always room.
                let _ = sim.control.encode(&mut sim.datagram);
                sim.socket.send_to(&sim.datagram, sim.to).map_or(Err(NotSent), |_| Ok(true))
            }
            Self::Robots(robots) => robots.send(commands, now, cfg),
        }
    }
}

/// On a free port of every interface.
fn socket() -> Result<UdpSocket, Error> {
    let socket = udp::bind(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0), Duration::ZERO)?;
    socket.set_nonblocking(true).map_err(|error| Error::Os("make the socket non-blocking", error))?;
    Ok(socket)
}

/// The base station of the older robots.
struct Radio {
    socket: UdpSocket,
    to: SocketAddrV4,
    datagram: [u8; nrf::MAX_DATAGRAM],
}

impl Radio {
    fn new(socket: UdpSocket, to: SocketAddrV4) -> Self {
        Self { socket, to, datagram: [0; nrf::MAX_DATAGRAM] }
    }

    fn send(&mut self, commands: &Commands, cfg: &LinkCfg) -> Result<bool, NotSent> {
        let len = convert::nrf_datagram(commands, cfg, &mut self.datagram);
        self.socket.send_to(&self.datagram[..len], self.to).map_or(Err(NotSent), |_| Ok(true))
    }
}

/// One wire sends a robot at most one command in this time, on average. All robots share the
/// airtime of one Wi-Fi channel, and more commands than this do not make a robot drive any better.
///
/// It is a schedule and not a distance between two sends: after a late tick the next one is sent
/// too, so a team at 100 Hz or slower never has a tick left out, and one at 101 Hz does not have
/// every second one left out. The price is one command more right after a pause.
pub(super) const SEND_PERIOD: Duration = Duration::from_millis(10);

/// What names the commands of this run to the robots. All wires of the run share it.
struct Session {
    id: u32,
    /// By robot id: the number of the last command. Shared, so that a robot can tell the order of
    /// two commands also when they are from two threads.
    seqs: [AtomicU32; MAX_ROBOTS],
}

impl Session {
    fn new(now: Timestamp) -> Self {
        let id = Rng::new(now.as_nanos() as u64).next_u64() as u32;
        Self { id, seqs: Default::default() }
    }

    fn next(&self, robot: usize) -> u32 {
        self.seqs[robot].fetch_add(1, Ordering::Relaxed).wrapping_add(1)
    }
}

/// Our own robots: the newer ones by the datagrams of `docs/robot-link.md`, and the older ones
/// through the radio if there is one.
pub(super) struct Robots {
    socket: UdpSocket,
    /// Where every robot takes commands.
    port: u16,
    addresses: Arc<Addresses>,
    session: Arc<Session>,
    /// By robot id, like the other arrays.
    peers: [Peer; MAX_ROBOTS],
    radio: Option<Radio>,
    /// By [`SEND_PERIOD`].
    next_send: Timestamp,
    /// The first command that no status has come after.
    unanswered: [Option<Timestamp>; MAX_ROBOTS],
    /// What the log has said last: whether the robot answers.
    answers: [Option<bool>; MAX_ROBOTS],
    /// Longer than a status, because later versions may append to it.
    inbox: [u8; 1024],
}

impl Robots {
    fn new(
        socket: UdpSocket,
        port: u16,
        addresses: Arc<Addresses>,
        session: Arc<Session>,
        radio: Option<Radio>,
    ) -> Self {
        Self {
            socket,
            port,
            addresses,
            session,
            peers: Default::default(),
            radio,
            next_send: Timestamp::ZERO,
            unanswered: [None; MAX_ROBOTS],
            answers: [None; MAX_ROBOTS],
            inbox: [0; 1024],
        }
    }

    fn send(&mut self, commands: &Commands, now: Timestamp, cfg: &LinkCfg) -> Result<bool, NotSent> {
        let mut result = self.radio.as_mut().map_or(Ok(false), |radio| radio.send(commands, cfg));
        if now < self.next_send {
            return result;
        }
        self.next_send = (self.next_send + SEND_PERIOD).max(now);
        for id in RobotId::all() {
            let i = id.index();
            let Some(address) = self.addresses.get(id) else { continue };
            let mut command = convert::robot_command(commands, id, cfg);
            self.peers[i].stamp(&mut command, self.session.id, self.session.next(i), now);
            let mut datagram = [0; robot::Command::LEN];
            let len = command.encode(&mut datagram);
            // One that cannot be reached must not keep the others from their commands.
            let sent = self.socket.send_to(&datagram[..len], (address, self.port));
            result = if sent.is_ok() { result.map(|_| true) } else { Err(NotSent) };
            self.unanswered[i].get_or_insert(now);
        }
        result
    }

    /// Enters the statuses that have arrived into `feedback`, without waiting. Returns how many
    /// datagrams were none, or not from the robot they name.
    pub(super) fn receive(
        &mut self,
        now: Timestamp,
        feedback: &mut Feedback,
        cfg: &LinkCfg,
        log: &Log,
    ) -> u64 {
        /// 16 robots send 32 in the longest tick, and what is left over comes next time.
        const MOST: usize = 128;

        let mut bad = 0;
        for _ in 0..MOST {
            let (len, from) = match self.socket.recv_from(&mut self.inbox) {
                Ok(received) => received,
                Err(error) if error.kind() == ErrorKind::WouldBlock => break,
                // Windows reports here that a robot does not listen, once for every command to it.
                // Behind that are the statuses of the others.
                Err(_) => continue,
            };
            let good = robot::Status::decode(&self.inbox[..len])
                .is_ok_and(|status| self.take(&status, from.ip(), now, feedback, cfg, log));
            bad += u64::from(!good);
        }
        self.complain(now, log);
        bad
    }

    /// False when there is something wrong with it.
    fn take(
        &mut self,
        status: &robot::Status,
        from: IpAddr,
        now: Timestamp,
        feedback: &mut Feedback,
        cfg: &LinkCfg,
        log: &Log,
    ) -> bool {
        let Some(id) = RobotId::new(status.robot.into()) else { return false };
        let i = id.index();
        match self.addresses.get(id) {
            // A robot that we have let go goes on for a second.
            None => return true,
            Some(address) if from != address => return false,
            Some(_) => {}
        }
        if !self.peers[i].on_status(status, self.session.id, now) {
            return true;
        }
        self.unanswered[i] = None;
        self.addresses.answered(id, now);
        if self.answers[i] != Some(true) {
            self.answers[i] = Some(true);
            log.info(format_args!("robot {id} answers"));
        }
        let report = convert::robot_status(status, now, &cfg.udp);
        if let Ok(report) = report {
            feedback.robots.insert(id, report);
        }
        report.is_ok()
    }

    /// Reports the robots that hear commands and say nothing, or do not hear them.
    fn complain(&mut self, now: Timestamp, log: &Log) {
        /// A status comes every 10 ms.
        const PATIENCE: Duration = Duration::from_secs(1);

        for id in RobotId::all() {
            let i = id.index();
            if self.addresses.get(id).is_none() {
                self.unanswered[i] = None;
            }
            let silent = self.unanswered[i].is_some_and(|since| now - since > PATIENCE);
            if silent && self.answers[i] != Some(false) {
                self.answers[i] = Some(false);
                // A robot reports to the program that it obeys, so there is no telling the two apart.
                log.warn(format_args!(
                    "robot {id} does not answer: it hears nothing, or obeys another program"
                ));
            }
        }
    }
}

/// One team in a simulator that speaks the league's protocol.
pub(super) struct Simulator {
    socket: UdpSocket,
    to: SocketAddrV4,
    // Kept from tick to tick, so that they allocate only at first.
    control: RobotControl,
    datagram: Vec<u8>,
    inbox: Vec<u8>,
    reply: RobotControlResponse,
    complained: Option<Timestamp>,
}

/// What was wrong with the replies of a simulator.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Trouble {
    pub(super) undecodable: u64,
    pub(super) errors: u64,
}

impl Simulator {
    fn new(socket: UdpSocket, to: SocketAddrV4) -> Self {
        Self {
            socket,
            to,
            control: RobotControl { robot_commands: Vec::with_capacity(16) },
            // 16 commands take 45 bytes each.
            datagram: Vec::with_capacity(2048),
            inbox: vec![1; udp::MAX_DATAGRAM],
            reply: RobotControlResponse { errors: Vec::new(), feedback: Vec::with_capacity(16) },
            complained: None,
        }
    }

    /// Enters the replies that have arrived into `feedback`, without waiting.
    pub(super) fn receive(&mut self, now: Timestamp, feedback: &mut Feedback, log: &Log) -> Trouble {
        /// One tick asks one question, so this many answers are far more than there should be.
        const MOST: usize = 64;
        /// Between two complaints of the simulator in the log. The others are only counted.
        const QUIET: Duration = Duration::from_secs(5);

        let mut trouble = Trouble::default();
        for _ in 0..MOST {
            // An error is about the past, as when nobody listens at the other end.
            let Ok(Some((len, _))) = udp::recv(&self.socket, &mut self.inbox) else { break };
            if decode_feedback_into(&self.inbox[..len], &mut self.reply).is_err() {
                trouble.undecodable += 1;
                continue;
            }
            // A robot whose id we do not have is none that we commanded.
            convert::sim_feedback(&self.reply, now, feedback);
            trouble.errors += self.reply.errors.len() as u64;
            if let Some(error) = self.reply.errors.first()
                && self.complained.is_none_or(|last| now - last > QUIET)
            {
                self.complained = Some(now);
                let text = error.message.as_deref().or(error.code.as_deref()).unwrap_or("no reason");
                log.warn(format_args!("the simulator complains about {}: {text}", feedback.team));
            }
        }
        trouble
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::io;
    use std::sync::Mutex;
    use std::thread;

    use base::Vec2;
    use base::msg::RobotCommand;
    use proto::robot::udp::{Command, Status};
    use record::log::Level;

    use super::super::tests::wait_until;
    use super::*;
    use crate::clock::Clock;
    use crate::logging;
    use crate::shell_cfg::Cfg;

    const NOW: Timestamp = Timestamp::from_nanos(1_700_000_000_000_000_000);

    fn after(ms: i64) -> Timestamp {
        NOW + Duration::from_millis(ms)
    }

    fn id(index: usize) -> RobotId {
        RobotId::from_index(index)
    }

    /// The wire of the team that owns the robots, and one socket that stands for all of them.
    struct Rig {
        robots: UdpSocket,
        addresses: Arc<Addresses>,
        wire: Wire,
        cfg: Cfg,
    }

    impl Rig {
        fn new(change: impl FnOnce(&mut Cfg)) -> Self {
            let robots = UdpSocket::bind("127.0.0.1:0").unwrap();
            robots.set_read_timeout(Some(std::time::Duration::from_secs(10))).unwrap();
            let mut cfg = Cfg::default();
            cfg.shell.network.link = Link::Robots;
            cfg.shell.network.robots.command_port = robots.local_addr().unwrap().port();
            change(&mut cfg);
            let addresses = Arc::new(Addresses::default());
            let wire = Wire::open(&cfg.shell.network, TeamColor::Yellow, &addresses, NOW).unwrap();
            Self { robots, addresses, wire, cfg }
        }

        fn discover(&self, robots: &[usize]) {
            for &robot in robots {
                self.addresses.set(id(robot), Some(Ipv4Addr::LOCALHOST));
            }
        }

        fn link(&mut self) -> &mut Robots {
            let Wire::Robots(robots) = &mut self.wire else { panic!() };
            robots
        }

        fn send(&mut self, commands: &Commands, now: Timestamp) -> Result<bool, NotSent> {
            self.wire.send(commands, 0, now, &self.cfg.link)
        }

        /// The next command that arrived.
        fn heard(&self) -> Command {
            let mut buf = [0; 100];
            let len = self.robots.recv(&mut buf).unwrap();
            assert_eq!(len, Command::LEN);
            Command::decode(&buf[..len]).unwrap()
        }

        /// Checks that no other command arrived.
        fn heard_all(&self) {
            // Something that is there for sure, to see that nothing came before it.
            let to = self.robots.local_addr().unwrap();
            UdpSocket::bind("127.0.0.1:0").unwrap().send_to(b"", to).unwrap();
            assert_eq!(self.robots.recv(&mut [0; 100]).unwrap(), 0);
        }

        /// To the wire, from the robots' address.
        fn report(&mut self, datagram: &[u8]) {
            let to = (Ipv4Addr::LOCALHOST, self.link().socket.local_addr().unwrap().port());
            self.robots.send_to(datagram, to).unwrap();
        }

        fn receive(&mut self, now: Timestamp, feedback: &mut Feedback, log: &Log) -> u64 {
            let cfg = self.cfg.link;
            self.link().receive(now, feedback, &cfg, log)
        }
    }

    fn encoded(status: &Status) -> [u8; Status::LEN] {
        let mut out = [0; Status::LEN];
        status.encode(&mut out);
        out
    }

    fn driving(robots: &[usize]) -> Commands {
        let mut commands = Commands { team: TeamColor::Yellow, time: NOW, ..Commands::default() };
        for &robot in robots {
            let velocity = Vec2::new(1000.0, 0.0);
            commands.robots.insert(id(robot), RobotCommand { halt: false, velocity, ..RobotCommand::HALT });
        }
        commands
    }

    #[test]
    fn robots_that_are_there_are_commanded_and_no_others() {
        let mut rig = Rig::new(|_| {});
        assert_eq!(rig.send(&driving(&[2, 7]), after(0)), Ok(false), "nobody is there");
        rig.discover(&[2, 5]);
        assert_eq!(rig.send(&driving(&[2, 7]), after(10)), Ok(true));
        let moving = rig.heard();
        assert_eq!((moving.robot, moving.halt, moving.vx), (2, false, 1.0));
        // Nobody has orders for this one. It may be on a table, or on the field and out of sight.
        let halted = rig.heard();
        assert_eq!((halted.robot, halted.halt), (5, true));
        assert!(!halted.charge && !halted.discharge, "{halted:?}");
        rig.heard_all();

        rig.addresses.set(id(2), None);
        assert_eq!(rig.send(&driving(&[2, 7]), after(20)), Ok(true));
        assert_eq!(rig.heard().robot, 5);
        rig.heard_all();
    }

    /// The commands of the other team would drive our robots of the same numbers.
    #[test]
    fn the_other_team_has_no_wire_to_the_robots() {
        let rig = Rig::new(|_| {});
        let blue = Wire::open(&rig.cfg.shell.network, TeamColor::Blue, &rig.addresses, NOW).unwrap();
        assert!(matches!(blue, Wire::None));
    }

    /// Prevents: a robot takes a halt from the housekeeping thread for older than the command that
    /// the team's thread sent before it hung.
    #[test]
    fn all_wires_of_a_run_count_together() {
        const EACH: i64 = 30;
        let mut rig = Rig::new(|_| {});
        rig.discover(&[4, 6]);
        let mut clone = rig.wire.try_clone().unwrap();
        let cfg = rig.cfg.link;
        // One after the other.
        rig.send(&driving(&[4]), after(0)).unwrap();
        clone.send(&driving(&[]), 0, after(0), &cfg).unwrap();
        rig.send(&driving(&[4]), after(10)).unwrap();
        let first: Vec<_> = (0..6).map(|_| rig.heard()).collect();
        let numbers: Vec<_> = first.iter().map(|command| (command.robot, command.seq)).collect();
        assert_eq!(numbers, [(4, 1), (6, 1), (4, 2), (6, 2), (4, 3), (6, 3)]);
        assert!(!first[0].halt && first[2].halt);
        // And at the same time.
        thread::scope(|scope| {
            scope.spawn(|| {
                for tick in 1..=EACH {
                    clone.send(&driving(&[]), 0, after(10 * tick), &cfg).unwrap();
                }
            });
            for tick in 2..=EACH + 1 {
                rig.wire.send(&driving(&[4]), 0, after(10 * tick), &cfg).unwrap();
            }
        });
        let mut numbers = [BTreeSet::new(), BTreeSet::new()];
        for _ in 0..4 * EACH {
            let command = rig.heard();
            assert_eq!(command.session, first[0].session);
            assert!(numbers[usize::from(command.robot == 6)].insert(command.seq), "{command:?} twice");
        }
        let expected: BTreeSet<_> = (4..=3 + 2 * EACH as u32).collect();
        assert_eq!(numbers, [expected.clone(), expected]);
        rig.heard_all();
    }

    #[test]
    fn every_run_has_a_session_of_its_own() {
        let sessions: BTreeSet<_> =
            (0..1000).map(|n| Session::new(NOW + Duration::from_nanos(n * 100)).id).collect();
        assert_eq!(sessions.len(), 1000);
    }

    #[test]
    fn only_a_new_status_of_the_robot_itself_becomes_feedback() {
        let (log, _) = logging::start_to(Clock::start(), Level::Info, io::sink()).unwrap();
        let mut rig = Rig::new(|_| {});
        rig.discover(&[3, 9]);
        // Where nobody is, and so not where the test's datagrams come from.
        rig.addresses.set(id(5), Some(Ipv4Addr::new(192, 0, 2, 1)));
        let session = rig.link().session.id;
        let mut feedback = Feedback { team: TeamColor::Yellow, ..Feedback::default() };
        let status = |robot, seq, battery| Status { robot, session, seq, battery, ..Status::default() };
        let mut marks = 0;
        // Receives until everything before a mark of robot 9 has arrived.
        let mut take = |rig: &mut Rig, ms: i64, datagrams: &[&[u8]], feedback: &mut Feedback| {
            datagrams.iter().for_each(|datagram| rig.report(datagram));
            marks += 1;
            let mark = status(9, marks, marks as f32);
            rig.report(&encoded(&mark));
            let mut bad = 0;
            wait_until("the mark arrives", || {
                bad += rig.receive(after(ms), feedback, &log);
                feedback.robots.get(id(9)).is_some_and(|robot| robot.battery == Some(mark.battery))
            });
            (bad, feedback.robots.get(id(3)).and_then(|robot| robot.battery))
        };

        assert_eq!(take(&mut rig, 0, &[&encoded(&status(3, 10, 24.0))], &mut feedback), (0, Some(24.0)));
        assert_eq!(feedback.robots.get(id(3)).unwrap().time, after(0));
        // Later versions append fields.
        let mut longer = encoded(&status(3, 11, 23.0)).to_vec();
        longer.extend([7; 500]);
        assert_eq!(take(&mut rig, 10, &[&longer], &mut feedback), (0, Some(23.0)));

        // None of these is a fault: a copy, one that was overtaken, one for another program, and
        // one of a robot that we have let go.
        let foreign = Status { session: session ^ 1, ..status(3, 13, 1.0) };
        let gone = encoded(&status(8, 1, 1.0));
        let old = [encoded(&status(3, 11, 1.0)), encoded(&status(3, 10, 1.0)), encoded(&foreign), gone];
        let old: Vec<&[u8]> = old.iter().map(|bytes| &bytes[..]).collect();
        assert_eq!(take(&mut rig, 20, &old, &mut feedback), (0, Some(23.0)));
        assert!(feedback.robots.get(id(8)).is_none());

        // These are: from where robot 5 is not, cut off, not a status, and beyond what we can take.
        let elsewhere = encoded(&status(5, 1, 1.0));
        let cut = &encoded(&status(3, 14, 1.0))[..100];
        let beacon = b"IM\x01\x01\x03";
        let huge = encoded(&Status { acceleration: [f32::MAX, 0.0, 0.0], ..status(3, 15, 1.0) });
        let bad: [&[u8]; 4] = [&elsewhere, cut, beacon, &huge];
        assert_eq!(take(&mut rig, 30, &bad, &mut feedback), (4, Some(23.0)));
        assert!(feedback.robots.get(id(5)).is_none());

        assert_eq!(take(&mut rig, 40, &[&encoded(&status(3, 16, 22.0))], &mut feedback), (0, Some(22.0)));
    }

    /// The team ticks for a second, and every wake-up is up to half a millisecond late.
    fn sends_in_a_second(tick_rate: u32, late: Duration) -> u32 {
        let mut rig = Rig::new(|cfg| cfg.shell.tick_rate = tick_rate);
        rig.discover(&[4]);
        let mut rng = Rng::new(tick_rate.into());
        let mut sends = 0;
        for tick in 0..tick_rate {
            let now = NOW + rig.cfg.shell.tick_period() * i64::from(tick) + late * f64::from(rng.f32());
            sends += u32::from(rig.send(&driving(&[4]), now).unwrap());
        }
        assert_eq!(rig.link().session.seqs[4].load(Ordering::Relaxed), sends);
        sends
    }

    #[test]
    fn a_robot_is_sent_at_most_100_commands_a_second() {
        let late = Duration::from_micros(500);
        for tick_rate in [101, 150, 200, 500, 1000] {
            let sends = sends_in_a_second(tick_rate, late);
            assert!((95..=101).contains(&sends), "{sends} at {tick_rate} Hz");
        }
    }

    /// Prevents: a tick that is on time comes less than 10 ms after a late one, and is skipped.
    #[test]
    fn no_tick_is_skipped_at_100_hz_or_less() {
        for tick_rate in [50, 60, 100] {
            assert_eq!(sends_in_a_second(tick_rate, Duration::from_millis(8)), tick_rate);
        }
    }

    #[test]
    fn the_radio_goes_beside_the_robots() {
        let station = UdpSocket::bind("127.0.0.1:0").unwrap();
        station.set_read_timeout(Some(std::time::Duration::from_secs(10))).unwrap();
        let mut rig = Rig::new(|cfg| {
            cfg.shell.tick_rate = 1000;
            cfg.shell.network.robots.radio = true;
            cfg.shell.network.robots.radio_address.set_ip(Ipv4Addr::LOCALHOST);
            cfg.shell.network.robots.radio_address.set_port(station.local_addr().unwrap().port());
        });
        let expected = |commands: &Commands| {
            let mut datagram = [0; nrf::MAX_DATAGRAM];
            let len = convert::nrf_datagram(commands, &LinkCfg::default(), &mut datagram);
            datagram[..len].to_vec()
        };
        let heard = || {
            let mut datagram = [0; nrf::MAX_DATAGRAM + 1];
            let len = station.recv(&mut datagram).unwrap();
            datagram[..len].to_vec()
        };
        // Whether one of the older robots is there nobody can say.
        assert_eq!(rig.send(&driving(&[2]), after(0)), Ok(true));
        assert_eq!(heard(), expected(&driving(&[2])));
        rig.discover(&[2]);
        for ms in 10..13 {
            assert_eq!(rig.send(&driving(&[ms]), after(ms as i64)), Ok(true));
            assert_eq!(heard(), expected(&driving(&[ms])), "in every tick");
        }
        // The robot's schedule starts with the first command, so one more follows at once.
        assert_eq!((rig.heard().seq, rig.heard().seq), (1, 2));
        rig.heard_all();
        let mut clone = rig.wire.try_clone().unwrap();
        assert_eq!(clone.send(&driving(&[]), 0, after(13), &rig.cfg.link), Ok(true));
        assert_eq!(heard(), expected(&driving(&[])));
    }

    #[derive(Clone, Default)]
    struct Page(Arc<Mutex<Vec<u8>>>);

    impl io::Write for Page {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().write(bytes)
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn the_log_says_once_whether_a_robot_answers() {
        let page = Page::default();
        let (log, _printer) = logging::start_to(Clock::start(), Level::Info, page.clone()).unwrap();
        let mut rig = Rig::new(|_| {});
        rig.discover(&[4, 6]);
        let session = rig.link().session.id;
        let mut feedback = Feedback::default();
        let mut seq = 0;
        // What the log has said when the time has gone from `from` to `to`.
        let mut play = |rig: &mut Rig, from: i64, to: i64, answers: bool| {
            for ms in (from..to).step_by(10) {
                rig.receive(after(ms), &mut feedback, &log);
                rig.send(&driving(&[4]), after(ms)).unwrap();
                if answers {
                    seq += 1;
                    rig.report(&encoded(&Status { robot: 4, session, seq, ..Status::default() }));
                    wait_until("it is heard", || {
                        rig.receive(after(ms), &mut feedback, &log);
                        rig.link().peers[4].heard_at() == Some(after(ms))
                    });
                }
            }
            log.info(format_args!("mark {to}"));
            let text = || String::from_utf8(page.0.lock().unwrap().clone()).unwrap();
            wait_until("the log is written", || text().contains(&format!("mark {to}")));
            let count = |what: &str| text().matches(what).count();
            (count("robot 4 answers"), count("robot 4 does not answer"), count("robot 6 does not answer"))
        };
        assert_eq!(play(&mut rig, 0, 900, false), (0, 0, 0), "it may take a moment");
        assert_eq!(play(&mut rig, 900, 3000, false), (0, 1, 1));
        assert_eq!(play(&mut rig, 3000, 5000, true), (1, 1, 1));
        assert_eq!(play(&mut rig, 5000, 8000, false), (1, 2, 1));
        assert_eq!(play(&mut rig, 8000, 8100, true), (2, 2, 1));
        // Nobody plays, and so nobody expects an answer.
        rig.receive(after(20_000), &mut Feedback::default(), &log);
        assert_eq!(play(&mut rig, 20_000, 20_500, false), (2, 2, 1));
    }
}
