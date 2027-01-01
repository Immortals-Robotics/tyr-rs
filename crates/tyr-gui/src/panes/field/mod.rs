//! The field at the cursor: the recorded geometry, the robots and the ball of the world
//! frame, and over them the debug drawings of every module.
//!
//! - `world` reads the recorded world frame.
//! - `scene` turns it and the ticks into one list of shapes, when one of them changed.
//! - `render` draws the shapes with a shader of its own; `camera` says where.
//! - `grab` drags things on the field, and `roi` is the region that vision looks at.
//! - This file is the pane: input, texts, hover, the menu and the toolbar.

use base::field::FieldGeometry;
use base::{Angle, TeamColor, Timestamp, Vec2};
use eframe::{egui_glow, glow};
use egui::{Color32, FontId, Key, Modifiers, PointerButton, Pos2, Rect, RichText, Sense, Stroke, Ui};
use io::sim_control::{Ball, Order};
use record::item::SiteKind;
use record::reader::Body;
use toml_edit::{Array, Table, value};

use super::robots::orders;
use super::{Action, Cx, Robot, Session};
use crate::widgets::{copy_item, icons};
use crate::{ops, settings, sites, theme, timefmt};

pub mod camera;
pub mod grab;
pub mod render;
pub mod roi;
pub mod scene;
pub mod world;

use camera::Camera;
use render::{Instance, Renderer};
use scene::{Freshness, Held, Origin, Scene, Shape, TextView, TickLayer, WorldLayer};
use world::World;

/// How far from a thin line the pointer may be to mean it, in points.
const SLACK: f32 = 6.0;
/// How much a point of scrolling zooms: a notch of a wheel makes about a fifth.
const ZOOM_PER_POINT: f32 = 0.0025;
/// Texts do not grow beyond this many points: their glyphs are kept in a texture.
const MAX_TEXT: f32 = 160.0;
const DEFAULT_MIN_TEXT: f32 = 10.0;
const MIN_ID: f32 = 7.0;

pub struct State {
    camera: Camera,
    /// The camera shows the whole field and keeps doing so when the pane changes its size.
    /// Ends when the user moves the camera.
    fitted: bool,
    /// Half the size of the field that the camera was last fitted to or moved over.
    fitted_to: Option<Vec2>,
    world_layer: bool,
    /// The smallest height of a text on the screen, in points.
    min_text: f32,
    /// The ends of the measured distance.
    ruler: Option<[Vec2; 2]>,
    menu: MenuAt,
    roi: roi::State,
    shown: Option<Shown>,
    scene: Scene,
    /// The scene as the GPU gets it, kept for its allocation.
    instances: Vec<Instance>,
    field: FieldGeometry,
    world: Option<World>,
    gpu: Gpu,
}

impl Default for State {
    fn default() -> Self {
        Self {
            camera: Camera::default(),
            fitted: true,
            fitted_to: None,
            world_layer: true,
            min_text: DEFAULT_MIN_TEXT,
            ruler: None,
            menu: MenuAt::default(),
            roi: roi::State::default(),
            shown: None,
            scene: Scene::default(),
            instances: Vec::new(),
            field: FieldGeometry::DIVISION_A,
            world: None,
            gpu: Gpu::Missing,
        }
    }
}

enum Gpu {
    Missing,
    Ready(Renderer),
    Failed(String),
}

/// What the right-click menu is about: the scene can change while it is open.
#[derive(Default)]
struct MenuAt {
    point: Vec2,
    site: Option<u32>,
    /// There was a simulator when it was opened. Its items must not come and go under the pointer.
    simulator: bool,
}

/// Everything the scene was built from. It is rebuilt when one of these changes.
#[derive(PartialEq)]
struct Shown {
    session: u64,
    /// The world frame that the geometry is from.
    geometry: Option<u64>,
    world: Option<(u64, Freshness)>,
    /// For each stream, its position in the index and the record of its tick.
    ticks: Vec<(u16, u64, Freshness)>,
    sites: u64,
    world_layer: bool,
    selected: Option<Robot>,
    /// Up on the screen, which a ball in the air is lifted to, depends on it.
    flip: bool,
    held: Vec<Held>,
}

/// A line under the toolbar about something that is missing or old.
struct Notice {
    text: String,
    severe: bool,
}

