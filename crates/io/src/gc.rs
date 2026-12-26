//! The game controller, as its web page talks to it: what the match is at, and what the person at the
//! page can tell it. A team talks to it over another port, see [`crate::rcon`].
//!
//! It sends its state after each change and says nothing to a request that it does not carry out. So what
//! became of one is seen only from the state.

use base::msg::raw::{Command, Stage};
use base::{Duration, TeamColor, Vec2};
use proto::referee as wire;

use crate::convert;
use crate::json::Value;
use crate::net::Error;
use crate::websocket::{Client, Received};

/// Where it serves its page unless it is told otherwise.
pub const PORT: u16 = 8081;
const PATH: &str = "/api/control";
const MM_PER_M: f64 = 1000.0;

/// What is going on in the game. The command is what brought it there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Game {
    Halt,
    Stop,
    Running,
    FreeKick,
    Kickoff,
    Penalty,
    Timeout,
    BallPlacement,
}

const GAMES: [(&str, Game); 8] = [
    ("HALT", Game::Halt),
    ("STOP", Game::Stop),
    ("RUNNING", Game::Running),
    ("FREE_KICK", Game::FreeKick),
    ("KICKOFF", Game::Kickoff),
    ("PENALTY", Game::Penalty),
    ("TIMEOUT", Game::Timeout),
    ("BALL_PLACEMENT", Game::BallPlacement),
];

/// Before it knows which of these it is, it does not offer to resume from halt. Commands it carries out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MatchType {
    GroupPhase,
    EliminationPhase,
    Friendly,
}

const MATCH_TYPES: [(&str, MatchType); 3] = [
    ("GROUP_PHASE", MatchType::GroupPhase),
    ("ELIMINATION_PHASE", MatchType::EliminationPhase),
    ("FRIENDLY", MatchType::Friendly),
];

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Team {
    pub name: String,
    pub goals: u32,
    pub keeper: u32,
    pub yellow_cards: u32,
    pub red_cards: u32,
    pub max_robots: u32,
}

/// Something that the game controller offers as the next step.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Action {
    /// As it calls it: `BALL_PLACEMENT_START`.
    pub name: String,
    pub team: Option<TeamColor>,
    /// Why it waits, or would rather not.
    pub issues: Vec<String>,
    /// It takes the step by itself when nothing is in the way and it was told to go on by itself.
    pub automatic: bool,
    /// It can be asked for. One that has issues can, too.
    pub possible: bool,
}

/// What the game controller last said.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct State {
    pub stage: Option<Stage>,
    pub stage_elapsed: Duration,
    /// Below zero in overtime.
    pub stage_left: Duration,
    /// `None` also for one that this code does not know.
    pub game: Option<Game>,
    /// Whose free kick, kickoff and so on it is.
    pub team: Option<TeamColor>,
    pub command: Option<Command>,
    /// The command that is due when the game goes on.
    pub next: Option<Command>,
    pub action_left: Duration,
    /// Where the ball is to be placed, in mm in the world frame.
    pub placement: Option<Vec2>,
    /// Indexed by [`TeamColor::index`].
    pub teams: [Team; 2],
    /// The team whose goal is on the +x side.
    pub positive_half: Option<TeamColor>,
    pub match_type: Option<MatchType>,
    pub division_b: bool,
    /// What the person at the page tells everybody.
    pub message: String,
    pub actions: Vec<Action>,
    pub hints: Vec<String>,
    /// It takes the next step by itself where the rules allow it. `None` until it said so.
    pub auto_continue: Option<bool>,
    /// The programs that tell it where the ball and the robots are.
    pub trackers: Vec<String>,
    /// Since then something came that cannot be read, and may have been this part.
    unread_match: bool,
    unread_steps: bool,
}

/// What a person can tell the game controller.
#[derive(Clone, Debug, PartialEq)]
pub enum Request {
    /// It has no [`Command::Goal`]: a goal is an event, and that request does nothing.
    Command(Command),
    Stage(Stage),
    /// Take the step it offers: [`Action::name`] and [`Action::team`].
    Continue(String, Option<TeamColor>),
    MatchType(MatchType),
    DivisionB(bool),
    /// Puts the goal of this team on the +x side, and that of the other one on the other.
    PositiveHalf(TeamColor),
    Placement(Vec2),
    AutoContinue(bool),
    /// Starts all over. The score and the cards are gone.
    ResetMatch,
}

