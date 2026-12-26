//! The connections to a game controller: the one its web page has, by which the match is refereed, and
//! one for each team, by which the team asks for a timeout and the like.
//!
//! Each has a thread of its own, so that no frame waits for an answer, and so that a team that another
//! program speaks for does not hold up the rest.

use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use base::TeamColor;
use base::msg::raw::Command;
use io::gc::{Page, Request, State};
use io::net::Error;
use io::rcon::{self, Remote, Reply};

pub mod program;

/// For each step of connecting.
const CONNECT: base::Duration = base::Duration::from_secs(1);
/// Until the next attempt.
const RETRY: Duration = Duration::from_millis(250);
/// A program that was started has to answer within this time, or it did not start.
const STARTS: Duration = Duration::from_secs(10);
/// A click waits this long at most before it goes out.
const LISTEN: base::Duration = base::Duration::from_millis(15);
/// How often the game controller has to show that it is there, also when nothing happens.
const PING: Duration = Duration::from_millis(500);
/// Silent for this long, it is gone.
const SILENT: Duration = Duration::from_secs(3);

/// Where it is unless a person says otherwise.
pub const HERE: &str = "127.0.0.1";

/// Whether `host` is this machine.
pub fn is_here(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost") || host.starts_with("127.")
}

/// One connection.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Peer {
    pub connected: bool,
    /// Why not. That nobody listens is no problem.
    pub problem: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Team {
    /// This window is to speak for the team.
    pub wanted: bool,
    pub peer: Peer,
    pub state: rcon::State,
    /// What the game controller said to the last request that it did not carry out.
    pub refusal: String,
}

/// What the frame reads of the connections.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct View {
    pub host: String,
    pub page: Peer,
    /// As long as it is not connected, that of the connection before.
    pub state: State,
    /// Indexed by [`TeamColor::index`].
    pub teams: [Team; 2],
}

enum ToPage {
    LookAt(String),
    HaltFirst,
    Request(Request),
}

enum ToTeam {
    LookAt(String, bool),
    Want(bool),
    Request(rcon::Request),
}

pub struct Link {
    shared: Arc<Mutex<View>>,
    /// A thread ends when its sender is gone.
    page: Sender<ToPage>,
    teams: [Sender<ToTeam>; 2],
}

impl Link {
    /// Starts looking for a game controller on `host`. `changed` is called, from the threads of the
    /// link, when [`Link::view`] has something new.
    pub fn start(host: &str, changed: impl Fn() + Clone + Send + 'static) -> std::io::Result<Self> {
        Self::on_ports(host, io::gc::PORT, rcon::PORT, changed)
    }

    fn on_ports(
        host: &str,
        page_port: u16,
        team_port: u16,
        changed: impl Fn() + Clone + Send + 'static,
    ) -> std::io::Result<Self> {
        let shared = Arc::new(Mutex::new(View::default()));
        let (page, inbox) = mpsc::channel();
        let (view, wake) = (Arc::clone(&shared), changed.clone());
        spawn("game controller", move || run_page(page_port, &view, &inbox, &wake))?;
        let team = |team: TeamColor| {
            let (sender, inbox) = mpsc::channel();
            let (view, wake) = (Arc::clone(&shared), changed.clone());
            let name = format!("remote control {team}");
            spawn(&name, move || run_team(team, team_port, &view, &inbox, &wake))?;
            Ok::<_, std::io::Error>(sender)
        };
        let [a, b] = TeamColor::BOTH;
        let teams = [team(a)?, team(b)?];
        let link = Self { shared, page, teams };
        link.look_at(host);
        Ok(link)
    }

    pub fn view(&self) -> View {
        lock(&self.shared).clone()
    }