pub fn ui(ui: &mut Ui, cx: &mut Cx<'_>, state: &mut State) {
    let Some(session) = cx.session else { return super::no_session(ui) };
    let Some(gl) = cx.gl else { return failed(ui, "The field needs OpenGL, and the window has none.") };
    if matches!(state.gpu, Gpu::Missing) {
        state.gpu = match Renderer::new(gl) {
            Ok(renderer) => Gpu::Ready(renderer),
            Err(error) => {
                log::error!("{error}");
                Gpu::Failed(error)
            }
        };
        state.shown = None;
    }
    if let Gpu::Failed(error) = &state.gpu {
        return failed(ui, error);
    }

    let (response, painter) = ui.allocate_painter(ui.available_size(), Sense::click_and_drag());
    let view = response.rect;
    let (shown, mut notices) = gather(&session, cx, state);
    if state.shown.as_ref() != Some(&shown) {
        rebuild(&session, cx, state, shown);
        if let Gpu::Ready(renderer) = &mut state.gpu {
            state.scene.instances(&mut state.instances);
            renderer.upload(gl, &state.instances);
        }
    }
    let walls = state.field.walled_area(0.0);
    let region = roi::update(&response, cx.config, cx.stack.live, &mut state.roi, &state.camera, walls);
    notices.extend(region.filter(|region| region.enabled).map(roi_notice));
    move_camera(ui, &response, state);

    let Gpu::Ready(renderer) = &state.gpu else { return };
    let pass = renderer.pass();
    let camera = state.camera;
    let callback = egui_glow::CallbackFn::new(move |info, painter| pass.draw(painter.gl(), &camera, &info));
    painter.rect_filled(view, 0.0, theme::PANE);
    painter.add(egui::PaintCallback { rect: view, callback: std::sync::Arc::new(callback) });
    paint_texts(&painter, view, state);
    if let Some(region) = region {
        roi::paint(&painter, view, &state.camera, region, &state.roi, cx.stack.live);
    }

    let menu_open = response.context_menu_opened();
    if let Some(pos) = response.hover_pos().filter(|_| !menu_open) {
        let point = state.camera.to_field(view, pos);
        let robot = robot_at(state, point);
        if response.clicked_by(PointerButton::Primary) {
            // A point that is asked for comes first, also on a robot. Then a robot is chosen,
            // whatever is drawn over it; drawings have the menu.
            match cx.pick.want.take() {
                Some(want) => cx.pick.got = Some((want, on_field(state, point))),
                None => *cx.selected = robot.map(|robot| (robot.team, robot.id)),
            }
            state.ruler = None;
            ui.ctx().request_repaint();
        }
        if let Some(want) = &cx.pick.want {
            ui.set_cursor_icon(egui::CursorIcon::Crosshair);
            let text = format!("Click the {} (Esc cancels)", want.label());
            label(&painter, pos + egui::vec2(14.0, -8.0), egui::Align2::LEFT_BOTTOM, &text);
        } else if !response.dragged() && !roi::is_hot(&state.roi) && !ui.input(|input| input.modifiers.shift)
        {
            hover(ui, &response, &session, state, point);
        }
        if ui.input(|input| input.modifiers.shift) {
            ui.set_cursor_icon(egui::CursorIcon::Crosshair);
        }
        position_label(&painter, view, point);
    }
    if let Some(ends) = state.ruler {
        paint_ruler(&painter, view, &state.camera, ends);
    }
    let mut used = false;
    if response.secondary_clicked()
        && let Some(pos) = response.interact_pointer_pos()
    {
        let point = state.camera.to_field(view, pos);
        let site = drawing_at(state, point).map(|(site, _)| site);
        state.menu = MenuAt { point, site, simulator: cx.simulator.view.answers };
        let shift = ui.input(|input| input.modifiers.shift);
        used = cx.pick.want.take().is_some() || (!shift && send_there(cx, on_field(state, point)));
        ui.ctx().request_repaint();
    }
    // A click that was an answer or an order opens no menu.
    if !used {
        response.context_menu(|ui| menu(ui, &session, cx, state));
    }
    toolbar(ui, cx, view, state, region, &notices);
    roi::send(ui, cx, &mut state.roi);
}

