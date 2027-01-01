//! What is on the field at one moment, as one list of shapes in paint order.
//!
//! [`Scene`] is built from the world frame and the ticks current at the cursor, and only
//! when one of them changes. It is in field coordinates and knows no camera: `instances`
//! turns it into what the GPU draws, [`Scene::hit`] finds the drawing under the pointer, and
//! the pane paints its texts.

use base::field::FieldGeometry;
use base::msg::BallState;
use base::{Angle, Duration, TeamColor, Vec2, Vec3, ball};
use record::item::{Align, Body, Shape as Recorded};
use record::{Color, Style};

use super::render::{Instance, InstanceKind};
use super::world::{Ball, World};
use crate::panes::{GONE, Robot, STALE};
use crate::sites::SiteFilter;
use crate::theme;

/// Endless lines end this far from the centre of the field, mm per axis. Every view the
/// camera allows is inside, and it is near enough for the `f32` maths of the shader.
const REACH: f32 = 100_000.0;
/// How much of its opacity a stale drawing keeps.
const FADED: f32 = 0.35;
/// The distance from a robot's centre to its flat front, in radii. Where the front of a
/// common SSL robot is.
pub const FRONT: f32 = 0.75;
/// How far up the screen a ball in the air is drawn from its shadow, as a share of its height.
pub const LIFT: f32 = 0.5;
/// The pieces that the way of a ball through the air is drawn with.
const FLIGHT_PIECES: i64 = 24;
/// Texts longer than this many characters are cut. The recorder cuts them earlier.
const MAX_TEXT: usize = 200;

pub const CARPET: Color = Color::rgb(0x166534);
pub const SURROUND: Color = Color::rgb(0x14532d);
pub const LINES: Color = Color::rgb(0xc5d8cd);
const GOALS: Color = Color::rgb(0xe8f0eb);
pub const WALLS: Color = Color::rgb(0x9caca3);
/// What is held by hand: the colour of no team and of nothing that is usually drawn.
const HELD: Color = of(theme::HAND);

const fn of(color: egui::Color32) -> Color {
    Color::rgb((color.r() as u32) << 16 | (color.g() as u32) << 8 | color.b() as u32)
}

/// How many times its size a ball at `height` is drawn: it is nearer to who looks from above.
pub fn grown(height: f32) -> f32 {
    1.0 + height.max(0.0) / 1500.0
}

/// How old what a stream last said is at the cursor.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Freshness {
    Fresh,
    /// Shown faded.
    Stale,
    /// Not shown.
    Gone,
}

impl Freshness {
    pub fn of(age: Duration) -> Self {
        if age > GONE {
            Self::Gone
        } else if age > STALE {
            Self::Stale
        } else {
            Self::Fresh
        }
    }

    /// What the opacity is multiplied with.
    fn opacity(self) -> f32 {
        match self {
            Self::Fresh => 1.0,
            Self::Stale => FADED,
            Self::Gone => 0.0,
        }
    }
}

/// What a shape is part of.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Origin {
    Field,
    Robot,
    Ball,
    /// A debug drawing: its call site, and its stream as a position in the index.
    Drawing {
        site: u32,
        stream: u16,
    },
    /// An order by hand.
    Held,
}

/// [`record::item::Shape`] without borrows: points and texts are ranges of the scene's.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Shape {
    Point { at: Vec2 },
    Segment { from: Vec2, to: Vec2 },
    Line { through: Vec2, direction: Angle },
    Circle { center: Vec2, radius: f32 },
    Arc { center: Vec2, radius: f32, start: Angle, end: Angle },
    Rectangle { min: Vec2, max: Vec2 },
    Triangle { corners: [Vec2; 3] },
    Polyline { points: Range },
    Arrow { from: Vec2, to: Vec2 },
    Text { at: Vec2, size: f32, align: Align, text: Range },
    Robot { at: Vec2, radius: f32, heading: Option<Angle> },
}

/// `std::ops::Range` is not `Copy`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Range {
    pub start: u32,
    pub end: u32,
}

impl Range {
    fn positions(self) -> std::ops::Range<usize> {
        self.start as usize..self.end as usize
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Prim {
    pub shape: Shape,
    pub style: Style,
    pub origin: Origin,
}

/// The world layer and how it is shown.
#[derive(Clone, Copy)]
pub struct WorldLayer<'a> {
    pub world: &'a World,
    pub freshness: Freshness,
    pub selected: Option<Robot>,
    /// The view is turned half a turn, so that up on the screen is -y.
    pub flip: bool,
}

/// A robot that a person holds, and the points of its order.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Held {
    pub robot: Robot,
    pub freshness: Freshness,
    /// Where it was sent.
    pub target: Option<Vec2>,
    /// What it kicks at or faces.
    pub aim: Option<Vec2>,
}

/// The debug items of the tick that a stream is at.
#[derive(Clone, Copy)]
pub struct TickLayer<'a> {
    /// Position of the stream in the index.
    pub stream: u16,
    pub debug: &'a [u8],
    pub freshness: Freshness,
}

#[derive(Default, Debug)]
pub struct Scene {
    pub prims: Vec<Prim>,
    points: Vec<Vec2>,
    text: String,
}

