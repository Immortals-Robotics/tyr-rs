//! The live driver against fake peers on loopback: cameras, a game controller, a simulator, a
//! robot and a GUI. Every port is free and every test has its own stop flag, so they run side by
//! side.
// clippy.toml allows it inside `#[test]` functions, but not in the helpers beside them.
#![allow(clippy::unwrap_used, clippy::print_stderr)]

mod common;
#[cfg(feature = "hot-reload")]
#[path = "common/example.rs"]
mod example;
#[path = "common/ports.rs"]
mod ports;
#[path = "common/robot.rs"]
mod robot;

use std::collections::HashSet;
use std::fs;
use std::net::{Ipv4Addr, SocketAddrV4, TcpListener, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Instant;

use base::containers::FixedStr;
use base::ids::{Module, TeamColor};
use base::msg::control::{Holder, Reply, Request, Status};
use base::msg::shell::{Arbitrated, HaltCause, Override, Sites};
use base::msg::{Facing, Feedback, Kick, Manual, ManualOrder, RobotCommand};
use base::time::{Duration, Timestamp};
use base::{Angle, Vec2};
use io::control::Client;
use jobs::Jobs;
use proto::Message as _;
use proto::referee::{Command, Stage};
use proto::robot::udp::{self as link, Capacitors};
use proto::sim::{MoveCommand, MoveLocalVelocity, RobotControl, RobotControlResponse, RobotFeedback};
use record::log::Level;
use record::reader::{Body, Reader, State, StreamId};
use record::store::ConfigPart;
use tyr::cli::{Args, Record};
use tyr::clock::Clock;
use tyr::headless::{referee_packet, vision_packet};
use tyr::live::{self, Outcome};
use tyr::modules::Modules;
use tyr::shell_cfg::{Cfg, Teams};
use tyr::{logging, replay};

use common::{BLUE, Dir, YELLOW, id};
use ports::free_port;
use robot::{Accepted, BATTERY, BadNetwork, FakeRobot};

/// Long enough that only a fault reaches it, on a machine that is busy with other things.
const HANG: std::time::Duration = std::time::Duration::from_secs(30);
const REPLY: Duration = Duration::from_secs(20);

fn sleep(ms: u64) {
    thread::sleep(std::time::Duration::from_millis(ms));
}

/// Waits until `check` gives something.
fn wait_for<T>(what: &str, mut check: impl FnMut() -> Option<T>) -> T {
    let start = Instant::now();
    loop {
        if let Some(value) = check() {
            return value;
        }
        assert!(start.elapsed() < HANG, "waited in vain: {what}");
        sleep(1);
    }
}

fn wait_until(what: &str, mut check: impl FnMut() -> bool) {
    wait_for(what, || check().then_some(()));
}

/// A thread of a fake peer. It ends with the test.
struct Peer {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Peer {
    fn start(body: impl FnOnce(&AtomicBool) + Send + 'static) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let thread = thread::spawn({
            let stop = stop.clone();
            move || body(&stop)
        });
        Self { stop, thread: Some(thread) }
    }
}

impl Drop for Peer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let result = thread.join();
            assert!(result.is_ok() || thread::panicking(), "a fake peer panicked");
        }
    }
}

/// Where robot `i` of either team stands.
fn position(team: TeamColor, i: usize) -> Vec2 {
    let side = if team == YELLOW { 1.0 } else { -1.0 };
    Vec2::new(side * (500.0 + 500.0 * i as f32), 300.0 * i as f32)
}

/// Cameras and the game controller. Robots 0 to 3 of both teams stand still.
struct Field {
    vision: Arc<AtomicBool>,
    /// What the referee says, or nothing for a negative number.
    command: Arc<AtomicU32>,
    _peer: Peer,
}

impl Field {
    fn start(vision_to: SocketAddrV4, referee_to: SocketAddrV4, sends: bool) -> Self {
        let vision = Arc::new(AtomicBool::new(true));
        let command = Arc::new(AtomicU32::new(Command::ForceStart as u32));
        let peer = Peer::start({
            let (vision, command) = (vision.clone(), command.clone());
            move |stop| {
                let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
                io::udp::set_multicast_interface(&socket, Ipv4Addr::LOCALHOST).unwrap();
                let clock = Clock::start();
                let start = clock.now();
                let robots: Vec<_> = TeamColor::BOTH
                    .into_iter()
                    .flat_map(|team| (0..4).map(move |i| (team, id(i), position(team, i), Angle::ZERO)))
                    .collect();
                let (mut number, mut counter, mut since, mut last) = (0, 0, start, 0);
                while sends && !stop.load(Ordering::Relaxed) {
                    let now = clock.now();
                    if vision.load(Ordering::Relaxed) {
                        let packet = vision_packet(number % 2, number, now, &[Vec2::ZERO], &robots);
                        let _ = socket.send_to(&packet.encode_to_vec(), vision_to);
                    }
                    if number % 5 == 0 {
                        let command = command.load(Ordering::Relaxed);
                        if command != last {
                            (counter, since, last) = (counter + 1, now, command);
                        }
                        let command = Command::try_from(command as i32).unwrap();
                        let packet = referee_packet(command, Stage::NormalFirstHalf, counter, since, now);
                        let _ = socket.send_to(&packet.encode_to_vec(), referee_to);
                    }
                    number += 1;
                    sleep(8);
                }
            }
        });
        Self { vision, command, _peer: peer }
    }

    fn see(&self, on: bool) {
        self.vision.store(on, Ordering::Relaxed);
    }

    fn referee(&self, command: Command) {
        self.command.store(command as u32, Ordering::Relaxed);
    }
}

/// One team's port of a simulator. Answers that every robot it hears about has the ball.
struct Simulator {
    port: u16,
    heard: Arc<Mutex<Vec<RobotControl>>>,
    _peer: Peer,
}

impl Simulator {
    fn start() -> Self {
        let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, free_port())).unwrap();
        socket.set_read_timeout(Some(std::time::Duration::from_millis(20))).unwrap();
        let port = socket.local_addr().unwrap().port();
        let heard = Arc::new(Mutex::new(vec![]));
        let peer = Peer::start({
            let heard = heard.clone();
            move |stop| {
                let mut buf = [0; 4096];
                while !stop.load(Ordering::Relaxed) {
                    let Ok((len, from)) = socket.recv_from(&mut buf) else { continue };
                    let packet = RobotControl::decode(&buf[..len]).unwrap();
                    let contact = |id| RobotFeedback { id, dribbler_ball_contact: Some(true), custom: None };
                    let feedback = packet.robot_commands.iter().map(|command| contact(command.id));
                    let reply = RobotControlResponse { errors: vec![], feedback: feedback.collect() };
                    heard.lock().unwrap().push(packet);
                    let _ = socket.send_to(&reply.encode_to_vec(), from);
                }
            }
        });
        Self { port, heard, _peer: peer }
    }

    /// How many packets there were.
    fn count(&self) -> usize {
        self.heard.lock().unwrap().len()
    }

    /// What the newest packet tells robot `i`.
    fn newest(&self, i: u32) -> Option<MoveLocalVelocity> {
        velocity(self.heard.lock().unwrap().last()?, i)
    }

    fn wait_moving(&self, i: u32) -> MoveLocalVelocity {
        wait_for("the robot moves", || self.newest(i).filter(|velocity| !is_halt(velocity)))
    }

    /// Waits until a new packet halts every robot in it.
    fn wait_halted(&self) {
        let before = self.count();
        wait_until("every robot halts", || {
            let heard = self.heard.lock().unwrap();
            heard.len() > before && heard.last().is_some_and(halts_all)
        });
    }

    /// Waits until it hears nothing more for `ms`, and returns the last packet.
    fn wait_quiet(&self, ms: u128) -> RobotControl {
        let (mut count, mut since) = (self.count(), Instant::now());
        wait_until("the link goes quiet", || {
            let now = self.count();
            if now != count {
                (count, since) = (now, Instant::now());
            }
            since.elapsed().as_millis() >= ms
        });
        self.heard.lock().unwrap().last().unwrap().clone()
    }
}

fn velocity(packet: &RobotControl, i: u32) -> Option<MoveLocalVelocity> {
    let command = packet.robot_commands.iter().find(|command| command.id == i)?;
    match command.move_command.as_ref()?.command.unwrap() {
        MoveCommand::LocalVelocity(velocity) => Some(velocity),
        other => panic!("{other:?}"),
    }
}

fn is_halt(velocity: &MoveLocalVelocity) -> bool {
    *velocity == MoveLocalVelocity::default()
}

fn halts_all(packet: &RobotControl) -> bool {
    let ids = packet.robot_commands.iter().map(|command| command.id);
    !packet.robot_commands.is_empty()
        && ids.into_iter().all(|id| velocity(packet, id).as_ref().is_some_and(is_halt))
}

