//! Paints the field, the play on it, and the robots of the playback.

use base::field::FieldGeometry;
use base::geom::Rect as FieldRect;
use base::{Duration, TeamColor, Vec2, Vec3};
use egui::{Align2, Color32, FontId, Painter, Pos2, Rect, Shape, Stroke, StrokeKind, pos2, vec2};
use playbook::{After, Fault, Lift, Pass, Play, Point, Runner, Timing, letter};

use super::edit::{self, Part};
use super::trial::Tried;
use crate::panes::field::camera::Camera;
use crate::widgets::team_color;

const GROUND: Color32 = Color32::from_rgb(0x0d, 0x12, 0x10);
const LINES: Color32 = Color32::from_rgb(0x5b, 0x66, 0x61);
const AREA: Color32 = Color32::from_rgb(0x4a, 0xde, 0x80);
pub const KICK: Color32 = Color32::from_rgb(0xfb, 0x92, 0x3c);
const BALL: Color32 = Color32::from_rgb(0xff, 0x7a, 0x1a);
const FAULT: Color32 = Color32::from_rgb(0xef, 0x44, 0x44);
const PANEL: Color32 = Color32::from_rgba_premultiplied(10, 14, 12, 200);
/// One for each runner a play can have.
const RUNNERS: [Color32; playbook::MAX_RUNNERS] = [
    Color32::from_rgb(0x4f, 0xc3, 0xf7),
    Color32::from_rgb(0xff, 0xd5, 0x4f),
    Color32::from_rgb(0xce, 0x93, 0xd8),
    Color32::from_rgb(0xa5, 0xd6, 0xa7),
    Color32::from_rgb(0xf4, 0x8f, 0xb1),
    Color32::from_rgb(0x4d, 0xd0, 0xc1),
    Color32::from_rgb(0xff, 0xab, 0x91),
    Color32::from_rgb(0x9f, 0xa8, 0xda),
    Color32::from_rgb(0xdc, 0xe7, 0x75),
];

/// The size of the ball, mm.
const BALL_RADIUS: f32 = 21.0;
/// From the centre of a robot to the ball that it is about to kick, mm.
const KICKER_DISTANCE: f32 = 110.0;
/// Handles are never smaller than this on the screen, in points.
const HANDLE: f32 = 5.0;

pub fn runner_color(runner: usize) -> Color32 {
    RUNNERS[runner % RUNNERS.len()]
}

/// From the field to the screen. A play is always drawn with the ball on the +y side, and `mirrored`
/// shows it as it is played on the other one.
#[derive(Clone, Copy)]
pub struct View {
    pub rect: Rect,
    pub camera: Camera,
    pub mirrored: bool,
}

impl View {
    /// From the frame of the play to that of the field, and back.
    pub fn turn(&self, at: Vec2) -> Vec2 {
        if self.mirrored { Vec2::new(at.x, -at.y) } else { at }
    }

    fn field(&self, at: Vec2) -> Pos2 {
        self.camera.to_screen(self.rect, at)
    }

    /// Of a point of the play.
    fn play(&self, at: Vec2) -> Pos2 {
        self.field(self.turn(at))
    }

    fn length(&self, mm: f32) -> f32 {
        mm * self.camera.scale
    }

    fn handle(&self, mm: f32) -> f32 {
        self.length(mm).max(HANDLE)
    }
}

pub fn ground(painter: &Painter, view: &View, field: &FieldGeometry) {
    painter.rect_filled(view.rect, 0.0, GROUND);
    let stroke = Stroke::new(view.length(field.line_thickness).max(1.0), LINES);
    let rect = |area: FieldRect| Rect::from_two_pos(view.field(area.min), view.field(area.max));
    let outline = |area| painter.rect_stroke(rect(area), 0.0, stroke, StrokeKind::Middle);
    outline(field.playing_area(0.0));
    outline(field.own_penalty_area(0.0, 0.0));
    outline(field.opp_penalty_area(0.0, 0.0));
    painter.circle_stroke(view.field(Vec2::ZERO), view.length(field.center_circle_radius), stroke);
    let half = field.half_width();
    painter.line_segment([Vec2::new(0.0, -half), Vec2::new(0.0, half)].map(|at| view.field(at)), stroke);
    for (goal, side) in [(field.own_goal(), -1.0), (field.opp_goal(), 1.0)] {
        let post = Vec2::new(0.0, field.goal_width / 2.0);
        let back = Vec2::new(side * field.goal_depth, 0.0);
        let net = [goal - post, goal - post + back, goal + post + back, goal + post];
        painter.line(net.map(|at| view.field(at)).to_vec(), Stroke::new(stroke.width + 1.0, LINES));
    }
}

