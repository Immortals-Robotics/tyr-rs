//! The window: a menu and status line at the top, the timeline at the bottom, the dock of
//! panes between them. It owns the open session, the one time cursor and the connection to
//! the running stack.

use std::cmp::Ordering;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver};
use std::time::Instant;

use base::msg::Manual;
use base::{Duration, TeamColor};
use eframe::glow;
use egui::containers::menu::{MenuButton, MenuConfig};
use egui::{Color32, Key, Modifiers, RichText, Ui};
use egui_tiles::{Tile, TileId, Tiles, Tree, UiResponse};
use record::reader::State as SessionState;
use toml_edit::{DocumentMut, Item, Table};

use crate::cfg::Recorded;
use crate::controls::{self, Notices};
use crate::demo;
use crate::gamepad::Gamepad;
use crate::link::{Hold, Link, View};
use crate::ops::{self, Owner, TeamOps};
use crate::panes::{self, Action, Cx, Pane, Panes, Pick, Robot, STALE, Session, Stack, Want};
use crate::sites::{SiteFilter, Switched};
use crate::source::Source;
use crate::transport::{Mode, Transport};
use crate::widgets::icons;
use crate::{layout, settings, timefmt, timeline};

pub struct App {
    source: Option<Source>,
    /// Why the last session could not be opened.
    problem: Option<String>,
    transport: Transport,
    step_by: Option<(u8, Option<TeamColor>)>,
    sites: SiteFilter,
    switched: Switched,
    tree: Tree<Pane>,
    panes: Panes,
    timeline: timeline::State,
    actions: Vec<Action>,
    /// The directory whose sessions are listed.
    root: PathBuf,
    /// The folder dialog that is open, if any; it answers from its own thread.
    picking: Option<Receiver<Option<PathBuf>>>,
    /// A demo session that is being written, by a made-up stack that the link is to then.
    demo: Option<demo::Live>,
    gl: Option<Arc<glow::Context>>,
    /// The port a real stack is looked for on.
    port: u16,
    /// `None` when its thread could not be started.
    link: Option<Link>,
    gamepad: Gamepad,
    mine: Mine,
    /// The robot that is chosen, in the field or in the robots pane.
    selected: Option<Robot>,
    /// A point of the field that the robots pane asks for.
    pick: Pick,
    ops: ops::Cache,
    /// The configuration of the open session at the cursor, for every pane.
    config: Recorded,
    /// The recording directory the stack last reported, to notice when it starts another.
    stack_session: String,
    /// The [`View::epoch`] that `held` was decided in.
    epoch: u64,
    /// When the stack that is connected last gave every held robot back for this window.
    gave_back: Option<base::Timestamp>,
    /// The point of the field that is asked for, and since when.
    pick_asked: Option<(Want, Instant)>,
    row: controls::Row,
    live_dir: SameDir,
    /// A text was being typed or a menu was open at the end of the last frame. egui lets go
    /// of both before the frame in which Esc reaches the window, and that Esc is not ours.
    busy: bool,
    notices: Notices,
}

/// How often the window is drawn at least while it holds robots: often enough that the
/// link never finds the orders stale.
const HOLD_FRAME: std::time::Duration = std::time::Duration::from_millis(30);
/// A question for a point of the field is taken back after this long. While it is open Esc
/// answers it and does not stop, which nobody remembers minutes later.
const PICK_TIME: std::time::Duration = std::time::Duration::from_secs(20);
/// For this long after this window let a robot go, the recording may still show it held.
const RECORDING_LAG: std::time::Duration = std::time::Duration::from_millis(500);

