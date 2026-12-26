//! A team's remote control of the game controller: what a robot handler asks for during a match, such as
//! a timeout or another goalkeeper. It is a TCP connection for one team, and a team can have only one.

use std::io::{Read as _, Write as _};
use std::net::TcpStream;

use base::{Duration, RobotId, TeamColor};
use proto::common;
use proto::rcon::controller_reply::StatusCode;
use proto::rcon::remote_control_to_controller::{Msg, Request as Plain};
use proto::rcon::{ControllerToRemoteControl, RemoteControlRegistration, RemoteControlToController};
use proto::{Message as _, rcon as wire};

use crate::net::{self, Error, os};

/// Where the game controller listens unless it is told otherwise.
pub const PORT: u16 = 10011;
/// Its answers have about a hundred bytes.
const MAX_MESSAGE: usize = 64 * 1024;

/// What a team can ask for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Request {
    /// Nothing: it shows whether the game controller is there, and how the team stands.
    Ping,
    Keeper(RobotId),
    /// At the next chance, or not any more.
    Substitution(bool),
    /// At the next stoppage, or not any more.
    Timeout(bool),
    StopTimeout,
    /// The game controller halts the game after some seconds, or does not any more.
    EmergencyStop(bool),
    /// Cannot be taken back.
    Challenge,
    FailPlacement,
}

/// The kinds of [`Request`] as the game controller lists them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    EmergencyStop,
    Substitution,
    Timeout,
    Challenge,
    Keeper,
    StopTimeout,
    FailPlacement,
}

/// How a team stands.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct State {
    /// What can be asked for now.
    pub available: Vec<Kind>,
    /// What was asked for and is not done yet.
    pub active: Vec<Kind>,
    pub keeper: Option<RobotId>,
    pub robots: u32,
    pub max_robots: u32,
    pub timeouts_left: u32,
    pub timeout_left: Duration,
    pub challenges_left: u32,
    pub substitutions_left: u32,
    /// The robots can be exchanged now.
    pub may_substitute: bool,
    pub substitution_left: Duration,
    /// Until the game controller halts the game, if an emergency stop was asked for.
    pub emergency_stop_in: Duration,
    /// How long each yellow card goes on.
    pub yellow_cards: Vec<Duration>,
}

/// What became of a request.
#[derive(Clone, Debug, PartialEq)]
pub enum Reply {
    Done(State),
    /// Why not, for a person to read.
    Refused(String),
}

/// The connection of one team.
pub struct Remote {
    stream: TcpStream,
}

impl Remote {
    /// Connects and says which team this is. [`Error::Refused`] when the game controller does not want
    /// it, for example because the team is connected already. `timeout` is for each step, and later for
    /// each answer.
    pub fn connect(host: &str, port: u16, team: TeamColor, timeout: Duration) -> Result<Self, Error> {
        let mut remote = Self { stream: net::connect(host, port, timeout)? };
        // It speaks first, for those who sign what they send.
        remote.receive()?;
        let team = match team {
            TeamColor::Yellow => common::Team::Yellow,
            TeamColor::Blue => common::Team::Blue,
        };
        remote.send(&RemoteControlRegistration { team: team.into(), signature: None })?;
        match refusal(&remote.receive()?) {
            Some(why) => Err(Error::Refused(why)),
            None => Ok(remote),
        }
    }

    /// Asks for something and waits for the answer. After an error the connection is of no use any more,
    /// since a late answer would be taken for that to the next request.
    pub fn ask(&mut self, request: Request) -> Result<Reply, Error> {
        self.send(&message(request))?;
        let answer = self.receive()?;
        Ok(match refusal(&answer) {
            Some(why) => Reply::Refused(why),
            None => Reply::Done(state(&answer.state.unwrap_or_default())),
        })
    }

    fn send(&mut self, message: &impl proto::Message) -> Result<(), Error> {
        self.stream
            .write_all(&message.encode_length_delimited_to_vec())
            .map_err(os("send to the game controller"))
    }