impl Scene {
    /// Everything there is to see, in paint order. Reuses the memory of the last scene.
    pub fn rebuild<'a>(
        &mut self,
        field: &FieldGeometry,
        world: Option<WorldLayer<'_>>,
        ticks: impl Iterator<Item = TickLayer<'a>>,
        held: &[Held],
        sites: &SiteFilter,
    ) {
        self.prims.clear();
        self.points.clear();
        self.text.clear();
        self.add_field(field);
        if let Some(layer) = world {
            self.add_world(layer, field.robot_radius);
        }
        for tick in ticks {
            self.add_tick(tick, sites);
        }
        for held in held {
            self.add_held(held, world, field.robot_radius);
        }
    }

    pub fn text(&self, range: Range) -> &str {
        &self.text[range.positions()]
    }

    fn push(&mut self, origin: Origin, style: Style, shape: Shape) {
        self.prims.push(Prim { shape, style, origin });
    }

    fn push_text(&mut self, origin: Origin, color: Color, at: Vec2, size: f32, align: Align, text: &str) {
        let end = text.char_indices().nth(MAX_TEXT).map_or(text.len(), |(end, _)| end);
        let start = self.text.len() as u32;
        self.text.push_str(&text[..end]);
        let text = Range { start, end: self.text.len() as u32 };
        self.push(origin, Style::filled(color), Shape::Text { at, size, align, text });
    }

    fn push_points(&mut self, origin: Origin, style: Style, points: impl Iterator<Item = Vec2>) {
        let start = self.points.len() as u32;
        self.points.extend(points);
        let points = Range { start, end: self.points.len() as u32 };
        self.push(origin, style, Shape::Polyline { points });
    }

    fn add_field(&mut self, field: &FieldGeometry) {
        let line = Style::outline(LINES, field.line_thickness);
        let (walls, lines) = (field.walled_area(0.0), field.playing_area(0.0));
        let ground = Style { width: 30.0, ..Style { stroke: WALLS, ..Style::filled(SURROUND) } };
        self.push(Origin::Field, ground, Shape::Rectangle { min: walls.min, max: walls.max });
        let carpet = Style { fill: CARPET, ..line };
        self.push(Origin::Field, carpet, Shape::Rectangle { min: lines.min, max: lines.max });
        let halfway = Vec2::new(0.0, field.half_width());
        self.push(Origin::Field, line, Shape::Segment { from: -halfway, to: halfway });
        let radius = field.center_circle_radius;
        self.push(Origin::Field, line, Shape::Circle { center: Vec2::ZERO, radius });
        for area in [field.own_penalty_area(0.0, 0.0), field.opp_penalty_area(0.0, 0.0)] {
            self.push(Origin::Field, line, Shape::Rectangle { min: area.min, max: area.max });
        }
        for (posts, side) in [(field.own_goal_posts(), -1.0), (field.opp_goal_posts(), 1.0)] {
            let back = Vec2::new(side * field.goal_depth, 0.0);
            let points = [posts[0], posts[0] + back, posts[1] + back, posts[1]];
            self.push_points(Origin::Field, Style::outline(GOALS, 20.0), points.into_iter());
        }
    }

    fn add_world(&mut self, layer: WorldLayer<'_>, radius: f32) {
        let opacity = layer.freshness.opacity();
        if opacity == 0.0 {
            return;
        }
        for robot in &layer.world.robots {
            let (origin, at) = (Origin::Robot, robot.position);
            if layer.selected == Some((robot.team, robot.id)) {
                let ring = fade(Style::outline(Color::WHITE, 20.0), opacity);
                self.push(origin, ring, Shape::Circle { center: at, radius: radius + 45.0 });
            }
            let style = Style { fill: Color::team(robot.team), stroke: of(theme::PANE), width: 5.0 };
            self.push(origin, fade(style, opacity), Shape::Robot { at, radius, heading: robot.angle });
            let ink = match robot.team {
                TeamColor::Yellow => Color::BLACK,
                TeamColor::Blue => Color::WHITE,
            };
            let ink = ink.with_alpha(opacity);
            self.push_text(origin, ink, at, radius * 1.2, Align::Center, &robot.id.to_string());
        }
        if let Some(ball) = layer.world.ball {
            self.add_ball(ball, layer.flip, opacity);
        }
    }

    /// The ball, and while it is in the air its shadow, the rest of its way, and where it lands.
    fn add_ball(&mut self, ball: Ball, flip: bool, opacity: f32) {
        // A lost ball stays in the frame where it was last seen.
        let lost = ball.unseen > STALE;
        let opacity = if lost { opacity * FADED } else { opacity };
        let up = if flip { -LIFT } else { LIFT };
        let lifted = |at: Vec3| at.truncate() + Vec2::new(0.0, up * at.z.max(0.0));
        let (ground, height) = (ball.position.truncate(), ball.position.z);
        let center = lifted(ball.position);
        if !center.is_finite() {
            return;
        }

        let shadow = fade(Style::outline(Color::BLACK.with_alpha(0.45), 10.0), opacity);
        if let Some(way) = flight(&ball).filter(|_| !lost) {
            let landing = way[way.len() - 1].truncate();
            let orange = fade(Style::outline(Color::ORANGE, 12.0), opacity);
            self.push(Origin::Ball, shadow, Shape::Segment { from: ground, to: landing });
            self.push_points(Origin::Ball, orange, way.into_iter().map(lifted));
            self.push(Origin::Ball, orange, Shape::Circle { center: landing, radius: 70.0 });
            self.push(Origin::Ball, orange, Shape::Point { at: landing });
        }
        // Below a millimetre it is noise of the filter, not a chip.
        let flies = height >= 1.0;
        // The outline keeps a ball of 43 mm in sight when the whole field is.
        let (radius, outline) = (ball.model.radius * grown(height), 12.0);
        if flies {
            let style = Style { fill: shadow.stroke, stroke: shadow.stroke, width: outline };
            self.push(Origin::Ball, style, Shape::Circle { center: ground, radius: ball.model.radius });
        }
        let style = Style { fill: Color::ORANGE, stroke: Color::ORANGE, width: outline };
        self.push(Origin::Ball, fade(style, opacity), Shape::Circle { center, radius });
        if flies {
            // Above the ball on the screen, also in a flipped view, where texts are turned.
            let align = if flip { Align::TopCenter } else { Align::BottomCenter };
            let at = center + Vec2::new(0.0, up.signum() * (radius + 40.0));
            let text = format!("{height:.0} mm up");
            self.push_text(Origin::Ball, Color::ORANGE.with_alpha(opacity), at, 110.0, align, &text);
        }
    }

    /// A frame around the robot, a cross in a circle where it was sent, and an arrow to what
    /// it kicks at or faces.
    fn add_held(&mut self, held: &Held, world: Option<WorldLayer<'_>>, radius: f32) {
        let color = HELD.with_alpha(held.freshness.opacity());
        let robots = world.filter(|layer| layer.freshness != Freshness::Gone);
        let mut robots = robots.into_iter().flat_map(|layer| &layer.world.robots);
        let at = robots.find(|robot| (robot.team, robot.id) == held.robot).map(|robot| robot.position);
        if let Some(at) = at {
            let half = Vec2::splat(radius + 60.0);
            let frame = Shape::Rectangle { min: at - half, max: at + half };
            self.push(Origin::Held, Style::outline(color, 16.0), frame);
        }
        if let Some(target) = held.target {
            if let Some(at) = at {
                self.push(Origin::Held, Style::outline(color, 10.0), Shape::Segment { from: at, to: target });
            }
            self.push(Origin::Held, Style::outline(color, 12.0), Shape::Point { at: target });
            let circle = Shape::Circle { center: target, radius };
            self.push(Origin::Held, Style::outline(color, 12.0), circle);
            let (team, id) = held.robot;
            let above = target + Vec2::new(0.0, radius + 30.0);
            let text = format!("{team} {id}");
            self.push_text(Origin::Held, color, above, 110.0, Align::BottomCenter, &text);
        }
        if let (Some(aim), Some(from)) = (held.aim, held.target.or(at)) {
            let faint = color.with_alpha(0.6 * held.freshness.opacity());
            self.push(Origin::Held, Style::outline(faint, 8.0), Shape::Arrow { from, to: aim });
        }
    }

    fn add_tick(&mut self, tick: TickLayer<'_>, sites: &SiteFilter) {
        let opacity = tick.freshness.opacity();
        if opacity == 0.0 {
            return;
        }
        for item in record::item::decode(tick.debug) {
            let Body::Draw { style, shape } = item.body else { continue };
            if !sites.is_visible(item.site) || !is_finite(&shape) {
                continue;
            }
            let origin = Origin::Drawing { site: item.site, stream: tick.stream };
            let style = fade(style, opacity);
            let shape = match shape {
                Recorded::Point { at } => Shape::Point { at },
                Recorded::Segment { from, to } => Shape::Segment { from, to },
                Recorded::Line { through, direction } => Shape::Line { through, direction },
                Recorded::Circle { center, radius } => Shape::Circle { center, radius },
                Recorded::Arc { center, radius, start, end } => Shape::Arc { center, radius, start, end },
                Recorded::Rectangle { min, max } => Shape::Rectangle { min, max },
                Recorded::Triangle { corners } => Shape::Triangle { corners },
                Recorded::Arrow { from, to } => Shape::Arrow { from, to },
                Recorded::Polyline(points) => {
                    self.push_points(origin, style, points.iter());
                    continue;
                }
                Recorded::Text { at, size, align, text } => {
                    self.push_text(origin, style.fill, at, size, align, text);
                    continue;
                }
                Recorded::Robot { at, radius, heading, id } => {
                    self.push(origin, style, Shape::Robot { at, radius, heading });
                    if let Some(id) = id {
                        // On a filled robot the outline's colour stands out, or else white.
                        let ink = if style.stroke.a > 0 && style.width > 0.0 {
                            style.stroke
                        } else {
                            Color::WHITE.with_alpha(opacity)
                        };
                        self.push_text(origin, ink, at, radius * 1.2, Align::Center, &id.to_string());
                    }
                    continue;
                }
            };
            self.push(origin, style, shape);
        }
    }

    /// The debug drawing that `point` most likely means, with `slack` mm of room for a
    /// pointer that is not exact: the nearest line, or else the topmost fill below it.
    /// `texts` tells how texts look at the moment.
    pub fn hit(&self, point: Vec2, slack: f32, texts: TextView) -> Option<&Prim> {
        let mut best = None;
        for prim in &self.prims {
            if !matches!(prim.origin, Origin::Drawing { .. }) {
                continue;
            }
            // The inside of a fill counts as just within reach, so that anything drawn on a
            // large fill can still be picked.
            let distance = self.distance(prim, point, texts).min(if self.covers(prim, point) {
                slack
            } else {
                f32::INFINITY
            });
            if distance <= slack && best.is_none_or(|(nearest, _)| distance <= nearest) {
                best = Some((distance, prim));
            }
        }
        best.map(|(_, prim)| prim)
    }

    /// Distance to the painted line of a shape, 0 on it. Infinite for one without a stroke.
    fn distance(&self, prim: &Prim, point: Vec2, texts: TextView) -> f32 {
        let distance = match prim.shape {
            Shape::Text { at, size, align, text } => {
                let (min, max) = texts.bounds(at, size, align, self.text(text));
                return (point - point.clamp(min, max)).length();
            }
            Shape::Point { at } => (point.distance(at) - prim.style.width * InstanceKind::CROSS_ARM).max(0.0),
            Shape::Segment { from, to } | Shape::Arrow { from, to } => to_segment(point, from, to),
            Shape::Line { through, direction } => (point - through).perp_dot(direction.to_vec()).abs(),
            Shape::Circle { center, radius } | Shape::Robot { at: center, radius, heading: None } => {
                (point.distance(center) - radius).abs()
            }
            Shape::Arc { center, radius, start, end } => {
                if in_sweep(Angle::from_vec(point - center), start, end) {
                    (point.distance(center) - radius).abs()
                } else {
                    let ends = [start, end].map(|end| point.distance(center + end.to_vec() * radius));
                    ends[0].min(ends[1])
                }
            }
            Shape::Rectangle { min, max } => {
                let outside = (point - point.clamp(min.min(max), max.max(min))).length();
                let inside = (point - min).abs().min((point - max).abs()).min_element();
                if outside > 0.0 { outside } else { inside }
            }
            Shape::Triangle { corners: [a, b, c] } => {
                to_segment(point, a, b).min(to_segment(point, b, c)).min(to_segment(point, c, a))
            }
            Shape::Polyline { points } => {
                let points = &self.points[points.positions()];
                let pieces = points.windows(2).map(|ends| to_segment(point, ends[0], ends[1]));
                pieces.fold(f32::INFINITY, f32::min)
            }
            Shape::Robot { at, radius, heading: Some(heading) } => {
                let front = (point - at).dot(heading.to_vec()) - radius * FRONT;
                (point.distance(at) - radius).max(front).abs()
            }
        };
        let visible = prim.style.width > 0.0 && prim.style.stroke.a > 0;
        if visible { (distance - prim.style.width / 2.0).max(0.0) } else { f32::INFINITY }
    }

    /// Whether `point` is on the painted fill of a shape.
    fn covers(&self, prim: &Prim, point: Vec2) -> bool {
        if prim.style.fill.a == 0 {
            return false;
        }
        match prim.shape {
            Shape::Circle { center, radius } | Shape::Robot { at: center, radius, heading: None } => {
                point.distance(center) <= radius
            }
            Shape::Arc { center, radius, start, end } => {
                let within = in_sweep(Angle::from_vec(point - center), start, end);
                within && point.distance(center) <= radius
            }
            Shape::Rectangle { min, max } => point == point.clamp(min.min(max), max.max(min)),
            Shape::Triangle { corners: [a, b, c] } => {
                let sides = [(a, b), (b, c), (c, a)].map(|(from, to)| (to - from).perp_dot(point - from));
                sides.iter().all(|side| *side >= 0.0) || sides.iter().all(|side| *side <= 0.0)
            }
            Shape::Robot { at, radius, heading: Some(heading) } => {
                let front = (point - at).dot(heading.to_vec());
                point.distance(at) <= radius && front <= radius * FRONT
            }
            Shape::Point { .. }
            | Shape::Segment { .. }
            | Shape::Line { .. }
            | Shape::Polyline { .. }
            | Shape::Arrow { .. }
            | Shape::Text { .. } => false,
        }
    }

    /// What the GPU draws of the scene: everything but the texts, in paint order.
    pub fn instances(&self, out: &mut Vec<Instance>) {
        out.clear();
        for prim in &self.prims {
            let mut add = |kind, a: [f32; 4], b: [f32; 4]| out.push(Instance::new(kind, a, b, prim.style));
            match prim.shape {
                Shape::Point { at } => add(InstanceKind::Cross, [at.x, at.y, 0.0, 0.0], [0.0; 4]),
                Shape::Segment { from, to } => {
                    add(InstanceKind::Capsule, [from.x, from.y, to.x, to.y], [0.0; 4]);
                }
                Shape::Line { through, direction } => {
                    if let Some([from, to]) = clip_line(through, direction, Vec2::splat(REACH)) {
                        add(InstanceKind::Capsule, [from.x, from.y, to.x, to.y], [0.0; 4]);
                    }
                }
                Shape::Circle { center, radius } | Shape::Robot { at: center, radius, heading: None } => {
                    add(InstanceKind::Circle, [center.x, center.y, radius, 0.0], [0.0; 4]);
                }
                Shape::Arc { center, radius, start, end } => {
                    let half = sweep(start, end) / 2.0;
                    let (sin, cos) = (start.rad() + half).sin_cos();
                    add(InstanceKind::Arc, [center.x, center.y, radius, half], [cos, sin, 0.0, 0.0]);
                }
                Shape::Rectangle { min, max } => {
                    let (center, half) = ((min + max) / 2.0, (max - min).abs() / 2.0);
                    add(InstanceKind::Rectangle, [center.x, center.y, half.x, half.y], [0.0; 4]);
                }
                Shape::Triangle { corners: [a, b, c] } => {
                    add(InstanceKind::Triangle, [a.x, a.y, b.x, b.y], [c.x, c.y, 0.0, 0.0]);
                }
                Shape::Polyline { points } => {
                    let points = &self.points[points.positions()];
                    for (at, ends) in points.windows(2).enumerate() {
                        // A piece leaves out what the one before it painted, so that the
                        // joints of a translucent line do not show as dots.
                        let before = match at.checked_sub(1) {
                            Some(before) => [points[before].x, points[before].y, 1.0, 0.0],
                            None => [0.0; 4],
                        };
                        let [from, to] = [ends[0], ends[1]];
                        add(InstanceKind::Capsule, [from.x, from.y, to.x, to.y], before);
                    }
                }
                Shape::Arrow { from, to } => {
                    add(InstanceKind::Arrow, [from.x, from.y, to.x, to.y], [0.0; 4]);
                }
                Shape::Robot { at, radius, heading: Some(heading) } => {
                    let ahead = heading.to_vec();
                    add(
                        InstanceKind::Robot,
                        [at.x, at.y, radius, radius * FRONT],
                        [ahead.x, ahead.y, 0.0, 0.0],
                    );
                }
                Shape::Text { .. } => {}
            }
        }
    }
}