/// Everything around one run of the driver.
struct Rig {
    field: Field,
    yellow: Simulator,
    blue: Simulator,
    control_port: u16,
    stop: Arc<AtomicBool>,
    run: Option<JoinHandle<Outcome>>,
    log: Page,
    dir: Dir,
}

/// What the driver logs.
#[derive(Clone, Default)]
struct Page(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Page {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().write(bytes)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Page {
    fn has(&self, text: &str) -> bool {
        self.text().contains(text)
    }
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().unwrap()).into_owned()
    }
}

struct Setup {
    teams: Teams,
    record: bool,
    /// More lines for the configuration file.
    more: String,
    /// The groups of vision and referee instead of unicast.
    groups: Option<[Ipv4Addr; 2]>,
    modules: Modules,
    /// Whether there are cameras and a game controller from the start.
    peers: bool,
    library: Option<PathBuf>,
}

impl Default for Setup {
    fn default() -> Self {
        Self {
            teams: Teams::Yellow,
            record: false,
            more: String::new(),
            groups: None,
            modules: Modules::StandIn,
            peers: true,
            library: None,
        }
    }
}

impl Rig {
    fn start(name: &str, setup: Setup) -> Self {
        let dir = Dir::new(name);
        let [vision_ip, referee_ip] = setup.groups.unwrap_or([Ipv4Addr::LOCALHOST; 2]);
        let vision = SocketAddrV4::new(vision_ip, free_port());
        let referee = SocketAddrV4::new(referee_ip, free_port());
        let (yellow, blue) = (Simulator::start(), Simulator::start());
        let mut text = format!(
            "shell.network.vision = '{vision}'\n\
             shell.network.referee = '{referee}'\n\
             shell.network.simulator.yellow = '127.0.0.1:{}'\n\
             shell.network.simulator.blue = '127.0.0.1:{}'\n",
            yellow.port, blue.port
        );
        text.push_str(&setup.more);
        fs::write(dir.0.join("config.toml"), text).unwrap();
        let control_port = free_port();
        let args = Args {
            config: dir.0.join("config.toml"),
            user: dir.0.join("user.toml"),
            teams: Some(setup.teams),
            record: if setup.record { Record::To(dir.0.join("sessions")) } else { Record::Off },
            control_port: Some(control_port),
            modules: setup.modules,
            library: setup.library,
        };
        let field = Field::start(vision, referee, setup.peers);
        let (stop, log) = (Arc::new(AtomicBool::new(false)), Page::default());
        let run = thread::spawn({
            let (stop, page) = (stop.clone(), log.clone());
            move || {
                let clock = Clock::start();
                let (log, printer) = logging::start_to(clock, Level::Info, page).unwrap();
                let outcome = live::run(&args, clock, stop, &log);
                printer.finish();
                outcome.unwrap()
            }
        });
        Self { field, yellow, blue, control_port, stop, run: Some(run), log, dir }
    }

    /// Waits until the newest tick of yellow that is recorded says that robot `i` halts because of
    /// `cause`, and returns its command. The run has to be recorded, but not to be over.
    fn wait_cause(&self, i: usize, cause: HaltCause) -> RobotCommand {
        let mut sessions = fs::read_dir(self.dir.0.join("sessions")).unwrap();
        let mut reader = Reader::open(&sessions.next().unwrap().unwrap().path()).unwrap();
        wait_for(&format!("robot {i} halts for {cause:?}"), || {
            reader.poll().unwrap();
            // Not there before the first tick.
            let ty = reader.type_of::<Arbitrated>()?.number;
            let stream = StreamId::message(Module::Shell as u8, Some(YELLOW), ty);
            let Body::Message(message) = reader.get(*reader.stream(stream).last()?).unwrap().body else {
                panic!()
            };
            let newest = message.read::<Arbitrated>().unwrap();
            let command = *newest.commands.robots.get(id(i)).unwrap();
            (newest.overruled[i] == Some(cause)).then_some(command)
        })
    }

    fn client(&self) -> Client {
        wait_for("the control socket opens", || Client::connect(self.control_port, REPLY).ok())
    }

    /// Ends the run and checks that nothing went wrong in it.
    fn finish(&mut self) -> Outcome {
        self.stop.store(true, Ordering::Relaxed);
        let run = self.run.take().unwrap();
        wait_until("the driver returns", || run.is_finished());
        let outcome = run.join().unwrap();
        assert_eq!(outcome.failure, None, "{}", self.log.text());
        outcome
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(run) = self.run.take() {
            let _ = run.join();
        }
        if thread::panicking() {
            eprintln!("the driver's log:\n{}", self.log.text());
        }
    }
}

fn ask(client: &mut Client, request: Request) -> Reply {
    client.request(&request, REPLY).unwrap()
}

fn order(client: &mut Client, request: Request) {
    assert_eq!(ask(client, request), Reply::Done);
}

fn status(client: &mut Client) -> Status {
    match ask(client, Request::Status) {
        Reply::Status { status } => status,
        other => panic!("{other:?}"),
    }
}

fn holding(team: TeamColor, robot: usize, order: ManualOrder) -> Manual {
    let mut manual = Manual { team, ..Manual::default() };
    manual.orders.insert(id(robot), order);
    manual
}

/// To a place 2 m further along +x than robot `i` stands, looking along +x.
fn go_ahead(team: TeamColor, i: usize) -> ManualOrder {
    let target = position(team, i) + Vec2::new(2000.0, 0.0);
    ManualOrder::GoTo { target, facing: Facing::Angle { angle: Angle::ZERO } }
}

/// A person at the GUI, who sends the same order again and again. Dropped, the GUI has crashed.
struct Hand {
    lets_go: Arc<AtomicBool>,
    _peer: Peer,
}

impl Hand {
    /// Gives the robots back.
    fn let_go(self) {
        self.lets_go.store(true, Ordering::Relaxed);
    }
}

fn hold(rig: &Rig, manual: Manual) -> Hand {
    let mut client = rig.client();
    let lets_go = Arc::new(AtomicBool::new(false));
    let peer = Peer::start({
        let lets_go = lets_go.clone();
        move |stop| {
            let mut holds = false;
            while !stop.load(Ordering::Relaxed) {
                match client.request(&Request::Manual { manual }, REPLY) {
                    Ok(Reply::Done) => holds = true,
                    // The one before may have crashed just now.
                    Ok(reply) => assert!(!holds && is_refused(&reply, "another client"), "{reply:?}"),
                    // The run has ended, which is for the test to judge.
                    Err(_) => return,
                }
                sleep(15);
            }
            if lets_go.load(Ordering::Relaxed) {
                let _ = client.request(&nobody(manual.team), REPLY);
            }
        }
    });
    Hand { lets_go, _peer: peer }
}

/// Holds nothing any more.
fn nobody(team: TeamColor) -> Request {
    Request::Manual { manual: Manual { team, ..Manual::default() } }
}

fn is_refused(reply: &Reply, because: &str) -> bool {
    matches!(reply, Reply::Refused { why } if why.contains(because))
}

/// Lifts the stop that is set.
fn rearm(client: &mut Client) {
    let stop = status(client).stop.expect("a stop is set");
    order(client, Request::Rearm { stop });
}

fn set(path: &str, value: &str) -> Request {
    Request::ConfigSet { path: path.into(), value: value.into() }
}

/// From the cameras to the wheels.
#[test]
fn an_order_becomes_a_command_for_the_right_robot() {
    let mut rig = Rig::start("live-loop", Setup::default());
    let _hand = hold(&rig, holding(YELLOW, 1, go_ahead(YELLOW, 1)));
    let velocity = rig.yellow.wait_moving(1);
    // The robot looks along +x, and so forward is towards the target.
    assert!(velocity.forward > 0.5 && velocity.left.abs() < 0.01, "{velocity:?}");
    let packet = rig.yellow.heard.lock().unwrap().last().unwrap().clone();
    let ids: Vec<_> = packet.robot_commands.iter().map(|command| command.id).collect();
    assert_eq!(ids, [0, 1, 2, 3], "every robot on the field and no other");
    for i in [0, 2, 3] {
        assert!(velocity_is_halt(&packet, i), "nobody told robot {i} to go");
    }
    rig.finish();
    assert_eq!(rig.blue.count(), 0, "nobody plays blue");
}

fn velocity_is_halt(packet: &RobotControl, i: u32) -> bool {
    velocity(packet, i).as_ref().is_some_and(is_halt)
}

