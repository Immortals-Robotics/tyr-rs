//! The window: a menu and status line at the top, the timeline and the row with the state of
//! the robots at the bottom, the dock of panes between them. It owns the open session, the one
//! time cursor and the connection to the running stack.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver};
use std::time::Instant;

use base::msg::Manual;
use base::{Duration, RobotId, TeamColor};
use eframe::glow;
use egui::containers::menu::{MenuButton, MenuConfig};
use egui::{Color32, Key, Modifiers, RichText, TextStyle, Ui, ViewportInfo, WidgetText};
use record::reader::State as SessionState;
use toml_edit::{DocumentMut, Item, Table};

use crate::cfg::Recorded;
use crate::controls::{self, Notices};
use crate::demo;
use crate::dock::{self, Area, Dock};
use crate::gamepad::Gamepad;
use crate::layout::{self, Layout, Place, Window};
use crate::link::{HeldByHand, Hold, Link, View};
use crate::ops;
use crate::panes::{self, Action, Cx, Pane, Panes, Pick, Robot, STALE, Session, Simulator, Stack, Want};
use crate::sites::{SiteFilter, Switched};
use crate::source::Source;
use crate::transport::{Mode, Transport};
use crate::widgets::icons;
use crate::{replay, settings, simulator, theme, timefmt, timeline};

pub struct App {
    source: Option<Source>,
    /// Below `source`, which reads what this removes at the end.
    replay: replay::State,
    /// Why the last session could not be opened.
    problem: Option<String>,
    transport: Transport,
    step_by: Option<(u8, Option<TeamColor>)>,
    sites: SiteFilter,
    switched: Switched,
    layout: Layout,
    dock: dock::Memory,
    pace: Pace,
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
    simulator: Option<simulator::Link>,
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
    /// The point of the field that is asked for, and since when.
    pick_asked: Option<(Want, Instant)>,
    row: controls::Row,
    live_dir: SameDir,
    /// A text was being typed or a menu was open at the end of the last frame. egui lets go
    /// of both before the frame in which Esc reaches the window, and that Esc is not ours.
    busy: bool,
    notices: Notices,
}

/// Keeps the frames as far apart as the screen shows them.
///
/// The usual way is to wait for the screen when a frame is presented. But every window waits by
/// itself then, one after the other, and with two of them the rate is half of the screen's.
#[derive(Default)]
struct Pace {
    last: Option<Instant>,
}

impl Pace {
    fn wait(&mut self, ctx: &egui::Context) {
        let rate = ctx.input(|input| input.viewport().monitor_refresh_rate).unwrap_or(60.0);
        // A little less than a frame of the screen, so that none is missed where the system paces
        // the frames too.
        let apart = std::time::Duration::from_secs_f32(0.95 / rate.clamp(30.0, 500.0));
        if let Some(left) = self.last.and_then(|last| apart.checked_sub(last.elapsed())) {
            std::thread::sleep(left);
        }
        self.last = Some(Instant::now());
    }
}