impl State {
    /// Something came that cannot be read. So the game controller may be further than this.
    pub fn may_be_old(&self) -> bool {
        self.unread_match || self.unread_steps
    }

    /// Takes in a message. Each holds one part of the state: the match, what can be done next, the
    /// settings or the log, which nobody here reads.
    ///
    /// The game controller sends an empty one when it cannot write a part down, as with a name from the
    /// network that is no text. The other parts still come, and it still obeys, so that is no error.
    pub fn update(&mut self, text: &str) {
        let Ok(message) = Value::parse(text) else {
            (self.unread_match, self.unread_steps) = (true, true);
            // Nobody is to take a step that may not be offered any more.
            self.actions.clear();
            self.hints.clear();
            return;
        };
        let part = |name: &str| Some(message.get(name)).filter(|part| !part.is_null());
        if let Some(part) = part("matchState") {
            self.take_match(part);
            self.unread_match = false;
        }
        if let Some(part) = part("gcState") {
            self.actions = part.get("continueActions").list().iter().map(action).collect();
            self.hints = texts(part.get("continueHints").list().iter().map(|hint| hint.get("message")));
            self.trackers = texts(part.get("trackers").entries().iter().map(|(_, name)| name));
            self.trackers.sort();
            self.unread_steps = false;
        }
        if let Some(part) = part("config") {
            self.auto_continue = part.get("autoContinue").bool();
        }
    }

    fn take_match(&mut self, part: &Value) {
        let word = |name: &str| part.get(name).text().unwrap_or_default();
        self.stage =
            wire::Stage::from_str_name(word("stage")).and_then(|s| convert::referee::stage(s.into()));
        self.stage_elapsed = duration(part.get("stageTimeElapsed"));
        self.stage_left = duration(part.get("stageTimeLeft"));
        let game = part.get("gameState");
        self.game = named(&GAMES, game.get("type"));
        self.team = team(game.get("forTeam"));
        self.command = command(part.get("command"));
        self.next = command(part.get("nextCommand"));
        self.action_left = duration(part.get("currentActionTimeRemaining"));
        self.placement = point(part.get("placementPos"));
        self.match_type = named(&MATCH_TYPES, part.get("matchType"));
        self.division_b = word("division") == "DIV_B";
        self.message = word("statusMessage").to_string();
        self.positive_half = None;
        for color in TeamColor::BOTH {
            let part = part.get("teamState").get(team_name(Some(color)));
            let count = |name: &str| part.get(name).number().unwrap_or_default() as u32;
            // A card stays in the list when its time is over.
            let is_due = |card: &&Value| duration(card.get("timeRemaining")) > Duration::ZERO;
            self.teams[color.index()] = Team {
                name: part.get("name").text().unwrap_or_default().to_string(),
                goals: count("goals"),
                keeper: count("goalkeeper"),
                yellow_cards: part.get("yellowCards").list().iter().filter(is_due).count() as u32,
                red_cards: part.get("redCards").list().len() as u32,
                max_robots: count("maxAllowedBots"),
            };
            if part.get("onPositiveHalf").bool() == Some(true) {
                self.positive_half = Some(color);
            }
        }
    }
}