/// Where the ball may be. The side that is shown is the one that can be changed.
pub fn area(painter: &Painter, view: &View, play: &Play, hot: Option<Part>) {
    let area = play.area.rect();
    let on_screen = |view: &View| Rect::from_two_pos(view.play(area.min), view.play(area.max));
    let other = View { mirrored: !view.mirrored, ..*view };
    painter.rect_filled(on_screen(&other), 0.0, AREA.gamma_multiply(0.03));
    let rect = on_screen(view);
    painter.rect_filled(rect, 0.0, AREA.gamma_multiply(0.08));
    let is_hot = matches!(hot, Some(Part::Area { .. }));
    let color = AREA.gamma_multiply(if is_hot { 0.9 } else { 0.45 });
    painter.rect_stroke(rect, 0.0, Stroke::new(1.0, color), StrokeKind::Middle);
    if let Some(Part::Area { x, y }) = hot {
        let at = view.play(edit::side(play.area, x, y));
        painter.rect_filled(Rect::from_center_size(at, vec2(10.0, 10.0)), 1.0, AREA);
    }
}

/// How the play is drawn.
pub struct Look<'a> {
    pub selected: Option<Point>,
    pub hot: Option<Part>,
    pub faults: &'a [Fault],
    /// Behind something else that matters more.
    pub faint: bool,
}

pub fn play(painter: &Painter, view: &View, play: &Play, ball: Vec2, pass: &Pass, look: &Look<'_>) {
    let strength = if look.faint { 0.35 } else { 1.0 };
    kick(painter, view, play, ball, pass, look, strength);
    let selected = look.selected.map(|point| usize::from(point.runner));
    let others = (0..play.runners.len()).filter(|runner| Some(*runner) != selected);
    // The selected one goes on top, where it is also found first.
    for index in others.chain(selected.filter(|runner| *runner < play.runners.len())) {
        let dimmed = selected.is_some_and(|selected| selected != index);
        let strength = if dimmed { 0.6 * strength } else { strength };
        run(painter, view, index, &play.runners[index], look, strength);
    }
    if let Some(selected) = look.selected.filter(|_| !look.faint) {
        for (point, middle) in edit::legs(play, selected.runner) {
            let hot = look.hot == Some(Part::Leg(point));
            let color = runner_color(usize::from(point.runner));
            let stroke = Stroke::new(1.5, color.gamma_multiply(if hot { 1.0 } else { 0.6 }));
            painter.circle(view.play(middle), if hot { 6.0 } else { 3.5 }, GROUND, stroke);
        }
    }
}

fn kick(
    painter: &Painter,
    view: &View,
    play: &Play,
    ball: Vec2,
    pass: &Pass,
    look: &Look<'_>,
    strength: f32,
) {
    let color = KICK.gamma_multiply(strength);
    let stroke = Stroke::new(2.0, color);
    let (from, to) = (view.play(ball), view.play(play.ball.target));
    let landing = pass.bounce.filter(|_| play.ball.lift == Lift::Chip).map(|bounce| view.play(bounce));
    if let Some(landing) = landing {
        // In the air it passes over robots.
        painter.extend(Shape::dashed_line(&[from, landing], stroke, 7.0, 5.0));
        painter.circle_stroke(landing, 4.0, stroke);
        if from.distance(to) > from.distance(landing) {
            arrow(painter, landing, to, stroke);
        }
    } else {
        arrow(painter, from, to, stroke);
    }
    let hot = look.hot == Some(Part::Target);
    let is_fault = look.faults.contains(&Fault::TargetOutside);
    let radius = view.handle(90.0) + if hot { 2.0 } else { 0.0 };
    let ring = if is_fault { FAULT } else { color };
    painter.circle_stroke(to, radius, Stroke::new(if hot { 3.0 } else { 2.0 }, ring));
    for arm in [vec2(1.0, 0.0), vec2(0.0, 1.0)] {
        painter.line_segment([to - arm * (radius + 4.0), to + arm * (radius + 4.0)], Stroke::new(1.0, ring));
    }
}