/// How often the window is drawn at least while it holds robots: often enough that the
/// link never finds the orders stale.
const HOLD_FRAME: std::time::Duration = std::time::Duration::from_millis(30);
/// How long another window can stay dead after it was restored, while the main one is hidden.
const HIDDEN_FRAME: std::time::Duration = std::time::Duration::from_millis(100);
/// A question for a point of the field is taken back after this long. While it is open Esc
/// answers it and does not stop, which nobody remembers minutes later.
const PICK_TIME: std::time::Duration = std::time::Duration::from_secs(20);
/// For this long after this window let a robot go, the stack may not have heard of it yet.
const ANSWER_LAG: std::time::Duration = std::time::Duration::from_millis(500);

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
        theme::apply(&cc.egui_ctx);
        let saved = cc.storage.and_then(|storage| storage.get_string(settings::KEY));
        let doc: DocumentMut = saved.and_then(|text| text.parse().ok()).unwrap_or_default();
        let table = |name: &str| settings::table(&doc, name);
        let app_table = table("app");
        let mut app = Self {
            source: None,
            replay: replay::State::default(),
            problem: None,
            transport: Transport::default(),
            step_by: None,
            sites: SiteFilter::load(&table("sites")),
            switched: Switched::default(),
            layout: layout::load(&table("layout")),
            dock: dock::Memory::default(),
            pace: Pace::default(),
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
                simulator: panes::simulator::load(&table(Pane::Simulator.key())),
                gc: panes::gc::load(&table(Pane::GameController.key())),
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
            simulator: None,
            mine: Mine::default(),
            selected: None,
            pick: Pick::default(),
            ops: ops::Cache::default(),
            config: Recorded::default(),
            stack_session: String::new(),
            epoch: 0,
            pick_asked: None,
            row: controls::Row::default(),
            live_dir: SameDir::default(),
            busy: false,
            notices: Notices::default(),
        };
        app.layout.only_main = crate::on_wayland();
        if app.layout.only_main {
            app.layout.gather();
        }
        app.connect(port, &cc.egui_ctx);
        let ctx = cc.egui_ctx.clone();
        match simulator::Link::start(move || ctx.request_repaint()) {
            Ok(link) => app.simulator = Some(link),
            Err(error) => app.problem = Some(format!("Cannot look for a simulator: {error}")),
        }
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
        if record::sessions::is_session(path) {
            self.open(path, ctx);
        } else {
            self.root = path.to_path_buf();
            self.layout.focus(Pane::Sessions);
        }
    }

    fn open(&mut self, dir: &Path, ctx: &egui::Context) {
        let ctx = ctx.clone();
        match Source::open(dir, move || ctx.request_repaint()) {
            Ok(source) => {
                self.transport.open(source.range(), source.is_live());
                self.step_by = None;
                self.replay.forget();
                self.source = Some(source);
                self.problem = None;
            }
            Err(error) => self.problem = Some(format!("Cannot open {}: {error}", dir.display())),
        }
    }

    fn close(&mut self) {
        self.replay.forget();
        self.source = None;
    }

    /// Starts a demo, which plays the stack too, on a port of its own. From then on the
    /// stop and every other control go to that one, and the top bar says so. The menu does
    /// not offer this while a real stack is connected.
    fn open_demo(&mut self, ctx: &egui::Context) {
        // The session being shown goes first: on Windows its files cannot be replaced
        // while they are mapped.
        self.close();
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
        self.close();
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
        if let Some(simulator) = &self.simulator {
            self.notices.add(simulator.take_refusals());
        }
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
                     the stack refused the orders. The bottom row of the main window shows who is held now.",
                    controls::names(self.mine.held.orders.ids().map(|id| (team, id)))
                ));
            }
            self.mine.lose();
            self.epoch = view.epoch;
        }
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
        }
        view
    }

    /// Repeats the held robots to the stack. Once per frame, after the panes had their say.
    fn hold(&mut self, ctx: &egui::Context) {
        let Some(link) = &self.link else { return };
        let out_of_sight = ctx.input(|input| out_of_sight(input.viewport(), input.raw.viewports.values()));
        if out_of_sight && !self.mine.held.orders.is_empty() {
            self.mine.lose();
            self.notices.say(
                "The main window was minimized, or no window was to be seen, so the robots held by hand \
                 are halted. Take them over again, or give them back to the AI, in the bottom row of \
                 the main window."
                    .into(),
            );
        }
        if !self.mine.renew(link, self.epoch) {
            // The bottom row was drawn before this and still shows them as this window's.
            ctx.request_repaint();
            self.notices.say(
                "This window was not drawn for a moment, so the robots held by hand are halted. \
                 Take them over again, or give them back to the AI, in the bottom row of the main window."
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
                Action::Close => self.close(),
                Action::SetRoot(root) => self.root = root,
                Action::PickFolder => self.pick_folder(ctx),
                Action::Focus(pane) => self.layout.focus(pane),
                Action::RevealSite(site) => {
                    panes::filter::reveal(&mut self.panes.filter, site);
                    self.layout.focus(Pane::Filter);
                }
                Action::Replay => {
                    if let Some(source) = &self.source
                        && let Err(problem) =
                            self.replay.start(source, self.transport.cursor, self.panes.plays.config(), ctx)
                    {
                        self.notices.say(problem);
                    }
                }
                Action::SwitchReplay => self.replay.switch(&mut self.source, &mut self.transport),
            }
        }
    }
}

