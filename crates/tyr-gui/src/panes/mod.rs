//! The panes of the dock and what each of them is given to work with.
//!
//! A pane is a module with a `State` of plain data and a function
//! `ui(ui, cx, state)`. It reads the session through [`Cx`], moves through time only
//! through [`Cx::transport`], tells the running stack what to do only through [`Cx::stack`],
//! and asks for anything else outside itself with an [`Action`].

use std::path::{Path, PathBuf};
use std::sync::Arc;

use base::msg::Manual;
use base::msg::control::{Holder, Request, Status};
use base::{RobotId, TeamColor, Timestamp, Vec2};
use eframe::glow;
use io::sim_control::Order;
use record::reader::{Reader, State as SessionState, StreamId};

use crate::cfg::Recorded;
use crate::gamepad;
use crate::index::Index;
use crate::link::Link;
use crate::ops::TeamOps;
use crate::sites::{SiteFilter, Switched};
use crate::transport::{Mode, Transport};
use crate::widgets::{centred_note, icons};

pub mod config;
pub mod field;
pub mod filter;
pub mod gc;
pub mod inspector;
pub mod logs;
pub mod plays;
pub mod plots;
pub mod robots;
pub mod sessions;
pub mod simulator;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Pane {
    Field,
    Plots,
    Logs,
    Filter,
    Config,
    Inspector,
    Sessions,
    Robots,
    Plays,
    Simulator,
    GameController,
}

impl Pane {
    pub const ALL: [Self; 11] = [
        Self::Field,
        Self::Plots,
        Self::Logs,
        Self::Filter,
        Self::Config,
        Self::Inspector,
        Self::Sessions,
        Self::Robots,
        Self::Plays,
        Self::Simulator,
        Self::GameController,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Self::Field => "Field",
            Self::Plots => "Plots",
            Self::Logs => "Logs",
            Self::Filter => "Filter",
            Self::Config => "Config",
            Self::Inspector => "Inspector",
            Self::Sessions => "Sessions",
            Self::Robots => "Robots",
            Self::Plays => "Plays",
            Self::Simulator => "Simulator",
            Self::GameController => "Game controller",
        }
    }

    pub fn icon(self) -> &'static str {
        match self {
            Self::Field => icons::FIELD,
            Self::Plots => icons::PLOTS,
            Self::Logs => icons::LOGS,
            Self::Filter => icons::FILTER,
            Self::Config => icons::CONFIG,
            Self::Inspector => icons::INSPECTOR,
            Self::Sessions => icons::SESSIONS,
            Self::Robots => icons::ROBOTS,
            Self::Plays => icons::PLAYS,
            Self::Simulator => icons::SIMULATOR,
            Self::GameController => icons::GAME_CONTROLLER,
        }
    }

    /// The name in the settings file.
    pub fn key(self) -> &'static str {
        match self {
            Self::Field => "field",
            Self::Plots => "plots",
            Self::Logs => "logs",
            Self::Filter => "filter",
            Self::Config => "config",
            Self::Inspector => "inspector",
            Self::Sessions => "sessions",
            Self::Robots => "robots",
            Self::Plays => "plays",
            Self::Simulator => "simulator",
            Self::GameController => "game_controller",
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|pane| pane.key() == key)
    }
}

/// The state of every pane. Plain data: what should survive a restart is written by each
/// pane's `save` and read back by its `load`.
#[derive(Default)]
pub struct Panes {
    pub field: field::State,
    pub plots: plots::State,
    pub logs: logs::State,
    pub filter: filter::State,
    pub config: config::State,
    pub inspector: inspector::State,
    pub sessions: sessions::State,
    pub robots: robots::State,
    pub plays: plays::State,
    pub simulator: simulator::State,
    pub gc: gc::State,
}

/// The open session, as a pane sees it for one frame.
#[derive(Clone, Copy)]
pub struct Session<'a> {
    /// Another number for every session that is opened, the same directory again included.
    /// A pane that keeps something it worked out from a session keeps this beside it.
    pub serial: u64,
    pub reader: &'a Reader,
    pub index: &'a Index,
    pub name: &'a str,
    pub dir: &'a Path,
    pub state: SessionState,
    /// The first and the newest timestamp.
    pub range: (Timestamp, Timestamp),
    /// What the times on the screen count from: the start of the session, or for a replay that of the
    /// original, so that a moment reads the same in both.
    pub zero: Timestamp,
}