/// What to open at the start.
pub enum Start {
    Nothing,
    /// A session, or a directory of sessions.
    Path(PathBuf),
    /// A generated session that keeps growing, as a running stack's does.
    Demo,
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>, start: Start, port: u16) -> Self {
        let saved = cc.storage.and_then(|storage| storage.get_string(settings::KEY));
        let doc: DocumentMut = saved.and_then(|text| text.parse().ok()).unwrap_or_default();
        let table = |name: &str| settings::table(&doc, name);
        let app_table = table("app");
        let mut app = Self {
            source: None,
            problem: None,
            transport: Transport::default(),
            step_by: None,
            sites: SiteFilter::load(&table("sites")),
            switched: Switched::default(),
            tree: layout::load(&table("layout")),
            panes: Panes {
                field: panes::field::load(&table(Pane::Field.key())),
                plots: panes::plots::load(&table(Pane::Plots.key())),
                logs: panes::logs::load(&table(Pane::Logs.key())),
                filter: panes::filter::load(&table(Pane::Filter.key())),
                config: panes::config::load(&table(Pane::Config.key())),
                inspector: panes::inspector::load(&table(Pane::Inspector.key())),
                sessions: panes::sessions::load(&table(Pane::Sessions.key())),
                robots: panes::robots::load(&table(Pane::Robots.key())),
                plays: panes::plays::load(&table(Pane::Plays.key())),
            },
            timeline: timeline::State::default(),
            actions: Vec::new(),
            root: settings::get_str(&app_table, "root")
                .map_or_else(|| PathBuf::from("sessions"), PathBuf::from),
            picking: None,
            demo: None,
            gl: cc.gl.clone(),
            port,
            link: None,
            gamepad: Gamepad::start(&cc.egui_ctx),
            mine: Mine::default(),
            selected: None,
            pick: Pick::default(),
            ops: ops::Cache::default(),
            config: Recorded::default(),
            stack_session: String::new(),
            epoch: 0,
            gave_back: None,
            pick_asked: None,
            row: controls::Row::default(),
            live_dir: SameDir::default(),
            busy: false,
            notices: Notices::default(),
        };
        app.connect(port, &cc.egui_ctx);
        app.transport.speed = settings::get_f32(&app_table, "speed").unwrap_or(1.0).clamp(0.1, 10.0);
        match start {
            Start::Nothing => {}
            Start::Path(path) => app.open_path(&path, &cc.egui_ctx),
            Start::Demo => app.open_demo(&cc.egui_ctx),
        }
        app
    }

    /// Opens `path` if it is a session; otherwise lists the sessions in it.
    fn open_path(&mut self, path: &Path, ctx: &egui::Context) {
        if path.join("000000.seg").exists() {
            self.open(path, ctx);
        } else {
            self.root = path.to_path_buf();
            layout::focus(&mut self.tree, Pane::Sessions);
        }
    }

    fn open(&mut self, dir: &Path, ctx: &egui::Context) {
        let ctx = ctx.clone();
        match Source::open(dir, move || ctx.request_repaint()) {
            Ok(source) => {
                self.transport.open(source.range(), source.is_live());
                self.step_by = None;
                self.source = Some(source);
                self.problem = None;
            }
            Err(error) => self.problem = Some(format!("Cannot open {}: {error}", dir.display())),
        }
    }

    /// Starts a demo, which plays the stack too, on a port of its own. From then on the
    /// stop and every other control go to that one, and the top bar says so. The menu does
    /// not offer this while a real stack is connected.
    fn open_demo(&mut self, ctx: &egui::Context) {
        // The session being shown goes first: on Windows its files cannot be replaced
        // while they are mapped.
        self.source = None;
        self.demo = None;
        match demo::start_live() {
            Ok(live) => {
                self.open(&live.dir.clone(), ctx);
                self.connect(live.port, ctx);
                self.demo = Some(live);
            }
            Err(error) => self.problem = Some(format!("Cannot write a demo session: {error}")),
        }
    }

    /// Ends the demo and looks for a real stack again.
    fn close_demo(&mut self, ctx: &egui::Context) {
        self.source = None;
        self.demo = None;
        self.connect(self.port, ctx);
    }

    /// Looks for a stack on `port` from now on, and forgets the one before.
    fn connect(&mut self, port: u16, ctx: &egui::Context) {
        self.link = None;
        self.mine.lose();
        self.stack_session.clear();
        match self.gamepad.link(port, ctx) {
            Ok(link) => self.link = Some(link),
            Err(error) => self.problem = Some(format!("Cannot start the connection to the stack: {error}")),
        }
    }

    /// Takes in what the link has learnt since the last frame.
    fn poll_stack(&mut self, ctx: &egui::Context) -> View {
        let Some(link) = &self.link else { return View::default() };
        let view = link.view();
        self.notices.add(link.take_refusals());
        if let Some(due) = self.notices.expire() {
            ctx.request_repaint_after(due);
        }
        if !view.connected || view.epoch != self.epoch {
            // A stack that comes back is not handed robots it never heard of, also when this
            // window was not drawn while it was away. And one that refused the orders is not
            // asked again until somebody takes a robot anew.
            if !self.mine.held.orders.is_empty() {
                let team = self.mine.held.team;
                self.notices.say(format!(
                    "This window does not hold {} any more: its connection to the stack ended, or \
                     the stack refused the orders. The top row shows who is held now.",
                    controls::names(self.mine.held.orders.ids().map(|id| (team, id)))
                ));
            }
            self.mine.lose();
            self.epoch = view.epoch;
        }
        self.gave_back = self.gave_back.max(view.gave_back);
        let session = view.status.map(|status| status.session.as_str().to_string()).unwrap_or_default();
        if view.status.is_some() && session != self.stack_session {
            // The stack has begun a recording. It is shown unless the screen has a recording
            // that somebody chose to look at instead.
            let dir = Path::new(&session);
            let showing = |source: &Source| same_dir(&source.dir, dir);
            let watching = self.source.as_ref().is_none_or(|source| {
                source.is_live() || same_dir(&source.dir, Path::new(&self.stack_session))
            });
            if !session.is_empty() && watching && !self.source.as_ref().is_some_and(showing) {
                self.open(dir, ctx);
            }
            self.stack_session = session;
            // Another run of the stack, with a clock of its own.
            self.gave_back = None;
        }
        view
    }

    /// Repeats the held robots to the stack. Once per frame, after the panes had their say.
    fn hold(&mut self, ctx: &egui::Context) {
        let Some(link) = &self.link else { return };
        if !self.mine.renew(link, self.epoch) {
            // The top row was drawn before this and still shows them as this window's.
            ctx.request_repaint();
            self.notices.say(
                "This window was not drawn for a moment, so the robots held by hand are halted. \
                 Take them over again, or give them back to the AI, in the top row."
                    .into(),
            );
        }
        if self.mine.holding {
            ctx.request_repaint_after(HOLD_FRAME);
        }
    }

    /// Takes back a question for a point of the field that nobody answered for [`PICK_TIME`].
    fn expire_pick(&mut self, ctx: &egui::Context) {
        if let Some(left) = expire_pick(&mut self.pick.want, &mut self.pick_asked, Instant::now()) {
            ctx.request_repaint_after(left);
        }
    }

    fn pick_folder(&mut self, ctx: &egui::Context) {
        if self.picking.is_some() {
            return;
        }
        let (sender, receiver) = mpsc::channel();
        let dialog = rfd::AsyncFileDialog::new().set_title("Open a session or a directory of sessions");
        let dialog = if self.root.is_dir() { dialog.set_directory(&self.root) } else { dialog };
        let ctx = ctx.clone();
        // The dialog is a future so that it can be shown from any thread on every system.
        // Nothing else runs on this thread, so waiting for it by parking is enough.
        let spawned = std::thread::Builder::new().name("dialog".into()).spawn(move || {
            let picked = crate::block_on(dialog.pick_folder());
            // The window may be gone by now; then nobody is asking any more.
            let _ = sender.send(picked.map(|folder| folder.path().to_path_buf()));
            ctx.request_repaint();
        });
        match spawned {
            Ok(_) => self.picking = Some(receiver),
            Err(error) => self.problem = Some(format!("Cannot show a dialog: {error}")),
        }
    }

    fn run_actions(&mut self, ctx: &egui::Context) {
        for action in std::mem::take(&mut self.actions) {
            match action {
                Action::Open(dir) => self.open(&dir, ctx),
                Action::Close => self.source = None,
                Action::SetRoot(root) => self.root = root,
                Action::PickFolder => self.pick_folder(ctx),
                Action::Focus(pane) => layout::focus(&mut self.tree, pane),
                Action::RevealSite(site) => {
                    panes::filter::reveal(&mut self.panes.filter, site);
                    layout::focus(&mut self.tree, Pane::Filter);
                }
            }
        }
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        if let Some(picked) = self.picking.as_ref().and_then(|picking| picking.try_recv().ok()) {
            self.picking = None;
            if let Some(path) = picked {
                self.open_path(&path, &ctx);
            }
        }

        if let Some(source) = &mut self.source {
            source.poll();
            let wall = f64::from(ctx.input(|input| input.stable_dt)).min(0.1);
            self.transport.advance(wall, source.range(), source.is_live());
            if self.transport.is_moving(source.is_live()) {
                ctx.request_repaint();
            }
        }

        let view = self.poll_stack(&ctx);
        let gamepad = self.gamepad.view();
        let mut menu = Menu::default();
        {
            // The index is locked for the frame; the worker waits with its next batch.
            let index = self.source.as_ref().map(Source::index);
            let session = self.source.as_ref().zip(index.as_deref()).map(|(source, index)| Session {
                serial: source.serial,
                reader: &source.reader,
                index,
                name: &source.name,
                dir: &source.dir,
                state: source.state,
                range: source.range(),
            });
            let stack_dir = view.status.as_ref().map(|status| Path::new(status.session.as_str()));
            let live = view.connected
                && self.transport.mode == Mode::Follow
                && session.zip(stack_dir).is_some_and(|(session, dir)| {
                    session.is_live() && !dir.as_os_str().is_empty() && self.live_dir.ask(session.dir, dir)
                });
            let ops = self.ops.update(session.as_ref(), self.transport.cursor);
            self.switched.update(session.as_ref(), self.transport.cursor);
            if let Some(session) = &session
                && self.config.update(session.reader, session.serial, self.transport.cursor)
            {
                ctx.request_repaint();
            }
            if let Some(status) = view.status.filter(|_| live) {
                self.config.note_status(status.config_pending, status.config_version);
            }
            let ignores_halt = live
                && self
                    .config
                    .value(panes::robots::IGNORES_HALT)
                    .is_some_and(|value| value.value.as_bool() == Some(true));
            if self.mine.released.update(&self.mine.held, Instant::now()) {
                ctx.request_repaint_after(RECORDING_LAG);
            }
            let mut elsewhere = Vec::new();
            if live {
                elsewhere = held_elsewhere(ops, &self.mine.held, self.transport.cursor, self.gave_back);
                elsewhere.retain(|robot| !self.mine.released.has(*robot));
            }
            let stack = Stack {
                link: self.link.as_ref(),
                connected: view.connected,
                status: view.status,
                live,
                demo: self.demo.is_some(),
                held: &mut self.mine.held,
                elsewhere: &elsewhere,
            };
            let mut cx = Cx {
                session,
                stack,
                transport: &mut self.transport,
                ops,
                config: &self.config,
                selected: &mut self.selected,
                pick: &mut self.pick,
                gamepad: &gamepad,
                step_by: &mut self.step_by,
                sites: &mut self.sites,
                switched: &self.switched,
                actions: &mut self.actions,
                gl: self.gl.as_ref(),
                root: &self.root,
            };
            if !ctx.egui_wants_keyboard_input() {
                shortcuts(&ctx, &mut cx, &mut menu);
            }
            if !self.busy {
                // Before the emergency stop, which has the same key.
                pick_keys(&ctx, cx.pick);
            }
            if controls::stop_key(&ctx, cx.stack.link.is_some(), self.busy) {
                cx.stack.send(base::msg::control::Request::Stop);
            }
            let (mut notices_top, mut take_over) = (0.0, false);
            egui::Panel::top("top").show(ui, |ui| {
                egui::MenuBar::new().ui(ui, |ui| {
                    let demo = match (cx.stack.demo, cx.stack.connected) {
                        (true, _) => Demo::Running,
                        (false, true) => Demo::Barred,
                        (false, false) => Demo::Offered,
                    };
                    menu_bar(ui, &mut self.tree, &mut menu, demo);
                    ui.separator();
                    // The stack's controls keep their place at the right end; the status
                    // takes what is left.
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let port = self.link.as_ref().map(|link| link.port);
                        controls::bar(ui, &cx.stack, port, &view.problem);
                        ui.separator();
                        ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                            let problem = self.source.as_ref().and_then(|source| source.problem.as_deref());
                            status(ui, &cx, problem);
                        });
                    });
                });
                let told = controls::Told {
                    problem: self.problem.as_deref(),
                    esc: controls::esc_now(&ctx, self.busy, cx.pick.want.is_some()),
                    ignores_halt,
                    stop_unanswered: view.stop_unanswered,
                };
                take_over = controls::state_row(ui, &mut self.row, &mut cx.stack, &told).1;
                notices_top = ui.max_rect().bottom();
            });
            if take_over {
                panes::robots::take_over(&mut cx, &mut self.panes.robots);
            }
            controls::notices(&ctx, notices_top, &mut self.notices);
            egui::Panel::bottom("timeline")
                .resizable(false)
                .show(ui, |ui| timeline::ui(ui, &mut cx, &mut self.timeline));
            egui::CentralPanel::default().frame(egui::Frame::NONE).show(ui, |ui| {
                self.tree.ui(&mut Dock { cx: &mut cx, panes: &mut self.panes }, ui);
            });
            // Also in a frame in which the pane is not drawn, and before the orders go out.
            panes::robots::settle(&mut cx, &mut self.panes.robots);
            self.busy = controls::busy(&ctx);
        }

        if menu.open {
            self.pick_folder(&ctx);
        }
        self.hold(&ctx);
        self.expire_pick(&ctx);
        if menu.demo {
            self.open_demo(&ctx);
        }
        if menu.close_demo {
            self.close_demo(&ctx);
        }
        if menu.close {
            self.source = None;
        }
        if menu.reset_layout {
            self.tree = layout::default();
        }
        self.run_actions(&ctx);
    }

    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        let mut doc = DocumentMut::new();
        put(&mut doc, "app", |table| {
            table["root"] = toml_edit::value(self.root.display().to_string());
            table["speed"] = toml_edit::value(f64::from(self.transport.speed));
        });
        put(&mut doc, "layout", |table| layout::save(&self.tree, table));
        put(&mut doc, "sites", |table| self.sites.save(table));
        let panes = &self.panes;
        put(&mut doc, Pane::Field.key(), |table| panes::field::save(&panes.field, table));
        put(&mut doc, Pane::Plots.key(), |table| panes::plots::save(&panes.plots, table));
        put(&mut doc, Pane::Logs.key(), |table| panes::logs::save(&panes.logs, table));
        put(&mut doc, Pane::Filter.key(), |table| panes::filter::save(&panes.filter, table));
        put(&mut doc, Pane::Config.key(), |table| panes::config::save(&panes.config, table));
        put(&mut doc, Pane::Inspector.key(), |table| panes::inspector::save(&panes.inspector, table));
        put(&mut doc, Pane::Sessions.key(), |table| panes::sessions::save(&panes.sessions, table));
        put(&mut doc, Pane::Robots.key(), |table| panes::robots::save(&panes.robots, table));
        put(&mut doc, Pane::Plays.key(), |table| panes::plays::save(&panes.plays, table));
        storage.set_string(settings::KEY, doc.to_string());
    }

    fn on_exit(&mut self, gl: Option<&glow::Context>) {
        if let Some(gl) = gl {
            panes::field::destroy(&mut self.panes.field, gl);
        }
    }
}

