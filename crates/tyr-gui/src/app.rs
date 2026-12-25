//! The window: a menu and status line at the top, the timeline at the bottom, the dock of
//! panes between them. It owns the open session and the one time cursor.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver};

use base::{Duration, TeamColor};
use eframe::glow;
use egui::{Color32, Key, Modifiers, RichText, Ui};
use egui_tiles::{Tile, TileId, Tiles, Tree, UiResponse};
use record::reader::State as SessionState;
use toml_edit::{DocumentMut, Item, Table};

use crate::demo;
use crate::panes::{self, Action, Cx, Pane, Panes, STALE, Session};
use crate::sites::{self, SiteFilter};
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
}

/// What to open at the start.
pub enum Start {
    Nothing,
    /// A session, or a directory of sessions.
    Path(PathBuf),
    /// A generated session that keeps growing, as a running stack's does.
    Demo,
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>, start: Start) -> Self {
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
            tree: layout::load(&table("layout")),
            panes: Panes {
                field: panes::field::load(&table(Pane::Field.key())),
                plots: panes::plots::load(&table(Pane::Plots.key())),
                logs: panes::logs::load(&table(Pane::Logs.key())),
                filter: panes::filter::load(&table(Pane::Filter.key())),
                config: panes::config::load(&table(Pane::Config.key())),
                inspector: panes::inspector::load(&table(Pane::Inspector.key())),
                sessions: panes::sessions::load(&table(Pane::Sessions.key())),
            },
            timeline: timeline::State::default(),
            actions: Vec::new(),
            root: settings::get_str(&app_table, "root")
                .map_or_else(|| PathBuf::from("sessions"), PathBuf::from),
            picking: None,
            demo: None,
            gl: cc.gl.clone(),
        };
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
                self.demo = Some(live);
            }
            Err(error) => self.problem = Some(format!("Cannot write a demo session: {error}")),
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
            let mut cx = Cx {
                session,
                transport: &mut self.transport,
                step_by: &mut self.step_by,
                sites: &mut self.sites,
                actions: &mut self.actions,
                gl: self.gl.as_ref(),
                root: &self.root,
            };
            if !ctx.egui_wants_keyboard_input() {
                shortcuts(&ctx, &mut cx, &mut menu);
            }
            egui::Panel::top("top").show(ui, |ui| {
                egui::MenuBar::new().ui(ui, |ui| {
                    menu_bar(ui, &mut self.tree, &mut menu);
                    ui.separator();
                    status(ui, &cx, self.source.as_ref().and_then(|source| source.problem.as_deref()));
                });
                if let Some(problem) = &self.problem {
                    ui.colored_label(ui.visuals().error_fg_color, problem);
                }
            });
            egui::Panel::bottom("timeline")
                .resizable(false)
                .show(ui, |ui| timeline::ui(ui, &mut cx, &mut self.timeline));
            egui::CentralPanel::default().frame(egui::Frame::NONE).show(ui, |ui| {
                self.tree.ui(&mut Dock { cx: &mut cx, panes: &mut self.panes }, ui);
            });
        }

        if menu.open {
            self.pick_folder(&ctx);
        }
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
        storage.set_string(settings::KEY, doc.to_string());
    }

    fn on_exit(&mut self, gl: Option<&glow::Context>) {
        if let Some(gl) = gl {
            panes::field::destroy(&mut self.panes.field, gl);
        }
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
        let second_ago = stream.starts.partition_point(|start| *start <= cursor - Duration::from_secs(1));
        let name = sites::stream_name(stream.module, stream.team);
        let Some(last) = upto.checked_sub(1).map(|last| stream.starts[last]) else {
            ui.weak(format!("{name} –"));
            continue;
        };
        let age = cursor - last;
        let text = if age > STALE {
            RichText::new(format!("{name} silent for {}", timefmt::span(age)))
                .color(ui.visuals().error_fg_color)
        } else {
            RichText::new(format!("{name} {} Hz", upto - second_ago))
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
        let percent = 100 * index.records_done / index.records_seen.max(1);
        ui.separator();
        ui.weak(format!("indexing {percent}%"))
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
