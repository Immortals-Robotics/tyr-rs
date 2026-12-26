//! End-to-end UDP tests against a running [`Runner`].
//!
//! The runner is started in `sync` mode, which never advances the world on its
//! own, and every request uses `sim_step = 0`, so no physics runs.

#![allow(clippy::unwrap_used)]

use std::net::UdpSocket;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use prost::Message as _;
use proto::{grsim, sim as wire};
use sim::field::Division;
use sim::params::{Realism, SimConfig};
use sim_net::endpoints::EndpointPorts;
use sim_net::{Log, Mode, RunOptions, Runner};

mod common;

struct Harness {
    ports: EndpointPorts,
    client: UdpSocket,
    runner: JoinHandle<()>,
}

impl Harness {
    fn start() -> Self {
        let [control, blue, yellow, legacy, vision_port] = common::free_ports();
        let ports = EndpointPorts { control, blue, yellow, legacy: Some(legacy), localhost: true };
        let options = RunOptions {
            mode: Mode::Sync,
            speed: 1.0,
            division: Division::A,
            ports,
            vision_addr: format!("127.0.0.1:{vision_port}").parse().unwrap(),
            truth: false,
            loopback: false,
            max_duration: Some(Duration::from_secs(20)),
            log: Log::none(),
        };
        let config =
            SimConfig { realism: Realism::none(), initial_robots_per_team: 6, ..SimConfig::default() };
        // A panic here puts the runner's error into the output of the test.
        let runner = thread::spawn(move || Runner::run(config, options).expect("the runner failed"));

        let client = UdpSocket::bind("127.0.0.1:0").expect("client bind");
        client.set_read_timeout(Some(Duration::from_millis(250))).expect("timeout");
        Self { ports, client, runner }
    }

    /// Send `bytes` to `port` until a reply arrives, and return its length.
    ///
    /// The runner binds its sockets on another thread. Until it has, a send
    /// can fail, and on Windows the receive after a send to a closed port
    /// fails at once instead of timing out, so every failed attempt waits
    /// before the next one.
    fn exchange(&self, port: u16, bytes: &[u8], buf: &mut [u8]) -> usize {
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            if self.client.send_to(bytes, ("127.0.0.1", port)).is_ok()
                && let Ok((n, _)) = self.client.recv_from(buf)
            {
                return n;
            }
            assert!(!self.runner.is_finished(), "the runner stopped before it answered on port {port}");
            thread::sleep(Duration::from_millis(25));
        }
        panic!("no reply from port {port}");
    }

    /// Send `msg` to `port` and decode the first reply, retrying until the
    /// runner's sockets are up.
    fn request<Req, Res>(&self, port: u16, msg: &Req) -> Res
    where
        Req: prost::Message,
        Res: prost::Message + Default,
    {
        let mut buf = vec![0u8; 65_536];
        let n = self.exchange(port, &msg.encode_to_vec(), &mut buf);
        Res::decode(&buf[..n]).expect("decode reply")
    }
}

#[test]
fn simulator_command_gets_a_simulator_response() {
    let h = Harness::start();
    let command = wire::SimulatorCommand {
        control: Some(wire::SimulatorControl {
            teleport_ball: Some(wire::TeleportBall { x: Some(1.0), ..Default::default() }),
            teleport_robot: Vec::new(),
            simulation_speed: None,
        }),
        config: None,
    };
    let response: wire::SimulatorResponse = h.request(h.ports.control, &command);
    assert_eq!(response.errors.len(), 1, "x without y is PARTIAL_COORD");
    assert_eq!(response.errors[0].code.as_deref(), Some("PARTIAL_COORD"));
}

/// What the GUI does with a simulator.
#[test]
fn the_orders_of_a_person_are_carried_out_or_refused_with_a_reason() {
    use base::{Angle, RobotId, TeamColor, Vec2};
    use io::sim_control::{Answer, Ball, Order, tell};

    let h = Harness::start();
    let addr = format!("127.0.0.1:{}", h.ports.control).parse().unwrap();
    // Until its sockets are up, and also when the machine is busy, an order can go without an answer.
    // Every one of these does the same when it is given twice.
    let tell = |order: &Order| {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            match tell(addr, order, base::Duration::from_millis(500)).unwrap() {
                Answer::Nothing => {}
                answer => return answer,
            }
            assert!(Instant::now() < deadline && !h.runner.is_finished(), "the runner does not answer");
            thread::sleep(Duration::from_millis(25));
        }
    };
    let (team, id) = (TeamColor::Yellow, RobotId::from_index(9));
    let ball = Ball { position: Vec2::new(500.0, 0.0), height: 100.0, velocity: Vec2::new(1000.0, 0.0) };
    for order in [
        Order::Ping,
        Order::Ball(ball),
        Order::Robot { team, id, position: Vec2::new(-2000.0, 500.0), facing: Some(Angle::from_deg(45.0)) },
        Order::RemoveRobot { team, id },
        Order::Speed(0.0),
        Order::Speed(0.5),
        Order::VisionPort(10006),
    ] {
        assert_eq!(tell(&order), Answer::Done, "{order:?}");
    }
    assert!(matches!(tell(&Order::Speed(-1.0)), Answer::Refused(why) if why.contains("simulation_speed")));
}