pub fn save(state: &State, out: &mut Table) {
    out["flip"] = value(state.camera.flip);
    out["world"] = value(state.world_layer);
    out["min_text"] = value(f64::from(state.min_text));
    // Without a camera the field is fitted when it is first shown.
    if let (false, Some(half)) = (state.fitted, state.fitted_to) {
        let camera = [state.camera.center.x, state.camera.center.y, state.camera.scale, half.x, half.y];
        out["camera"] = value(Array::from_iter(camera.map(f64::from)));
    }
}

pub fn load(table: &Table) -> State {
    let flag = |key: &str| table.get(key).and_then(|item| item.as_bool());
    let mut state = State::default();
    state.camera.flip = flag("flip").unwrap_or(false);
    state.world_layer = flag("world").unwrap_or(true);
    if let Some(size) = settings::get_f32(table, "min_text").filter(|size| size.is_finite()) {
        state.min_text = size.clamp(*TEXT_SIZES.start(), *TEXT_SIZES.end());
    }
    let camera: Vec<f32> = settings::get_f32s(table, "camera").collect();
    if let &[x, y, scale, half_x, half_y] = camera.as_slice() {
        state.camera = Camera { center: Vec2::new(x, y), scale, flip: state.camera.flip };
        state.camera.limit();
        state.fitted = false;
        state.fitted_to = Some(Vec2::new(half_x, half_y));
    }
    state
}

/// Frees what the renderer holds on the GPU.
pub fn destroy(state: &mut State, gl: &glow::Context) {
    if let Gpu::Ready(renderer) = std::mem::replace(&mut state.gpu, Gpu::Missing) {
        renderer.destroy(gl);
    }
}

const TEXT_SIZES: std::ops::RangeInclusive<f32> = 6.0..=30.0;

fn failed(ui: &mut Ui, error: &str) {
    ui.centered_and_justified(|ui| ui.colored_label(ui.visuals().error_fg_color, error));
}

/// Which records are current at the cursor, and what to tell the user about them.
fn gather(session: &Session<'_>, cx: &Cx<'_>, state: &State) -> (Shown, Vec<Notice>) {
    let cursor = cx.transport.cursor;
    let mut notices = Vec::new();
    let mut silent = |name: &str, what: &str, start: Timestamp| {
        let age = world::age(start, cursor);
        let freshness = Freshness::of(age);
        let effect = match freshness {
            Freshness::Fresh => return freshness,
            Freshness::Stale => "shown faded",
            Freshness::Gone => "not shown",
        };
        let text = format!("{name} silent for {}: {what} {effect}", timefmt::span(age));
        notices.push(Notice { text, severe: freshness == Freshness::Gone });
        freshness
    };

    let stream = world::stream(session.reader);
    let at_cursor = stream.and_then(|stream| session.reader.at(stream, cursor));
    let world = at_cursor.and_then(|record| {
        let start = session.reader.get(record).ok()?.time;
        Some((record, silent("world frames", "robots and ball", start)))
    });
    // Before the first frame the field is already the one that will be played on.
    let first = || session.reader.stream(stream?).first().copied();
    let geometry = at_cursor.or_else(first);

    let mut ticks = Vec::new();
    let mut incomplete = Vec::new();
    for (position, stream) in session.index.streams.iter().enumerate() {
        let Some(tick) = session.tick_at(stream.module, stream.team, cursor) else { continue };
        let name = &stream.name;
        let freshness = silent(name, "its drawings", tick.start);
        ticks.push((position as u16, tick.record, freshness));
        let Ok(entry) = session.reader.get(tick.record) else { continue };
        if let (Body::Tick(tick), true) = (entry.body, freshness != Freshness::Gone) {
            if tick.debug_lost {
                incomplete.push(format!("{name}: the recorder dropped the drawings of this tick"));
            } else if tick.debug_cut {
                incomplete.push(format!("{name}: some drawings of this tick did not fit and are missing"));
            }
        }
    }
    notices.extend(incomplete.into_iter().map(|text| Notice { text, severe: false }));
    if geometry.is_none() {
        let text = "No world frame recorded: this is a division A field".to_string();
        notices.insert(0, Notice { text, severe: false });
    }
    let shown = Shown {
        session: session.serial,
        geometry,
        world,
        ticks,
        sites: cx.sites.generation,
        world_layer: state.world_layer,
        selected: *cx.selected,
        flip: state.camera.flip,
        held: held_at(cx),
    };
    (shown, notices)
}

