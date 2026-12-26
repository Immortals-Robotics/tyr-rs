//! The control port of a simulator, over which a person moves the ball and the robots by hand and
//! changes how fast time passes. The robots' commands go over other ports, see
//! [`crate::convert::command`].
//!
//! It is the league's simulation protocol: a datagram with a command, and one with the errors it
//! caused as the reply. Nothing in a reply says which command it is for, so a [`Client`] has one
//! command under way at a time, and throws away a reply that came after it had given up on it.

use std::net::{Ipv4Addr, SocketAddrV4, UdpSocket};

use base::{Angle, Duration, RobotId, TeamColor, Vec2};
use proto::Message as _;
use proto::{common, sim};

use crate::net::{Error, os};
use crate::udp;

/// The port of the league's protocol, on which every simulator listens unless it is told otherwise.
pub const PORT: u16 = 10300;

const MM_PER_M: f32 = 1000.0;

/// What a simulator is told to do. The points are in the world frame, whose +x is where vision has
/// it: nothing is mirrored for a team here.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Order {
    /// Nothing: any simulator answers it, so it shows whether there is one.
    Ping,
    Ball(Ball),
    /// Puts a robot there, standing still. It is made if it does not exist. Without `facing` it
    /// keeps its heading.
    Robot {
        team: TeamColor,
        id: RobotId,
        position: Vec2,
        facing: Option<Angle>,
    },
    RemoveRobot {
        team: TeamColor,
        id: RobotId,
    },
    /// How many seconds of the simulation pass in one of the clock on the wall. 0 is a pause.
    Speed(f32),
    /// Vision goes to this port from now on. The multicast group stays.
    VisionPort(u16),
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Ball {
    pub position: Vec2,
    /// Over the ground, mm.
    pub height: f32,
    pub velocity: Vec2,
}

fn message(order: &Order) -> sim::SimulatorCommand {
    let robot = |team: TeamColor, id: RobotId| {
        let team = match team {
            TeamColor::Blue => common::Team::Blue,
            TeamColor::Yellow => common::Team::Yellow,
        };
        common::RobotId { id: Some(id.index() as u32), team: Some(team.into()) }
    };
    let control = match *order {
        Order::VisionPort(port) => {
            let config = sim::SimulatorConfig { vision_port: Some(port.into()), ..Default::default() };
            return sim::SimulatorCommand { control: None, config: Some(config) };
        }
        // Not a command without anything in it: that would be a datagram without a byte.
        Order::Ping => sim::SimulatorControl::default(),
        Order::Speed(speed) => sim::SimulatorControl { simulation_speed: Some(speed), ..Default::default() },
        Order::Ball(ball) => {
            let position = ball.position / MM_PER_M;
            let velocity = ball.velocity / MM_PER_M;
            let ball = sim::TeleportBall {
                x: Some(position.x),
                y: Some(position.y),
                z: Some(ball.height / MM_PER_M),
                vx: Some(velocity.x),
                vy: Some(velocity.y),
                vz: Some(0.0),
                // As a ball that was rolled there, and not one that slides like after a kick.
                roll: Some(ball.height <= 0.0),
                ..Default::default()
            };
            sim::SimulatorControl { teleport_ball: Some(ball), ..Default::default() }
        }
        Order::Robot { team, id, position, facing } => {
            let robot = sim::TeleportRobot {
                id: robot(team, id),
                x: Some(position.x / MM_PER_M),
                y: Some(position.y / MM_PER_M),
                orientation: facing.map(Angle::rad),
                v_x: Some(0.0),
                v_y: Some(0.0),
                v_angular: Some(0.0),
                present: Some(true),
                ..Default::default()
            };
            sim::SimulatorControl { teleport_robot: vec![robot], ..Default::default() }
        }
        Order::RemoveRobot { team, id } => {
            let robot =
                sim::TeleportRobot { id: robot(team, id), present: Some(false), ..Default::default() };
            sim::SimulatorControl { teleport_robot: vec![robot], ..Default::default() }
        }
    };
    sim::SimulatorCommand { control: Some(control), config: None }
}

/// What a simulator said to an order.
#[derive(Clone, Debug, PartialEq)]
pub enum Answer {
    Done,
    /// Why not, for a person to read.
    Refused(String),
    /// Nothing came in time. The order may have been carried out all the same.
    Nothing,
}

pub struct Client {
    socket: UdpSocket,
    buffer: Vec<u8>,
}

impl Client {
    /// Nothing is sent yet, so this also works without a simulator.
    pub fn open(addr: SocketAddrV4) -> Result<Self, Error> {
        let socket = udp::bind(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0), Duration::from_millis(1))?;
        // Then the system tells when nobody listens there, and nobody else's datagrams come in.
        socket.connect(addr).map_err(os("choose the simulator"))?;
        Ok(Self { socket, buffer: vec![0; udp::MAX_DATAGRAM] })
    }

    /// Sends `order` and waits up to `timeout` for the answer. An error is a network that does not
    /// work; that nothing listens there is no answer.
    pub fn tell(&mut self, order: &Order, timeout: Duration) -> Result<Answer, Error> {
        self.throw_away()?;
        let refused = |error: &std::io::Error| {
            use std::io::ErrorKind::{ConnectionRefused, ConnectionReset};
            matches!(error.kind(), ConnectionRefused | ConnectionReset)
        };
        match self.socket.send(&message(order).encode_to_vec()) {
            Ok(_) => {}
            Err(error) if refused(&error) => return Ok(Answer::Nothing),
            Err(error) => return Err(Error::Os("send to the simulator", error)),
        }
        self.socket.set_read_timeout(Some(crate::net::wait(timeout))).map_err(os("set the read timeout"))?;
        match self.socket.recv(&mut self.buffer) {
            Ok(len) => {
                let response = sim::SimulatorResponse::decode(&self.buffer[..len])
                    .map_err(|_| Error::Protocol("the simulator's answer cannot be read"))?;
                Ok(answer(&response))
            }
            Err(error) if refused(&error) || crate::net::is_timeout(&error) => Ok(Answer::Nothing),
            Err(error) => Err(Error::Os("receive from the simulator", error)),
        }
    }

    /// Forgets what arrived for earlier orders, news that nobody listened to them included.
    fn throw_away(&mut self) -> Result<(), Error> {
        self.socket.set_nonblocking(true).map_err(os("look for late answers"))?;
        // As many as a simulator can be behind with. One that keeps sending must not hold this up.
        for _ in 0..64 {
            match self.socket.recv(&mut self.buffer) {
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => break,
                _ => {}
            }
        }
        self.socket.set_nonblocking(false).map_err(os("look for late answers"))
    }
}