impl eframe::App for App {
    /// Runs also while the main window is minimized or covered and nothing is drawn. Whether another
    /// one is to be seen is found out only by drawing it, and one that was restored would stay dead,
    /// its STOP too.
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        let hidden = ctx.input(|input| input.viewport().visible()) == Some(false);
        if hidden && !self.layout.windows.is_empty() {
            ctx.send_viewport_cmd(egui::ViewportCommand::RequestPaintWhileHidden);
            ctx.request_repaint_after(HIDDEN_FRAME);
        }
    }

    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        // A frame can take a second pass, which is not shown by itself.
        if ctx.current_pass_index() == 0 {
            self.pace.wait(&ctx);
        }
        if let Some(picked) = self.picking.as_ref().and_then(|picking| picking.try_recv().ok()) {
            self.picking = None;
            if let Some(path) = picked {
                self.open_path(&path, &ctx);
            }
        }

        if let Some(problem) = self.replay.poll(&mut self.source, &mut self.transport, &ctx) {
            self.notices.say(problem);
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
                zero: source.zero,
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
                ctx.request_repaint_after(ANSWER_LAG);
            }
            let elsewhere = held_elsewhere(view.held, &self.mine);
            let stack = Stack {
                link: self.link.as_ref(),
                connected: view.connected,
                status: view.status,
                live,
                demo: self.demo.is_some(),
                held: &mut self.mine.held,
                elsewhere: &elsewhere,
                holder: view.held.map(|held| held.holder),
            };
            let mut cx = Cx {
                session,
                stack,
                simulator: Simulator {
                    link: self.simulator.as_ref(),
                    view: self.simulator.as_ref().map(simulator::Link::view).unwrap_or_default(),
                },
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
            keys(&ctx, &mut cx, &mut menu, self.busy);
            let (mut notices_top, mut take_over) = (0.0, false);
            let bar = egui::Frame::new().fill(theme::BACK).inner_margin(egui::Margin::symmetric(8, 4));
            egui::Panel::top("top").frame(bar).show(ui, |ui| {
                egui::MenuBar::new().ui(ui, |ui| {
                    let demo = match (cx.stack.demo, cx.stack.connected) {
                        (true, _) => Demo::Running,
                        (false, true) => Demo::Barred,
                        (false, false) => Demo::Offered,
                    };
                    menu_bar(ui, &mut self.layout, &mut menu, demo);
                    ui.separator();
                    // The stack's controls keep their place at the right end; the status
                    // takes what is left.
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let port = self.link.as_ref().map(|link| link.port);
                        controls::bar(ui, &cx.stack, port, &view.problem);
                        ui.separator();
                        ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                            let problem = self.source.as_ref().and_then(|source| source.problem.as_deref());
                            status(ui, &cx, problem, self.replay.is_shown());
                        });
                    });
                });
                notices_top = ui.max_rect().bottom();
            });
            // The whole width says that nothing moves, wherever one looks.
            let stopped = cx.stack.status.is_some_and(|status| status.stop.is_some());
            let bar = if stopped { bar.fill(theme::STOPPED) } else { bar };
            let told = controls::Told {
                problem: self.problem.as_deref(),
                esc: controls::esc_now(&ctx, self.busy, cx.pick.want.is_some()),
                ignores_halt,
                stop_unanswered: view.stop_unanswered,
            };
            egui::Panel::bottom("state").frame(bar).show(ui, |ui| {
                ui.horizontal(|ui| {
                    take_over = controls::state_row(ui, &mut self.row, &mut cx.stack, &told).1;
                    if let Some(session) = &cx.session {
                        let right = egui::Layout::right_to_left(egui::Align::Center);
                        ui.with_layout(right, |ui| rates(ui, session, cx.transport.cursor));
                    }
                });
            });
            if take_over {
                panes::robots::take_over(&mut cx, &mut self.panes.robots);
            }
            self.notices.pointed_at = false;
            controls::notices(&ctx, notices_top, &mut self.notices);
            let strip = egui::Frame::new().fill(theme::PANE).inner_margin(egui::Margin::symmetric(8, 6));
            egui::Panel::bottom("timeline").frame(strip).resizable(false).show(ui, |ui| {
                timeline::ui(ui, &mut cx, &mut self.timeline, &mut self.replay, self.panes.plays.config());
            });
            if ctx.input(|input| input.viewport().focused) == Some(true) {
                self.layout.main_focused = ctx.input(|input| input.time);
            }
            let mut dock =
                Dock::new(&ctx, &mut cx, &mut self.panes, std::mem::take(&mut self.dock), &self.layout);
            egui::CentralPanel::default().frame(egui::Frame::NONE).show(ui, |ui| {
                dock.show(ui, &mut self.layout.main, None);
            });
            for window in &mut self.layout.windows {
                show_window(&ctx, window, &mut dock, &told, &mut menu, &mut self.notices);
            }
            self.dock = dock.finish(&ctx, &mut self.layout);
            // Also in a frame in which the pane is not drawn, and before the orders go out.
            panes::robots::settle(&mut cx, &mut self.panes.robots);
            panes::simulator::settle(&ctx, &mut cx, &mut self.panes.simulator);
            panes::gc::settle(&ctx, &mut cx, &mut self.panes.gc);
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
            self.close();
        }
        if menu.reset_layout {
            self.layout.reset();
        }
        self.run_actions(&ctx);
    }

    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        let mut doc = DocumentMut::new();
        put(&mut doc, "app", |table| {
            table["root"] = toml_edit::value(self.root.display().to_string());
            table["speed"] = toml_edit::value(f64::from(self.transport.speed));
        });
        put(&mut doc, "layout", |table| layout::save(&self.layout, table));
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
        put(&mut doc, Pane::Simulator.key(), |table| panes::simulator::save(&panes.simulator, table));
        put(&mut doc, Pane::GameController.key(), |table| panes::gc::save(&panes.gc, table));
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
    /// lost: a person who has not seen them for a while decides anew.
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