    fn receive(&mut self) -> Result<ControllerToRemoteControl, Error> {
        let mut read =
            |bytes: &mut [u8]| self.stream.read_exact(bytes).map_err(os("receive from the game controller"));
        let mut len = 0;
        for shift in (0..).step_by(7) {
            let mut byte = [0];
            read(&mut byte)?;
            len |= usize::from(byte[0] & 0x7f) << shift;
            if len > MAX_MESSAGE || shift > 14 {
                return Err(Error::Protocol("the game controller's answer is too long"));
            }
            if byte[0] & 0x80 == 0 {
                break;
            }
        }
        let mut bytes = vec![0; len];
        read(&mut bytes)?;
        ControllerToRemoteControl::decode(&bytes[..])
            .map_err(|_| Error::Protocol("the game controller's answer cannot be read"))
    }
}

fn message(request: Request) -> RemoteControlToController {
    let plain = |request: Plain| Msg::Request(request.into());
    let msg = match request {
        Request::Ping => plain(Plain::Ping),
        Request::Keeper(id) => Msg::DesiredKeeper(id.index() as i32),
        Request::Substitution(wanted) => Msg::RequestRobotSubstitution(wanted),
        Request::Timeout(wanted) => Msg::RequestTimeout(wanted),
        Request::StopTimeout => plain(Plain::StopTimeout),
        Request::EmergencyStop(wanted) => Msg::RequestEmergencyStop(wanted),
        Request::Challenge => plain(Plain::ChallengeFlag),
        Request::FailPlacement => plain(Plain::FailBallplacement),
    };
    RemoteControlToController { signature: None, msg: Some(msg) }
}

/// Why the game controller does not do what it was asked, if it does not.
fn refusal(answer: &ControllerToRemoteControl) -> Option<String> {
    let reply = answer.controller_reply.as_ref()?;
    let refused = reply.status_code() == StatusCode::Rejected;
    refused.then(|| reply.reason.clone().unwrap_or_else(|| "it did not say why".into()))
}

fn state(state: &wire::RemoteControlTeamState) -> State {
    use wire::RemoteControlRequestType as Wire;
    let kinds = |list: &[i32]| {
        let kind = |number: &i32| {
            Some(match Wire::try_from(*number).ok()? {
                Wire::UnknownRequestType => return None,
                Wire::EmergencyStop => Kind::EmergencyStop,
                Wire::RobotSubstitution => Kind::Substitution,
                Wire::Timeout => Kind::Timeout,
                Wire::ChallengeFlag => Kind::Challenge,
                Wire::ChangeKeeperId => Kind::Keeper,
                Wire::StopTimeout => Kind::StopTimeout,
                Wire::FailBallplacement => Kind::FailPlacement,
            })
        };
        list.iter().filter_map(kind).collect()
    };
    let count = |number: i32| u32::try_from(number).unwrap_or(0);
    let seconds = |seconds: f32| Duration::from_secs_f32(if seconds.is_finite() { seconds } else { 0.0 });
    State {
        available: kinds(&state.available_requests),
        active: kinds(&state.active_requests),
        keeper: state.keeper_id.and_then(|id| RobotId::new(u32::try_from(id).ok()?)),
        robots: count(state.robots_on_field()),
        max_robots: count(state.max_robots()),
        timeouts_left: count(state.timeouts_left()),
        timeout_left: seconds(state.timeout_time_left()),
        challenges_left: count(state.challenge_flags_left()),
        substitutions_left: state.bot_substitutions_left(),
        may_substitute: state.can_substitute_robot(),
        substitution_left: seconds(state.bot_substitution_time_left()),
        emergency_stop_in: seconds(state.emergency_stop_in()),
        yellow_cards: state.yellow_cards_due.iter().map(|due| seconds(*due)).collect(),
    }
}

#[cfg(test)]
mod tests {
    use std::net::{Ipv4Addr, TcpListener};

    use proto::rcon::{ControllerReply, RemoteControlTeamState};

    use super::*;

    const WAIT: Duration = Duration::from_secs(5);