fn run(painter: &Painter, view: &View, index: usize, runner: &Runner, look: &Look<'_>, strength: f32) {
    let color = runner_color(index).gamma_multiply(strength);
    let places: Vec<Pos2> = runner.points().map(|at| view.play(at)).collect();
    let stroke = Stroke::new(2.0, color);
    for leg in places.windows(2) {
        if runner.optional {
            painter.extend(Shape::dashed_line(leg, stroke, 5.0, 4.0));
        } else {
            painter.line_segment([leg[0], leg[1]], stroke);
        }
        head(painter, leg[0].lerp(leg[1], 0.5), leg[1] - leg[0], stroke);
    }
    let last = places.len() - 1;
    for (i, at) in places.iter().enumerate() {
        let point = Point { runner: index as u8, index: i as u8 };
        let hot = look.hot == Some(Part::Point(point));
        let radius = view.handle(90.0) + if hot { 2.0 } else { 0.0 };
        let edge = if look.selected == Some(point) && !look.faint { Color32::WHITE } else { color };
        let edge = Stroke::new(2.0, edge);
        let waits = i == last && runner.after != After::Free;
        // Filled where it stays, a square where it stands in the way.
        let fill = if waits { color.gamma_multiply(0.75) } else { GROUND.gamma_multiply(0.8) };
        if i == last && runner.after == After::Stay {
            let square = Rect::from_center_size(*at, vec2(2.0, 2.0) * radius);
            painter.rect(square, 2.0, fill, edge, StrokeKind::Middle);
        } else {
            painter.circle(*at, radius, fill, edge);
        }
        let name = if i == 0 { letter(index as u8).to_string() } else { i.to_string() };
        let text = if waits { Color32::BLACK } else { color };
        // A digit in a small dot would only be a blot.
        if radius >= 7.0 {
            painter.text(*at, Align2::CENTER_CENTER, name, FontId::proportional(1.3 * radius), text);
        } else if i == 0 {
            painter.text(
                *at - vec2(0.0, 7.0),
                Align2::CENTER_BOTTOM,
                name,
                FontId::proportional(12.0),
                color,
            );
        }
        if look.faults.iter().any(|fault| is_about(fault, point)) {
            painter.circle_stroke(*at, radius + 5.0, Stroke::new(2.5, FAULT));
        }
    }
}

/// Whether a person should look at `point` because of `fault`.
pub fn is_about(fault: &Fault, point: Point) -> bool {
    match fault {
        Fault::Outside(at) | Fault::InPenaltyArea(at) => *at == point,
        Fault::Collide(a, b) => point.runner == *a || point.runner == *b,
        _ => false,
    }
}

fn arrow(painter: &Painter, from: Pos2, to: Pos2, stroke: Stroke) {
    painter.line_segment([from, to], stroke);
    head(painter, from.lerp(to, 0.6), to - from, stroke);
}

/// The head of an arrow in the middle of a line, where no handle covers it.
fn head(painter: &Painter, tip: Pos2, along: egui::Vec2, stroke: Stroke) {
    let length = along.length();
    if length < 30.0 {
        return;
    }
    let along = along / length * 8.0;
    let across = along.rot90() * 0.55;
    let corners = vec![tip + along * 0.5, tip - along * 0.5 + across, tip - along * 0.5 - across];
    painter.add(Shape::convex_polygon(corners, stroke.color, Stroke::NONE));
}

/// The free kick itself, which can be dragged.
pub fn ball(painter: &Painter, view: &View, at: Vec2, hot: bool) {
    let at = view.play(at);
    let radius = view.length(BALL_RADIUS).max(4.0) + if hot { 2.0 } else { 0.0 };
    painter.circle(at, radius, BALL, Stroke::new(1.5, Color32::BLACK));
    painter.circle_stroke(at, radius + 5.0, Stroke::new(1.0, BALL.gamma_multiply(0.7)));
}

