//! The region of interest of the vision module: the part of the field it looks at.
//!
//! The region is an ordinary value of the stack's configuration. So it is shown as the
//! recording has it at the cursor, and placing it is a config edit like any other: applied
//! at once, offered only while the view is live, and saved from the config pane.

use base::Vec2;
use base::field::FieldGeometry;
use base::geom::{Rect, Segment};
use egui::{Color32, CursorIcon, Response, RichText, Stroke, StrokeKind, Ui, pos2, vec2};
use toml_edit::{Array, Value};

use super::camera::Camera;
use super::grab::{Did, Grab};
use crate::cfg::{Recorded, Toml};
use crate::panes::Cx;
use crate::panes::config::{self, echo::Echoes};
use crate::theme;
use crate::widgets::icons;

// The names are those of `vision::RoiCfg`, where a test guards them.
const ENABLED: &str = "vision.roi.enabled";
const AREA: &str = "vision.roi.area";

/// The region is never made smaller than this, or there would be nothing left to take hold
/// of, mm.
const MIN_SIZE: f32 = 300.0;
/// Beyond every field, and the end of the range that the stack allows, mm.
const LIMIT: f32 = 20_000.0;
/// Dragged sides stop at multiples of this, mm.
const GRID: f32 = 10.0;

/// In force.
const COLOR: Color32 = theme::WARN;
/// Switched off.
const IDLE: Color32 = theme::TEXT_WEAK;
/// Over what vision ignores.
const DIM: Color32 = Color32::from_black_alpha(140);

#[derive(Default)]
pub struct State {
    /// The controls are shown, and the sides can be dragged.
    pub open: bool,
    grab: Grab<Part>,
    /// The side or corner under the pointer or held by it.
    hot: Option<Part>,
    /// What was edited, until the recording has it.
    echoes: Echoes,
}

/// What a drag moves: for each axis the lower side (-1), the upper one (1) or neither (0),
/// and with neither on both axes the whole region.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Part {
    x: i8,
    y: i8,
}

const WHOLE: Part = Part { x: 0, y: 0 };
/// The corners come first: near one, its sides are as near.
const PARTS: [Part; 9] = [
    Part { x: -1, y: -1 },
    Part { x: 1, y: -1 },
    Part { x: -1, y: 1 },
    Part { x: 1, y: 1 },
    Part { x: -1, y: 0 },
    Part { x: 1, y: 0 },
    Part { x: 0, y: -1 },
    Part { x: 0, y: 1 },
    WHOLE,
];

/// The region as it is to be shown in this frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Roi {
    pub enabled: bool,
    /// What of it is within the walls. `None` when that is nothing.
    pub area: Option<Rect>,
}

/// The region at the cursor, or what the person just made of it. `None` when the session has
/// no such setting.
fn read(recorded: &Recorded, echoes: &Echoes, walls: Rect) -> Option<Roi> {
    let value = |path| Some(&echoes.value(path).or_else(|| recorded.value(path))?.value);
    let enabled = value(ENABLED)?.as_bool()?;
    let area = parse(value(AREA)?)?;
    Some(Roi { enabled, area: area.intersection(walls) })
}

fn parse(value: &Value) -> Option<Rect> {
    let numbers = |value: &Value| {
        let pair = value.as_array().filter(|pair| pair.len() == 2)?;
        let number = |index| crate::settings::number(pair.get(index)?).map(|number| number as f32);
        Some(Vec2::new(number(0)?, number(1)?)).filter(|point| point.is_finite())
    };
    let corners = value.as_array().filter(|corners| corners.len() == 2)?;
    Some(Rect::from_corners(numbers(corners.get(0)?)?, numbers(corners.get(1)?)?))
}

/// The value for a region that is shown as `area`. A side at the wall is one without a limit: a
/// ball that flies is seen beyond the walls, and the next field may be larger.
fn to_toml(area: Rect, walls: Rect) -> Toml {
    let mut area = area;
    for axis in 0..2 {
        if area.min[axis] < walls.min[axis] + 1.0 {
            area.min[axis] = -LIMIT;
        }
        if area.max[axis] > walls.max[axis] - 1.0 {
            area.max[axis] = LIMIT;
        }
    }
    // Adding zero turns -0 into 0.
    let corner = |at: Vec2| Array::from_iter((at.round() + Vec2::ZERO).to_array().map(f64::from));
    Toml::new(&Value::Array(Array::from_iter([corner(area.min), corner(area.max)])))
}