#[test]
fn the_emergency_stop_holds_until_it_is_lifted() {
    let mut rig = Rig::start("live-stop", Setup::default());
    let _hand = hold(&rig, holding(YELLOW, 0, go_ahead(YELLOW, 0)));
    rig.yellow.wait_moving(0);
    let mut client = rig.client();
    assert_eq!(status(&mut client).stop, None);
    let stop = Timestamp::from_nanos(1);
    assert!(is_refused(&ask(&mut client, Request::Rearm { stop }), "no stop"));

    order(&mut client, Request::Stop);
    // A tick may have been on its way to the simulator when the reply came.
    rig.yellow.wait_halted();
    let halted = rig.yellow.count();
    let first = status(&mut client).stop.unwrap();
    // Somebody else presses it too. Lifting the first one does not undo that.
    order(&mut rig.client(), Request::Stop);
    assert!(is_refused(&ask(&mut client, Request::Rearm { stop: first }), "again"));
    assert!(status(&mut client).stop.is_some_and(|stop| stop > first));
    // The order to go keeps coming, and does not lift it.
    wait_until("20 more ticks", || rig.yellow.count() > halted + 20);
    assert!(rig.yellow.heard.lock().unwrap()[halted..].iter().all(halts_all));

    rearm(&mut client);
    rig.yellow.wait_moving(0);
    let now = status(&mut client);
    assert_eq!((now.stop, now.teams), (None, [true, false]));
    assert!(now.time > Timestamp::ZERO && now.session.is_empty());
    rig.finish();
}

#[test]
fn robots_halt_without_vision_and_without_a_referee_that_lets_them_play() {
    let mut rig = Rig::start("live-vision", Setup { record: true, ..Setup::default() });
    let _hand = hold(&rig, holding(YELLOW, 0, go_ahead(YELLOW, 0)));
    rig.yellow.wait_moving(0);
    rig.field.see(false);
    assert_eq!(rig.wait_cause(0, HaltCause::StaleWorld), RobotCommand::HALT, "it keeps its charge");
    rig.yellow.wait_halted();
    let halted = rig.yellow.count();
    wait_until("20 more ticks", || rig.yellow.count() > halted + 20);
    assert!(rig.yellow.heard.lock().unwrap()[halted..].iter().all(halts_all));
    rig.field.see(true);
    rig.yellow.wait_moving(0);

    rig.field.referee(Command::Halt);
    assert_eq!(rig.wait_cause(0, HaltCause::Referee), RobotCommand::HALT_DISCHARGE);
    rig.yellow.wait_halted();
    rig.field.referee(Command::ForceStart);
    rig.yellow.wait_moving(0);
    rig.finish();
}

/// A GUI that crashes while it drives a robot.
#[test]
fn a_robot_halts_when_the_person_who_holds_it_is_gone() {
    let mut rig = Rig::start("live-dead-man", Setup::default());
    let hand = hold(&rig, holding(YELLOW, 2, go_ahead(YELLOW, 2)));
    rig.yellow.wait_moving(2);
    drop(hand);
    rig.yellow.wait_halted();
    let halted = rig.yellow.count();
    wait_until("30 more ticks", || rig.yellow.count() > halted + 30);
    assert!(rig.yellow.heard.lock().unwrap()[halted..].iter().all(halts_all), "it stays halted");
    // And moves again for the next person.
    let _hand = hold(&rig, holding(YELLOW, 2, go_ahead(YELLOW, 2)));
    rig.yellow.wait_moving(2);
    rig.finish();
}

/// Prevents: two GUIs that each hold a robot take turns, and in between each robot is the AI's.
#[test]
fn one_client_at_a_time_holds_robots() {
    let mut rig = Rig::start("live-two-hands", Setup::default());
    let hand = hold(&rig, holding(YELLOW, 0, go_ahead(YELLOW, 0)));
    rig.yellow.wait_moving(0);
    let mut other = rig.client();
    let from = rig.yellow.count();
    for (team, robot) in [(YELLOW, 1), (BLUE, 1)] {
        let manual = holding(team, robot, go_ahead(team, robot));
        let reply = ask(&mut other, Request::Manual { manual });
        assert!(is_refused(&reply, "another client"), "{reply:?}");
    }
    assert!(
        is_refused(&ask(&mut other, nobody(YELLOW)), "another client"),
        "nor does it let go for the first"
    );
    wait_until("20 more ticks", || rig.yellow.count() > from + 20);
    assert!(rig.yellow.heard.lock().unwrap()[from..].iter().all(|packet| velocity_is_halt(packet, 1)));
    rig.yellow.wait_moving(0);
    assert_eq!(rig.blue.count(), 0);
    drop(other);

    // Whoever lets go makes room at once, and whoever falls silent after the dead-man timeout.
    hand.let_go();
    let hand = hold(&rig, holding(YELLOW, 1, go_ahead(YELLOW, 1)));
    rig.yellow.wait_moving(1);
    drop(hand);
    let mut both = holding(YELLOW, 1, ManualOrder::Hold);
    both.orders.insert(id(2), go_ahead(YELLOW, 2));
    let _hand = hold(&rig, both);
    rig.yellow.wait_moving(2);
    rig.finish();
}

/// Prevents: a GUI that holds two robots crashes, somebody else takes a third one, and the two are the
/// AI's again although nobody decided that.
#[test]
fn robots_stay_halted_until_somebody_takes_over_or_releases_all_of_them() {
    let mut rig = Rig::start("live-left-behind", Setup { record: true, ..Setup::default() });
    let mut two = holding(YELLOW, 1, go_ahead(YELLOW, 1));
    two.orders.insert(id(2), go_ahead(YELLOW, 2));
    let mut other = rig.client();
    let seen = |client: &mut Client| {
        let status = status(client);
        (status.held_team, status.held, status.holder)
    };
    assert_eq!(seen(&mut other), (YELLOW, 0, Holder::Nobody));
    let hand = hold(&rig, two);
    rig.yellow.wait_moving(1);
    wait_until("it is seen", || seen(&mut other) == (YELLOW, 0b110, Holder::Other));
    drop(hand);
    rig.yellow.wait_halted();
    wait_until("the holder is gone", || seen(&mut other) == (YELLOW, 0b110, Holder::Gone));

    let mut three = holding(YELLOW, 3, go_ahead(YELLOW, 3));
    let ticks = rig.yellow.count();
    wait_until("20 more ticks", || {
        let reply = ask(&mut other, Request::Manual { manual: three });
        assert!(is_refused(&reply, "gone: yellow 1 2; take over all"), "{reply:?}");
        rig.yellow.count() > ticks + 20
    });
    assert!(rig.yellow.heard.lock().unwrap()[ticks..].iter().all(halts_all));
    // Not the AI's, which has nothing to do for them here and would halt them as well.
    for i in [1, 2] {
        rig.wait_cause(i, HaltCause::ManualTimeout);
    }

    for i in [1, 2] {
        three.orders.insert(id(i), ManualOrder::Hold);
    }
    let hand = hold(&rig, three);
    rig.yellow.wait_moving(3);
    drop(hand);
    wait_until("this one is gone too", || seen(&mut other) == (YELLOW, 0b1110, Holder::Gone));
    let reply = ask(&mut other, nobody(YELLOW));
    assert!(is_refused(&reply, "gone: yellow 1 2 3"), "{reply:?}");
    order(&mut other, Request::Release);
    assert_eq!(seen(&mut other).1, 0);
    let one = holding(YELLOW, 0, go_ahead(YELLOW, 0));
    let _hand = hold(&rig, one);
    rig.yellow.wait_moving(0);
    rig.finish();
}

/// Prevents: a GUI crashes while it holds a robot of a team that the AI does not play, and we send
/// halts to that team for ever, against another program that may play it.
#[test]
fn a_team_goes_quiet_when_the_person_who_plays_it_is_gone() {
    let mut rig = Rig::start("live-gone", Setup { teams: Teams::None, ..Setup::default() });
    for _ in 0..2 {
        let hand = hold(&rig, holding(BLUE, 1, go_ahead(BLUE, 1)));
        rig.blue.wait_moving(1);
        drop(hand);
        assert!(halts_all(&rig.blue.wait_quiet(1000)), "a halt is the last thing it hears");
        let heard = rig.blue.heard.lock().unwrap();
        let halts = heard.iter().rev().take_while(|packet| halts_all(packet)).count();
        assert!(halts >= 10, "{halts}");
    }
    rig.finish();
}

/// The driver's main thread stuck in a file, as on a network drive that is gone: the user's
/// configuration file becomes a pipe whose writer says nothing. It lasts until this is dropped.
#[cfg(unix)]
struct Stall {
    user: PathBuf,
    _writer: fs::File,
}