/// Builds the scene that `shown` describes, and refits the camera when the field in it has
/// another size.
fn rebuild(session: &Session<'_>, cx: &Cx<'_>, state: &mut State, shown: Shown) {
    let frame = shown.geometry.and_then(|record| world::read(session.reader, record));
    match &frame {
        Some(frame) => state.field = frame.field,
        None if shown.geometry.is_none() => state.field = FieldGeometry::DIVISION_A,
        // A damaged frame among good ones: the field stays as it was.
        None => {}
    }
    // A default field is no reason to give up the camera that was saved for the real one.
    if frame.is_some() || state.fitted {
        let half = state.field.walled_area(0.0).max;
        if state.fitted_to != Some(half) {
            (state.fitted, state.fitted_to) = (true, Some(half));
        }
    }
    let freshness = shown.world.map(|(_, freshness)| freshness);
    let visible = state.world_layer && freshness.is_some_and(|freshness| freshness != Freshness::Gone);
    state.world = frame.filter(|_| visible);

    let layer = state.world.as_ref().zip(freshness);
    let (selected, flip) = (shown.selected, shown.flip);
    let layer = layer.map(|(world, freshness)| WorldLayer { world, freshness, selected, flip });
    let ticks = shown.ticks.iter().filter_map(|&(stream, record, freshness)| {
        let Body::Tick(tick) = session.reader.get(record).ok()?.body else { return None };
        Some(TickLayer { stream, debug: tick.debug, freshness })
    });
    state.scene.rebuild(&state.field, layer, ticks, &shown.held, cx.sites);
    state.shown = Some(shown);
}

/// The orders by hand that are current at the cursor. Those of a team whose commands stopped
/// coming go with its other drawings.
fn held_at(cx: &Cx<'_>) -> Vec<Held> {
    let mut all = Vec::new();
    for (team, ops) in TeamColor::BOTH.into_iter().zip(cx.ops) {
        let Some(commanded) = ops.commanded else { continue };
        let freshness = Freshness::of(world::age(commanded, cx.transport.cursor));
        if freshness == Freshness::Gone {
            continue;
        }
        all.extend(ops::held(ops).map(|(id, order)| Held {
            robot: (team, id),
            freshness,
            target: order.target,
            // What it faces matters only for an order that does not kick at something.
            aim: order.aim.or(order.faces),
        }));
    }
    all
}

/// Sends the chosen robot to a point, when it is held with "go to" and the view is live.
fn send_there(cx: &mut Cx<'_>, point: Vec2) -> bool {
    let robot = cx.selected.filter(|_| cx.stack.live);
    robot.is_some_and(|robot| orders::go_there(cx.stack.held, robot, point))
}

/// The nearest point that is not behind the walls, in whole mm.
fn on_field(state: &State, point: Vec2) -> Vec2 {
    let walls = state.field.walled_area(0.0);
    point.clamp(walls.min, walls.max).round()
}

fn roi_notice(region: roi::Roi) -> Notice {
    match region.area {
        Some(_) => Notice { text: "Vision ignores what is outside the ROI".to_string(), severe: false },
        None => Notice { text: "The ROI is not on the field: vision sees nothing".to_string(), severe: true },
    }
}

/// Wheel, drag, double-click and `F`, and the ruler, which is a drag with Shift.
fn move_camera(ui: &Ui, response: &egui::Response, state: &mut State) {
    let view = response.rect;
    if response.contains_pointer() {
        let (scroll, pinch, pointer) =
            ui.input(|input| (input.smooth_scroll_delta().y, input.zoom_delta(), input.pointer.hover_pos()));
        let factor = (scroll * ZOOM_PER_POINT).exp() * pinch;
        if let Some(pos) = pointer.filter(|_| factor != 1.0) {
            state.camera.zoom_about(view, pos, factor);
            state.fitted = false;
        }
        let typing = ui.ctx().egui_wants_keyboard_input();
        if !typing && ui.input_mut(|input| input.consume_key(Modifiers::NONE, Key::F)) {
            state.fitted = true;
        }
        if !typing && state.ruler.is_some() && ui.input(|input| input.key_pressed(Key::Escape)) {
            state.ruler = None;
        }
    }
    if response.double_clicked() {
        state.fitted = true;
    }

    let held = roi::is_held(&state.roi);
    let shift = ui.input(|input| input.modifiers.shift);
    if !held && response.drag_started_by(PointerButton::Primary) {
        // Where the button went down, not where the pointer was once it counted as a drag.
        let from = ui.input(|input| input.pointer.press_origin()).filter(|_| shift);
        state.ruler = from.map(|pos| [state.camera.to_field(view, pos); 2]);
    }
    if !held && (response.dragged_by(PointerButton::Primary) || response.dragged_by(PointerButton::Middle)) {
        match (&mut state.ruler, response.interact_pointer_pos()) {
            (Some([_, to]), Some(pos)) if response.dragged_by(PointerButton::Primary) => {
                *to = state.camera.to_field(view, pos);
            }
            _ if response.drag_delta() != egui::Vec2::ZERO => {
                state.camera.pan(response.drag_delta());
                state.fitted = false;
            }
            _ => {}
        }
    }
    if state.fitted
        && let Some(half) = state.fitted_to
    {
        state.camera.fit(view, half);
    }
}