/// The robots of the play and the ball as they would be at `time`.
pub fn drawn(painter: &Painter, view: &View, play: &Play, from: Vec2, timing: &Timing, time: Duration) {
    let way = (play.ball.target - from).normalize_or(Vec2::X);
    let kicker = from - way * KICKER_DISTANCE;
    robot(painter, view, view.play(kicker), Some(view.play(kicker + way)), Color32::GRAY, "K");
    for (slot, runner) in play.runners.iter().enumerate() {
        let at = view.play(timing.runner(slot, runner, time));
        robot(painter, view, at, None, runner_color(slot), &letter(slot as u8).to_string());
    }
    let ball = timing.ball(time);
    flying_ball(painter, view, view.play(ball.truncate()), ball);
}

fn robot(painter: &Painter, view: &View, at: Pos2, towards: Option<Pos2>, color: Color32, name: &str) {
    let radius = view.handle(90.0).max(7.0);
    painter.circle(at, radius, color, Stroke::new(1.5, Color32::WHITE));
    if let Some(towards) = towards {
        let front = (towards - at).normalized() * radius;
        painter.line_segment([at, at + front], Stroke::new(2.0, Color32::WHITE));
    }
    // Whatever can be read on the color.
    let text = if color.intensity() > 0.5 { Color32::BLACK } else { Color32::WHITE };
    painter.text(at, Align2::CENTER_CENTER, name, FontId::proportional(1.3 * radius), text);
}

/// A ball in the air is drawn larger, beside its shadow.
fn flying_ball(painter: &Painter, view: &View, ground: Pos2, ball: Vec3) {
    let radius = view.length(BALL_RADIUS).max(4.0);
    let height = view.length(ball.z.max(0.0));
    if height > 1.0 {
        painter.circle_filled(ground, radius, Color32::from_black_alpha(150));
    }
    let grown = radius * (1.0 + ball.z.max(0.0) / 1500.0);
    painter.circle(ground - vec2(0.0, 0.5 * height), grown, BALL, Stroke::new(1.0, Color32::BLACK));
}

/// What the simulator made of the play, at `time`, and the ways that our robots and the ball took
/// since the free kick was given.
pub fn tried(painter: &Painter, view: &View, tried: &Tried, time: f32) {
    let frames = tried.until(time);
    let given = tried.given.unwrap_or(0.0);
    let since = frames.partition_point(|frame| frame.time < given);
    let Some(now) = frames.last() else { return };
    // Every few frames are enough for a way.
    let steps = || frames[since..].iter().step_by(4).chain([now]);
    for robot in now.robots.iter().filter(|robot| robot.team == super::trial::US) {
        let way = steps().filter_map(|frame| {
            let robot = frame.robots.iter().find(|other| (other.team, other.id) == (robot.team, robot.id));
            Some(view.field(robot?.position))
        });
        let color = team_color(robot.team).gamma_multiply(0.45);
        painter.line(way.collect(), Stroke::new(1.5, color));
    }
    let way = steps().filter_map(|frame| Some(view.field(frame.ball?.truncate())));
    painter.line(way.collect(), Stroke::new(1.5, BALL.gamma_multiply(0.8)));
    for state in &now.robots {
        let at = view.field(state.position);
        let front = state.position + Vec2::new(state.angle.cos(), state.angle.sin()) * 90.0;
        robot(painter, view, at, Some(view.field(front)), team_color(state.team), &state.id.to_string());
    }
    if let Some(ball) = now.ball {
        flying_ball(painter, view, view.field(ball.truncate()), ball);
    }
}

pub fn label(painter: &Painter, pos: Pos2, align: Align2, text: &str) {
    let galley = painter.layout_no_wrap(text.to_string(), FontId::proportional(12.0), Color32::WHITE);
    let rect = align.anchor_size(pos, galley.size() + vec2(8.0, 6.0));
    // Not over the edge of the pane.
    let bounds = painter.clip_rect();
    let shift = vec2((bounds.right() - rect.right()).min(0.0), (bounds.bottom() - rect.bottom()).min(0.0));
    let rect = rect.translate(shift);
    painter.rect_filled(rect, 4.0, PANEL);
    painter.galley(rect.min + vec2(4.0, 3.0), galley, Color32::WHITE);
}

/// The legend of what the two teams are, while a try is shown.
pub fn teams(painter: &Painter, view: &View) {
    let at = pos2(view.rect.right() - 8.0, view.rect.top() + 8.0);
    let ours = if super::trial::US == TeamColor::Blue { "We are blue" } else { "We are yellow" };
    label(painter, at, Align2::RIGHT_TOP, ours);
}