#[cfg(unix)]
impl Stall {
    fn begin(rig: &Rig) -> Self {
        use std::os::unix::fs::OpenOptionsExt as _;
        let user = rig.dir.0.join("user.toml");
        assert!(std::process::Command::new("mkfifo").arg(&user).status().unwrap().success());
        // Refused until the driver has opened the other end.
        let mut open = fs::OpenOptions::new();
        open.write(true).custom_flags(libc::O_NONBLOCK);
        let writer = wait_for("the driver reads its files", || open.open(&user).ok());
        Self { user, _writer: writer }
    }
}

#[cfg(unix)]
impl Drop for Stall {
    fn drop(&mut self) {
        // Before the writer closes, or the driver would get stuck in the next read.
        let _ = fs::remove_file(&self.user);
    }
}

/// Prevents: the stack hangs, a GUI goes on sending for a moment and freezes, and when the stack is
/// back it takes the orders that waited for new ones and drives a robot that nobody holds any more.
#[cfg(unix)]
#[test]
fn orders_that_waited_while_the_driver_hung_move_nothing() {
    let mut rig = Rig::start("live-backlog", Setup::default());
    let mut client = rig.client();
    let go = |client: &mut Client| {
        client.send(&Request::Manual { manual: holding(YELLOW, 0, go_ahead(YELLOW, 0)) }).unwrap();
        client.replies(|reply| assert_eq!(reply, Reply::Done)).unwrap();
    };
    let moves = |rig: &Rig| rig.yellow.newest(0).is_some_and(|velocity| !is_halt(&velocity));
    let drive = |client: &mut Client| {
        wait_until("it moves", || {
            go(client);
            sleep(15);
            moves(&rig)
        });
    };
    drive(&mut client);
    let stall = Stall::begin(&rig);
    // Fewer than it may have unanswered.
    for _ in 0..30 {
        client.send(&Request::Manual { manual: holding(YELLOW, 0, go_ahead(YELLOW, 0)) }).unwrap();
        sleep(5);
    }
    // Its connection stays open, so only their age tells that these orders are nobody's.
    rig.yellow.wait_halted();
    let halted = rig.yellow.count();
    wait_until("20 more ticks", || rig.yellow.count() > halted + 20);
    drop(stall);
    wait_until("they are handled", || {
        client.replies(|reply| assert_eq!(reply, Reply::Done)).unwrap();
        status(&mut rig.client()).time > Timestamp::ZERO && rig.log.has("housekeeping hung for")
    });
    let back = rig.yellow.count();
    wait_until("30 more ticks", || rig.yellow.count() > back + 30);
    assert!(rig.yellow.heard.lock().unwrap()[halted..].iter().all(halts_all), "it stays halted");
    // The GUI thaws.
    drive(&mut client);
    rig.finish();
}

/// Prevents: a person stops the robots while the stack hangs, their GUI gives up on the silent stack
/// and closes its connection, and the stack comes back without the stop and lets the robots drive.
#[cfg(unix)]
#[test]
fn a_stop_sent_while_the_driver_hung_holds_when_it_is_back() {
    let mut rig = Rig::start("live-lost-stop", Setup::default());
    let mut client = rig.client();
    let go = |client: &mut Client| {
        client.send(&Request::Manual { manual: holding(YELLOW, 0, go_ahead(YELLOW, 0)) }).unwrap();
        client.replies(|_| {}).unwrap();
    };
    wait_until("it moves", || {
        go(&mut client);
        sleep(15);
        rig.yellow.newest(0).is_some_and(|velocity| !is_halt(&velocity))
    });
    // Connected before the stack hangs: one that hangs shakes no hands.
    let mut person = rig.client();
    let stall = Stall::begin(&rig);
    rig.yellow.wait_halted();
    person.send(&Request::Stop).unwrap();
    drop(person);
    sleep(50);
    let halted = rig.yellow.count();
    drop(stall);
    wait_until("the stop is set", || rig.log.has("EMERGENCY STOP by the operator"));
    assert!(status(&mut rig.client()).stop.is_some());
    // Somebody else still holds the stick down.
    let back = rig.yellow.count();
    wait_until("30 more ticks", || {
        go(&mut client);
        sleep(5);
        rig.yellow.count() > back + 30
    });
    assert!(rig.yellow.heard.lock().unwrap()[halted..].iter().all(halts_all), "it never moved again");
    rig.finish();
}

#[test]
fn a_team_that_is_switched_off_halts_and_goes_quiet() {
    let mut rig = Rig::start("live-team", Setup { teams: Teams::None, ..Setup::default() });
    let mut client = rig.client();
    // Something else plays here, and we must not disturb it.
    wait_until("both sockets are open", || {
        rig.log.has("vision: listening") && rig.log.has("referee: listening")
    });
    sleep(200);
    assert_eq!((rig.yellow.count(), rig.blue.count()), (0, 0));

    let hand = hold(&rig, holding(BLUE, 1, go_ahead(BLUE, 1)));
    order(&mut client, Request::Team { team: BLUE, run: true });
    let velocity = rig.blue.wait_moving(1);
    assert!(velocity.forward > 0.5, "{velocity:?}");
    assert_eq!(status(&mut client).teams, [false, true]);

    order(&mut client, Request::Team { team: BLUE, run: false });
    assert_eq!(status(&mut client).teams, [false, false]);
    // Still held, so the order is still carried out.
    let ticks = rig.blue.count() + 1;
    wait_until("20 more ticks", || rig.blue.count() > ticks + 20);
    let heard = rig.blue.heard.lock().unwrap()[ticks..].to_vec();
    assert!(heard.iter().any(|packet| !velocity_is_halt(packet, 1)));
    assert!(heard.iter().all(|packet| [0, 2, 3].iter().all(|&i| velocity_is_halt(packet, i))));
    hand.let_go();
    assert!(halts_all(&rig.blue.wait_quiet(1000)), "a halt is the last thing it hears");

    order(&mut client, Request::Team { team: BLUE, run: true });
    let quiet = rig.blue.count();
    wait_until("it plays again", || rig.blue.count() > quiet);
    assert_eq!(rig.yellow.count(), 0);
    rig.finish();
}

/// On the bench, with neither vision nor a referee nor an AI.
#[test]
fn a_robot_on_the_bench_moves_without_anything_else() {
    let mut rig = Rig::start("live-bench", Setup { teams: Teams::None, ..Setup::default() });
    let halt = holding(BLUE, 9, ManualOrder::Bench { command: RobotCommand::HALT });
    let mut turning = halt;
    let command = RobotCommand { halt: false, velocity: Vec2::new(300.0, 0.0), ..RobotCommand::HALT };
    turning.orders.insert(id(9), ManualOrder::Bench { command });
    let hand = hold(&rig, turning);
    // The cameras do not see it, so it is addressed only because somebody holds it.
    let velocity = rig.blue.wait_moving(9);
    assert!((velocity.forward - 0.3).abs() < 1e-3, "{velocity:?}");
    // Let go in full motion.
    hand.let_go();
    let last = rig.blue.wait_quiet(1000);
    assert!(velocity_is_halt(&last, 9), "it is not forgotten: {last:?}");
    rig.finish();
}