/// The robots this window holds by hand.
#[derive(Default)]
struct Mine {
    /// Repeated to the stack in every frame. The panes change it.
    held: Manual,
    /// Whether the last frame told the stack about held robots, so that the frame after the
    /// last one is let go still says so.
    holding: bool,
    released: Released,
}

impl Mine {
    /// Forgets the robots without giving them back: the stack goes on taking them for held,
    /// and halts them. So they count as held elsewhere from now on, without exception.
    fn lose(&mut self) {
        self.held.orders.clear();
        self.holding = false;
        self.released = Released::default();
    }

    /// Says to the stack what is held in this frame, and once more after the last robot was
    /// let go. Returns `false` when the orders before had lapsed: the window was not drawn
    /// for so long that the stack halted the robots. Then nothing is said and the robots are
    /// lost. The window does not know what became of them meanwhile, nor whom somebody else
    /// has taken, and orders for its own ones alone would hand those to the AI.
    fn renew(&mut self, link: &Link, epoch: u64) -> bool {
        let any = !self.held.orders.is_empty();
        if (any || self.holding) && link.hold(&self.held, epoch) == Hold::Lapsed {
            self.lose();
            return false;
        }
        self.holding = any;
        true
    }
}

/// Whether two paths name one directory. Paths that cannot be resolved are compared as they
/// are written.
fn same_dir(a: &Path, b: &Path) -> bool {
    let resolved = |path: &Path| std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    a == b || resolved(a) == resolved(b)
}

