//! Datagrams with commands: to a simulator, or to the radio base station of the older robots.

use std::net::{Ipv4Addr, SocketAddrV4, UdpSocket};

use ::io::convert::{self, LinkCfg};
use ::io::net::Error;
use ::io::udp;
use base::ids::TeamColor;
use base::msg::{Commands, Feedback};
use base::time::{Duration, Timestamp};
use proto::Message as _;
use proto::robot::nrf;
use proto::sim::{RobotControl, RobotControlResponse, decode_feedback_into};

use crate::logging::Log;
use crate::shell_cfg::{Link, NetworkCfg};

/// How the commands of one team leave its thread. Sending never blocks.
pub(super) enum Wire {
    None,
    // Both hold buffers, and there are four of them in the process.
    Simulator(Box<Simulator>),
    Radio(Box<Radio>),
}

/// The system did not take the datagram.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct NotSent;

impl Wire {
    pub(super) fn open(network: &NetworkCfg, team: TeamColor) -> Result<Self, Error> {
        let to = match team {
            TeamColor::Yellow => network.simulator.yellow,
            TeamColor::Blue => network.simulator.blue,
        };
        Ok(match network.link {
            Link::Simulator => Self::Simulator(Box::new(Simulator::new(socket()?, to))),
            Link::Robots if network.robots.radio && network.robots.team == team => {
                let to = network.robots.radio_address;
                Self::Radio(Box::new(Radio { socket: socket()?, to, datagram: [0; nrf::MAX_DATAGRAM] }))
            }
            Link::None | Link::Robots => Self::None,
        })
    }

    /// A second one on the same socket, for another thread.
    pub(super) fn try_clone(&self) -> Result<Self, Error> {
        let clone = |socket: &UdpSocket| {
            socket.try_clone().map_err(|error| Error::Os("share the socket with another thread", error))
        };
        Ok(match self {
            Self::None => Self::None,
            Self::Simulator(sim) => Self::Simulator(Box::new(Simulator::new(clone(&sim.socket)?, sim.to))),
            Self::Radio(radio) => {
                let (socket, to) = (clone(&radio.socket)?, radio.to);
                Self::Radio(Box::new(Radio { socket, to, datagram: [0; nrf::MAX_DATAGRAM] }))
            }
        })
    }

    /// Sends commands to the robots in the mask `robots`; the radio always addresses all of them.
    /// Returns whether there was anybody to send to.
    pub(super) fn send(&mut self, commands: &Commands, robots: u16, cfg: &LinkCfg) -> Result<bool, NotSent> {
        let sent = match self {
            Self::None => return Ok(false),
            // Before vision sees the first robot. An empty packet would say nothing.
            Self::Simulator(_) if robots == 0 => return Ok(false),
            Self::Simulator(sim) => {
                convert::sim_control(commands, robots, cfg, &mut sim.control);
                sim.datagram.clear();
                // A `Vec` grows, so there is always room.
                let _ = sim.control.encode(&mut sim.datagram);
                sim.socket.send_to(&sim.datagram, sim.to)
            }
            Self::Radio(radio) => {
                let len = convert::nrf_datagram(commands, cfg, &mut radio.datagram);
                radio.socket.send_to(&radio.datagram[..len], radio.to)
            }
        };
        sent.map_or(Err(NotSent), |_| Ok(true))
    }
}

/// On a free port of every interface.
fn socket() -> Result<UdpSocket, Error> {
    let socket = udp::bind(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0), Duration::ZERO)?;
    socket.set_nonblocking(true).map_err(|error| Error::Os("make the socket non-blocking", error))?;
    Ok(socket)
}

pub(super) struct Radio {
    socket: UdpSocket,
    to: SocketAddrV4,
    datagram: [u8; nrf::MAX_DATAGRAM],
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