    /// Looks for a game controller on `host` from now on. This window speaks for the teams only on this
    /// machine, until [`Link::want`] says otherwise: at a match the others need their places.
    pub fn look_at(&self, host: &str) {
        let wanted = is_here(host);
        let team = || Team { wanted, ..Team::default() };
        *lock(&self.shared) = View { host: host.into(), teams: [team(), team()], ..View::default() };
        // The threads end only with this.
        let _ = self.page.send(ToPage::LookAt(host.into()));
        for team in &self.teams {
            let _ = team.send(ToTeam::LookAt(host.into(), wanted));
        }
    }

    /// The next game controller that answers was started just now, and the first that it is told is to halt.
    /// It goes on where it was when it was ended, and that may have been in the middle of a game.
    pub fn halt_first(&self) {
        let _ = self.page.send(ToPage::HaltFirst);
    }

    /// Speaks for `team`, or leaves it to somebody else.
    pub fn want(&self, team: TeamColor, wanted: bool) {
        lock(&self.shared).teams[team.index()].wanted = wanted;
        let _ = self.teams[team.index()].send(ToTeam::Want(wanted));
    }

    /// Tells it to the game controller, if it is connected.
    pub fn send(&self, request: Request) {
        let _ = self.page.send(ToPage::Request(request));
    }

    /// Asks for it in the name of `team`, if that is connected.
    pub fn ask(&self, team: TeamColor, request: rcon::Request) {
        let _ = self.teams[team.index()].send(ToTeam::Request(request));
    }
}

fn spawn(name: &str, work: impl FnOnce() + Send + 'static) -> std::io::Result<()> {
    std::thread::Builder::new().name(name.into()).spawn(work).map(drop)
}

fn lock(shared: &Mutex<View>) -> MutexGuard<'_, View> {
    // A thread that panicked holding it had finished nothing that the others rely on.
    shared.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The connection failed with `error`, or ended.
fn lost(error: &Error) -> Peer {
    use std::io::ErrorKind::{ConnectionRefused, TimedOut};
    // Nobody is there, or it was stopped.
    let nobody = matches!(error, Error::Os(_, error) if matches!(error.kind(), ConnectionRefused | TimedOut));
    Peer { connected: false, problem: if nobody { String::new() } else { error.to_string() } }
}

/// Changes what the frames see of a connection to `host`, if they still look there.
fn enter(shared: &Mutex<View>, host: &str, changed: &impl Fn(), change: impl FnOnce(&mut View)) {
    let mut view = lock(shared);
    if view.host != host {
        return;
    }
    let before = view.clone();
    change(&mut view);
    let news = *view != before;
    drop(view);
    if news {
        changed();
    }
}

fn run_page(port: u16, shared: &Mutex<View>, inbox: &Receiver<ToPage>, changed: &impl Fn()) {
    let mut host = String::new();
    let mut wait = Duration::ZERO;
    let mut started: Option<Instant> = None;
    loop {
        match inbox.recv_timeout(wait) {
            Ok(ToPage::LookAt(at)) => (host, wait, started) = (at, Duration::ZERO, None),
            Ok(ToPage::HaltFirst) => started = Some(Instant::now()),
            // Too late: it is not kept for the next game controller.
            Ok(ToPage::Request(_)) => {}
            Err(RecvTimeoutError::Disconnected) => return,
            Err(RecvTimeoutError::Timeout) if host.is_empty() => wait = RETRY,
            Err(RecvTimeoutError::Timeout) => {
                let ended = Page::connect(&host, port, CONNECT).and_then(|mut page| {
                    if started.take().is_some_and(|started| started.elapsed() < STARTS) {
                        page.send(&Request::Command(Command::Halt))?;
                    }
                    referee(page, &mut host, shared, inbox, changed)
                });
                match ended {
                    Ok(End::Elsewhere) => wait = Duration::ZERO,
                    Ok(End::Over) => return,
                    Err(error) => {
                        enter(shared, &host, changed, |view| view.page = lost(&error));
                        wait = RETRY;
                    }
                }
            }
        }
    }
}