/// [`same_dir`] for the pair that is asked about in every frame. It asks the file system
/// about once a second, because a path on a network drive can take long to resolve.
struct SameDir {
    a: PathBuf,
    b: PathBuf,
    same: bool,
    asked: Instant,
}

impl Default for SameDir {
    fn default() -> Self {
        Self { a: PathBuf::new(), b: PathBuf::new(), same: false, asked: Instant::now() }
    }
}

impl SameDir {
    fn ask(&mut self, a: &Path, b: &Path) -> bool {
        if self.a != a || self.b != b || self.asked.elapsed() > std::time::Duration::from_secs(1) {
            *self =
                Self { a: a.to_path_buf(), b: b.to_path_buf(), same: same_dir(a, b), asked: Instant::now() };
        }
        self.same
    }
}

/// The robots the recording shows held by hand or on the bench at `cursor` that `held` does
/// not have.
///
/// Two records say it. The orders of a person, as the team's last tick saw them: they stay
/// what they were when the person went away, and so does the record, since a team that
/// nobody plays does not tick. For the same reason nothing is recorded when such robots
/// are given back, so orders from before `gave_back`, when the stack last did that for this
/// window, do not count. And the owner of each robot in the team's last commands, which
/// says nothing about now when it is older than [`STALE`].
///
/// The stack takes orders for one team at a time. When both teams seem to have held robots,
/// the ones of the team that was given orders last are, and the others were let go unseen.
fn held_elsewhere(
    ops: &[TeamOps; 2],
    held: &Manual,
    cursor: base::Timestamp,
    gave_back: Option<base::Timestamp>,
) -> Vec<Robot> {
    let mut teams = [0u16; 2];
    for team in TeamColor::BOTH {
        let fresh =
            |time: base::Timestamp| cursor.as_nanos().saturating_sub(time.as_nanos()) <= STALE.as_nanos();
        let commanded = ops[team.index()].commanded.is_some_and(fresh);
        let ordered = ops[team.index()].ordered > gave_back;
        for id in base::RobotId::all() {
            let robot = &ops[team.index()].robots[id.index()];
            let owned = commanded && matches!(robot.owner, Some(Owner::Manual | Owner::Bench));
            let left = ordered && robot.order.is_some();
            teams[team.index()] |= u16::from(owned || left) << id.index();
        }
    }
    if teams.iter().all(|robots| *robots != 0) {
        match ops[0].ordered.cmp(&ops[1].ordered) {
            Ordering::Less => teams[0] = 0,
            Ordering::Equal => {}
            Ordering::Greater => teams[1] = 0,
        }
    }
    teams[held.team.index()] &= !held.orders.mask();
    let robots = |team: TeamColor| {
        let robots = teams[team.index()];
        base::RobotId::all().filter(move |id| robots & 1 << id.index() != 0).map(move |id| (team, id))
    };
    robots(TeamColor::Blue).chain(robots(TeamColor::Yellow)).collect()
}