/// Where a part of the region is.
fn place(area: Rect, part: Part) -> Vec2 {
    area.center() + area.size() * 0.5 * Vec2::new(f32::from(part.x), f32::from(part.y))
}

/// The part within `reach` of a point. A side can be taken anywhere along it.
fn part_at(area: Rect, point: Vec2, reach: f32) -> Option<(Part, Vec2)> {
    let distance = |part: Part| {
        let at = place(area, part);
        let half = area.size() * 0.5;
        let mut along = Vec2::ZERO;
        if part != WHOLE {
            // A side lies along the axis on which it is neither end.
            along = half * Vec2::new(f32::from(part.x == 0), f32::from(part.y == 0));
        }
        Segment::new(at - along, at + along).distance(point)
    };
    let found = PARTS.into_iter().find(|part| distance(*part) <= reach);
    found.map(|part| (part, place(area, part)))
}

/// The region once a part of it is at `to`. It stays within the walls.
fn moved(area: Rect, part: Part, to: Vec2, walls: Rect) -> Rect {
    let to = (to / GRID).round() * GRID;
    if part == WHOLE {
        let half = area.size() * 0.5;
        let room = Rect { min: walls.min + half, max: walls.max - half };
        return Rect::from_center(room.nearest_inside(to), area.size());
    }
    let mut area = area;
    for (axis, side) in [part.x, part.y].into_iter().enumerate() {
        // The walls win over the least size, on a field that is smaller than that.
        match side {
            -1 => area.min[axis] = to[axis].min(area.max[axis] - MIN_SIZE).max(walls.min[axis]),
            1 => area.max[axis] = to[axis].max(area.min[axis] + MIN_SIZE).min(walls.max[axis]),
            _ => {}
        }
    }
    area
}

/// Takes in the pointer and returns the region to show. It can be dragged while its controls are
/// open and the view is `live`. To be called before the camera takes
/// the drag, which it must not when [`is_held`] says so.
pub fn update(
    response: &Response,
    recorded: &Recorded,
    live: bool,
    state: &mut State,
    camera: &Camera,
    walls: Rect,
) -> Option<Roi> {
    if !live {
        state.echoes.clear();
    }
    let mut roi = read(recorded, &state.echoes, walls);
    state.hot = None;
    let area = roi.and_then(|roi| roi.area).filter(|_| state.open && live);
    let Some(area) = area else {
        state.grab.cancel(response);
        return roi;
    };
    let find = |point, reach| part_at(area, point, reach);
    let (part, to, dropped) = match state.grab.update(response, response.rect, camera, find) {
        Did::Nothing => return roi,
        Did::Over(part) => {
            state.hot = Some(part);
            response.ctx.set_cursor_icon(cursor(part, false));
            return roi;
        }
        Did::Moving(part, to) => (part, to, false),
        Did::Dropped(part, to) => (part, to, true),
    };
    state.hot = Some(part);
    response.ctx.set_cursor_icon(cursor(part, true));
    let area = moved(area, part, to, walls);
    // Only the place where it is dropped is sent: on the way there a side can pass over
    // robots, which must not vanish for that.
    if dropped {
        edit(&response.ctx, state, AREA, to_toml(area, walls));
    }
    if let Some(roi) = &mut roi {
        roi.area = Some(area);
    }
    roi
}

/// Whether the pointer is at a part of the region that it can drag.
pub fn is_hot(state: &State) -> bool {
    state.hot.is_some()
}

pub fn is_held(state: &State) -> bool {
    state.grab.is_held()
}

fn edit(ctx: &egui::Context, state: &mut State, path: &str, value: Toml) {
    let now = ctx.input(|input| input.time);
    state.echoes.edit(path, Some(value), false, now);
}

/// Sends what was edited in this frame.
pub fn send(ui: &Ui, cx: &Cx<'_>, state: &mut State) {
    let now = ui.input(|input| input.time);
    for (path, text) in state.echoes.end_frame(now, |path| cx.config.value(path)) {
        match config::set(&path, &text) {
            Ok(request) => cx.stack.send(request),
            Err(why) => log::error!("{path}: {why}"),
        }
    }
    if let Some(wait) = state.echoes.next_frame(now) {
        ui.ctx().request_repaint_after_secs(wait as f32);
    }
}