    fn reply(status: StatusCode, reason: Option<&str>) -> ControllerToRemoteControl {
        let reply = ControllerReply {
            status_code: Some(status.into()),
            reason: reason.map(String::from),
            ..Default::default()
        };
        ControllerToRemoteControl { controller_reply: Some(reply), state: None }
    }

    /// Plays a game controller that sends `answers`, one after the greeting and one after each message,
    /// and returns the messages that it got.
    fn controller(answers: Vec<ControllerToRemoteControl>) -> (u16, std::thread::JoinHandle<Vec<Vec<u8>>>) {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let thread = std::thread::spawn(move || {
            let mut stream = listener.accept().unwrap().0;
            stream.set_read_timeout(Some(std::time::Duration::from_secs(5))).unwrap();
            stream.write_all(&reply(StatusCode::Ok, None).encode_length_delimited_to_vec()).unwrap();
            let mut got = Vec::new();
            for answer in answers {
                let mut len = [0];
                stream.read_exact(&mut len).unwrap();
                let mut bytes = vec![0; usize::from(len[0])];
                stream.read_exact(&mut bytes).unwrap();
                got.push(bytes);
                stream.write_all(&answer.encode_length_delimited_to_vec()).unwrap();
            }
            got
        });
        (port, thread)
    }

    #[test]
    fn a_team_registers_asks_and_hears_how_it_stands() {
        let state = RemoteControlTeamState {
            available_requests: vec![wire::RemoteControlRequestType::Timeout.into(), 99],
            active_requests: vec![wire::RemoteControlRequestType::RobotSubstitution.into()],
            keeper_id: Some(7),
            timeouts_left: Some(-1),
            timeout_time_left: Some(12.5),
            // Makes it longer than one byte of length can say.
            yellow_cards_due: vec![1.5; 40],
            ..Default::default()
        };
        let done = ControllerToRemoteControl { state: Some(state), ..reply(StatusCode::Ok, None) };
        let answers =
            vec![reply(StatusCode::Ok, None), done, reply(StatusCode::Rejected, Some("No timeouts left"))];
        let (port, thread) = controller(answers);
        let mut remote = Remote::connect("127.0.0.1", port, TeamColor::Blue, WAIT).unwrap();
        let Reply::Done(state) = remote.ask(Request::Keeper(RobotId::from_index(7))).unwrap() else {
            panic!("refused");
        };
        assert_eq!(
            (&state.available[..], &state.active[..]),
            (&[Kind::Timeout][..], &[Kind::Substitution][..])
        );
        assert_eq!((state.keeper, state.timeouts_left), (RobotId::new(7), 0));
        assert_eq!((state.timeout_left, state.yellow_cards.len()), (Duration::from_millis(12_500), 40));
        let refused = remote.ask(Request::Timeout(true)).unwrap();
        assert_eq!(refused, Reply::Refused("No timeouts left".into()));
        let got = thread.join().unwrap();
        assert_eq!(RemoteControlRegistration::decode(&got[0][..]).unwrap().team(), common::Team::Blue);
        let sent = |bytes: &[u8]| RemoteControlToController::decode(bytes).unwrap().msg.unwrap();
        assert_eq!(sent(&got[1]), Msg::DesiredKeeper(7));
        assert_eq!(sent(&got[2]), Msg::RequestTimeout(true));
        // It has gone away.
        assert!(remote.ask(Request::Ping).is_err());
    }

    #[test]
    fn a_team_that_is_there_already_is_told_so() {
        let why = "Team already registered: BLUE";
        let (port, thread) = controller(vec![reply(StatusCode::Rejected, Some(why))]);
        let error = Remote::connect("127.0.0.1", port, TeamColor::Blue, WAIT).err().unwrap();
        assert!(matches!(&error, Error::Refused(reason) if reason == why), "{error}");
        thread.join().unwrap();
    }

    #[test]
    fn a_length_without_end_is_an_error() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let thread = std::thread::spawn(move || listener.accept().unwrap().0.write_all(&[0xff; 64]).unwrap());
        assert!(matches!(Remote::connect("127.0.0.1", port, TeamColor::Blue, WAIT), Err(Error::Protocol(_))));
        thread.join().unwrap();
    }
}