/// The robots this window gave back a moment ago. The recording may still show them held for
/// [`RECORDING_LAG`], and that is no news.
#[derive(Default)]
struct Released {
    /// The robots that were held in the frame before.
    before: (TeamColor, u16),
    robots: (TeamColor, u16),
    at: Option<Instant>,
}

impl Released {
    /// Takes in what is held in this frame. Returns whether there are robots that were given
    /// back a moment ago.
    fn update(&mut self, held: &Manual, now: Instant) -> bool {
        if self.at.is_some_and(|at| now.duration_since(at) >= RECORDING_LAG) {
            (self.robots, self.at) = ((held.team, 0), None);
        }
        let (team, before) = self.before;
        self.before = (held.team, held.orders.mask());
        let gone = if held.team == team { before & !held.orders.mask() } else { before };
        if gone != 0 {
            let still = if self.robots.0 == team { self.robots.1 } else { 0 };
            (self.robots, self.at) = ((team, still | gone), Some(now));
        }
        self.at.is_some()
    }

    fn has(&self, (team, id): Robot) -> bool {
        self.robots.0 == team && self.robots.1 & 1 << id.index() != 0
    }
}

/// Adds the table `name` to the settings, filled by `fill`.
fn put(doc: &mut DocumentMut, name: &str, fill: impl FnOnce(&mut Table)) {
    let mut table = Table::new();
    fill(&mut table);
    doc[name] = Item::Table(table);
}

/// What was chosen in the menu or by a key this frame. Acted on after the frame, when
/// nothing borrows the session any more.
#[derive(Default)]
struct Menu {
    open: bool,
    demo: bool,
    close_demo: bool,
    close: bool,
    reset_layout: bool,
}

/// What the File menu has for the demo.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Demo {
    Offered,
    /// A real stack is connected. A demo would take the stop and every other control away
    /// from it, to a stack that no robot hears.
    Barred,
    Running,
}

fn menu_bar(ui: &mut Ui, tree: &mut Tree<Pane>, menu: &mut Menu, demo: Demo) {
    // A click on an item that is switched off must not close the menu: the click after it
    // would land on whatever the menu covered. So only what an item did closes it.
    let stays = MenuConfig::new().close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside);
    MenuButton::new("File").config(stays).ui(ui, |ui| {
        let before = (menu.open, menu.close, menu.demo, menu.close_demo);
        menu.open |= ui.add(egui::Button::new("Open…").shortcut_text("Ctrl+O")).clicked();
        menu.close |= ui.button("Close the session").clicked();
        ui.separator();
        if demo == Demo::Running {
            menu.close_demo |= ui
                .button("Close the demo")
                .on_hover_text("Ends the made-up stack and looks for a real one again")
                .clicked();
        } else {
            let start = ui.add_enabled(demo == Demo::Offered, egui::Button::new("Start a demo"));
            let start = start.on_hover_text(
                "A made-up session with a made-up stack. STOP and every other control go to that \
                 stack and reach no robot until the demo is closed.",
            );
            let barred = "A stack is connected, and a demo would take STOP away from it. Start \
                          another viewer with --demo instead.";
            menu.demo |= start.on_disabled_hover_text(barred).clicked();
        }
        ui.separator();
        if ui.button("Quit").clicked() {
            ui.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        if before != (menu.open, menu.close, menu.demo, menu.close_demo) {
            ui.close();
        }
    });
    ui.menu_button("View", |ui| {
        for pane in Pane::ALL {
            let mut visible = layout::is_visible(tree, pane);
            if ui.checkbox(&mut visible, pane.title()).changed() {
                if visible { layout::focus(tree, pane) } else { layout::set_visible(tree, pane, false) }
            }
        }
        ui.separator();
        menu.reset_layout |= ui.button("Reset the layout").clicked();
    });
    ui.menu_button("Help", |ui| {
        egui::Grid::new("keys").num_columns(2).show(ui, |ui| {
            for (keys, what) in SHORTCUTS {
                ui.monospace(*keys);
                ui.label(*what);
                ui.end_row();
            }
        });
    });
}

const SHORTCUTS: &[(&str, &str)] = &[
    ("Space", "Play or pause"),
    ("L", "Follow the live session"),
    ("← →", "One tick back or forwards"),
    ("Shift ← →", "One second back or forwards"),
    ("Home End", "The start or the end of the session"),
    ("[ ]", "Play slower or faster"),
    ("Ctrl+O", "Open a session"),
    ("Esc", "Emergency stop of the connected stack. First it leaves a text, a menu or a pick on the field"),
    ("Gamepad Start", "Emergency stop too, whatever the window shows. Try it before you count on it"),
    ("F", "Fit the field to its pane (pointer over the field or the plays)"),
    ("Ctrl+S", "Save the plays (this and the next ones: pointer over the plays)"),
    ("Ctrl+Z Ctrl+Shift+Z", "Undo or redo an edit of the plays"),
    ("Ctrl+D", "Duplicate the play"),
    ("Delete", "Take the selected point out of the play"),
    ("P", "Play or pause the playback of the play"),
];