/// A tick of one stream as it relates to a moment.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TickAt {
    /// The tick's record number.
    pub record: u64,
    pub start: Timestamp,
}

impl Session<'_> {
    /// The last tick of a stream that started at or before `time`: what the module had
    /// last said at that moment.
    pub fn tick_at(&self, module: u8, team: Option<TeamColor>, time: Timestamp) -> Option<TickAt> {
        let record = self.reader.at(StreamId::tick(module, team), time)?;
        let start = self.reader.get(record).ok()?.time;
        Some(TickAt { record, start })
    }

    pub fn is_live(&self) -> bool {
        self.state == SessionState::Live
    }
}

/// What a pane asks the app to do after the frame.
#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    /// Open the session in this directory.
    Open(PathBuf),
    Close,
    /// List the sessions of this directory in the sessions pane.
    SetRoot(PathBuf),
    /// Ask for a session or a directory of sessions with the system's folder dialog.
    PickFolder,
    /// Bring a pane to the front.
    Focus(Pane),
    /// Show a call site in the filter pane.
    RevealSite(u32),
    /// Replay the session from the cursor on, see [`crate::replay`].
    Replay,
    /// Show the original instead of its replay, or the other way round.
    SwitchReplay,
}

/// The running stack, as a pane sees it for one frame.
pub struct Stack<'a> {
    pub link: Option<&'a Link>,
    pub connected: bool,
    /// The newest status. `None` without a stack, and for a moment after it was found.
    pub status: Option<Status>,
    /// The session on the screen is the one the stack is recording and the cursor follows
    /// it, so what is shown is what is happening. A control that acts on what is shown, such
    /// as sending a robot to a point of the field, is offered only then.
    pub live: bool,
    /// The stack is the one a demo plays inside this window: no robot hears it.
    pub demo: bool,
    /// The robots held by hand and their orders. A pane changes it; the window repeats it to
    /// the stack for as long as it is drawn, and shows it whichever pane is in front.
    pub held: &'a mut Manual,
    /// Robots that the stack has as held by hand and this window does not hold: a window
    /// that is gone left them, or another one has them. All are of one team. While there are any,
    /// no single robot can be taken here: they are taken over or given back first, so that none
    /// of them drives off without somebody meaning it to.
    pub elsewhere: &'a [Robot],
    /// Who commands the robots that are held by hand, as the stack sees it. `None` until the
    /// stack has said it.
    pub holder: Option<Holder>,
}

impl<'a> Stack<'a> {
    /// No stack: what a pane sees of a recording that nobody is writing.
    pub fn none(held: &'a mut Manual) -> Self {
        Self {
            link: None,
            connected: false,
            status: None,
            live: false,
            demo: false,
            held,
            elsewhere: &[],
            holder: None,
        }
    }

    /// Sends `request` at once. A refusal is shown by the window.
    pub fn send(&self, request: Request) {
        if let Some(link) = self.link {
            link.send(request);
        }
    }
}

/// The simulator, as a pane sees it for one frame.
#[derive(Default)]
pub struct Simulator<'a> {
    pub link: Option<&'a crate::simulator::Link>,
    pub view: crate::simulator::View,
}

impl Simulator<'_> {
    /// Sends `order` at once. A refusal is shown by the window.
    pub fn send(&self, order: Order) {
        if let Some(link) = self.link {
            link.send(order);
        }
    }
}

/// One robot of either team.
pub type Robot = (TeamColor, RobotId);

/// Which point of an order by hand a click on the field gives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PointOf {
    Target,
    Facing,
    Aim,
}

/// A point that is asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Want {
    /// For the order by hand of a robot.
    Order(Robot, PointOf),
    /// Where the simulator puts the ball.
    Ball,
    /// Where the simulator puts a robot.
    Robot(Robot),
    /// Where the game controller has the ball placed.
    Placement,
}

impl Want {
    /// `target of blue 3`.
    pub fn label(&self) -> String {
        let (what, (team, id)) = match *self {
            Self::Order(robot, PointOf::Target) => ("target of", robot),
            Self::Order(robot, PointOf::Facing) => ("point to face for", robot),
            Self::Order(robot, PointOf::Aim) => ("point to aim at for", robot),
            Self::Ball => return "new place of the ball".into(),
            Self::Placement => return "point for the ball placement".into(),
            Self::Robot(robot) => ("new place of", robot),
        };
        format!("{what} {team} {id}")
    }
}