impl Request {
    fn json(&self) -> String {
        let change = |change: String| format!("{{\"change\":{{{change}}}}}");
        match self {
            Self::Command(command) => {
                let (name, team) = command_name(*command);
                let team = team_name(team);
                let command = format!("{{\"type\":\"{name}\",\"forTeam\":\"{team}\"}}");
                change(format!("\"newCommandChange\":{{\"command\":{command}}}"))
            }
            Self::Stage(stage) => {
                change(format!("\"changeStageChange\":{{\"newStage\":\"{}\"}}", stage_name(*stage)))
            }
            Self::Continue(name, team) => {
                // It came from the other side, and nothing but a name goes back into the message.
                let name: String = name.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '_').collect();
                let team = team_name(*team);
                format!("{{\"continueAction\":{{\"type\":\"{name}\",\"forTeam\":\"{team}\"}}}}")
            }
            Self::MatchType(kind) => {
                let name = name_of(&MATCH_TYPES, *kind);
                change(format!("\"updateConfigChange\":{{\"matchType\":\"{name}\"}}"))
            }
            Self::DivisionB(b) => {
                let name = if *b { "DIV_B" } else { "DIV_A" };
                change(format!("\"updateConfigChange\":{{\"division\":\"{name}\"}}"))
            }
            Self::PositiveHalf(team) => {
                let team = team_name(Some(*team));
                let update = format!("{{\"forTeam\":\"{team}\",\"onPositiveHalf\":true}}");
                change(format!("\"updateTeamStateChange\":{update}"))
            }
            Self::Placement(at) => {
                let [x, y] = [at.x, at.y].map(|mm| f64::from(mm) / MM_PER_M);
                change(format!("\"setBallPlacementPosChange\":{{\"pos\":{{\"x\":{x},\"y\":{y}}}}}"))
            }
            Self::AutoContinue(on) => format!("{{\"configDelta\":{{\"autoContinue\":{on}}}}}"),
            Self::ResetMatch => "{\"resetMatch\":true}".to_string(),
        }
    }
}

/// The connection to a game controller.
pub struct Page {
    client: Client,
}

impl Page {
    /// `timeout` is for each step of connecting, and later for sending.
    pub fn connect(host: &str, port: u16, timeout: Duration) -> Result<Self, Error> {
        Ok(Self { client: Client::connect(host, port, PATH, timeout)? })
    }

    pub fn send(&mut self, request: &Request) -> Result<(), Error> {
        self.client.send(&request.json())
    }

    /// Asks for a sign of life. While nothing changes, the game controller sends nothing by itself.
    pub fn ping(&mut self) -> Result<(), Error> {
        self.client.ping()
    }

    /// Waits up to `timeout` for a message, with zero not at all, and takes it into `state`. `false` if none
    /// came.
    pub fn receive(&mut self, state: &mut State, timeout: Duration) -> Result<bool, Error> {
        match self.client.receive(timeout)? {
            None => return Ok(false),
            Some(Received::Alive) => {}
            Some(Received::Text(text)) => state.update(&text),
        }
        Ok(true)
    }
}

fn named<T: Copy>(names: &[(&str, T)], value: &Value) -> Option<T> {
    let text = value.text()?;
    names.iter().find(|(name, _)| *name == text).map(|(_, value)| *value)
}