fn paint_texts(painter: &egui::Painter, view: Rect, state: &State) {
    let camera = &state.camera;
    for prim in &state.scene.prims {
        let Shape::Text { at, size, align, text } = prim.shape else { continue };
        let text = state.scene.text(text);
        // Whole points, so that zooming does not fill the font texture with every size.
        let drawn = matches!(prim.origin, Origin::Drawing { .. } | Origin::Ball | Origin::Held);
        // The id has to leave something of its robot to see.
        let smallest = if drawn { state.min_text } else { MIN_ID };
        let size = (size * camera.scale).round().clamp(smallest, MAX_TEXT);
        let pos = camera.to_screen(view, at);
        if !view.expand(size * text.len() as f32).contains(pos) {
            continue;
        }
        let ink = prim.style.fill;
        let color = Color32::from_rgba_unmultiplied(ink.r, ink.g, ink.b, ink.a);
        let font = if drawn { FontId::proportional(size) } else { theme::semibold(size) };
        let galley = painter.layout_no_wrap(text.to_string(), font, color);
        let anchor = scene::anchor(align, camera.flip);
        let corner = pos - galley.size() * egui::vec2(anchor.x, anchor.y);
        // Or a text over a line of its own colour is lost, and a dark one on the carpet. Not for
        // the ids of the world layer, which stand on a plain robot.
        let bright = u32::from(ink.r) + u32::from(ink.g) + u32::from(ink.b) > 384;
        if drawn {
            let shadow = if bright { Color32::BLACK } else { Color32::WHITE };
            let shadow = shadow.gamma_multiply_u8(ink.a / 2);
            painter.galley_with_override_text_color(corner + egui::vec2(0.0, 1.0), galley.clone(), shadow);
        }
        painter.galley(corner, galley, color);
    }
}

/// The robot of the world layer nearest to `point`, if the pointer is about on it.
fn robot_at(state: &State, point: Vec2) -> Option<world::Robot> {
    let reach = state.field.robot_radius + SLACK / state.camera.scale;
    let near = state.world.iter().flat_map(|world| &world.robots);
    let near = near.map(|robot| (robot.position.distance(point), *robot));
    let nearest = near.filter(|(distance, _)| *distance <= reach).min_by(|a, b| a.0.total_cmp(&b.0));
    nearest.map(|(_, robot)| robot)
}

/// The call site and the stream of the debug drawing at `point`.
fn drawing_at(state: &State, point: Vec2) -> Option<(u32, u16)> {
    let scale = state.camera.scale;
    let texts = TextView { min_size: state.min_text / scale, flip: state.camera.flip };
    match state.scene.hit(point, SLACK / scale, texts)?.origin {
        Origin::Drawing { site, stream } => Some((site, stream)),
        _ => None,
    }
}

fn hover(ui: &Ui, response: &egui::Response, session: &Session<'_>, state: &State, point: Vec2) {
    let (robot, drawing) = (robot_at(state, point), drawing_at(state, point));
    if robot.is_none() && drawing.is_none() {
        return;
    }
    let tip =
        egui::Tooltip::always_open(ui.ctx().clone(), ui.layer_id(), response.id, egui::PopupAnchor::Pointer);
    tip.gap(14.0).show(|ui| {
        ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);
        if let Some(robot) = robot {
            let color = crate::widgets::team_color(robot.team);
            ui.label(RichText::new(format!("{} {}", robot.team, robot.id)).color(color).strong());
            let heading =
                robot.angle.map_or(String::new(), |angle| format!(", facing {:.0} deg", angle.deg()));
            ui.label(format!("{} mm{heading}", coordinates(robot.position)));
            ui.label(format!("{:.0} mm/s", robot.velocity.length()));
        }
        if robot.is_some() && drawing.is_some() {
            ui.separator();
        }
        if let Some((site, stream)) = drawing {
            let stream = session.index.streams.get(stream as usize);
            let stream = stream.map_or("", |stream| &stream.name);
            match session.reader.sites().get(site) {
                Some(site) => {
                    ui.label(RichText::new(site.name).strong());
                    ui.label(stream);
                    ui.weak(sites::place(site.file, site.line));
                }
                None => _ = ui.label(format!("{stream}, a call site not described yet")),
            }
        }
    });
}

