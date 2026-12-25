//! The window: a menu and status line at the top, the timeline at the bottom, the dock of
//! panes between them. It owns the open session, the one time cursor and the connection to
//! the running stack.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver};

use base::msg::Manual;
use base::{Duration, TeamColor};
use eframe::glow;
use egui::{Color32, Key, Modifiers, RichText, Ui};
use egui_tiles::{Tile, TileId, Tiles, Tree, UiResponse};
use record::reader::State as SessionState;
use toml_edit::{DocumentMut, Item, Table};

use crate::controls::{self, Notices};
use crate::demo;
use crate::link::{Link, View};
use crate::ops;
use crate::panes::{self, Action, Cx, Pane, Panes, Pick, Robot, STALE, Session, Stack};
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
    /// A demo session that is being written.
    demo: Option<demo::Live>,
    gl: Option<Arc<glow::Context>>,
    /// `None` when its thread could not be started.
    link: Option<Link>,
    /// The robots held by hand, repeated to the stack in every frame.
    held: Manual,
    /// Whether the last frame told the stack about held robots, so that the frame after the
    /// last one is let go still says so.
    holding: bool,
    /// The robot that is chosen, in the field or in the robots pane.
    selected: Option<Robot>,
    /// A point of the field that the robots pane asks for.
    pick: Pick,
    ops: ops::Cache,
    /// The recording directory the stack last reported, to notice when it starts another.
    stack_session: String,
    /// The [`View::connection`] that `held` was said to.
    connection: u64,
    /// A text was being typed or a menu was open at the end of the last frame. egui lets go
    /// of both before the frame in which Esc reaches the window, and that Esc is not ours.
    busy: bool,
    notices: Notices,
}

/// How often the window is drawn at least while it holds robots: often enough that the
/// link never finds the orders stale.
const HOLD_FRAME: std::time::Duration = std::time::Duration::from_millis(30);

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
            },
            timeline: timeline::State::default(),
            actions: Vec::new(),
            root: settings::get_str(&app_table, "root")
                .map_or_else(|| PathBuf::from("sessions"), PathBuf::from),
            picking: None,
            demo: None,
            gl: cc.gl.clone(),
            link: None,
            held: Manual::default(),
            holding: false,
            selected: None,
            pick: Pick::default(),
            ops: ops::Cache::default(),
            stack_session: String::new(),
            connection: 0,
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

    fn open_demo(&mut self, ctx: &egui::Context) {
        // The session being shown goes first: on Windows its files cannot be replaced
        // while they are mapped.
        self.source = None;
        self.demo = None;
        match demo::start_live() {
            Ok(live) => {
                self.open(&live.dir.clone(), ctx);
                // The demo plays the stack too, on a port of its own.
                self.connect(live.port, ctx);
                self.demo = Some(live);
            }
            Err(error) => self.problem = Some(format!("Cannot write a demo session: {error}")),
        }
    }

    /// Looks for a stack on `port` from now on, and forgets the one before.
    fn connect(&mut self, port: u16, ctx: &egui::Context) {
        self.link = None;
        self.held = Manual::default();
        self.holding = false;
        self.stack_session.clear();
        let ctx = ctx.clone();
        match Link::start(port, move || ctx.request_repaint()) {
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
        if !view.connected || view.connection != self.connection {
            // A stack that comes back is not handed robots it never heard of, also when this
            // window was not drawn while it was away.
            self.held.orders.clear();
            self.holding = false;
            self.connection = view.connection;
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
        let held = !self.held.orders.is_empty();
        if held || self.holding {
            link.hold(&self.held, self.connection);
        }
        self.holding = held;
        if held {
            ctx.request_repaint_after(HOLD_FRAME);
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
                    session.is_live() && !dir.as_os_str().is_empty() && same_dir(session.dir, dir)
                });
            let stack = Stack {
                link: self.link.as_ref(),
                connected: view.connected,
                status: view.status,
                live,
                held: &mut self.held,
            };
            let ops = self.ops.update(session.as_ref(), self.transport.cursor);
            let mut cx = Cx {
                session,
                stack,
                transport: &mut self.transport,
                ops,
                selected: &mut self.selected,
                pick: &mut self.pick,
                step_by: &mut self.step_by,
                sites: &mut self.sites,
                switched: &mut self.switched,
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
            if controls::stop_key(&ctx, cx.stack.connected, self.busy) {
                cx.stack.send(base::msg::control::Request::Stop);
            }
            let mut refusals_top = 0.0;
            egui::Panel::top("top").show(ui, |ui| {
                egui::MenuBar::new().ui(ui, |ui| {
                    menu_bar(ui, &mut self.tree, &mut menu);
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
                controls::state_row(ui, &mut cx.stack, self.problem.as_deref());
                refusals_top = ui.max_rect().bottom();
            });
            controls::refusals(&ctx, refusals_top, &mut self.notices);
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
        if menu.demo {
            self.open_demo(&ctx);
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
        storage.set_string(settings::KEY, doc.to_string());
    }

    fn on_exit(&mut self, gl: Option<&glow::Context>) {
        if let Some(gl) = gl {
            panes::field::destroy(&mut self.panes.field, gl);
        }
    }
}

/// Whether two paths name one directory. Paths that cannot be resolved are compared as they
/// are written.
fn same_dir(a: &Path, b: &Path) -> bool {
    let resolved = |path: &Path| std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    a == b || resolved(a) == resolved(b)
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
    close: bool,
    reset_layout: bool,
}

fn menu_bar(ui: &mut Ui, tree: &mut Tree<Pane>, menu: &mut Menu) {
    ui.menu_button("File", |ui| {
        menu.open |= ui.add(egui::Button::new("Open…").shortcut_text("Ctrl+O")).clicked();
        menu.demo |= ui.button("Open a demo session").clicked();
        menu.close |= ui.button("Close the session").clicked();
        ui.separator();
        if ui.button("Quit").clicked() {
            ui.send_viewport_cmd(egui::ViewportCommand::Close);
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
    ("Esc", "Emergency stop of the connected stack (first takes back a pick on the field)"),
    ("F", "Fit the field to its pane (pointer over the field)"),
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