enum End {
    /// Another host was chosen.
    Elsewhere,
    /// The window closes.
    Over,
}

fn referee(
    mut page: Page,
    host: &mut String,
    shared: &Mutex<View>,
    inbox: &Receiver<ToPage>,
    changed: &impl Fn(),
) -> Result<End, Error> {
    let mut state = State::default();
    let (mut heard, mut asked) = (Instant::now(), Instant::now());
    loop {
        if page.receive(&mut state, LISTEN)? {
            heard = Instant::now();
            // At first it says all that it knows, in several parts.
            if state.stage.is_some() || state.game.is_some() {
                enter(shared, host, changed, |view| {
                    view.page = Peer { connected: true, problem: String::new() };
                    view.state.clone_from(&state);
                });
            }
        }
        if heard.elapsed() > SILENT {
            return Err(Error::Protocol("the game controller says nothing any more"));
        }
        if asked.elapsed() > PING {
            asked = Instant::now();
            page.ping()?;
        }
        loop {
            match inbox.try_recv() {
                Ok(ToPage::Request(request)) => page.send(&request)?,
                // It was ended, and that has not been noticed here yet.
                Ok(ToPage::HaltFirst) => page.send(&Request::Command(Command::Halt))?,
                Ok(ToPage::LookAt(at)) => {
                    *host = at;
                    return Ok(End::Elsewhere);
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return Ok(End::Over),
            }
        }
    }
}

fn run_team(team: TeamColor, port: u16, shared: &Mutex<View>, inbox: &Receiver<ToTeam>, changed: &impl Fn()) {
    let (mut host, mut wanted) = (String::new(), false);
    let mut remote = None;
    let mut wait = Duration::ZERO;
    loop {
        // Nothing is to be done until somebody wants something.
        let message = if wanted { inbox.recv_timeout(wait) } else { inbox.recv().map_err(Into::into) };
        let request = match message {
            Ok(ToTeam::LookAt(at, want)) => {
                (host, wanted, remote, wait) = (at, want, None, Duration::ZERO);
                continue;
            }
            Ok(ToTeam::Want(want)) => {
                (wanted, remote, wait) = (want, None, Duration::ZERO);
                enter(shared, &host, changed, |view| {
                    view.teams[team.index()] = Team { wanted, ..Team::default() };
                });
                continue;
            }
            Ok(ToTeam::Request(request)) => request,
            Err(RecvTimeoutError::Timeout) => rcon::Request::Ping,
            Err(RecvTimeoutError::Disconnected) => return,
        };
        if remote.is_none() {
            if request != rcon::Request::Ping {
                // Too late, as above.
                continue;
            }
            match Remote::connect(&host, port, team, CONNECT) {
                Ok(connected) => remote = Some(connected),
                Err(error) => {
                    enter(shared, &host, changed, |view| view.teams[team.index()].peer = lost(&error));
                    wait = RETRY;
                    continue;
                }
            }
        }
        let Some(connected) = &mut remote else { continue };
        let answer = connected.ask(request);
        wait = PING;
        if answer.is_err() {
            (remote, wait) = (None, RETRY);
        }
        enter(shared, &host, changed, |view| {
            let team = &mut view.teams[team.index()];
            team.peer = Peer { connected: true, problem: String::new() };
            match answer {
                Ok(Reply::Done(state)) => {
                    team.state = state;
                    if request != rcon::Request::Ping {
                        team.refusal.clear();
                    }
                }
                Ok(Reply::Refused(why)) => team.refusal = why,
                Err(error) => team.peer = lost(&error),
            }
        });
        if remote.is_some() && request != rcon::Request::Ping {
            // The answer has the state from before the request was carried out.
            wait = Duration::from_millis(30);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Read as _, Write as _};
    use std::net::{Ipv4Addr, TcpListener};

    use base::msg::raw::Stage;
    use io::gc::Game;

    use super::*;

    fn wait(link: &Link, what: &str, until: impl Fn(&View) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !until(&link.view()) {
            assert!(Instant::now() < deadline, "not {what}: {:?}", link.view());
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn listener() -> (TcpListener, u16) {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        (listener, port)
    }

    /// A port where nobody listens.
    fn nowhere() -> u16 {
        listener().1
    }

    #[test]
    fn a_match_is_shown_told_and_missed_when_it_is_gone() {
        let (listener, port) = listener();
        let server = std::thread::spawn(move || {
            let mut stream = listener.accept().unwrap().0;
            stream.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
            let _ = stream.read(&mut [0; 1024]).unwrap();
            stream
                .write_all(b"HTTP/1.1 101 ok\r\nSec-WebSocket-Accept: s3pPLMBiTxaQ9kYGzzhZRbK+xOo=\r\n\r\n")
                .unwrap();
            let state = r#"{"matchState":{"stage":"POST_GAME","gameState":{"type":"HALT"}}}"#;
            stream.write_all(&[0x81, state.len() as u8]).unwrap();
            stream.write_all(state.as_bytes()).unwrap();
            let mut said = Vec::new();
            while said.len() < 2 {
                let mut head = [0; 6];
                stream.read_exact(&mut head).unwrap();
                let mut payload = vec![0; usize::from(head[1] & 0x7f)];
                stream.read_exact(&mut payload).unwrap();
                if head[0] == 0x81 {
                    let text = payload.iter().zip(head[2..].iter().cycle()).map(|(byte, mask)| byte ^ mask);
                    said.push(String::from_utf8(text.collect()).unwrap());
                } else {
                    stream.write_all(&[0x8a, 0]).unwrap();
                }
            }
            said
        });
        let link = Link::on_ports("", port, nowhere(), || {}).unwrap();
        link.halt_first();
        link.look_at(HERE);
        link.halt_first();
        wait(&link, "connected", |view| view.page.connected);
        assert_eq!(link.view().state.stage, Some(Stage::PostGame));
        assert_eq!(link.view().state.game, Some(Game::Halt));
        link.send(Request::Command(Command::Stop));
        let said = server.join().unwrap();
        assert!(said[0].contains("HALT") && said[1].contains("STOP"), "{said:?}");
        wait(&link, "missed", |view| !view.page.connected);
    }

    #[test]
    fn this_window_speaks_for_the_teams_only_where_it_should() {
        let (listener, port) = listener();
        listener.set_nonblocking(true).unwrap();
        let link = Link::on_ports("127.0.0.1", nowhere(), port, || {}).unwrap();
        let deadline = Instant::now() + Duration::from_secs(20);
        // Kept open, as nothing more is said to them.
        let mut came = Vec::new();
        while came.len() < 2 {
            assert!(Instant::now() < deadline, "only {} of the teams came", came.len());
            came.extend(listener.accept().ok());
            std::thread::sleep(Duration::from_millis(5));
        }
        // The name of nothing.
        link.look_at("tyr.invalid");
        assert!(link.view().teams.iter().all(|team| !team.wanted));
        link.want(TeamColor::Blue, true);
        assert!(link.view().teams[TeamColor::Blue.index()].wanted);
        wait(&link, "looked up", |view| !view.teams[TeamColor::Blue.index()].peer.problem.is_empty());
        assert_eq!(link.view().teams[TeamColor::Yellow.index()], Team::default());
    }

    #[test]
    fn what_was_said_to_another_host_is_not_shown() {
        let shared = Mutex::new(View { host: "new".into(), ..View::default() });
        let connected = |view: &mut View| view.page.connected = true;
        enter(&shared, "old", &|| panic!("nothing changed"), connected);
        assert!(!lock(&shared).page.connected);
        enter(&shared, "new", &|| {}, connected);
        assert!(lock(&shared).page.connected);
        assert!(is_here("127.0.1.1") && is_here("LocalHost") && !is_here("192.168.1.5"));
    }
}