fn shortcuts(ctx: &egui::Context, cx: &mut Cx<'_>, menu: &mut Menu) {
    let pressed = |modifiers: Modifiers, key: Key| ctx.input_mut(|input| input.consume_key(modifiers, key));
    menu.open |= pressed(Modifiers::COMMAND, Key::O);
    let Some(session) = cx.session else { return };
    let range = session.range;
    if pressed(Modifiers::NONE, Key::Space) {
        cx.transport.toggle(range);
    }
    if pressed(Modifiers::NONE, Key::L) && session.is_live() {
        cx.transport.follow();
    }
    for (key, forward) in [(Key::ArrowLeft, false), (Key::ArrowRight, true)] {
        if pressed(Modifiers::SHIFT, key) {
            let second = Duration::from_secs(if forward { 1 } else { -1 });
            cx.transport.seek((cx.transport.cursor + second).clamp(range.0, range.1));
        }
        if pressed(Modifiers::NONE, key) {
            let stream = step_stream(&session, *cx.step_by);
            cx.transport.step(stream.map_or(&[], |stream| &stream.starts), forward);
        }
    }
    if pressed(Modifiers::NONE, Key::Home) {
        cx.transport.seek(range.0);
    }
    if pressed(Modifiers::NONE, Key::End) {
        cx.transport.seek(range.1);
    }
    for (key, faster) in [(Key::OpenBracket, false), (Key::CloseBracket, true)] {
        if pressed(Modifiers::NONE, key) {
            cx.transport.change_speed(faster);
        }
    }
}

/// Takes back the question `want` when it has been open for [`PICK_TIME`]; `asked` is which
/// one was open at the last call and since when. Returns how long it has left.
fn expire_pick(
    want: &mut Option<Want>,
    asked: &mut Option<(Want, Instant)>,
    now: Instant,
) -> Option<std::time::Duration> {
    if *want != asked.map(|(want, _)| want) {
        *asked = want.map(|want| (want, now));
    }
    let (_, since) = (*asked)?;
    let left = PICK_TIME.checked_sub(now.duration_since(since));
    if left.is_none() {
        (*want, *asked) = (None, None);
    }
    left
}

/// Esc takes back a question for a point of the field, and does nothing else then.
fn pick_keys(ctx: &egui::Context, pick: &mut Pick) {
    let elsewhere = ctx.egui_wants_keyboard_input() || egui::Popup::is_any_open(ctx);
    if pick.want.is_some()
        && !elsewhere
        && ctx.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Escape))
    {
        pick.want = None;
    }
}

/// The stream that stepping goes by: the chosen one, or the first that has ticks.
pub fn step_stream<'a>(
    session: &Session<'a>,
    chosen: Option<(u8, Option<TeamColor>)>,
) -> Option<&'a crate::index::TickStream> {
    let chosen = chosen.and_then(|(module, team)| session.index.stream(module, team));
    chosen.or_else(|| session.index.streams.first())
}

const LIVE: Color32 = Color32::from_rgb(0x4a, 0xde, 0x80);
const BEHIND: Color32 = Color32::from_rgb(0xf5, 0x9e, 0x0b);
const RECORDED: Color32 = Color32::from_rgb(0x60, 0xa5, 0xfa);

/// Always in view: what is being looked at, and how fresh each module's data is at the
/// cursor.
fn status(ui: &mut Ui, cx: &Cx<'_>, problem: Option<&str>) {
    let Some(session) = &cx.session else {
        ui.weak("No session");
        return;
    };
    let behind = session.range.1 - cx.transport.cursor;
    let (color, label) = match (session.state, cx.transport.mode) {
        (SessionState::Live, Mode::Follow) => (LIVE, "LIVE".to_string()),
        (SessionState::Live, _) => (BEHIND, format!("{} BEHIND LIVE", timefmt::span(behind).to_uppercase())),
        (SessionState::Closed, _) => (RECORDED, "RECORDED".to_string()),
        (SessionState::Crashed, _) => (RECORDED, "RECORDED (its writer crashed)".to_string()),
        (SessionState::Damaged, _) => (BEHIND, "RECORDED (damaged)".to_string()),
    };
    let (dot, _) =
        ui.allocate_exact_size(egui::vec2(10.0, ui.spacing().interact_size.y), egui::Sense::hover());
    icons::dot(ui.painter(), dot.center(), color);
    ui.label(RichText::new(label).color(color).strong()).on_hover_text(match problem {
        Some(problem) => format!("{}\n{problem}", session.dir.display()),
        None => session.dir.display().to_string(),
    });
    ui.label(session.name);
    ui.separator();

    let cursor = cx.transport.cursor;
    for stream in &session.index.streams {
        let upto = stream.starts.partition_point(|start| *start <= cursor);
        let name = &stream.name;
        let Some(last) = upto.checked_sub(1).map(|last| stream.starts[last]) else {
            ui.weak(format!("{name} –"));
            continue;
        };
        let age = cursor - last;
        let text = if age > STALE {
            RichText::new(format!("{name} silent for {}", timefmt::span(age)))
                .color(ui.visuals().error_fg_color)
        } else {
            RichText::new(format!("{name} {} Hz", stream.ticks_in_last_second(cursor)))
        };
        let dropped = match (stream.lost, stream.cut) {
            (0, 0) => String::new(),
            (lost, cut) => format!("\n{lost} ticks lost their debug data, {cut} had more than fits"),
        };
        ui.label(text).on_hover_text(format!(
            "{} ticks, the last one {} before the cursor{dropped}",
            stream.starts.len(),
            timefmt::span(age)
        ));
    }
    let index = session.index;
    if !index.complete && index.records_done < index.records_seen && !session.is_live() {
        ui.separator();
        ui.weak(format!("indexing {}%", index.percent_done()))
            .on_hover_text("Logs, plots and markers fill in as the session is read.");
    }
}

/// Shows each pane of the dock and gives it the frame's context.
struct Dock<'a, 'b> {
    cx: &'a mut Cx<'b>,
    panes: &'a mut Panes,
}