fn name_of<T: PartialEq>(names: &[(&'static str, T)], value: T) -> &'static str {
    names.iter().find(|(_, other)| *other == value).map_or("", |(name, _)| name)
}

fn texts<'a>(values: impl Iterator<Item = &'a Value>) -> Vec<String> {
    values.filter_map(Value::text).map(str::to_string).collect()
}

fn team(value: &Value) -> Option<TeamColor> {
    match value.text()? {
        "YELLOW" => Some(TeamColor::Yellow),
        "BLUE" => Some(TeamColor::Blue),
        _ => None,
    }
}

fn team_name(team: Option<TeamColor>) -> &'static str {
    match team {
        None => "UNKNOWN",
        Some(TeamColor::Yellow) => "YELLOW",
        Some(TeamColor::Blue) => "BLUE",
    }
}

/// `"-12.5s"`.
fn duration(value: &Value) -> Duration {
    let seconds = value.text().and_then(|text| text.strip_suffix('s')).and_then(|text| text.parse().ok());
    // A number that is not finite does not say how long either.
    Duration::from_secs_f64(seconds.filter(|seconds: &f64| seconds.is_finite()).unwrap_or(0.0))
}

fn point(value: &Value) -> Option<Vec2> {
    let axis = |name: &str| value.get(name).number().map(|m| (m * MM_PER_M) as f32);
    Some(Vec2::new(axis("x")?, axis("y")?)).filter(|point| point.is_finite())
}

fn action(value: &Value) -> Action {
    let state = value.get("state").text().unwrap_or_default();
    Action {
        name: value.get("type").text().unwrap_or_default().to_string(),
        team: team(value.get("forTeam")),
        issues: texts(value.get("continuationIssues").list().iter()),
        automatic: matches!(state, "READY_AUTO" | "WAITING" | "BLOCKED"),
        possible: state != "DISABLED",
    }
}

fn command(value: &Value) -> Option<Command> {
    let (name, team) = (value.get("type").text()?, team(value.get("forTeam")));
    Some(match name {
        "HALT" => Command::Halt,
        "STOP" => Command::Stop,
        "NORMAL_START" => Command::NormalStart,
        "FORCE_START" => Command::ForceStart,
        "DIRECT" => Command::FreeKick { team: team? },
        "KICKOFF" => Command::PrepareKickoff { team: team? },
        "PENALTY" => Command::PreparePenalty { team: team? },
        "TIMEOUT" => Command::Timeout { team: team? },
        "BALL_PLACEMENT" => Command::BallPlacement { team: team? },
        _ => return None,
    })
}

fn command_name(command: Command) -> (&'static str, Option<TeamColor>) {
    match command {
        Command::Halt => ("HALT", None),
        Command::Stop => ("STOP", None),
        Command::NormalStart => ("NORMAL_START", None),
        Command::ForceStart => ("FORCE_START", None),
        Command::FreeKick { team } => ("DIRECT", Some(team)),
        Command::PrepareKickoff { team } => ("KICKOFF", Some(team)),
        Command::PreparePenalty { team } => ("PENALTY", Some(team)),
        Command::Timeout { team } => ("TIMEOUT", Some(team)),
        Command::BallPlacement { team } => ("BALL_PLACEMENT", Some(team)),
        Command::Goal { team } => ("UNKNOWN", Some(team)),
    }
}

/// The names are those of the referee messages.
fn stage_name(stage: Stage) -> &'static str {
    let is_it = |number: &i32| convert::referee::stage(*number) == Some(stage);
    let wire = (0..32).find(is_it).and_then(|number| wire::Stage::try_from(number).ok());
    wire.map_or("", |stage| stage.as_str_name())
}

#[cfg(test)]
mod tests {
    use std::io::{Read as _, Write as _};
    use std::net::{Ipv4Addr, TcpListener, TcpStream};

    use super::*;

    const WAIT: Duration = Duration::from_secs(5);