#[test]
fn a_value_that_is_set_takes_effect_and_is_recorded() {
    let mut rig = Rig::start("live-config", Setup { record: true, ..Setup::default() });
    let mut client = rig.client();
    let before = status(&mut client);
    assert_eq!(before.config_pending, 0);
    let session = before.session.to_string();
    assert!(session.starts_with(rig.dir.0.to_str().unwrap()), "{session}");

    // With the referee's halt overruled, a person can drive on.
    rig.field.referee(Command::Halt);
    let _hand = hold(&rig, holding(YELLOW, 0, go_ahead(YELLOW, 0)));
    rig.wait_cause(0, HaltCause::Referee);
    rig.yellow.wait_halted();
    order(&mut client, set("shell.safety.manual_ignores_halt", "true"));
    rig.yellow.wait_moving(0);
    let after = status(&mut client);
    assert_eq!((after.config_version, after.config_pending), (before.config_version + 1, 1));

    for (path, value) in [
        ("shell.safety.no_such_value", "1"),
        ("shell.safety.final_halt", "\"1h\""),
        ("shell.safety.final_halt", "= ="),
    ] {
        let reply = ask(&mut client, set(path, value));
        assert!(matches!(&reply, Reply::Refused { why } if !why.is_empty()), "{path} {value}: {reply:?}");
    }
    assert_eq!(status(&mut client).config_version, after.config_version);

    // Saved for the next start.
    order(&mut client, set("shell.tick_rate", "200"));
    order(&mut client, Request::ConfigSave { path: "shell.tick_rate".into(), per_machine: false });
    assert!(fs::read_to_string(rig.dir.0.join("config.toml")).unwrap().contains("tick_rate = 200"));
    assert_eq!(status(&mut client).config_pending, 1);
    order(&mut client, Request::ConfigRevert { path: FixedStr::new() });
    rig.wait_cause(0, HaltCause::Referee);
    rig.yellow.wait_halted();
    order(&mut client, Request::ConfigReset { path: "shell.tick_rate".into(), to_default: true });
    assert_eq!(status(&mut client).config_pending, 1);
    let last = status(&mut client).config_version;

    // A file that somebody edits.
    let file = rig.dir.0.join("config.toml");
    let text = fs::read_to_string(&file).unwrap();
    fs::write(&file, format!("{text}\n[shell.safety]\npanic_limit = 5\n")).unwrap();
    wait_until("the file is read", || status(&mut client).config_version > last);
    // And one that they break. The values stay.
    let last = status(&mut client).config_version;
    let reported = || rig.log.has(" WARN shell project file, line 1");
    assert!(!reported());
    fs::write(&file, "[[[").unwrap();
    wait_until("the mistake is reported", reported);
    assert_eq!(status(&mut client).config_version, last);

    let (dir, stats) = rig.finish().session.unwrap();
    assert_eq!(dir.display().to_string(), session);
    assert_eq!(stats.records_dropped, 0);
    let reader = Reader::open(&dir).unwrap();
    assert_eq!(reader.state(), State::Closed);
    let versions = |part| -> Vec<u64> {
        reader.stream(StreamId::config(part)).iter().map(|&n| reader.get(n).unwrap().key).collect()
    };
    assert_eq!(versions(ConfigPart::Values), (1..=last).collect::<Vec<_>>(), "every version is there");
    let changes: String = reader
        .stream(StreamId::config(ConfigPart::Change))
        .iter()
        .map(|&number| match reader.get(number).unwrap().body {
            Body::Config(_, bytes) => String::from_utf8_lossy(bytes).into_owned(),
            _ => panic!(),
        })
        .collect();
    assert!(changes.contains("manual_ignores_halt") && changes.contains("panic_limit"), "{changes}");
}

#[test]
fn a_debug_site_can_be_switched() {
    let mut rig = Rig::start("live-sites", Setup { record: true, ..Setup::default() });
    let mut client = rig.client();
    let dir = PathBuf::from(status(&mut client).session.as_str());
    // As the GUI does: it learns the sites from the recording while that is written.
    let mut reader = wait_for("a session", || Reader::open(&dir).ok());
    let ticks = StreamId::tick(Module::Soccer as u8, Some(YELLOW));
    let debug = |reader: &Reader, number| match reader.get(number).unwrap().body {
        Body::Tick(tick) => tick.debug.len(),
        _ => panic!(),
    };
    let newest = |reader: &mut Reader| {
        reader.poll().unwrap();
        reader.stream(ticks).last().map(|&number| (debug(reader, number), number))
    };
    let (full, _) = wait_for("a tick", || newest(&mut reader).filter(|(len, _)| *len > 0));
    // Every site there is, also those whose description comes late.
    let mut sites = HashSet::new();
    wait_until("silence", || {
        let (len, _) = newest(&mut reader).unwrap();
        for (id, _) in reader.sites().iter().filter(|(id, _)| sites.insert(*id)) {
            order(&mut client, Request::Site { id, on: Some(false) });
        }
        len == 0
    });
    for &id in &sites {
        order(&mut client, Request::Site { id, on: None });
    }
    wait_until("it talks again", || newest(&mut reader).is_some_and(|(len, _)| len >= full / 2));
    drop(reader);
    rig.finish();
}

/// Prevents: a viewer takes a site that was switched off for one that had nothing to say.
#[test]
fn the_recording_says_which_sites_were_switched_and_when() {
    let mut rig = Rig::start("live-sites-recorded", Setup { record: true, ..Setup::default() });
    let mut client = rig.client();
    // A status is answered in a later turn than the order before it, so these times lie between.
    let mut switch = |site: u32, on| {
        order(&mut client, Request::Site { id: site, on });
        status(&mut client).time
    };
    let switched = |site, enabled| Override { site, enabled };
    let steps = [
        (switch(7, Some(false)), vec![switched(7, false)]),
        (switch(9, Some(true)), vec![switched(7, false), switched(9, true)]),
        // Changes nothing, so it is not recorded.
        (switch(9, Some(true)), vec![switched(7, false), switched(9, true)]),
        (switch(7, None), vec![switched(9, true)]),
        (switch(9, None), vec![]),
    ];
    let ticks = rig.yellow.count();
    wait_until("some ticks", || rig.yellow.count() > ticks + 3);

    let (dir, stats) = rig.finish().session.unwrap();
    assert_eq!((stats.records_dropped, stats.records_too_large), (0, 0));
    let reader = Reader::open(&dir).unwrap();
    let stream = StreamId::message(Module::Shell as u8, None, reader.type_of::<Sites>().unwrap().number);
    let read = |number| match reader.get(number).unwrap().body {
        Body::Message(message) => message.read::<Sites>().unwrap(),
        _ => panic!(),
    };
    for (time, expected) in &steps {
        let mut sites = read(reader.at(stream, *time).unwrap()).switched.to_vec();
        sites.sort_unstable_by_key(|entry| entry.site);
        assert_eq!(sites, *expected, "at {time}");
    }
    let keys: Vec<_> = reader.stream(stream).iter().map(|&number| reader.get(number).unwrap().key).collect();
    assert_eq!(keys, [0, 1, 2, 3], "one for each change");
    let first = reader.get(reader.stream(stream)[0]).unwrap().time;
    assert_eq!(reader.at(stream, first - Duration::from_nanos(1)), None, "as declared until then");
    drop(reader);
    replays(&dir);
}

#[test]
fn the_last_thing_the_robots_hear_is_a_halt() {
    for team in TeamColor::BOTH {
        let mut rig = Rig::start("live-end", Setup { teams: Teams::Both, record: true, ..Setup::default() });
        let (held, other) = if team == YELLOW { (&rig.yellow, &rig.blue) } else { (&rig.blue, &rig.yellow) };
        let _hand = hold(&rig, holding(team, 0, go_ahead(team, 0)));
        held.wait_moving(0);
        wait_until("the other team plays", || other.count() > 0);
        let before = held.count();
        let start = Instant::now();
        let (dir, _) = rig.finish().session.unwrap();
        let took = start.elapsed();
        // The final halt is 0.3 s. Loaded or not, it must end in good time.
        assert!(took >= std::time::Duration::from_millis(300), "{took:?}");
        assert!(took < std::time::Duration::from_secs(5), "{took:?}");
        for sim in [&rig.yellow, &rig.blue] {
            sim.wait_quiet(100);
            let heard = sim.heard.lock().unwrap();
            let halts = heard.iter().rev().take_while(|packet| halts_all(packet)).count();
            assert!(halts >= 10, "{halts} halts at the end");
        }
        let held = if team == YELLOW { &rig.yellow } else { &rig.blue };
        assert!(held.count() > before + 10);
        assert_eq!(Reader::open(&dir).unwrap().state(), State::Closed);
    }
}

/// Runs a session again and checks that everything is there and comes out the same.
fn replays(dir: &Path) -> replay::Report {
    replays_with(dir, Modules::StandIn)
}

fn replays_with(dir: &Path, modules: Modules) -> replay::Report {
    let options = replay::Options {
        cfg: None,
        teams: None,
        from: None,
        to: None,
        record: None,
        created: Timestamp::ZERO,
        modules,
    };
    let report = replay::run(dir, &options, Jobs::inline()).unwrap();
    assert_eq!((report.mismatches, report.missing), (0, 0), "{report}");
    assert!(report.passed(), "{report}");
    // From the snapshots in the middle too, if it ran long enough to have any.
    let (start, end) = Reader::open(dir).unwrap().time_range();
    for from in [(end - start) * 0.5, end - start] {
        let options = replay::Options { from: Some(from), ..options.clone() };
        let part = replay::run(dir, &options, Jobs::inline()).unwrap();
        assert!(part.passed(), "from {from:?}: {part}");
    }
    report
}

/// Prevents: the real modules only work in virtual time, or move a robot that they cannot see.
#[test]
fn the_real_modules_halt_without_vision_and_referee() {
    let setup = Setup { modules: Modules::Real, peers: false, record: true, ..Setup::default() };
    let mut rig = Rig::start("live-real-halt", setup);
    // The driver commands only robots that are seen or held.
    let hand = hold(&rig, holding(YELLOW, 1, go_ahead(YELLOW, 1)));
    wait_until("half a second of commands", || rig.yellow.count() > 50);
    rig.wait_cause(1, HaltCause::StaleWorld);
    drop(hand);
    let (dir, _) = rig.finish().session.unwrap();
    let heard = rig.yellow.heard.lock().unwrap();
    assert!(heard.iter().all(halts_all));
    assert!(!rig.log.has("panicked"), "{}", rig.log.text());
    assert_eq!(rig.blue.count(), 0);
    replays_with(&dir, Modules::Real);
}