impl egui_tiles::Behavior<Pane> for Dock<'_, '_> {
    fn pane_ui(&mut self, ui: &mut Ui, _tile: TileId, pane: &mut Pane) -> UiResponse {
        let margin = if *pane == Pane::Field { 0 } else { 6 };
        egui::Frame::new().inner_margin(margin).show(ui, |ui| match pane {
            Pane::Field => panes::field::ui(ui, self.cx, &mut self.panes.field),
            Pane::Plots => panes::plots::ui(ui, self.cx, &mut self.panes.plots),
            Pane::Logs => panes::logs::ui(ui, self.cx, &mut self.panes.logs),
            Pane::Filter => panes::filter::ui(ui, self.cx, &mut self.panes.filter),
            Pane::Config => panes::config::ui(ui, self.cx, &mut self.panes.config),
            Pane::Inspector => panes::inspector::ui(ui, self.cx, &mut self.panes.inspector),
            Pane::Sessions => panes::sessions::ui(ui, self.cx, &mut self.panes.sessions),
            Pane::Robots => panes::robots::ui(ui, self.cx, &mut self.panes.robots),
            Pane::Plays => panes::plays::ui(ui, self.cx, &mut self.panes.plays),
        });
        UiResponse::None
    }

    fn tab_title_for_pane(&mut self, pane: &Pane) -> egui::WidgetText {
        pane.title().into()
    }

    fn is_tab_closable(&self, tiles: &Tiles<Pane>, tile: TileId) -> bool {
        matches!(tiles.get(tile), Some(Tile::Pane(_)))
    }

    /// Closing a tab hides the pane; the View menu brings it back where it was.
    fn on_tab_close(&mut self, tiles: &mut Tiles<Pane>, tile: TileId) -> bool {
        tiles.set_visible(tile, false);
        false
    }