/// The robots that the stack has as held by hand and this window neither holds nor has just let go.
fn held_elsewhere(stack: Option<HeldByHand>, mine: &Mine) -> Vec<Robot> {
    let HeldByHand { team, robots, .. } = stack.unwrap_or_default();
    let here = |id: RobotId| mine.held.team == team && mine.held.orders.get(id).is_some();
    let all = RobotId::all().filter(|id| robots & 1 << id.index() != 0 && !here(*id)).map(|id| (team, id));
    all.filter(|robot| !mine.released.has(*robot)).collect()
}

/// The robots this window gave back a moment ago. The stack may still say for [`ANSWER_LAG`] that
/// they are held, and that is no news.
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
        if self.at.is_some_and(|at| now.duration_since(at) >= ANSWER_LAG) {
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

fn menu_bar(ui: &mut Ui, layout: &mut Layout, menu: &mut Menu, demo: Demo) {
    // A click on an item that is switched off must not close the menu: the click after it
    // would land on whatever the menu covered. So only what an item did closes it.
    let stays = MenuConfig::new().close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside);
    MenuButton::new("File").config(stays).ui(ui, |ui| {
        let before = (menu.open, menu.close, menu.demo, menu.close_demo);
        menu.open |=
            ui.add(egui::Button::new(icons::with(icons::OPEN, "Open…")).shortcut_text("Ctrl+O")).clicked();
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
            let mut visible = layout.is_visible(pane);
            if ui.checkbox(&mut visible, icons::with(pane.icon(), pane.title())).changed() {
                if visible { layout.focus(pane) } else { layout.hide(pane) }
            }
        }
        ui.separator();
        let several = !layout.windows.is_empty();
        let gather = ui.add_enabled(several, egui::Button::new("Close the other windows"));
        let gather = gather
            .on_hover_text(
                "Puts every pane back into this window, also from a screen that is not there any more",
            )
            .on_disabled_hover_text(
                "Every pane is in this window. Drag a tab out of it to give the pane a window of its own.",
            );
        if gather.clicked() {
            layout.gather();
            ui.close();
        }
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
    ("R", "Show the original or its replay"),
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
    if pressed(Modifiers::NONE, replay::SWITCH) {
        cx.actions.push(Action::SwitchReplay);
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

/// The keys that work in every window, whatever pane is under the pointer. `busy` is about this
/// window at the end of its last frame, as [`App::busy`].
fn keys(ctx: &egui::Context, cx: &mut Cx<'_>, menu: &mut Menu, busy: bool) {
    if !ctx.egui_wants_keyboard_input() {
        shortcuts(ctx, cx, menu);
    }
    if !busy {
        // Before the emergency stop, which has the same key.
        pick_keys(ctx, cx.pick);
    }
    if controls::stop_key(ctx, cx.stack.link.is_some(), busy) {
        cx.stack.send(base::msg::control::Request::Stop);
    }
}

/// Whether the robots held by hand have to be let go of although frames are drawn. While the `main`
/// window is minimized the others are drawn at no steady rate, and where robots are given back is
/// not to be seen. With every window covered nobody sees that robots are held, and frames are drawn
/// all the same, see `App::logic`. `all` has the main window too.
fn out_of_sight<'a>(main: &ViewportInfo, mut all: impl Iterator<Item = &'a ViewportInfo>) -> bool {
    // eframe does not say it on macOS, but then leaves out the place of the window.
    let minimized = main.minimized == Some(true) || cfg!(target_os = "macos") && main.inner_rect.is_none();
    minimized || all.all(|window| window.visible() == Some(false))
}

/// Shows one of the windows beside the main one, as part of the main one's frame. It has the
/// panes, the emergency stop, and what a person who looks only at this screen has to know.
fn show_window(
    ctx: &egui::Context,
    window: &mut Window,
    dock: &mut Dock<'_, '_>,
    told: &controls::Told<'_>,
    menu: &mut Menu,
    notices: &mut Notices,
) {
    let titles: Vec<&str> = layout::panes(&window.tree).into_iter().map(Pane::title).collect();
    let Place { at, size, maximized } = window.opens;
    let builder = egui::ViewportBuilder::default()
        .with_title(format!("{} - Tyr", titles.join(", ")))
        .with_inner_size(size)
        .with_min_inner_size(layout::LEAST)
        .with_maximized(maximized);
    // About right, so that it is on the right screen from the start; see `Window::moves`. Later it
    // would be taken for a wish to move the window.
    let scale = Area::of(ctx, None).map_or(1.0, |area| area.scale);
    let first = !std::mem::replace(&mut window.shown, true);
    let builder = match at.filter(|_| first) {
        Some(at) => builder.with_position((at.to_vec2() / scale).to_pos2()),
        None => builder,
    };
    let id = window.viewport();
    ctx.show_viewport_immediate(id, builder, |ui, _| {
        let ctx = ui.ctx().clone();
        keys(&ctx, dock.cx, menu, window.busy);
        let esc = controls::esc_now(&ctx, window.busy, dock.cx.pick.want.is_some());
        let told = controls::Told { esc, ..*told };
        let stopped = dock.cx.stack.status.is_some_and(|status| status.stop.is_some());
        let fill = if stopped || told.stop_unanswered { theme::STOPPED } else { theme::BACK };
        let bar = egui::Frame::new().fill(fill).inner_margin(egui::Margin::symmetric(8, 4));
        egui::Panel::bottom("state").frame(bar).show(ui, |ui| {
            controls::window_row(ui, &dock.cx.stack, &told);
        });
        controls::notices(&ctx, 0.0, notices);
        egui::CentralPanel::default().frame(egui::Frame::NONE).show(ui, |ui| {
            dock.show(ui, &mut window.tree, Some(window.id));
        });
        window.busy = controls::busy(&ctx);
        let info = ctx.input(|input| input.viewport().clone());
        if info.focused == Some(true) {
            window.focused = ctx.input(|input| input.time);
        }
        if info.close_requested() {
            dock.close(&window.tree);
        }
        // A window that is minimized has no place.
        if let (Some(area), Some(inner), Some(outer)) =
            (Area::of(&ctx, Some(window.id)), info.inner_rect, info.outer_rect)
        {
            let at = (outer.min.to_vec2() * area.scale).to_pos2();
            // macOS says it only when the window opens.
            let maximized = info.maximized == Some(true) && !cfg!(target_os = "macos");
            window.now = Place { at: Some(at), size: inner.size(), maximized };
            if let Some(to) = window.moves.take().filter(|to| to.distance(at) > 1.5) {
                let to = (to.to_vec2() / area.scale).to_pos2();
                ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(to));
            }
        }
    });
    if std::mem::take(&mut window.raise) {
        ctx.send_viewport_cmd_to(id, egui::ViewportCommand::Minimized(false));
        ctx.send_viewport_cmd_to(id, egui::ViewportCommand::Focus);
    }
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

const LIVE: Color32 = theme::GOOD;
const BEHIND: Color32 = theme::WARN;
const REPLAY: Color32 = theme::INFO;
const RECORDED: Color32 = theme::INFO;

/// Always in view: what is being looked at.
fn status(ui: &mut Ui, cx: &Cx<'_>, problem: Option<&str>, is_replay: bool) {
    let Some(session) = &cx.session else {
        ui.weak("No session");
        return;
    };
    let behind = session.range.1 - cx.transport.cursor;
    let (color, label) = match (session.state, cx.transport.mode) {
        (SessionState::Live, Mode::Follow) => (LIVE, "LIVE".to_string()),
        (SessionState::Live, _) => (BEHIND, format!("{} BEHIND LIVE", timefmt::span(behind).to_uppercase())),
        _ if is_replay => (REPLAY, "REPLAY OF".to_string()),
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
    let index = session.index;
    if !index.complete && index.records_done < index.records_seen && !session.is_live() {
        ui.separator();
        ui.weak(format!("indexing {}%", index.percent_done()))
            .on_hover_text("Logs, plots and markers fill in as the session is read.");
    }
}

/// How fresh each module's data is at the cursor, laid out from right to left. In a narrow
/// window it gives way to who commands the robots.
fn rates(ui: &mut Ui, session: &Session<'_>, cursor: base::Timestamp) {
    const GAP: f32 = 6.0;
    let streams = &session.index.streams;
    let entries = streams.iter().rev().map(|stream| {
        let name = &stream.name;
        let upto = stream.starts.partition_point(|start| *start <= cursor);
        let age = upto.checked_sub(1).map(|last| cursor - stream.starts[last]);
        let silent = age.is_some_and(|age| age > STALE);
        let text = match age {
            None => RichText::new(format!("{name} –")).weak(),
            Some(age) if silent => RichText::new(format!("{name} silent for {}", timefmt::span(age)))
                .color(ui.visuals().error_fg_color),
            Some(_) => RichText::new(format!("{name} {} Hz", stream.ticks_in_last_second(cursor))).weak(),
        };
        let extend = Some(egui::TextWrapMode::Extend);
        let galley = WidgetText::from(text).into_galley(ui, extend, f32::INFINITY, TextStyle::Body);
        (stream, age, silent, galley)
    });
    let entries: Vec<_> = entries.collect();
    let spacing = GAP + 2.0 * ui.spacing().item_spacing.x;
    let sizes: Vec<_> =
        entries.iter().map(|(.., silent, galley)| (*silent, galley.size().x + spacing)).collect();
    let fit = that_fit(&sizes, ui.available_width());
    for ((stream, age, _, galley), _) in entries.into_iter().zip(fit).filter(|(_, fits)| *fits) {
        let shown = ui.label(galley);
        ui.add_space(GAP);
        let Some(age) = age else { continue };
        let dropped = match (stream.lost, stream.cut) {
            (0, 0) => String::new(),
            (lost, cut) => format!("\n{lost} ticks lost their debug data, {cut} had more than fits"),
        };
        shown.on_hover_text(format!(
            "{} ticks, the last one {} before the cursor{dropped}",
            stream.starts.len(),
            timefmt::span(age)
        ));
    }
}

/// Which of the texts have room in `width`, given whether each is urgent and how wide it is. The
/// urgent ones are served first.
fn that_fit(texts: &[(bool, f32)], width: f32) -> Vec<bool> {
    let (mut fit, mut left) = (vec![false; texts.len()], width);
    for now in [true, false] {
        for (fits, (urgent, wide)) in fit.iter_mut().zip(texts) {
            if *urgent == now && *wide <= left {
                *fits = true;
                left -= wide;
            }
        }
    }
    fit
}

#[cfg(test)]
mod tests {
    use std::time::Duration as Wall;

    use base::msg::ManualOrder;
    use base::msg::control::{Holder, Reply, Request, Status};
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
    fn a_module_that_went_silent_is_shown_before_the_rates_of_the_others() {
        let texts = [(false, 100.0), (false, 90.0), (true, 180.0)];
        assert_eq!(that_fit(&texts, 400.0), [true, true, true]);
        assert_eq!(that_fit(&texts, 285.0), [true, false, true]);
        assert_eq!(that_fit(&texts, 185.0), [false, false, true]);
        assert_eq!(that_fit(&texts, 95.0), [false, true, false]);
        assert_eq!(that_fit(&texts, 10.0), [false, false, false]);
    }

    #[test]
    fn robots_are_held_only_while_a_window_is_to_be_seen() {
        let info = |minimized, occluded| ViewportInfo {
            minimized: Some(minimized),
            occluded: Some(occluded),
            inner_rect: Some(egui::Rect::ZERO),
            ..Default::default()
        };
        let (seen, covered, minimized) = (info(false, false), info(false, true), info(true, false));
        let lost = |main: &ViewportInfo, beside: &[&ViewportInfo]| {
            out_of_sight(main, std::iter::once(main).chain(beside.iter().copied()))
        };
        assert!(!lost(&seen, &[]));
        assert!(!lost(&seen, &[&covered, &minimized]));
        assert!(!lost(&covered, &[&minimized, &seen]), "the other window says who is held");
        assert!(lost(&covered, &[&covered, &minimized]));
        assert!(lost(&minimized, &[&seen]), "robots cannot be given back");
        // Not every system says whether a window is covered.
        let unknown = ViewportInfo { inner_rect: seen.inner_rect, ..Default::default() };
        assert!(!lost(&unknown, &[&covered]));
    }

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
        // Given back, taken again and lost, all within the time the stack may be behind.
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
        // The second one goes a moment later. Each is forgotten when the stack has heard of it.
        held.orders.clear();
        assert!(released.update(&held, start + ANSWER_LAG / 2));
        assert!(released.has(robot(2)) && released.has(robot(5)));
        assert!(!released.update(&held, start + ANSWER_LAG * 2));
        assert!(!released.has(robot(2)) && !released.has(robot(5)));
    }

    #[test]
    fn robots_that_the_stack_holds_and_this_window_does_not_are_held_elsewhere() {
        let robot = |team, id| (team, RobotId::from_index(id));
        let (blue, yellow) = (TeamColor::Blue, TeamColor::Yellow);
        let stack = |team, robots| Some(HeldByHand { team, robots, holder: Holder::Gone });
        let mut mine = Mine::default();
        assert_eq!(held_elsewhere(None, &mine), []);
        assert_eq!(held_elsewhere(stack(blue, 0b1100), &mine), [robot(blue, 2), robot(blue, 3)]);
        mine.held.team = blue;
        mine.held.orders.insert(THREE, ManualOrder::Hold);
        mine.released.update(&mine.held, Instant::now());
        assert_eq!(held_elsewhere(stack(blue, 0b1100), &mine), [robot(blue, 2)]);
        assert_eq!(
            held_elsewhere(stack(yellow, 0b1000), &mine),
            [robot(yellow, 3)],
            "yellow 3 is not blue 3"
        );
        // Given back here, it is no news. Lost, it is: the stack halts it, and nobody has it.
        mine.held.orders.clear();
        mine.released.update(&mine.held, Instant::now());
        assert_eq!(held_elsewhere(stack(blue, 0b1000), &mine), []);
        mine.lose();
        assert_eq!(held_elsewhere(stack(blue, 0b1000), &mine), [robot(blue, 3)]);
    }

    #[test]
    fn a_question_for_a_point_is_taken_back_when_nobody_answers_it() {
        let robot = (TeamColor::Blue, THREE);
        let target = Want::Order(robot, panes::PointOf::Target);
        let aim = Want::Order(robot, panes::PointOf::Aim);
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
        let want = Want::Order((TeamColor::Blue, THREE), panes::PointOf::Target);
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