/// The sides are upright on the screen also when the view is turned half a turn, and a
/// diagonal stays the same one.
fn cursor(part: Part, held: bool) -> CursorIcon {
    match (part.x, part.y) {
        (0, 0) if held => CursorIcon::Grabbing,
        (0, 0) => CursorIcon::Grab,
        (_, 0) => CursorIcon::ResizeHorizontal,
        (0, _) => CursorIcon::ResizeVertical,
        (x, y) if x == y => CursorIcon::ResizeNeSw,
        _ => CursorIcon::ResizeNwSe,
    }
}

/// Dims what vision ignores, and frames what it looks at.
pub fn paint(
    painter: &egui::Painter,
    view: egui::Rect,
    camera: &Camera,
    roi: Roi,
    state: &State,
    live: bool,
) {
    if !roi.enabled && !state.open {
        return;
    }
    let on_screen = |area: Rect| {
        egui::Rect::from_two_pos(camera.to_screen(view, area.min), camera.to_screen(view, area.max))
    };
    let color = if roi.enabled { COLOR } else { IDLE };
    let Some(area) = roi.area else {
        if roi.enabled {
            painter.rect_filled(view, 0.0, DIM);
        }
        return;
    };
    let rect = on_screen(area);
    if roi.enabled {
        // What of the view is above, below, left and right of it.
        let inner = rect.intersect(view);
        let around = if inner.is_positive() {
            vec![
                egui::Rect::from_min_max(view.min, pos2(view.max.x, inner.min.y)),
                egui::Rect::from_min_max(pos2(view.min.x, inner.max.y), view.max),
                egui::Rect::from_min_max(pos2(view.min.x, inner.min.y), pos2(inner.min.x, inner.max.y)),
                egui::Rect::from_min_max(pos2(inner.max.x, inner.min.y), pos2(view.max.x, inner.max.y)),
            ]
        } else {
            vec![view]
        };
        for part in around.into_iter().filter(|part| part.is_positive()) {
            painter.rect_filled(part, 0.0, DIM);
        }
    }
    painter.rect_stroke(rect, 0.0, Stroke::new(4.0, Color32::from_black_alpha(160)), StrokeKind::Middle);
    painter.rect_stroke(rect, 0.0, Stroke::new(2.0, color), StrokeKind::Middle);
    if !state.open || !live {
        return;
    }
    for part in PARTS {
        let at = camera.to_screen(view, place(area, part));
        let hot = state.hot == Some(part);
        let fill = if hot { Color32::WHITE } else { color };
        let edge = Stroke::new(1.5, Color32::BLACK);
        if part == WHOLE {
            painter.circle(at, if hot { 9.0 } else { 7.0 }, fill, edge);
            for arm in [vec2(4.0, 0.0), vec2(0.0, 4.0)] {
                painter.line_segment([at - arm, at + arm], edge);
            }
        } else {
            let size = if hot { 13.0 } else { 10.0 };
            let square = egui::Rect::from_center_size(at, vec2(size, size));
            painter.rect(square, 1.0, fill, edge, StrokeKind::Middle);
        }
    }
}

/// The switch in the toolbar that opens the controls. It has the colour of the region while
/// that is in force.
pub fn button(ui: &mut Ui, roi: Option<Roi>, state: &mut State) {
    let mut text = RichText::new(icons::REGION);
    if roi.is_some_and(|roi| roi.enabled) {
        text = text.color(COLOR);
    }
    let Some(_) = roi else {
        let button = ui.add_enabled(false, icons::framed(false, text));
        button.on_disabled_hover_text("This session has no region of interest recorded");
        return;
    };
    let hint = "The region of interest: the part of the field that vision looks at";
    if icons::named(ui.add(icons::framed(state.open, text)), Some(state.open), hint).clicked() {
        state.open = !state.open;
    }
}