/// A team that is switched off and on starts afresh in the middle of the run, and its random
/// numbers with it.
#[test]
fn a_run_of_the_real_modules_replays_without_a_difference() {
    let setup = Setup {
        teams: Teams::Both,
        record: true,
        more: "shell.workers = 1\n".into(),
        modules: Modules::Real,
        ..Setup::default()
    };
    let mut rig = Rig::start("live-real-replay", setup);
    let moves = |sim: &Simulator| {
        wait_until("a robot moves", || (0..4).any(|i| sim.newest(i).is_some_and(|v| !is_halt(&v))));
    };
    moves(&rig.yellow);
    moves(&rig.blue);
    let mut client = rig.client();
    order(&mut client, Request::Team { team: BLUE, run: false });
    rig.blue.wait_quiet(100);
    order(&mut client, Request::Team { team: BLUE, run: true });
    moves(&rig.blue);
    let (dir, _) = rig.finish().session.unwrap();
    assert!(!rig.log.has("panicked"), "{}", rig.log.text());
    replays_with(&dir, Modules::Real);
}

/// Prevents: the robots stop for a new AI, a library that is of no use ends the run, or nobody can tell
/// from the recording when the AI changed.
#[cfg(feature = "hot-reload")]
#[test]
fn a_new_ai_takes_over_while_the_robots_move() {
    let build = Dir::new("live-hot-library");
    let library = build.0.join("ai.dll");
    let setup = Setup {
        record: true,
        more: "shell.workers = 1\n".into(),
        modules: Modules::Real,
        library: Some(library.clone()),
        ..Setup::default()
    };
    let mut rig = Rig::start("live-hot", setup);
    let sim = &rig.yellow;
    wait_until("a robot moves", || (0..4).any(|i| sim.newest(i).is_some_and(|v| !is_halt(&v))));

    fs::copy(example::example("hot_interface"), &library).unwrap();
    wait_until("it is refused", || rig.log.has("needs a restart"));

    fs::copy(example::example("hot_other"), &library).unwrap();
    // All of them, at the speed that no other AI has them drive.
    let new = |v: MoveLocalVelocity| (v.forward.hypot(v.left) - 0.1).abs() < 1e-4;
    wait_until("the new one plays", || (0..4).all(|i| sim.newest(i).is_some_and(new)));
    // At the start they wait for the cameras.
    let heard = sim.heard.lock().unwrap().clone();
    let halts =
        heard.iter().skip_while(|packet| halts_all(packet)).filter(|packet| halts_all(packet)).count();
    assert_eq!(halts, 0, "of {} packets", heard.len());
    let (dir, _) = rig.finish().session.unwrap();
    let text = rig.log.text();
    assert!(!text.contains("panicked"), "{text}");
    let logs = common::logs(&dir);
    let changes = logs.iter().filter(|line| line.contains("new code from this tick on")).count();
    assert_eq!(changes, 1);
    assert!(logs.iter().any(|line| line == "along x"), "its own log lines are recorded too");
}

/// What proves that the live driver feeds the pipeline in the way that replay assumes.
#[test]
fn a_run_replays_without_a_difference() {
    let setup = Setup {
        teams: Teams::Both,
        record: true,
        more: "shell.workers = 1\n".into(),
        groups: None,
        ..Setup::default()
    };
    let mut rig = Rig::start("live-replay", setup);
    let mut client = rig.client();
    let hand = hold(&rig, holding(YELLOW, 0, go_ahead(YELLOW, 0)));
    rig.yellow.wait_moving(0);
    order(&mut client, Request::Stop);
    rig.yellow.wait_halted();
    rearm(&mut client);
    rig.yellow.wait_moving(0);
    order(&mut client, set("shell.safety.world_timeout", "'120ms'"));
    rig.field.see(false);
    rig.wait_cause(0, HaltCause::StaleWorld);
    rig.field.see(true);
    hand.let_go();
    // The stand-in for the AI panics on this one.
    let nowhere = ManualOrder::GoTo { target: Vec2::INFINITY, facing: Facing::Angle { angle: Angle::ZERO } };
    order(&mut client, Request::Manual { manual: holding(BLUE, 0, nowhere) });
    wait_until("the panic is reported", || rig.log.has("a tick of blue panicked"));
    wait_until("too many of them", || status(&mut client).stop.is_some());
    order(&mut client, Request::Manual { manual: Manual::default() });
    // One more panic after it is lifted would set it again.
    let ticks = rig.blue.count();
    wait_until("the order is gone", || rig.blue.count() > ticks + 3);
    rearm(&mut client);
    order(&mut client, Request::Team { team: BLUE, run: false });
    // The ticks go on where they were.
    rig.blue.wait_quiet(500);
    // By hand first, and then with the AI, which starts afresh while the order goes on.
    let _hand = hold(&rig, holding(BLUE, 3, go_ahead(BLUE, 3)));
    rig.blue.wait_moving(3);
    order(&mut client, Request::Team { team: BLUE, run: true });
    let ticks = rig.blue.count();
    wait_until("it plays", || rig.blue.count() > ticks + 20);
    rig.blue.wait_moving(3);

    let (dir, stats) = rig.finish().session.unwrap();
    assert_eq!((stats.records_dropped, stats.records_too_large), (0, 0));
    let report = replays(&dir);
    assert!(report.panics >= 3 && report.team_ticks.iter().all(|&ticks| ticks > 50), "{report}");

    // The robots' reports came back into the ticks.
    let reader = Reader::open(&dir).unwrap();
    let ty = reader.type_of::<Feedback>().unwrap().number;
    let feedbacks = reader.stream(StreamId::message(Module::Shell as u8, Some(YELLOW), ty));
    let had_ball = feedbacks.iter().any(|&number| match reader.get(number).unwrap().body {
        Body::Message(message) => {
            message.read::<Feedback>().unwrap().robots.get(id(0)).is_some_and(|robot| robot.ball_contact)
        }
        _ => false,
    });
    assert!(had_ball);
}

/// The configuration for a stack whose yellow robots take commands on `command_port`.
fn real_robots(discovery: u16, command_port: u16) -> String {
    format!(
        "shell.network.link = 'Robots'\n\
         shell.safety.manual_timeout = '2s'\n\
         [shell.network.robots]\n\
         team = 'Yellow'\n\
         discovery_port = {discovery}\n\
         command_port = {command_port}\n"
    )
}

/// Whether the robot drives towards the target of [`go_ahead`].
fn moves(robot: &FakeRobot) -> bool {
    robot.driven().is_some_and(|command| command.vx > 0.5)
}

/// Checks what holds for all that a robot ever accepts: within a session it is always newer, and
/// another session comes only after a silence.
fn check_order(accepted: &[Accepted]) {
    for pair in accepted.windows(2) {
        let [before, after] = pair else { unreachable!() };
        if before.command.session == after.command.session {
            assert!(link::newer(after.command.seq, before.command.seq), "{before:?}, then {after:?}");
        } else {
            assert!(after.at - before.at > link::LINK_TIMEOUT_MS, "{before:?}, then {after:?}");
        }
    }
}

/// Checks that the run left the robot halted and told it to discharge.
fn check_end(robot: &FakeRobot) {
    // The last datagrams may still be on their way.
    wait_until("the final halt", || robot.newest().is_some_and(|command| command.halt && command.discharge));
    assert_eq!((robot.driven(), robot.capacitors()), (None, Capacitors::Discharge));
    let accepted = robot.accepted();
    let halts = accepted.iter().rev().take_while(|accepted| accepted.command.halt).count();
    assert!(halts >= 5, "{halts} halts at the end");
    check_order(&accepted);
}

/// The voltages that robot 1 of `team` reported, as far as the ticks of the team knew.
fn batteries(reader: &Reader, team: TeamColor) -> Vec<f32> {
    let Some(ty) = reader.type_of::<Feedback>() else { return vec![] };
    let feedbacks = reader.stream(StreamId::message(Module::Shell as u8, Some(team), ty.number));
    let battery = |&number| match reader.get(number).unwrap().body {
        Body::Message(message) => message.read::<Feedback>().unwrap().robots.get(id(1))?.battery,
        _ => None,
    };
    feedbacks.iter().filter_map(battery).collect()
}