    /// As the game controller sent it on 2026-12-26, version d267f6b, shortened.
    const MATCH: &str = r#"{"matchState":{"stage":"NORMAL_FIRST_HALF", "command":{"type":"STOP", "forTeam":"UNKNOWN"},
        "gameState":{"type":"BALL_PLACEMENT", "forTeam":"BLUE"}, "stageTimeElapsed":"1550s", "stageTimeLeft":"-1249s",
        "teamState":{
            "BLUE":{"name":"Immortals", "goals":2, "goalkeeper":3, "yellowCards":[{"id":1,
                "timeRemaining":"0s"}, {"id":2, "timeRemaining":"12.500s"}], "redCards":[{"id":1}],
                "onPositiveHalf":true, "maxAllowedBots":9},
            "YELLOW":{"name":"Unknown", "goals":0, "goalkeeper":0, "yellowCards":[], "redCards":[],
                "onPositiveHalf":false, "maxAllowedBots":11}},
        "placementPos":{"x":-1.5, "y":0.25}, "nextCommand":{"type":"DIRECT", "forTeam":"YELLOW"},
        "currentActionTimeRemaining":"7s", "division":"DIV_B", "matchType":"FRIENDLY",
        "statusMessage":null}, "gcState":null, "protocol":null, "config":null}"#;
    const ACTIONS: &str = r#"{"matchState":null, "gcState":{"trackers":{"b":"TIGERs", "a":"ssl-sim-truth"},
        "continueActions":[
            {"type":"RESUME_FROM_HALT", "forTeam":"UNKNOWN", "continuationIssues":["Match type is not set"],
                "readyAt":null, "state":"DISABLED"},
            {"type":"NEXT_COMMAND", "forTeam":"YELLOW", "continuationIssues":["Ball is moving"],
                "readyAt":"2026-12-26T02:56:20.656511319Z", "state":"BLOCKED"}],
        "continueHints":[{"message":"Timeout time left: 3m"}]}, "protocol":null, "config":null}"#;

    #[test]
    fn the_state_is_read_in_our_units() {
        let mut state = State::default();
        state.update(MATCH);
        state.update(ACTIONS);
        assert_eq!((state.stage, state.stage_left), (Some(Stage::FirstHalf), Duration::from_secs(-1249)));
        assert_eq!((state.game, state.team), (Some(Game::BallPlacement), Some(TeamColor::Blue)));
        assert_eq!(state.command, Some(Command::Stop));
        assert_eq!(state.next, Some(Command::FreeKick { team: TeamColor::Yellow }));
        assert_eq!(state.placement, Some(Vec2::new(-1500.0, 250.0)));
        assert_eq!((state.division_b, state.match_type), (true, Some(MatchType::Friendly)));
        assert_eq!(state.positive_half, Some(TeamColor::Blue));
        let blue = &state.teams[TeamColor::Blue.index()];
        assert_eq!((blue.name.as_str(), blue.goals, blue.keeper, blue.max_robots), ("Immortals", 2, 3, 9));
        assert_eq!((blue.yellow_cards, blue.red_cards), (1, 1), "the first card is over");
        let [resume, next] = &state.actions[..] else { panic!("{:?}", state.actions) };
        assert!(!resume.possible && next.possible && next.automatic);
        assert_eq!((next.team, next.issues.join("")), (Some(TeamColor::Yellow), "Ball is moving".into()));
        assert_eq!(state.hints, ["Timeout time left: 3m"]);
        assert_eq!(state.trackers, ["TIGERs", "ssl-sim-truth"]);
        assert_eq!(state.auto_continue, None);
        state.update(r#"{"config":{"autoContinue":true}}"#);
        assert_eq!((state.auto_continue, state.trackers.len()), (Some(true), 2), "the rest stays");
    }

    #[test]
    fn a_message_full_of_nonsense_is_no_panic() {
        let mut state = State::default();
        let text = r#"{"matchState":{"stage":7, "gameState":[], "stageTimeLeft":"NaNs", "placementPos":{"x":1e300,
            "y":0}, "teamState":{"BLUE":{"goals":-1e300}}, "nextCommand":{"type":"DIRECT", "forTeam":null}},
            "gcState":{"continueActions":[null, 3], "trackers":[1]}, "config":{"autoContinue":"yes"}}"#;
        state.update(text);
        assert_eq!((state.stage, state.game, state.placement, state.next), (None, None, None, None));
        assert_eq!(state.stage_left, Duration::ZERO);
    }

    /// Prevents: a tracker with a broken name, which the game controller cannot write down, takes the
    /// connection and with it HALT away from the referee.
    #[test]
    fn a_part_that_cannot_be_read_leaves_the_others() {
        let mut state = State::default();
        state.update(MATCH);
        state.update(ACTIONS);
        assert!(!state.may_be_old());
        state.update("");
        assert!(state.may_be_old() && state.actions.is_empty());
        assert_eq!(state.game, Some(Game::BallPlacement));
        state.update(MATCH);
        assert!(state.may_be_old(), "the steps are still missing");
        state.update(ACTIONS);
        assert!(!state.may_be_old() && state.actions.len() == 2);
    }

    #[test]
    fn a_request_is_what_the_web_page_would_send() {
        let kick = Request::Command(Command::FreeKick { team: TeamColor::Blue });
        assert_eq!(
            kick.json(),
            r#"{"change":{"newCommandChange":{"command":{"type":"DIRECT","forTeam":"BLUE"}}}}"#
        );
        assert_eq!(
            Request::Placement(Vec2::new(-1500.0, 250.0)).json(),
            r#"{"change":{"setBallPlacementPosChange":{"pos":{"x":-1.5,"y":0.25}}}}"#
        );
        assert_eq!(
            Request::Continue("END\"_GAME".into(), None).json(),
            r#"{"continueAction":{"type":"END_GAME","forTeam":"UNKNOWN"}}"#
        );
        for request in [
            Request::Stage(Stage::PostGame),
            Request::MatchType(MatchType::Friendly),
            Request::DivisionB(true),
            Request::PositiveHalf(TeamColor::Yellow),
            Request::AutoContinue(false),
            Request::ResetMatch,
        ] {
            assert!(Value::parse(&request.json()).is_ok(), "{}", request.json());
        }
    }

    #[test]
    fn every_command_and_stage_has_the_name_it_is_read_by() {
        let team = TeamColor::Yellow;
        for sent in [
            Command::Halt,
            Command::Stop,
            Command::NormalStart,
            Command::ForceStart,
            Command::FreeKick { team },
            Command::PrepareKickoff { team },
            Command::PreparePenalty { team },
            Command::Timeout { team },
            Command::BallPlacement { team },
        ] {
            let json = Value::parse(&Request::Command(sent).json()).unwrap();
            assert_eq!(command(json.get("change").get("newCommandChange").get("command")), Some(sent));
        }
        for number in 0..=13 {
            let stage = convert::referee::stage(number).unwrap();
            assert_eq!(wire::Stage::from_str_name(stage_name(stage)).map(i32::from), Some(number));
        }
    }

    /// Reads what a client sent until its whole request for a WebSocket is there, and accepts it.
    fn accept(listener: &TcpListener) -> TcpStream {
        let mut stream = listener.accept().unwrap().0;
        stream.set_read_timeout(Some(std::time::Duration::from_secs(5))).unwrap();
        let mut head = Vec::new();
        while !head.ends_with(b"\r\n\r\n") {
            let mut byte = [0];
            stream.read_exact(&mut byte).unwrap();
            head.push(byte[0]);
        }
        assert!(head.starts_with(b"GET /api/control HTTP/1.1\r\n"));
        let accept = "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\n\
                      sec-websocket-accept: s3pPLMBiTxaQ9kYGzzhZRbK+xOo=\r\n\r\n";
        stream.write_all(accept.as_bytes()).unwrap();
        stream
    }

    fn frame(first: u8, payload: &[u8]) -> Vec<u8> {
        let mut frame = vec![first, 126];
        frame.extend((payload.len() as u16).to_be_bytes());
        frame.extend(payload);
        frame
    }

    #[test]
    fn the_state_comes_in_pieces_and_requests_go_out() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let mut stream = accept(&listener);
            // In two frames with a ping between them, which is allowed, and the first one torn.
            let (start, end) = MATCH.as_bytes().split_at(200);
            let mut bytes = frame(0x01, start);
            bytes.extend([0x89, 2, b'h', b'i']);
            bytes.extend(frame(0x80, end));
            stream.write_all(&bytes[..100]).unwrap();
            stream.flush().unwrap();
            std::thread::sleep(std::time::Duration::from_millis(20));
            stream.write_all(&bytes[100..]).unwrap();
            let mut pong = [0; 8];
            stream.read_exact(&mut pong).unwrap();
            assert_eq!(pong[..2], [0x8a, 0x82]);
            let mut head = [0; 6];
            stream.read_exact(&mut head).unwrap();
            assert_eq!(head[0], 0x81);
            let mut text = vec![0; usize::from(head[1] & 0x7f)];
            stream.read_exact(&mut text).unwrap();
            for (byte, mask) in text.iter_mut().zip(head[2..].iter().cycle()) {
                *byte ^= mask;
            }
            assert_eq!(text, b"{\"resetMatch\":true}");
            // A frame that says it goes on for ever.
            stream.write_all(&[0x81, 127, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff]).unwrap();
        });
        let mut page = Page::connect("127.0.0.1", port, WAIT).unwrap();
        let mut state = State::default();
        while state.stage.is_none() {
            assert!(page.receive(&mut state, WAIT).unwrap(), "nothing came");
        }
        assert_eq!(state.stage, Some(Stage::FirstHalf));
        assert!(!page.receive(&mut state, Duration::ZERO).unwrap(), "that was all");
        page.send(&Request::ResetMatch).unwrap();
        assert!(page.receive(&mut state, WAIT).is_err());
        server.join().unwrap();
    }

    #[test]
    fn another_web_server_is_not_a_game_controller() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let mut stream = listener.accept().unwrap().0;
            // Read, so that closing it does not take the answer back.
            let _ = stream.read(&mut [0; 1024]).unwrap();
            stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n").unwrap();
        });
        assert!(Page::connect("127.0.0.1", port, WAIT).is_err());
        server.join().unwrap();
        assert!(Page::connect("127.0.0.1", port, WAIT).is_err(), "nobody is there any more");
    }
}