    fn simplification_options(&self) -> egui_tiles::SimplificationOptions {
        // Every pane keeps a tab, so that it always has a title and a way to close it.
        egui_tiles::SimplificationOptions { all_panes_must_have_tabs: true, ..Default::default() }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration as Wall;

    use base::RobotId;
    use base::msg::ManualOrder;
    use base::msg::control::{Reply, Request, Status};
    use io::control::Server;

    use super::*;
    use crate::link::HELD_FRESH;

    /// Plays the stack for `time`, or until `done`. Returns the orders by hand that came.
    fn serve(server: &mut Server, time: Wall, mut done: impl FnMut() -> bool) -> Vec<Manual> {
        let (until, mut orders) = (Instant::now() + time, Vec::new());
        while Instant::now() < until && !done() {
            server.poll(base::Timestamp::from_nanos(0), |_, request| match request {
                Request::Status => Reply::Status { status: Status::default() },
                Request::Manual { manual } => {
                    orders.push(*manual);
                    Reply::Done
                }
                _ => Reply::Done,
            });
            std::thread::sleep(Wall::from_millis(1));
        }
        orders
    }

    const THREE: RobotId = RobotId::from_index(3);

    #[test]
    fn a_window_that_stalled_says_nothing_more_about_its_robots() {
        let mut server = Server::bind(0).unwrap();
        let link = Link::start(server.local_port(), || {}).unwrap();
        serve(&mut server, Wall::from_secs(5), || link.view().connected);
        let epoch = link.view().epoch;
        let mut mine = Mine::default();
        mine.held.team = TeamColor::Blue;
        mine.held.orders.insert(THREE, ManualOrder::Intercept);

        // Frames as a window draws them while it holds a robot.
        let mut orders = Vec::new();
        for _ in 0..8 {
            assert!(mine.renew(&link, epoch));
            orders.extend(serve(&mut server, Wall::from_millis(20), || false));
        }
        assert!(!orders.is_empty());
        assert!(orders.iter().all(|manual| manual.orders.get(THREE) == Some(&ManualOrder::Intercept)));

        // No frame for a while, and then frames again. Neither the old orders are sent, nor
        // empty ones, which would give the robot to the AI: a person decides.
        serve(&mut server, HELD_FRESH * 2, || false);
        assert!(!mine.renew(&link, epoch), "the stall went unnoticed");
        assert!(mine.held.orders.is_empty(), "the window still shows the robot as its own");
        let mut after = Vec::new();
        for _ in 0..8 {
            assert!(mine.renew(&link, epoch));
            after.extend(serve(&mut server, Wall::from_millis(20), || false));
        }
        assert_eq!(after, [], "the window spoke for robots it had lost");

        // Taken over again, they are held as before, and given back as before.
        mine.held.orders.insert(THREE, ManualOrder::Hold);
        assert!(mine.renew(&link, epoch));
        let taken = serve(&mut server, HELD_FRESH / 2, || false);
        assert!(!taken.is_empty());
        mine.held.orders.clear();
        assert!(mine.renew(&link, epoch));
        let given_back = serve(&mut server, HELD_FRESH, || false);
        assert!(given_back.last().is_some_and(|manual| manual.orders.is_empty()), "{given_back:?}");
    }

    #[test]
    fn a_robot_that_was_lost_is_news_also_when_this_window_gave_it_back_before() {
        let robot = (TeamColor::Blue, THREE);
        let mut mine = Mine::default();
        mine.held.team = TeamColor::Blue;
        mine.held.orders.insert(THREE, ManualOrder::Hold);
        let now = Instant::now();
        mine.released.update(&mine.held, now);
        // Given back, taken again and lost, all within the time the recording may be behind.
        mine.held.orders.clear();
        mine.released.update(&mine.held, now);
        assert!(mine.released.has(robot));
        mine.held.orders.insert(THREE, ManualOrder::Hold);
        mine.released.update(&mine.held, now);
        mine.lose();
        assert!(!mine.released.update(&mine.held, now), "a loss was taken for a giving back");
        assert!(!mine.released.has(robot) && mine.held.orders.is_empty() && !mine.holding);
    }

    #[test]
    fn only_robots_this_window_gave_back_itself_are_no_news() {
        let robot = |id| (TeamColor::Blue, RobotId::from_index(id));
        let mut held = Manual { team: TeamColor::Blue, ..Manual::default() };
        held.orders.insert(robot(2).1, ManualOrder::Hold);
        held.orders.insert(robot(5).1, ManualOrder::Hold);
        let (mut released, start) = (Released::default(), Instant::now());
        assert!(!released.update(&held, start));
        held.orders.remove(robot(2).1);
        assert!(released.update(&held, start));
        assert!(released.has(robot(2)) && !released.has(robot(5)) && !released.has(robot(3)));
        assert!(!released.has((TeamColor::Yellow, robot(2).1)));
        // The second one goes a moment later. Each is forgotten when the recording has it.
        held.orders.clear();
        assert!(released.update(&held, start + RECORDING_LAG / 2));
        assert!(released.has(robot(2)) && released.has(robot(5)));
        assert!(!released.update(&held, start + RECORDING_LAG * 2));
        assert!(!released.has(robot(2)) && !released.has(robot(5)));
    }

    #[test]
    fn robots_the_recording_shows_held_and_this_window_does_not_hold_are_held_elsewhere() {
        let mut ops: [TeamOps; 2] = Default::default();
        let now = base::Timestamp::from_nanos(5_000_000_000);
        ops.iter_mut().for_each(|team| team.commanded = Some(now));
        let blue = TeamColor::Blue.index();
        ops[blue].robots[2].owner = Some(Owner::Manual);
        ops[blue].robots[3].owner = Some(Owner::Bench);
        ops[blue].robots[4].owner = Some(Owner::Ai);
        ops[TeamColor::Yellow.index()].robots[3].owner = Some(Owner::Manual);
        let mut held = Manual { team: TeamColor::Blue, ..Manual::default() };
        held.orders.insert(THREE, ManualOrder::Hold);
        let elsewhere = held_elsewhere(&ops, &held, now, None);
        assert_eq!(elsewhere, [(TeamColor::Blue, RobotId::from_index(2)), (TeamColor::Yellow, THREE)]);
        held.orders.insert(RobotId::from_index(2), ManualOrder::Hold);
        assert_eq!(held_elsewhere(&ops, &held, now, None), [(TeamColor::Yellow, THREE)]);
        // Yellow got its last commands a second ago: who had its robots then is not news.
        let yellow = TeamColor::Yellow.index();
        let long_ago = now - Duration::from_secs(1);
        ops[yellow].commanded = Some(long_ago);
        assert_eq!(held_elsewhere(&ops, &held, now, None), []);
        // But an order that a person left is: nobody plays yellow, so nothing newer can be
        // recorded, and the stack still has yellow 5 as held.
        ops[yellow].ordered = Some(long_ago);
        ops[yellow].robots[5].order = Some(ops::Order::default());
        let five = [(TeamColor::Yellow, RobotId::from_index(5))];
        assert_eq!(held_elsewhere(&ops, &held, now, None), five);
        assert_eq!(held_elsewhere(&ops, &held, now, Some(long_ago - Duration::from_secs(1))), five);
        // Until the stack gave every robot back: that is not recorded for such a team either.
        assert_eq!(held_elsewhere(&ops, &held, now, Some(long_ago)), []);
        // Orders that somebody gives after that are news again.
        ops[yellow].ordered = Some(now);
        assert_eq!(held_elsewhere(&ops, &held, now, Some(long_ago)), five);

        // Blue got orders after yellow did, so yellow 5 was let go, unseen: the stack holds
        // robots of one team at a time.
        ops[blue].ordered = Some(now + Duration::from_millis(10));
        assert_eq!(held_elsewhere(&ops, &held, now, None), []);
        held.orders.clear();
        let left = [2, 3].map(|id| (TeamColor::Blue, RobotId::from_index(id)));
        assert_eq!(held_elsewhere(&ops, &held, now, None), left);
    }

    #[test]
    fn a_question_for_a_point_is_taken_back_when_nobody_answers_it() {
        let robot = (TeamColor::Blue, THREE);
        let target = Want { robot, what: panes::PointOf::Target };
        let aim = Want { robot, what: panes::PointOf::Aim };
        let (mut want, mut asked, start) = (Some(target), None, Instant::now());
        assert_eq!(expire_pick(&mut want, &mut asked, start), Some(PICK_TIME));
        let later = start + PICK_TIME - Wall::from_secs(1);
        assert_eq!(expire_pick(&mut want, &mut asked, later), Some(Wall::from_secs(1)));
        // Another question has its own time.
        want = Some(aim);
        assert_eq!(expire_pick(&mut want, &mut asked, later), Some(PICK_TIME));
        assert_eq!(expire_pick(&mut want, &mut asked, later + PICK_TIME), Some(Wall::ZERO));
        assert_eq!(want, Some(aim));
        assert_eq!(expire_pick(&mut want, &mut asked, later + PICK_TIME + Wall::from_millis(1)), None);
        assert_eq!((want, asked), (None, None));
        assert_eq!(expire_pick(&mut want, &mut asked, later), None, "nothing is asked");
    }

    #[test]
    fn esc_takes_back_a_question_for_a_point_and_is_used_up_by_it() {
        let ctx = egui::Context::default();
        let key = egui::Event::Key {
            key: Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        };
        let want = Want { robot: (TeamColor::Blue, THREE), what: panes::PointOf::Target };
        let mut pick = Pick { want: Some(want), got: None };
        let mut stops = Vec::new();
        for _ in 0..2 {
            let input = egui::RawInput { events: vec![key.clone()], ..Default::default() };
            let mut output = ctx.run_ui(input, |ui| {
                pick_keys(ui.ctx(), &mut pick);
                stops.push(controls::stop_key(ui.ctx(), true, false));
            });
            output.textures_delta.clear();
        }
        assert_eq!(pick.want, None);
        assert_eq!(stops, [false, true], "the first Esc was the pick's, the second is the stop");
    }

    #[test]
    fn two_spellings_of_a_directory_are_one() {
        let dir = std::env::temp_dir();
        let mut same = SameDir::default();
        assert!(same.ask(&dir, &dir.join(".")));
        assert!(!same.ask(&dir, &dir.join("no such directory")));
        assert!(same.ask(&dir, &dir.join(".")), "it answered for the pair before");
    }
}