fn menu(ui: &mut Ui, session: &Session<'_>, cx: &mut Cx<'_>, state: &mut State) {
    let MenuAt { point, site, simulator } = state.menu;
    copy_item(ui, &format!("Copy {}", coordinates(point)), || coordinates(point));
    ui.separator();
    if let Some(site) = site {
        let described = session.reader.sites().get(site);
        ui.weak(described.map_or("This drawing", |site| site.name));
        if ui.button("Hide this call site").clicked() {
            cx.sites.set_visible(site, false);
        }
        // Among the drawings: logs and plots keep what is chosen for them.
        if ui.button("Show only this call site").clicked() {
            cx.sites.solo(&[site], draw_sites(session));
        }
        if ui.button("Find in filter").clicked() {
            cx.actions.push(Action::RevealSite(site));
        }
        ui.separator();
    }
    if simulator {
        simulate(ui, cx, on_field(state, point));
        ui.separator();
    }
    let hidden = draw_sites(session).any(|site| !cx.sites.is_visible(site));
    if ui.add_enabled(hidden, egui::Button::new("Show all drawings")).clicked() {
        for site in draw_sites(session) {
            cx.sites.set_visible(site, true);
        }
    }
    ui.horizontal(|ui| {
        ui.label("Smallest text");
        ui.add(egui::DragValue::new(&mut state.min_text).range(TEXT_SIZES).speed(0.1).suffix(" pt"));
    });
}

/// What a simulator can put at `point`.
fn simulate(ui: &mut Ui, cx: &Cx<'_>, point: Vec2) {
    ui.weak("In the simulator");
    if ui.button("Put the ball here").clicked() {
        cx.simulator.send(Order::Ball(Ball { position: point, ..Ball::default() }));
    }
    if let Some((team, id)) = *cx.selected
        && ui.button(format!("Put {team} {id} here")).clicked()
    {
        cx.simulator.send(Order::Robot { team, id, position: point, facing: None });
    }
}

fn draw_sites<'a>(session: &Session<'a>) -> impl Iterator<Item = u32> + use<'a> {
    let sites = session.reader.sites().iter();
    sites.filter(|(_, site)| site.kind == SiteKind::Draw).map(|(id, _)| id)
}

/// Over the top left of the field, with what is stale or missing under it.
fn toolbar(
    ui: &mut Ui,
    cx: &Cx<'_>,
    view: Rect,
    state: &mut State,
    region: Option<roi::Roi>,
    notices: &[Notice],
) {
    let builder =
        egui::UiBuilder::new().max_rect(view.shrink(6.0)).layout(egui::Layout::top_down(egui::Align::Min));
    ui.scope_builder(builder, |ui| {
        ui.set_clip_rect(view.intersect(ui.clip_rect()));
        panel(ui, |ui| {
            ui.horizontal(|ui| {
                let hint = "Show the whole field (F, or double-click)";
                if icons::selectable(ui, state.fitted, icons::FIT, hint).clicked() {
                    state.fitted = true;
                }
                let hint = "Turn the view half a turn, as seen from the other side";
                icons::toggle(ui, &mut state.camera.flip, icons::FLIP, hint);
                let hint = "The robots and the ball as vision sees them";
                icons::toggle(ui, &mut state.world_layer, icons::WORLD, hint);
                roi::button(ui, region, &mut state.roi);
            });
        });
        if let Some(region) = region.filter(|_| state.roi.open) {
            panel(ui, |ui| {
                roi::controls(ui, cx, region, &mut state.roi, &state.camera, &state.field);
            });
        }
        for notice in notices {
            let color = if notice.severe { ui.visuals().error_fg_color } else { ui.visuals().warn_fg_color };
            panel(ui, |ui| _ = ui.colored_label(color, &notice.text));
        }
    });
}