fn answer(response: &sim::SimulatorResponse) -> Answer {
    if response.errors.is_empty() {
        return Answer::Done;
    }
    let errors: Vec<&str> = response
        .errors
        .iter()
        .map(|error| match (error.message(), error.code()) {
            ("", "") => "it did not say why",
            ("", code) => code,
            (message, _) => message,
        })
        .collect();
    Answer::Refused(errors.join("; "))
}

#[cfg(test)]
mod tests {
    use super::*;

    const WAIT: Duration = Duration::from_millis(500);

    fn simulator() -> (UdpSocket, SocketAddrV4) {
        let socket = udp::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0), Duration::from_secs(5)).unwrap();
        let port = socket.local_addr().unwrap().port();
        (socket, SocketAddrV4::new(Ipv4Addr::LOCALHOST, port))
    }

    fn error(code: Option<&str>, message: Option<&str>) -> sim::SimulatorError {
        sim::SimulatorError { code: code.map(String::from), message: message.map(String::from) }
    }

    #[test]
    fn orders_are_sent_in_the_units_of_the_wire() {
        let ball =
            Ball { position: Vec2::new(1500.0, -250.0), height: 0.0, velocity: Vec2::new(-2000.0, 0.0) };
        let control = message(&Order::Ball(ball)).control.unwrap();
        let sent = control.teleport_ball.unwrap();
        assert_eq!((sent.x, sent.y), (Some(1.5), Some(-0.25)));
        assert_eq!((sent.vx, sent.vy, sent.vz), (Some(-2.0), Some(0.0), Some(0.0)));
        assert_eq!(sent.roll, Some(true));
        let flying = Order::Ball(Ball { height: 500.0, ..ball });
        let sent = message(&flying).control.unwrap().teleport_ball.unwrap();
        assert_eq!((sent.z, sent.roll), (Some(0.5), Some(false)));

        let (team, id) = (TeamColor::Yellow, RobotId::from_index(7));
        let order = Order::Robot {
            team,
            id,
            position: Vec2::new(-3000.0, 100.0),
            facing: Some(Angle::from_deg(90.0)),
        };
        let sent = message(&order).control.unwrap().teleport_robot[0];
        assert_eq!((sent.id.id(), sent.id.team()), (7, common::Team::Yellow));
        assert_eq!((sent.x, sent.y, sent.present), (Some(-3.0), Some(0.1), Some(true)));
        assert!((sent.orientation() - std::f32::consts::FRAC_PI_2).abs() < 1e-6);
        let sent = message(&Order::RemoveRobot { team, id }).control.unwrap().teleport_robot[0];
        assert_eq!((sent.x, sent.present), (None, Some(false)));
    }

    #[test]
    fn every_order_is_a_datagram_that_has_something_in_it() {
        for order in [Order::Ping, Order::Speed(0.0), Order::VisionPort(10006)] {
            assert!(!message(&order).encode_to_vec().is_empty(), "{order:?}");
        }
    }

    #[test]
    fn the_errors_of_a_simulator_are_put_in_words() {
        let errors = vec![error(Some("A"), Some("no such robot")), error(Some("B"), None), error(None, None)];
        let said = Answer::Refused("no such robot; B; it did not say why".into());
        assert_eq!(answer(&sim::SimulatorResponse { errors }), said);
        assert_eq!(answer(&sim::SimulatorResponse::default()), Answer::Done);
    }

    #[test]
    fn an_answer_that_came_too_late_is_not_taken_for_the_next_one() {
        let (socket, addr) = simulator();
        let mut client = Client::open(addr).unwrap();
        assert_eq!(client.tell(&Order::Speed(-1.0), Duration::from_millis(1)).unwrap(), Answer::Nothing);
        let mut buf = [0; 256];
        let (_, from) = socket.recv_from(&mut buf).unwrap();
        let late = sim::SimulatorResponse { errors: vec![error(None, Some("late"))] };
        socket.send_to(&late.encode_to_vec(), from).unwrap();
        let simulator = std::thread::spawn(move || {
            let (len, from) = socket.recv_from(&mut buf).unwrap();
            // No errors at all is a datagram without a byte.
            socket.send_to(&[], from).unwrap();
            sim::SimulatorCommand::decode(&buf[..len]).unwrap()
        });
        assert_eq!(client.tell(&Order::Speed(2.0), WAIT).unwrap(), Answer::Done);
        assert_eq!(simulator.join().unwrap(), message(&Order::Speed(2.0)));
    }

    #[test]
    fn a_port_where_nobody_listens_gives_no_answer() {
        let (socket, addr) = simulator();
        drop(socket);
        let mut client = Client::open(addr).unwrap();
        for _ in 0..3 {
            assert_eq!(client.tell(&Order::Ping, Duration::from_millis(20)).unwrap(), Answer::Nothing);
        }
    }
}