/// How a pane gets a point from the field: it says what it wants, and the next click on the
/// field answers. Esc or a click with the right button takes the question back.
#[derive(Default, Debug)]
pub struct Pick {
    pub want: Option<Want>,
    /// The answer, in mm in the world frame, until the pane that asked takes it.
    pub got: Option<(Want, Vec2)>,
}

pub struct Cx<'a> {
    /// `None` while no session is open.
    pub session: Option<Session<'a>>,
    pub stack: Stack<'a>,
    pub simulator: Simulator<'a>,
    pub transport: &'a mut Transport,
    /// What the shell recorded about people and robots at the cursor, by [`TeamColor::index`].
    pub ops: &'a [TeamOps; 2],
    /// The configuration the session recorded, as it was at the cursor.
    pub config: &'a Recorded,
    /// The one robot that is chosen in the whole window.
    pub selected: &'a mut Option<Robot>,
    pub pick: &'a mut Pick,
    pub gamepad: &'a gamepad::View,
    /// The stream whose ticks the step keys go by. `None` steps by the first stream.
    pub step_by: &'a mut Option<(u8, Option<TeamColor>)>,
    pub sites: &'a mut SiteFilter,
    /// Which debug sites the stack records against what their code declares, at the cursor.
    pub switched: &'a Switched,
    pub actions: &'a mut Vec<Action>,
    /// For the field renderer.
    pub gl: Option<&'a Arc<glow::Context>>,
    /// The directory whose sessions the sessions pane lists.
    pub root: &'a Path,
}

impl Cx<'_> {
    /// The text at `path` of the config that the stack runs with. `None` while the screen does not show
    /// what a stack does. An edit of an entry that needs a restart is not in it before that.
    pub fn running(&self, path: &str) -> Option<&str> {
        self.config.running(path).filter(|_| self.stack.live)?.value.as_str()
    }

    /// Why nothing that acts on what is shown can be used at the moment, for a person to
    /// read. `None` when it can: [`Stack::live`].
    pub fn why_not_live(&self) -> Option<&'static str> {
        if self.stack.live {
            return None;
        }
        let live = self.session.is_some_and(|session| session.is_live());
        Some(match self.stack.status {
            _ if !self.stack.connected => "No stack is connected.",
            None => "The stack has not said yet what it does.",
            Some(status) if status.session.is_empty() => {
                "The stack is not recording, so the screen cannot show what it does."
            }
            Some(_) if live && self.transport.mode != Mode::Follow => {
                "The view is behind live. Press L to follow."
            }
            Some(_) => "The screen shows a recording and not the running stack.",
        })
    }
}

/// A stream that has not ticked for this long before the cursor is shown as stale: its
/// last drawings fade and its name turns red.
pub const STALE: base::Duration = base::Duration::from_millis(250);
/// And after this long its drawings are not shown at all.
pub const GONE: base::Duration = base::Duration::from_millis(2000);

/// Asks for a point of the field, or takes the question back. The click there is the order.
pub fn pick_button(ui: &mut egui::Ui, cx: &mut Cx<'_>, want: Want, color: egui::Color32) {
    let waits = cx.pick.want == Some(want);
    let text = if waits { "Click on the field..." } else { "Put on the field" };
    let button = egui::Button::new(egui::RichText::new(text).color(color)).selected(waits);
    // As wide with either text.
    let button = button.min_size(egui::vec2(140.0, 0.0));
    let button = ui.add_enabled(cx.session.is_some(), button);
    let button = button.on_disabled_hover_text("There is no field to click on: no session is open");
    if button.on_hover_text("With the next click on the field").clicked() {
        cx.pick.want = (!waits).then_some(want);
        cx.actions.push(Action::Focus(Pane::Field));
    }
}

/// What every pane shows while there is nothing to show.
pub fn no_session(ui: &mut egui::Ui) {
    let rect = ui.available_rect_before_wrap();
    centred_note(ui, rect, "No session open. Pick one in Sessions, or File > Open.");
}