/// A robot that announces itself, plays, falls silent, comes back, and hears the final halt.
#[test]
fn a_real_robot() {
    let robot = FakeRobot::start(1);
    let discovery = free_port();
    let more = real_robots(discovery, robot.port);
    let mut rig =
        Rig::start("live-robot", Setup { teams: Teams::Both, record: true, more, ..Setup::default() });
    let mut client = rig.client();
    // Blue plays too and halts its robot 1, since nobody holds that. Any of it at our robot would
    // show below.
    let hand = hold(&rig, holding(YELLOW, 1, go_ahead(YELLOW, 1)));
    robot.announce(Some(discovery));
    wait_until("it moves", || moves(&robot));
    let from = robot.count();
    wait_until("it goes on", || robot.count() > from + 80);
    let commands = robot.accepted().split_off(from);
    let halted = commands.iter().filter(|accepted| accepted.command.halt).count();
    assert!(halted < commands.len() / 3, "{halted} halts of {}", commands.len());
    assert!(rig.log.has("robot 1 is at 127.0.0.1") && rig.log.has("robot 1 answers"));

    order(&mut client, Request::Stop);
    wait_until("it halts", || robot.newest().is_some_and(|command| command.halt && command.discharge));
    rearm(&mut client);
    wait_until("it moves again", || moves(&robot));

    // Without beacons alone it would stay: it still answers.
    robot.announce(None);
    robot.switch_off();
    wait_until("the stack lets go of it", || rig.log.has("robot 1 is gone"));
    robot.restart();
    let let_go = robot.count();
    let ticks = status(&mut client).time;
    wait_until("a while passes", || status(&mut client).time - ticks > Duration::from_millis(300));
    assert_eq!(robot.count(), let_go, "it is left alone");
    robot.announce(Some(discovery));
    wait_until("it moves after it came back", || moves(&robot));

    let (dir, _) = rig.finish().session.unwrap();
    drop(hand);
    check_end(&robot);
    let accepted = robot.accepted();
    let first = accepted[0].command.session;
    assert!(accepted.iter().all(|accepted| accepted.command.session == first), "one run, one session");
    assert_eq!((rig.yellow.count(), rig.blue.count()), (0, 0), "nothing for a simulator");

    // What it reports reaches the ticks of its team, and of no other.
    let reader = Reader::open(&dir).unwrap();
    let ours = batteries(&reader, YELLOW);
    assert!(ours.len() > 50 && ours.iter().all(|&volts| volts == BATTERY), "{ours:?}");
    assert_eq!(batteries(&reader, BLUE), []);
    replays(&dir);
}

/// Loss, copies and overtaking cost time and nothing else.
#[test]
fn a_robot_behind_a_bad_network() {
    let robot = FakeRobot::start(1);
    let network = BadNetwork::start(robot.port, 0xbad);
    let discovery = free_port();
    let more = real_robots(discovery, network.port);
    let mut rig = Rig::start("live-bad-network", Setup { more, ..Setup::default() });
    let _hand = hold(&rig, holding(YELLOW, 1, go_ahead(YELLOW, 1)));
    robot.announce(Some(discovery));
    wait_until("it moves", || moves(&robot));
    wait_until("it goes on", || robot.count() > 300 && moves(&robot));
    wait_until("it is heard", || rig.log.has("robot 1 answers"));
    rig.finish();
    check_end(&robot);
    let damage = network.damage();
    assert!(damage.lost > 100 && damage.copied > 30 && damage.overtaken > 100, "{damage:?}");
    assert!(robot.refused() > 50, "{}", robot.refused());
}

/// A kick that a person keeps ordering, with the ball at the kicker all the time.
fn check_kicks(name: &str, bad_network: Option<u64>) {
    /// The stack arms a kick again this long after it knows of the one before.
    const REARM: u64 = 100;

    let robot = FakeRobot::start(1);
    let network = bad_network.map(|seed| BadNetwork::start(robot.port, seed));
    let discovery = free_port();
    // A tick that halts for a moment, because this machine is busy, would make the next kick another
    // one.
    let more = format!(
        "shell.safety.manual_ignores_halt = true\n\
         shell.safety.commands_timeout = '1s'\n{}",
        real_robots(discovery, network.as_ref().map_or(robot.port, |network| network.port))
    );
    let mut rig = Rig::start(name, Setup { teams: Teams::None, more, ..Setup::default() });
    let command = RobotCommand { halt: false, kick: Kick::Flat { speed: 3000.0 }, ..RobotCommand::HALT };
    let _hand = hold(&rig, holding(YELLOW, 1, ManualOrder::Bench { command }));
    robot.announce(Some(discovery));
    // The ids as they came, each once for as long as it stayed.
    let armed = || {
        let mut ids: Vec<u8> = robot.accepted().iter().map(|accepted| accepted.command.kick_id).collect();
        ids.dedup();
        ids.retain(|&id| id != 0);
        ids
    };
    let ordered = || robot.accepted().iter().filter(|accepted| accepted.command.kick_id != 0).count();
    wait_until("a kick is ordered for a while", || ordered() > 60);
    assert_eq!((armed().len(), robot.fired().len()), (1, 0), "one kick, which waits for the ball");

    robot.ball(true);
    let from = ordered();
    wait_until("a kick is ordered for longer", || ordered() > from + 150 && robot.fired().len() >= 4);
    rig.finish();
    check_end(&robot);
    let (fired, armed) = (robot.fired(), armed());
    let ids: Vec<u8> = fired.iter().map(|fired| fired.id).collect();
    assert_eq!(ids, armed, "every id once");
    assert_eq!(ids.iter().collect::<HashSet<_>>().len(), ids.len(), "and none again: {ids:?}");
    assert!(fired.iter().all(|fired| !fired.kick.chip && fired.kick.speed == 3.0), "{fired:?}");
    // Both ends round to milliseconds.
    let soon = fired.windows(2).find(|pair| pair[1].at - pair[0].at < REARM - 2);
    assert_eq!(soon, None, "armed again before the robot had reported the last one");
}

#[test]
fn a_kick_is_fired_once_for_each_time_it_is_armed() {
    check_kicks("live-kick", None);
}

#[test]
fn a_kick_is_fired_once_also_over_a_bad_network() {
    check_kicks("live-kick-bad-network", Some(0xba11));
}

/// It counts its statuses from 1 again, and knows nothing of the stack.
#[test]
fn a_robot_that_restarts_plays_on_at_once() {
    const NEW_BATTERY: f32 = 22.0;

    let robot = FakeRobot::start(1);
    let discovery = free_port();
    let more = real_robots(discovery, robot.port);
    let mut rig = Rig::start("live-restart", Setup { record: true, more, ..Setup::default() });
    let mut client = rig.client();
    let _hand = hold(&rig, holding(YELLOW, 1, go_ahead(YELLOW, 1)));
    robot.announce(Some(discovery));
    wait_until("it has played for a while", || moves(&robot) && robot.statuses() > 300);
    let dir = PathBuf::from(status(&mut client).session.as_str());
    let mut reader = wait_for("a session", || Reader::open(&dir).ok());

    let last = robot.newest().unwrap();
    let before = robot.restart();
    // After the restart, so that only a status from after it can have this.
    robot.battery(NEW_BATTERY);
    wait_until("it is commanded again", || {
        moves(&robot) && robot.newest().is_some_and(|command| link::newer(command.seq, last.seq))
    });
    wait_until("it is heard again", || {
        reader.poll().unwrap();
        batteries(&reader, YELLOW).last() == Some(&NEW_BATTERY)
    });
    // A stack that waits for a higher number than the last one hears it only then.
    let since = robot.statuses();
    assert!(since < before, "it had to send {since} statuses, and {before} before");
    drop(reader);
    rig.finish();
    check_end(&robot);
}

/// The robot obeys one run of the stack at a time, and the next one as soon as that is over.
#[test]
fn a_stack_that_restarts_takes_its_robots_over() {
    let robot = FakeRobot::start(1);
    let discovery = free_port();
    robot.announce(Some(discovery));
    let start =
        |name| Rig::start(name, Setup { more: real_robots(discovery, robot.port), ..Setup::default() });

    let mut rig = start("live-first-run");
    let hand = hold(&rig, holding(YELLOW, 1, go_ahead(YELLOW, 1)));
    wait_until("it plays for a while", || moves(&robot) && robot.count() > 200);
    let first = robot.newest().unwrap();
    // Another program on the network, whatever its numbers are.
    let other = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let mut foreign = link::Command { robot: 1, session: !first.session, seq: 1 << 30, ..first };
    wait_until("the other one is refused", || {
        foreign.seq += 1;
        let mut datagram = [0; link::Command::LEN];
        let len = foreign.encode(&mut datagram);
        other.send_to(&datagram[..len], (Ipv4Addr::LOCALHOST, robot.port)).unwrap();
        robot.refused() > 5
    });
    let count = robot.count();
    wait_until("it goes on", || moves(&robot) && robot.count() > count + 20);
    rig.finish();
    drop(hand);
    check_end(&robot);
    let last = robot.newest().unwrap();
    assert_eq!(last.session, first.session);

    let count = robot.count();
    let mut rig = start("live-second-run");
    let _hand = hold(&rig, holding(YELLOW, 1, go_ahead(YELLOW, 1)));
    wait_until("it moves for the second run", || moves(&robot));
    let taken = robot.accepted()[count].command;
    assert_ne!(taken.session, last.session);
    assert!(taken.seq < last.seq, "{} after {}: it counts from the start", taken.seq, last.seq);
    wait_until("it is heard", || rig.log.has("robot 1 answers"));
    rig.finish();
    check_end(&robot);
    assert_eq!(robot.newest().unwrap().session, taken.session);
}