/// How texts look in the current view.
#[derive(Clone, Copy, Debug)]
pub struct TextView {
    /// The smallest height a text is painted with, mm.
    pub min_size: f32,
    pub flip: bool,
}

impl TextView {
    /// Roughly what a text covers on the field.
    fn bounds(self, at: Vec2, size: f32, align: Align, text: &str) -> (Vec2, Vec2) {
        /// The mean width of a character in the pane's font, in text heights.
        const CHARACTER: f32 = 0.5;
        let size = size.max(self.min_size);
        let extent = Vec2::new(size * CHARACTER * text.chars().count() as f32, size);
        // Texts stay upright in a flipped view, so on the field they are turned.
        let (anchor, sign) = (anchor(align, self.flip), if self.flip { -1.0 } else { 1.0 });
        let left_top = at - Vec2::new(anchor.x, -anchor.y) * extent * sign;
        let right_bottom = left_top + Vec2::new(extent.x, -extent.y) * sign;
        (left_top.min(right_bottom), left_top.max(right_bottom))
    }
}

/// Where in a text its anchor is, from the left and from the top, 0 to 1. In a flipped view
/// it is on the other side, as [`record::item::Shape`] does for a mirrored module, so a label
/// placed clear of a robot stays clear of it.
pub fn anchor(align: Align, flip: bool) -> Vec2 {
    let (x, y) = match align {
        Align::TopLeft => (0.0, 0.0),
        Align::TopCenter => (0.5, 0.0),
        Align::TopRight => (1.0, 0.0),
        Align::MiddleLeft => (0.0, 0.5),
        Align::Center => (0.5, 0.5),
        Align::MiddleRight => (1.0, 0.5),
        Align::BottomLeft => (0.0, 1.0),
        Align::BottomCenter => (0.5, 1.0),
        Align::BottomRight => (1.0, 1.0),
    };
    if flip { Vec2::new(1.0 - x, 1.0 - y) } else { Vec2::new(x, y) }
}