/// The controls below the toolbar.
pub fn controls(
    ui: &mut Ui,
    cx: &Cx<'_>,
    roi: Roi,
    state: &mut State,
    camera: &Camera,
    field: &FieldGeometry,
) {
    let live = cx.stack.live;
    ui.horizontal(|ui| {
        ui.add_enabled_ui(live, |ui| {
            let mut enabled = roi.enabled;
            if ui.checkbox(&mut enabled, "Ignore what is outside").changed() {
                edit(ui.ctx(), state, ENABLED, Toml::new(&enabled.into()));
            }
            let walls = field.walled_area(0.0);
            let lower = Rect { max: walls.max.with_x(0.0), ..walls };
            let upper = Rect { min: walls.min.with_x(0.0), ..walls };
            // As they are on the screen.
            let (left, right) = if camera.flip { (upper, lower) } else { (lower, upper) };
            for (name, area) in [("Whole field", walls), ("Left half", left), ("Right half", right)] {
                if ui.button(name).clicked() {
                    edit(ui.ctx(), state, AREA, to_toml(area, walls));
                }
            }
        });
    });
    let extent = roi.area.map_or("The region is not on the field".to_string(), |Rect { min, max }| {
        format!("x {:.0} to {:.0}, y {:.0} to {:.0} mm", min.x, max.x, min.y, max.y)
    });
    ui.label(extent);
    let unsaved = |path| {
        let index = cx.config.entries.iter().position(|entry| entry.path == path);
        index.is_some_and(|index| cx.config.is_unsaved(index))
    };
    if let Some(why) = cx.why_not_live() {
        ui.weak(format!("Cannot be changed. {why}"));
    } else if unsaved(ENABLED) || unsaved(AREA) {
        ui.weak("Not saved. The Config pane has the button to save.");
    } else {
        ui.weak("Drag a side, a corner or the middle.");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::demo::stack::Cfg;
    use crate::testing::{Recording, START, TempDir};
    use base::Vec2 as V;
    use egui::{Event, Modifiers, PointerButton, Pos2, Sense};
    use record::store::{ConfigPart, SegmentSize, Writer};

    const WALLS: Rect = Rect { min: V::new(-4800.0, -3300.0), max: V::new(4800.0, 3300.0) };
    const AREA_NOW: Rect = Rect { min: V::new(-3000.0, -2000.0), max: V::new(1000.0, 2000.0) };

    /// A session that starts with this configuration.
    fn recorded(text: &str) -> Recorded {
        let dir = TempDir::new("roi");
        let size = SegmentSize { bytes: 1 << 20, rows: 1 << 10 };
        let mut writer = Writer::create(dir.path(), START, START, "test", size).unwrap();
        let (cfg, problems) = ::config::from_text::<Cfg>(text);
        assert_eq!(problems, []);
        let schema = ::config::schema_toml(&::config::schema::<Cfg>());
        writer.config(ConfigPart::Schema, 1, START, schema.as_bytes()).unwrap();
        writer.config(ConfigPart::Values, 1, START, ::config::to_text(&cfg).as_bytes()).unwrap();
        writer.close();
        let recording = Recording::open(dir);
        let mut recorded = Recorded::default();
        recorded.update(&recording.reader, 1, START);
        recorded
    }

    #[test]
    fn the_region_is_what_the_recording_says_within_the_walls() {
        let roi = |text: &str| read(&recorded(text), &Echoes::default(), WALLS).unwrap();
        assert_eq!(roi(""), Roi { enabled: false, area: Some(WALLS) });
        let area = Some(Rect { min: V::new(-4800.0, -10.0), max: V::new(0.0, 3300.0) });
        let text = "[vision.roi]\nenabled = true\narea = [[0, 9000], [-9000, -10]]";
        assert_eq!(roi(text), Roi { enabled: true, area });
        let text = "[vision.roi]\nenabled = true\narea = [[5000, 0], [6000, 100]]";
        assert_eq!(roi(text), Roi { enabled: true, area: None });
        // A session of a build that had no region.
        assert_eq!(read(&Recorded::default(), &Echoes::default(), WALLS), None);
    }

    #[test]
    fn a_region_survives_being_written() {
        assert_eq!(parse(&to_toml(AREA_NOW, WALLS).value), Some(AREA_NOW));
        let half = Rect { min: V::new(-0.0, -0.4), max: V::new(10.4, 20.0) };
        assert_eq!(to_toml(half, WALLS).text, "[[0.0, 0.0], [10.0, 20.0]]");
        for text in ["3", "[]", "[[1, 2]]", "[[1, 2], [3]]", "[[1, 2], [3, nan]]", "[[1, 2], [3, 'x']]"] {
            assert_eq!(parse(&text.parse().unwrap()), None, "{text}");
        }
    }

    #[test]
    fn a_side_at_the_wall_has_no_limit() {
        let whole = to_toml(WALLS, WALLS);
        assert_eq!(whole.text, "[[-20000.0, -20000.0], [20000.0, 20000.0]]");
        assert_eq!(parse(&whole.value).unwrap().intersection(WALLS), Some(WALLS), "shown as before");
        let left = Rect { max: WALLS.max.with_x(0.0), ..WALLS };
        assert_eq!(to_toml(left, WALLS).text, "[[-20000.0, -20000.0], [0.0, 20000.0]]");
    }

    #[test]
    fn a_side_is_taken_anywhere_and_a_corner_before_its_sides() {
        let part = |x, y| part_at(AREA_NOW, V::new(x, y), 90.0).map(|(part, _)| (part.x, part.y));
        assert_eq!(part(1050.0, 1300.0), Some((1, 0)));
        assert_eq!(part(-2500.0, -2050.0), Some((0, -1)));
        assert_eq!(part(1050.0, 1950.0), Some((1, 1)));
        assert_eq!(part(-3000.0, 2000.0), Some((-1, 1)));
        assert_eq!(part(-1000.0, 40.0), Some((0, 0)));
        assert_eq!(part(0.0, 1000.0), None, "inside, but at nothing");
        assert_eq!(part(1100.0, 0.0), None);
    }

    #[test]
    fn a_moved_part_stays_within_the_walls_and_leaves_something_to_hold() {
        let to = |x, y, at: V| {
            let Rect { min, max } = moved(AREA_NOW, Part { x, y }, at, WALLS);
            [min.x, min.y, max.x, max.y]
        };
        assert_eq!(to(1, 0, V::new(2003.0, 777.0)), [-3000.0, -2000.0, 2000.0, 2000.0]);
        assert_eq!(to(-1, 1, V::new(-9000.0, 9000.0)), [-4800.0, -2000.0, 1000.0, 3300.0]);
        assert_eq!(to(-1, 0, V::new(3000.0, 0.0)), [700.0, -2000.0, 1000.0, 2000.0]);
        assert_eq!(to(0, 0, V::new(0.0, 0.0)), [-2000.0, -2000.0, 2000.0, 2000.0]);
        assert_eq!(to(0, 0, V::new(9000.0, -9000.0)), [800.0, -3300.0, 4800.0, 700.0]);
    }

    /// Drags the right side 1000 mm to the right. Returns what was shown while the pointer
    /// moved and at the end, and what was sent.
    fn drag(open: bool, live: bool) -> ([Option<Rect>; 2], Vec<(String, String)>) {
        let recorded = recorded("vision.roi.area = [[-3000, -2000], [1000, 2000]]");
        let (ctx, camera) = (egui::Context::default(), Camera::default());
        let view = egui::Rect::from_min_size(Pos2::ZERO, vec2(1000.0, 800.0));
        let mut state = State { open, ..State::default() };
        let mut sent = Vec::new();
        let mut frame = |events| {
            let mut shown = None;
            let input = egui::RawInput { screen_rect: Some(view), events, ..Default::default() };
            let mut output = ctx.run_ui(input, |ui| {
                let response = ui.interact(view, egui::Id::unique("field"), Sense::click_and_drag());
                shown = update(&response, &recorded, live, &mut state, &camera, WALLS).unwrap().area;
                sent.extend(state.echoes.end_frame(0.0, |path| recorded.value(path)));
            });
            output.textures_delta.clear();
            shown
        };
        let button = |pos, pressed| Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        let from = camera.to_screen(view, V::new(1000.0, 500.0));
        let to = from + vec2(100.0, 0.0);
        frame(vec![Event::PointerMoved(from)]);
        frame(vec![button(from, true)]);
        let moving = frame(vec![Event::PointerMoved(to)]);
        frame(vec![button(to, false)]);
        ([moving, frame(vec![])], sent)
    }

    #[test]
    fn a_drag_is_shown_at_once_and_sent_once_where_it_ends() {
        let wider = Rect { max: V::new(2000.0, 2000.0), ..AREA_NOW };
        let (shown, sent) = drag(true, true);
        assert_eq!(shown, [Some(wider); 2], "also before the recording has it");
        assert_eq!(sent, [(AREA.to_string(), "[[-3000.0, -2000.0], [2000.0, 2000.0]]".to_string())]);
        let still = ([Some(AREA_NOW); 2], vec![]);
        assert_eq!(drag(false, true), still, "the controls are closed");
        assert_eq!(drag(true, false), still, "not live");
    }
}