/// The same over multicast, as on a real field.
#[test]
fn vision_and_referee_over_multicast() {
    let groups = [Ipv4Addr::new(239, 83, 2, 1), Ipv4Addr::new(239, 83, 2, 2)];
    let probe = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).unwrap();
    probe.set_read_timeout(Some(std::time::Duration::from_secs(1))).unwrap();
    let group = Ipv4Addr::new(239, 83, 2, 250);
    let works = probe.join_multicast_v4(&group, &Ipv4Addr::LOCALHOST).is_ok() && {
        let sender = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        io::udp::set_multicast_interface(&sender, Ipv4Addr::LOCALHOST).unwrap();
        sender.send_to(b"probe", (group, probe.local_addr().unwrap().port())).is_ok()
            && probe.recv_from(&mut [0; 8]).is_ok()
    };
    assert!(works || !cfg!(target_os = "linux"), "Linux lost a multicast datagram on loopback");
    if !works {
        eprintln!("skipped: this machine does not deliver multicast on loopback");
        return;
    }
    let mut rig = Rig::start("live-multicast", Setup { groups: Some(groups), ..Setup::default() });
    let _hand = hold(&rig, holding(YELLOW, 1, go_ahead(YELLOW, 1)));
    rig.yellow.wait_moving(1);
    rig.finish();
}

#[test]
fn what_cannot_start_says_so() {
    let dir = Dir::new("live-errors");
    let (log, printer) = logging::start_to(Clock::start(), Level::Info, std::io::sink()).unwrap();
    let taken = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let mut args = Args {
        config: dir.0.join("config.toml"),
        user: dir.0.join("user.toml"),
        teams: None,
        record: Record::Off,
        control_port: Some(taken.local_addr().unwrap().port()),
        modules: Modules::StandIn,
        library: None,
    };
    let run = |args: &Args| live::run(args, Clock::start(), Arc::default(), &log);
    assert!(matches!(run(&args), Err(live::Error::Config)), "there is no file");
    fs::write(&args.config, "[shell").unwrap();
    assert!(matches!(run(&args), Err(live::Error::Config)), "the file is broken");
    fs::write(&args.config, "").unwrap();
    assert!(matches!(run(&args), Err(live::Error::Socket(..))), "another one is running");

    // One that is told to stop before it begins still starts and ends in order.
    args.control_port = Some(free_port());
    fs::write(&args.config, "shell.network.link = 'None'").unwrap();
    let stopped = Arc::new(AtomicBool::new(true));
    let outcome = live::run(&args, Clock::start(), stopped, &log).unwrap();
    assert_eq!(outcome.failure, None);
    printer.finish();
}

/// The configuration file the project is run with, in full and with what each value is for.
///
/// Its values are the defaults until the team tunes them: a value that is meant to differ is changed
/// in both places. `BLESS=1 cargo test -p tyr --test live` writes it again. The plays at the end are
/// the team's own, with no default to compare them to.
#[test]
fn the_projects_configuration_is_the_default() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/config.toml");
    let mut text = fs::read_to_string(&path).unwrap().replace("\r\n", "\n");
    let values = documented();
    // The description of the list stays above the first play.
    let values = values.strip_suffix("list = []\n").expect("the plays are the last value");
    if std::env::var_os("BLESS").is_some() {
        let plays = text.find("[[soccer.plays.list]]").map_or("list = []\n", |at| &text[at..]);
        text = format!("{values}{plays}");
        fs::write(&path, &text).unwrap();
    }
    let (mut cfg, problems) = config::from_text::<Cfg>(&text);
    cfg.soccer.plays.list.clear();
    assert_eq!((cfg, problems), (Cfg::default(), vec![]));
    assert!(text.starts_with(values), "the values are right, but the text is old");
}

/// A play that the AI never chooses is of no use to anybody, so the ones that are switched off are
/// kept right too.
#[test]
fn the_projects_plays_can_be_played() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/config.toml");
    let (cfg, _) = config::from_text::<Cfg>(&fs::read_to_string(path).unwrap());
    let plays = &cfg.soccer.plays.list;
    for (i, play) in plays.iter().enumerate() {
        let faults = playbook::faults(play, &base::field::FieldGeometry::DIVISION_A);
        assert!(faults.is_empty(), "{}: {}", play.name, faults[0]);
        assert!(plays.iter().skip(i + 1).all(|other| other.name != play.name), "two plays are {}", play.name);
    }
}

/// Every default with its description above it.
fn documented() -> String {
    let schema = config::schema::<Cfg>();
    let mut text = "# The configuration of the project. A value that belongs to one machine goes into\n\
                    # user.toml instead, which wins over this file.\n"
        .to_string();
    let mut table = String::new();
    for line in config::to_text(&Cfg::default()).lines() {
        if let Some(name) = line.strip_prefix('[').and_then(|line| line.strip_suffix(']')) {
            table = format!("{name}.");
        } else if let Some((key, _)) = line.split_once(" = ") {
            let path = format!("{table}{key}");
            let entry = schema.iter().find(|entry| entry.path == path).unwrap();
            let mut about = entry.doc.replace('\n', " ");
            if !entry.unit.is_empty() {
                about.push_str(&format!(". In {}", entry.unit));
            }
            if entry.kind == config::Kind::Angle {
                about.push_str(". In degrees");
            }
            if let Some((min, max)) = &entry.range {
                about.push_str(&format!(". From {min} to {max}"));
            }
            text.push('\n');
            let mut width = 0;
            for word in about.split_whitespace() {
                if width + 1 + word.len() > 98 {
                    text.push('\n');
                    width = 0;
                }
                if width == 0 {
                    text.push('#');
                    width = 1;
                }
                text.push(' ');
                text.push_str(word);
                width += 1 + word.len();
            }
            text.push('\n');
        }
        text.push_str(line);
        text.push('\n');
    }
    text
}

/// How punctual the driver is on this machine: both teams and a recording for some seconds.
/// `cargo test --release -p tyr --test live timing -- --ignored --nocapture`
#[test]
#[ignore = "a measurement"]
fn timing() {
    let mut rig = Rig::start("live-timing", Setup { teams: Teams::Both, record: true, ..Setup::default() });
    let _hand = hold(&rig, holding(YELLOW, 0, go_ahead(YELLOW, 0)));
    wait_until("20 s of play", || rig.yellow.count() >= 2000);
    let (dir, stats) = rig.finish().session.unwrap();
    let reader = Reader::open(&dir).unwrap();
    let print = |what: &str, mut times: Vec<Duration>| {
        times.sort();
        let at = |share: f64| times[((times.len() - 1) as f64 * share) as usize].as_nanos() as f64 / 1e3;
        let [low, median, high, most] = [0.0, 0.5, 0.99, 1.0].map(at);
        eprintln!("{what:34} min {low:8.1}  median {median:8.1}  99% {high:8.1}  max {most:8.1} us");
    };
    for (name, module, team) in [
        ("perception", Module::Vision, None),
        ("yellow", Module::Soccer, Some(YELLOW)),
        ("blue", Module::Soccer, Some(BLUE)),
    ] {
        let ticks: Vec<_> = reader
            .stream(StreamId::tick(module as u8, team))
            .iter()
            .map(|&number| match reader.get(number).unwrap().body {
                Body::Tick(tick) => tick.record,
                _ => panic!(),
            })
            .collect();
        eprintln!("{name}: {} ticks", ticks.len());
        print("  duration", ticks.iter().map(|tick| tick.end - tick.start).collect());
        if team.is_some() {
            let period = Duration::from_millis(10);
            let late = ticks.windows(2).map(|pair| (pair[1].start - pair[0].start - period).abs());
            print("  period, off by", late.collect());
            let sent = |tick: &record::store::TickRecord| tick.commands_sent;
            print(
                "  start to commands sent",
                ticks.iter().filter_map(|t| Some(sent(t)? - t.start)).collect(),
            );
            let from_packet = |tick: &record::store::TickRecord| Some(sent(tick)? - tick.packet_arrival?);
            print("  newest packet to commands sent", ticks.iter().filter_map(from_packet).collect());
        }
    }
    eprintln!("{stats:?}");
}