/// A box over the field. A drag or a click on it is not one on the field below. It never has the
/// focus, which would take the first Esc.
fn panel(ui: &mut Ui, content: impl FnOnce(&mut Ui)) {
    ui.scope_builder(egui::UiBuilder::new().sense(Sense::CLICK | Sense::DRAG), |ui| {
        egui::Frame::new().fill(theme::OVER_FIELD).corner_radius(4.0).inner_margin(4.0).show(ui, content);
    });
}

fn position_label(painter: &egui::Painter, view: Rect, point: Vec2) {
    label(
        painter,
        view.left_bottom() + egui::vec2(6.0, -6.0),
        egui::Align2::LEFT_BOTTOM,
        &format!("{} mm", coordinates(point)),
    );
}

fn label(painter: &egui::Painter, pos: Pos2, align: egui::Align2, text: &str) {
    let galley = painter.layout_no_wrap(text.to_string(), FontId::monospace(12.0), Color32::WHITE);
    let rect = align.anchor_size(pos, galley.size() + egui::vec2(8.0, 6.0));
    painter.rect_filled(rect, 4.0, theme::OVER_FIELD);
    painter.galley(rect.min + egui::vec2(4.0, 3.0), galley, Color32::WHITE);
}

fn paint_ruler(painter: &egui::Painter, view: Rect, camera: &Camera, [from, to]: [Vec2; 2]) {
    let ends = [from, to].map(|end| camera.to_screen(view, end));
    painter.line_segment(ends, Stroke::new(3.0, Color32::BLACK));
    painter.line_segment(ends, Stroke::new(1.5, Color32::WHITE));
    for end in ends {
        painter.circle(end, 3.0, Color32::WHITE, Stroke::new(1.0, Color32::BLACK));
    }
    let text = format!("{:.0} mm, {:.1} deg", from.distance(to), Angle::from_vec(to - from).deg());
    // Away from the line, so that the pointer does not cover the text.
    let align = if ends[1].x >= ends[0].x { egui::Align2::LEFT_CENTER } else { egui::Align2::RIGHT_CENTER };
    label(
        painter,
        ends[1] + egui::vec2(16.0 * if ends[1].x >= ends[0].x { 1.0 } else { -1.0 }, 0.0),
        align,
        &text,
    );
}

fn coordinates(point: Vec2) -> String {
    // Adding zero turns -0 into 0.
    format!("{:.0}, {:.0}", point.x.round() + 0.0, point.y.round() + 0.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn saved(state: &State) -> Table {
        let mut table = Table::new();
        save(state, &mut table);
        // Through text, as in the settings file.
        table.to_string().parse::<toml_edit::DocumentMut>().unwrap().as_table().clone()
    }

    #[test]
    fn settings_survive_a_restart() {
        let camera = Camera { center: Vec2::new(-1250.5, 300.0), scale: 0.5, flip: true };
        let state = State {
            camera,
            fitted: false,
            fitted_to: Some(Vec2::new(5200.0, 3700.0)),
            world_layer: false,
            min_text: 14.5,
            ..Default::default()
        };
        let loaded = load(&saved(&state));
        assert_eq!((loaded.camera, loaded.fitted, loaded.fitted_to), (camera, false, state.fitted_to));
        assert_eq!((loaded.world_layer, loaded.min_text), (false, 14.5));
    }

    #[test]
    fn a_fitted_view_is_fitted_again() {
        let state = State { fitted_to: Some(Vec2::new(5200.0, 3700.0)), ..Default::default() };
        let loaded = load(&saved(&state));
        assert!(loaded.fitted && loaded.fitted_to.is_none());
        let empty = load(&Table::new());
        assert!(empty.fitted && empty.world_layer && !empty.camera.flip);
        assert_eq!(empty.min_text, DEFAULT_MIN_TEXT);
    }

    #[test]
    fn broken_settings_give_a_usable_camera() {
        let text = "min_text = nan\nflip = 3\ncamera = [nan, 1e30, -5.0, 1.0, 1.0]\n";
        let doc: toml_edit::DocumentMut = text.parse().unwrap();
        let state = load(doc.as_table());
        assert_eq!(state.min_text, DEFAULT_MIN_TEXT);
        assert!(state.camera.scale > 0.0 && state.camera.center.is_finite());
    }
}
