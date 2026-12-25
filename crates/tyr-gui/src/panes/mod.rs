//! The panes of the dock and what each of them is given to work with.
//!
//! A pane is a module with a `State` of plain data and a function
//! `ui(ui, cx, state)`. It reads the session through [`Cx`], moves through time only
//! through [`Cx::transport`], and asks for anything outside itself with an [`Action`].

use std::path::{Path, PathBuf};
use std::sync::Arc;

use base::{TeamColor, Timestamp};
use eframe::glow;
use record::reader::{Reader, State as SessionState, StreamId};

use crate::index::Index;
use crate::sites::SiteFilter;
use crate::transport::Transport;
use crate::widgets::centred_note;

pub mod config;
pub mod field;
pub mod filter;
pub mod inspector;
pub mod logs;
pub mod plots;
pub mod sessions;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Pane {
    Field,
    Plots,
    Logs,
    Filter,
    Config,
    Inspector,
    Sessions,
}

impl Pane {
    pub const ALL: [Self; 7] =
        [Self::Field, Self::Plots, Self::Logs, Self::Filter, Self::Config, Self::Inspector, Self::Sessions];

    pub fn title(self) -> &'static str {
        match self {
            Self::Field => "Field",
            Self::Plots => "Plots",
            Self::Logs => "Logs",
            Self::Filter => "Filter",
            Self::Config => "Config",
            Self::Inspector => "Inspector",
            Self::Sessions => "Sessions",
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
}

pub struct Cx<'a> {
    /// `None` while no session is open.
    pub session: Option<Session<'a>>,
    pub transport: &'a mut Transport,
    /// The stream whose ticks the step keys go by. `None` steps by the first stream.
    pub step_by: &'a mut Option<(u8, Option<TeamColor>)>,
    pub sites: &'a mut SiteFilter,
    pub actions: &'a mut Vec<Action>,
    /// For the field renderer.
    pub gl: Option<&'a Arc<glow::Context>>,
    /// The directory whose sessions the sessions pane lists.
    pub root: &'a Path,
}

/// A stream that has not ticked for this long before the cursor is shown as stale: its
/// last drawings fade and its name turns red.
pub const STALE: base::Duration = base::Duration::from_millis(250);
/// And after this long its drawings are not shown at all.
pub const GONE: base::Duration = base::Duration::from_millis(2000);

/// What every pane shows while there is nothing to show.
pub fn no_session(ui: &mut egui::Ui) {
    let rect = ui.available_rect_before_wrap();
    centred_note(ui, rect, "No session open. Pick one in Sessions, or File > Open.");
}