#[test]
fn unreadable_control_datagram_gets_unreadable() {
    let h = Harness::start();
    let mut buf = vec![0u8; 4096];
    // 0xFF is not a valid protobuf tag byte start for these messages.
    let garbage = vec![0xFFu8, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF];
    let n = h.exchange(h.ports.control, &garbage, &mut buf);
    let response = wire::SimulatorResponse::decode(&buf[..n]).expect("decode");
    assert_eq!(response.errors[0].code.as_deref(), Some("UNREADABLE"));
}

#[test]
fn robot_control_gets_feedback_on_the_team_port() {
    let h = Harness::start();
    let control =
        wire::RobotControl {
            robot_commands: vec![wire::RobotCommand {
                id: 2,
                move_command: Some(wire::RobotMoveCommand {
                    command: Some(wire::robot_move_command::Command::LocalVelocity(
                        wire::MoveLocalVelocity { forward: 1.0, left: 0.0, angular: 0.0 },
                    )),
                }),
                kick_speed: Some(4.0),
                kick_angle: Some(45.0),
                dribbler_speed: Some(1000.0),
            }],
        };
    let response: wire::RobotControlResponse = h.request(h.ports.blue, &control);
    assert!(response.errors.is_empty(), "{:?}", response.errors);
    assert_eq!(response.feedback.len(), 1);
    assert_eq!(response.feedback[0].id, 2);
    assert_eq!(response.feedback[0].dribbler_ball_contact, Some(false));
}

#[test]
fn sync_request_on_a_team_port_gets_a_sync_response() {
    let h = Harness::start();
    let request = wire::SimulationSyncRequest {
        sim_step: Some(0.0),
        simulator_command: None,
        robot_control: Some(wire::RobotControl {
            robot_commands: vec![wire::RobotCommand { id: 1, kick_speed: Some(3.0), ..Default::default() }],
        }),
    };
    let response: wire::SimulationSyncResponse = h.request(h.ports.yellow, &request);
    let rcr = response.robot_control_response.expect("robot control response");
    assert!(rcr.errors.is_empty(), "{:?}", rcr.errors);
    assert_eq!(rcr.feedback.len(), 1);
    assert_eq!(rcr.feedback[0].id, 1);
}

#[test]
fn legacy_grsim_packet_is_accepted_without_a_reply() {
    let h = Harness::start();
    let packet = grsim::GrSimPacket {
        commands: Some(grsim::GrSimCommands {
            timestamp: 0.0,
            isteamyellow: false,
            robot_commands: vec![grsim::GrSimRobotCommand {
                id: 0,
                kickspeedx: 5.0,
                kickspeedz: 0.0,
                veltangent: 1.0,
                velnormal: 0.0,
                velangular: 0.0,
                spinner: true,
                wheelsspeed: false,
                wheel1: None,
                wheel2: None,
                wheel3: None,
                wheel4: None,
            }],
        }),
        replacement: Some(grsim::GrSimReplacement {
            ball: Some(grsim::GrSimBallReplacement {
                x: Some(0.5),
                y: Some(0.5),
                vx: Some(0.0),
                vy: Some(0.0),
            }),
            robots: Vec::new(),
        }),
    };
    let bytes = packet.encode_to_vec();
    let legacy_port = h.ports.legacy.unwrap();
    // The legacy port answers only with Robots_Status, and only once vision
    // frames start flowing, so all we assert here is that the datagram is
    // accepted and the runner keeps serving other ports afterwards. A reply
    // on the control port first shows that the legacy port is bound too: the
    // runner binds all of them before it serves any.
    let ping = wire::SimulatorCommand { control: Some(wire::SimulatorControl::default()), config: None };
    let _: wire::SimulatorResponse = h.request(h.ports.control, &ping);
    h.client.send_to(&bytes, ("127.0.0.1", legacy_port)).expect("send to the legacy port");

    // A request whose reply cannot be mistaken for a late one to a ping: half a position is
    // an error.
    let ball = wire::TeleportBall { x: Some(1.0), ..Default::default() };
    let probe = wire::SimulatorCommand {
        control: Some(wire::SimulatorControl { teleport_ball: Some(ball), ..Default::default() }),
        config: None,
    };
    let answered = (0..50).any(|_| {
        let response: wire::SimulatorResponse = h.request(h.ports.control, &probe);
        response.errors.iter().any(|error| error.code.as_deref() == Some("PARTIAL_COORD"))
    });
    assert!(answered, "the control port stopped answering after the legacy packet");
}