/// The way of a ball in the air from where it is to where it meets the ground next. `None` for one
/// on the ground, and when that cannot be told.
fn flight(ball: &Ball) -> Option<Vec<Vec3>> {
    let state = BallState { position: ball.position, velocity: ball.velocity?, ..Default::default() };
    let landing =
        ball::next_touchdown(&state, &ball.model).filter(|landing| landing.after > Duration::ZERO)?;
    let after = |piece| Duration::from_nanos(landing.after.as_nanos() / FLIGHT_PIECES * piece);
    let way = (0..FLIGHT_PIECES).map(|piece| ball::predict(&state, &ball.model, after(piece)).position);
    let way: Vec<Vec3> = way.chain([landing.position.extend(0.0)]).collect();
    way.iter().all(|at| at.abs().max_element() <= REACH).then_some(way)
}

fn fade(style: Style, opacity: f32) -> Style {
    let fade = |color: Color| color.with_alpha(f32::from(color.a) / 255.0 * opacity);
    Style { fill: fade(style.fill), stroke: fade(style.stroke), width: style.width }
}

/// Whether every number of a recorded shape is one. A module that divides by zero can draw
/// anything; such a shape is nowhere on the field.
fn is_finite(shape: &Recorded<'_>) -> bool {
    match *shape {
        Recorded::Point { at } | Recorded::Line { through: at, .. } => at.is_finite(),
        Recorded::Segment { from, to }
        | Recorded::Arrow { from, to }
        | Recorded::Rectangle { min: from, max: to } => from.is_finite() && to.is_finite(),
        Recorded::Circle { center: at, radius: size }
        | Recorded::Arc { center: at, radius: size, .. }
        | Recorded::Text { at, size, .. }
        | Recorded::Robot { at, radius: size, .. } => at.is_finite() && size.is_finite() && size >= 0.0,
        Recorded::Triangle { corners } => corners.iter().all(|corner| corner.is_finite()),
        Recorded::Polyline(points) => points.iter().all(|point| point.is_finite()),
    }
}

/// How far an arc turns, counter-clockwise, in radians. Equal ends are the whole circle.
fn sweep(start: Angle, end: Angle) -> f32 {
    let sweep = (end.rad() - start.rad()).rem_euclid(std::f32::consts::TAU);
    if sweep == 0.0 { std::f32::consts::TAU } else { sweep }
}

fn in_sweep(angle: Angle, start: Angle, end: Angle) -> bool {
    start == end || (angle.rad() - start.rad()).rem_euclid(std::f32::consts::TAU) <= sweep(start, end)
}

fn to_segment(point: Vec2, from: Vec2, to: Vec2) -> f32 {
    let along = to - from;
    let share = (point - from).dot(along) / along.length_squared().max(f32::MIN_POSITIVE);
    point.distance(from + along * share.clamp(0.0, 1.0))
}

/// The part of an endless line inside the box that reaches `half` to every side of the
/// centre, from its back to its front. `None` when the line misses the box.
fn clip_line(through: Vec2, direction: Angle, half: Vec2) -> Option<[Vec2; 2]> {
    let ahead = direction.to_vec();
    let (mut enter, mut leave) = (f32::NEG_INFINITY, f32::INFINITY);
    for axis in 0..2 {
        // A line along an axis never meets the two sides beside it.
        if ahead[axis].abs() < 1e-9 {
            if through[axis].abs() > half[axis] {
                return None;
            }
            continue;
        }
        let sides = [-half[axis], half[axis]].map(|side| (side - through[axis]) / ahead[axis]);
        enter = enter.max(sides[0].min(sides[1]));
        leave = leave.min(sides[0].max(sides[1]));
    }
    (enter < leave).then(|| [through + ahead * enter, through + ahead * leave])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::panes::field::world;
    use crate::testing::{Recording, at};
    use base::{Module, RobotId, Timestamp};
    use record::buffer::Buffer;
    use record::draw;
    use record::reader::{Body as RecordBody, StreamId};
    use record::sink::{Context, install};

    const TEXTS: TextView = TextView { min_size: 0.0, flip: false };
    const RED: Color = Color::RED;

    /// The debug bytes of a tick that draws what `emit` draws.
    fn drawn(emit: impl FnOnce()) -> Vec<u8> {
        let mut buffer = Buffer::new(1 << 16);
        let context = Context {
            module: Module::Soccer as u8,
            team: None,
            tick: 0,
            time: Timestamp::from_nanos(0),
            mirror: false,
        };
        {
            let _sink = install(&mut buffer, context);
            emit();
        }
        buffer.as_bytes().to_vec()
    }

    fn scene_of(debug: &[u8], freshness: Freshness, sites: &SiteFilter) -> Scene {
        let mut scene = Scene::default();
        let tick = TickLayer { stream: 3, debug, freshness };
        scene.rebuild(&FieldGeometry::DIVISION_B, None, std::iter::once(tick), &[], sites);
        scene
    }

    /// Only the drawings of [`drawn`], without the field under them.
    fn drawings(scene: &Scene) -> Vec<Prim> {
        let drawings = scene.prims.iter().filter(|prim| matches!(prim.origin, Origin::Drawing { .. }));
        drawings.copied().collect()
    }

    fn v(x: f32, y: f32) -> Vec2 {
        Vec2::new(x, y)
    }

    #[test]
    fn a_demo_tick_shows_every_kind_of_shape() {
        let recording = Recording::demo("scene", 1.0);
        let reader = &recording.reader;
        let cursor = at(0.9);
        let record =
            reader.at(StreamId::tick(Module::Soccer as u8, Some(TeamColor::Yellow)), cursor).unwrap();
        let RecordBody::Tick(tick) = reader.get(record).unwrap().body else { panic!() };

        let mut sites = SiteFilter::default();
        let scene = scene_of(tick.debug, Freshness::Fresh, &sites);
        let all = drawings(&scene);
        let mut kinds = [0; 11];
        for prim in &all {
            kinds[match prim.shape {
                Shape::Point { .. } => 0,
                Shape::Segment { .. } => 1,
                Shape::Line { .. } => 2,
                Shape::Circle { .. } => 3,
                Shape::Arc { .. } => 4,
                Shape::Rectangle { .. } => 5,
                Shape::Triangle { .. } => 6,
                Shape::Polyline { .. } => 7,
                Shape::Arrow { .. } => 8,
                Shape::Text { .. } => 9,
                Shape::Robot { .. } => 10,
            }] += 1;
        }
        // Six robots have an arrow, a target, a path and a role each, with an obstacle for
        // each opponent. The keeper's id is the seventh text.
        assert_eq!(kinds, [1, 1, 1, 12, 1, 1, 1, 6, 6, 7, 1]);

        // A hidden call site is left out, and nothing else is.
        let Origin::Drawing { site, stream: 3 } = all[0].origin else { panic!() };
        sites.set_visible(site, false);
        let rest = drawings(&scene_of(tick.debug, Freshness::Fresh, &sites));
        assert_eq!(rest.len(), all.len() - 6);

        // The world comes in between the field and the drawings.
        let frame = reader.at(world::stream(reader).unwrap(), cursor).unwrap();
        let world = world::read(reader, frame).unwrap();
        let selected = Some((TeamColor::Blue, RobotId::from_index(2)));
        let layer = WorldLayer { world: &world, freshness: Freshness::Fresh, selected, flip: false };
        let tick = TickLayer { stream: 0, debug: tick.debug, freshness: Freshness::Fresh };
        let mut scene = Scene::default();
        let held = Held {
            robot: (TeamColor::Blue, RobotId::from_index(3)),
            freshness: Freshness::Fresh,
            target: Some(v(100.0, 200.0)),
            aim: Some(v(0.0, 0.0)),
        };
        scene.rebuild(&world.field, Some(layer), std::iter::once(tick), &[held], &SiteFilter::default());
        let rank = |prim: &Prim| match prim.origin {
            Origin::Field => 0,
            Origin::Robot => 1,
            Origin::Ball => 2,
            Origin::Drawing { .. } => 3,
            Origin::Held => 4,
        };
        assert!(scene.prims.is_sorted_by_key(rank));
        let robots = scene.prims.iter().filter(|prim| prim.origin == Origin::Robot);
        assert_eq!(robots.count(), 12 * 2 + 1, "a body and an id each, and a ring around one");
    }

    fn fresh(world: &World, flip: bool) -> WorldLayer<'_> {
        WorldLayer { world, freshness: Freshness::Fresh, selected: None, flip }
    }

    /// What is drawn of a ball, back to front.
    fn ball_shapes(ball: Ball, flip: bool) -> (Scene, Vec<Shape>) {
        let world = World { ball: Some(ball), ..World::default() };
        let mut scene = Scene::default();
        let layer = Some(fresh(&world, flip));
        scene.rebuild(&FieldGeometry::DIVISION_B, layer, std::iter::empty(), &[], &SiteFilter::default());
        let shapes = scene.prims.iter().filter(|prim| prim.origin == Origin::Ball);
        let shapes = shapes.map(|prim| prim.shape).collect();
        (scene, shapes)
    }

    /// At the top of a chip that lands 1000 mm further on, 0.4 s later.
    fn chipped() -> Ball {
        let height = ball::GRAVITY * 0.4 * 0.4 / 2.0;
        Ball {
            position: Vec3::new(100.0, 200.0, height),
            velocity: Some(Vec3::new(2500.0, 0.0, 0.0)),
            model: Default::default(),
            unseen: Duration::ZERO,
        }
    }

    #[test]
    fn a_ball_in_the_air_is_lifted_up_the_screen_and_shows_where_it_lands() {
        let ball = chipped();
        let lift = LIFT * ball.position.z;
        for (flip, up) in [(false, 1.0), (true, -1.0)] {
            let (scene, shapes) = ball_shapes(ball, flip);
            let [
                Shape::Segment { from, to },
                Shape::Polyline { points },
                Shape::Circle { center: ring, .. },
                Shape::Point { at: cross },
                Shape::Circle { center: shadow, .. },
                Shape::Circle { center, radius },
                Shape::Text { at: label, text, size, align },
            ] = shapes[..]
            else {
                panic!("{shapes:?}")
            };
            let landing = v(1100.0, 200.0);
            assert_eq!((from, shadow), (v(100.0, 200.0), v(100.0, 200.0)));
            assert!(to.distance(landing) < 0.1 && ring == to && cross == to, "{to}");
            assert!(center.distance(v(100.0, 200.0 + up * lift)) < 0.1 && radius > ball.model.radius);
            // The way starts at the ball, ends at the landing, and bends up the screen.
            let way = &scene.points[points.positions()];
            assert!(way[0].distance(center) < 0.1 && way[way.len() - 1] == to);
            let middle = way[way.len() / 2];
            assert!(middle.distance(v(600.0, 200.0 + up * 0.75 * lift)) < 0.1, "{middle}");
            // The label is beyond the ball on the screen and does not reach back to it.
            assert_eq!(scene.text(text), "785 mm up");
            let (min, max) = TextView { min_size: 0.0, flip }.bounds(label, size, align, "785 mm up");
            let edges = [min.y, max.y].map(|y| (y - center.y) * up);
            assert!(edges.iter().all(|edge| *edge > radius), "{edges:?}");
        }
    }

    #[test]
    fn a_ball_that_does_not_fly_or_is_lost_has_no_landing() {
        let lands = |ball| {
            let (_, shapes) = ball_shapes(ball, false);
            shapes.iter().any(|shape| matches!(shape, Shape::Polyline { .. }))
        };
        let ball = chipped();
        assert!(lands(ball));
        // About to leave the ground.
        let kicked = Ball { position: Vec3::ZERO, velocity: Some(Vec3::new(2000.0, 0.0, 3000.0)), ..ball };
        assert!(lands(kicked));
        let rolling = Ball { position: Vec3::ZERO, ..ball };
        assert_eq!(ball_shapes(rolling, false).1.len(), 1);
        assert!(!lands(Ball { unseen: STALE + Duration::from_nanos(1), ..ball }));
        assert!(!lands(Ball { velocity: None, ..ball }));
        let falling = Ball { position: Vec3::ZERO, velocity: Some(Vec3::new(0.0, 0.0, -3000.0)), ..ball };
        assert!(!lands(falling), "it has landed");
        // Numbers of a broken recording: a way without an end, and one that leaves every view.
        for velocity in [Vec3::splat(f32::MAX), Vec3::new(f32::MAX, 0.0, 6000.0), Vec3::new(1e7, 0.0, 6000.0)]
        {
            assert!(!lands(Ball { velocity: Some(velocity), ..ball }));
        }
        let nowhere = Ball { position: Vec3::new(0.0, f32::MAX, f32::MAX), ..ball };
        assert!(ball_shapes(nowhere, false).1.is_empty());
    }

    #[test]
    fn a_held_robot_is_framed_and_its_target_marked() {
        let robot = (TeamColor::Blue, RobotId::from_index(3));
        let (at, target) = (v(-500.0, 0.0), v(1000.0, 200.0));
        let shown =
            world::Robot { team: robot.0, id: robot.1, position: at, velocity: v(0.0, 0.0), angle: None };
        let world = World { robots: vec![shown], ..World::default() };
        let marks = |held: Held, world: Option<&World>| {
            let layer = world.map(|world| fresh(world, false));
            let mut scene = Scene::default();
            let ticks = std::iter::empty();
            scene.rebuild(&FieldGeometry::DIVISION_B, layer, ticks, &[held], &SiteFilter::default());
            let marks = scene.prims.iter().filter(|prim| prim.origin == Origin::Held);
            marks.map(|prim| prim.shape).collect::<Vec<_>>()
        };
        let standing = Held { robot, freshness: Freshness::Fresh, target: None, aim: None };
        let frame = Shape::Rectangle { min: at - Vec2::splat(150.0), max: at + Vec2::splat(150.0) };
        assert_eq!(marks(standing, Some(&world)), [frame]);
        let sent = Held { target: Some(target), ..standing };
        let all = marks(sent, Some(&world));
        assert!(all.contains(&Shape::Segment { from: at, to: target }));
        assert!(all.contains(&Shape::Point { at: target }));
        // Vision does not see the robot: where it was sent is still marked.
        let blind = marks(sent, None);
        assert!(blind.contains(&Shape::Point { at: target }) && !blind.contains(&frame));
        let kicking = Held { aim: Some(target), ..standing };
        assert!(marks(kicking, Some(&world)).contains(&Shape::Arrow { from: at, to: target }));
    }

    #[test]
    fn stale_drawings_fade_and_then_go() {
        assert_eq!(Freshness::of(Duration::ZERO), Freshness::Fresh);
        assert_eq!(Freshness::of(STALE), Freshness::Fresh);
        assert_eq!(Freshness::of(STALE + Duration::from_nanos(1)), Freshness::Stale);
        assert_eq!(Freshness::of(GONE + Duration::from_nanos(1)), Freshness::Gone);

        let debug = drawn(|| {
            draw::circle(v(0.0, 0.0), 50.0, Style { fill: RED.with_alpha(0.5), stroke: RED, width: 5.0 });
        });
        let style = |freshness| {
            let drawings = drawings(&scene_of(&debug, freshness, &SiteFilter::default()));
            drawings.first().map(|prim| (prim.style.fill.a, prim.style.stroke.a))
        };
        assert_eq!(style(Freshness::Fresh), Some((128, 255)));
        assert_eq!(style(Freshness::Stale), Some((45, 89)));
        assert_eq!(style(Freshness::Gone), None);
    }

    #[test]
    fn shapes_that_are_nowhere_are_left_out() {
        let debug = drawn(|| {
            draw::point(v(f32::NAN, 0.0), RED);
            draw::circle(v(0.0, 0.0), f32::INFINITY, RED);
            draw::polyline([v(0.0, 0.0), v(0.0, f32::NAN)], RED);
            draw::text(v(0.0, 0.0), -10.0, Align::Center, RED, format_args!("upside down"));
            draw::polyline([], RED);
            draw::point(v(1.0, 0.0), RED);
        });
        let scene = scene_of(&debug, Freshness::Fresh, &SiteFilter::default());
        assert_eq!(drawings(&scene).len(), 2);
        let mut instances = Vec::new();
        scene.instances(&mut instances);
        assert_eq!(instances.last().unwrap().kind, InstanceKind::Cross);
    }

    #[test]
    fn an_endless_line_crosses_the_whole_box() {
        let half = v(1000.0, 500.0);
        let clip = |x, y, deg| clip_line(v(x, y), Angle::from_deg(deg), half);
        let close = |line: Option<[Vec2; 2]>, from: Vec2, to: Vec2| {
            let [a, b] = line.unwrap();
            assert!(a.distance(from) < 0.1 && b.distance(to) < 0.1, "{a} {b}");
        };
        close(clip(20.0, 100.0, 0.0), v(-1000.0, 100.0), v(1000.0, 100.0));
        close(clip(20.0, 100.0, 90.0), v(20.0, -500.0), v(20.0, 500.0));
        close(clip(0.0, 0.0, 45.0), v(-500.0, -500.0), v(500.0, 500.0));
        // Its point may be outside, as long as the line comes by.
        close(clip(5000.0, 100.0, 180.0), v(1000.0, 100.0), v(-1000.0, 100.0));
        assert_eq!(clip(0.0, 700.0, 0.0), None);
        assert_eq!(clip(2000.0, 0.0, 90.0), None);
        assert_eq!(clip(1400.0, 0.0, 135.0).map(|_| ()), Some(()));
        assert_eq!(clip(1600.0, 0.0, 135.0), None);
    }

    #[test]
    fn an_arc_turns_counter_clockwise() {
        let deg = Angle::from_deg;
        assert!((sweep(deg(-30.0), deg(30.0)).to_degrees() - 60.0).abs() < 1e-3);
        assert!((sweep(deg(30.0), deg(-30.0)).to_degrees() - 300.0).abs() < 1e-3);
        assert!((sweep(deg(170.0), deg(-170.0)).to_degrees() - 20.0).abs() < 1e-3);
        assert_eq!(sweep(deg(80.0), deg(80.0)), std::f32::consts::TAU);

        // What the shader gets: the middle of the arc and half of what it turns.
        let debug = drawn(|| draw::arc(v(5.0, 6.0), 300.0, deg(90.0), deg(-90.0), RED));
        let mut instances = Vec::new();
        scene_of(&debug, Freshness::Fresh, &SiteFilter::default()).instances(&mut instances);
        let arc = instances.last().unwrap();
        assert_eq!((arc.kind, &arc.a[..3]), (InstanceKind::Arc, &[5.0, 6.0, 300.0][..]));
        assert!((arc.a[3].to_degrees() - 90.0).abs() < 1e-3);
        assert!((arc.b[0] + 1.0).abs() < 1e-6 && arc.b[1].abs() < 1e-6, "to the left: {:?}", arc.b);
    }

    #[test]
    fn a_polyline_becomes_pieces_that_know_the_one_before() {
        let debug = drawn(|| draw::polyline([v(0.0, 0.0), v(1.0, 0.0), v(1.0, 2.0)], RED));
        let mut instances = Vec::new();
        scene_of(&debug, Freshness::Fresh, &SiteFilter::default()).instances(&mut instances);
        let pieces: Vec<_> = instances.iter().rev().take(2).rev().map(|piece| (piece.a, piece.b)).collect();
        assert_eq!(pieces, [([0.0, 0.0, 1.0, 0.0], [0.0; 4]), ([1.0, 0.0, 1.0, 2.0], [0.0, 0.0, 1.0, 0.0])]);
    }

    #[test]
    fn every_kind_of_shape_can_be_picked() {
        let deg = Angle::from_deg;
        let line = Style::outline(RED, 10.0);
        type Case = (&'static str, fn(Style), Vec2, Vec2);
        // A point on the outline and one that is clearly off it, mostly inside.
        let cases: [Case; 11] = [
            ("point", |style| draw::point(v(100.0, 0.0), style), v(110.0, 0.0), v(200.0, 0.0)),
            ("segment", |s| draw::segment(v(0.0, 0.0), v(500.0, 0.0), s), v(250.0, 8.0), v(600.0, 0.0)),
            ("line", |s| draw::line(v(0.0, 0.0), Angle::from_deg(45.0), s), v(9e3, 9e3), v(0.0, 90.0)),
            ("circle", |s| draw::circle(v(0.0, 0.0), 300.0, s), v(0.0, 300.0), v(0.0, 0.0)),
            (
                "arc",
                |s| draw::arc(v(0.0, 0.0), 300.0, Angle::from_deg(0.0), Angle::from_deg(90.0), s),
                v(212.0, 212.0),
                v(212.0, -212.0),
            ),
            (
                "rectangle",
                |s| draw::rectangle(v(0.0, 0.0), v(400.0, 200.0), s),
                v(400.0, 50.0),
                v(200.0, 100.0),
            ),
            (
                "triangle",
                |s| draw::triangle(v(0.0, 0.0), v(400.0, 0.0), v(0.0, 400.0), s),
                v(200.0, 200.0),
                v(100.0, 100.0),
            ),
            (
                "polyline",
                |s| draw::polyline([v(0.0, 0.0), v(300.0, 0.0), v(300.0, 300.0)], s),
                v(300.0, 200.0),
                v(0.0, 300.0),
            ),
            ("arrow", |s| draw::arrow(v(0.0, 0.0), v(0.0, 400.0), s), v(0.0, 390.0), v(100.0, 200.0)),
            (
                "text",
                |s| draw::text(v(0.0, 0.0), 100.0, Align::BottomLeft, s.stroke, format_args!("word")),
                v(100.0, 50.0),
                v(100.0, -50.0),
            ),
            (
                "robot",
                |s| draw::robot(v(0.0, 0.0), 90.0, Angle::ZERO, None, s),
                v(90.0 * FRONT, 0.0),
                v(0.0, 0.0),
            ),
        ];
        for (name, draw, on, off) in cases {
            let debug = drawn(|| draw(line));
            let scene = scene_of(&debug, Freshness::Fresh, &SiteFilter::default());
            assert!(scene.hit(on, 12.0, TEXTS).is_some(), "{name} at {on}");
            assert!(scene.hit(off, 12.0, TEXTS).is_none(), "{name} at {off}");
        }

        // The inside of a fill counts.
        let filled = |draw: fn(Style)| {
            let debug = drawn(|| draw(Style::filled(RED)));
            scene_of(&debug, Freshness::Fresh, &SiteFilter::default())
        };
        for (_, draw, _, inside) in
            cases.into_iter().filter(|case| ["circle", "rectangle", "triangle", "robot"].contains(&case.0))
        {
            assert!(filled(draw).hit(inside, 1.0, TEXTS).is_some());
        }
        let sector = filled(|s| {
            draw::arc(v(0.0, 0.0), 300.0, Angle::from_deg(0.0), Angle::from_deg(90.0), s);
        });
        assert!(sector.hit(deg(45.0).to_vec() * 200.0, 1.0, TEXTS).is_some());
        assert!(sector.hit(deg(135.0).to_vec() * 200.0, 1.0, TEXTS).is_none());
    }

    #[test]
    fn a_line_on_a_fill_is_picked_before_the_fill() {
        let debug = drawn(|| {
            draw::segment(v(-500.0, 0.0), v(500.0, 0.0), RED);
            draw::circle(v(0.0, 0.0), 400.0, Style::filled(RED));
            draw::rectangle(v(-50.0, -50.0), v(50.0, 200.0), Style::filled(RED));
        });
        let scene = scene_of(&debug, Freshness::Fresh, &SiteFilter::default());
        let shape = |point| scene.hit(point, 20.0, TEXTS).map(|prim| prim.shape);
        assert!(matches!(shape(v(0.0, 10.0)), Some(Shape::Segment { .. })));
        assert!(matches!(shape(v(0.0, 100.0)), Some(Shape::Rectangle { .. })), "the topmost fill");
        assert!(matches!(shape(v(200.0, 100.0)), Some(Shape::Circle { .. })));
    }

    #[test]
    fn a_text_keeps_clear_of_its_anchor_in_both_views() {
        // It stands on a point above a robot at the origin.
        let at = v(0.0, 130.0);
        let normal = TEXTS.bounds(at, 100.0, Align::BottomCenter, "role");
        assert_eq!(normal, (v(-100.0, 130.0), v(100.0, 230.0)));
        // In the flipped view it hangs from the point, which is still away from the robot.
        let flipped = TextView { flip: true, ..TEXTS };
        assert_eq!(flipped.bounds(at, 100.0, Align::BottomCenter, "role"), normal);
        assert_eq!(anchor(Align::BottomCenter, true), v(0.5, 0.0));
        assert_eq!(
            TEXTS.bounds(at, 100.0, Align::TopLeft, "role"),
            flipped.bounds(at, 100.0, Align::TopLeft, "role")
        );
        // Small texts are painted larger than they are.
        let readable = TextView { min_size: 200.0, flip: false };
        assert_eq!(readable.bounds(at, 100.0, Align::BottomLeft, "role").1, v(400.0, 330.0));
    }
}
