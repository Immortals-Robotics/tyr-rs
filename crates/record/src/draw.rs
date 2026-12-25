//! Drawing on the field: generic shapes that a viewer paints without knowing any module.
//!
//! ```
//! use base::{Angle, Vec2};
//! use record::draw::{self, Align};
//! use record::{Color, Style};
//!
//! let target = Vec2::new(100.0, 0.0);
//! draw::circle(target, 40.0, Color::RED);
//! draw::circle(target, 40.0, Style::filled(Color::RED.with_alpha(0.5)));
//! draw::robot(target, 90.0, Angle::ZERO, None, Style::outline(Color::BLUE, 20.0));
//! draw::text(target, 100.0, Align::BottomCenter, Color::WHITE, format_args!("{:.1}", target.x));
//! record::layer("candidates", || {
//!     (0..10).for_each(|i| draw::point(target * i as f32, Color::GRAY));
//! });
//! ```
//!
//! Positions are in the module's coordinates; see [`crate::sink::Context::mirror`]. A
//! function does nothing while its call site is switched off. In one file, draws of one shape
//! in the same [`crate::layer`] are one site; see [`crate::sink`]. The arguments must be free
//! of side effects.
//! Shapes without an inside (points, lines, arrows) use the stroke, or the fill if there is
//! no stroke.

use core::fmt;

use base::{Angle, RobotId, Vec2};

use crate::color::{Color, Style};
pub use crate::item::Align;
use crate::item::{Shape, SiteKind};
use crate::log::Line;
use crate::sink;

/// Text drawn on the field is cut to this many bytes.
const MAX_TEXT: usize = 96;

/// A small cross.
#[inline]
#[track_caller]
pub fn point(at: Vec2, style: impl Into<Style>) {
    sink::draw("point", style.into().as_stroke(), Shape::Point { at });
}

#[inline]
#[track_caller]
pub fn segment(from: Vec2, to: Vec2, style: impl Into<Style>) {
    sink::draw("segment", style.into().as_stroke(), Shape::Segment { from, to });
}

/// A line without ends.
#[inline]
#[track_caller]
pub fn line(through: Vec2, direction: Angle, style: impl Into<Style>) {
    sink::draw("line", style.into().as_stroke(), Shape::Line { through, direction });
}

/// An arrow with its head at `to`.
#[inline]
#[track_caller]
pub fn arrow(from: Vec2, to: Vec2, style: impl Into<Style>) {
    sink::draw("arrow", style.into().as_stroke(), Shape::Arrow { from, to });
}

#[inline]
#[track_caller]
pub fn circle(center: Vec2, radius: f32, style: impl Into<Style>) {
    sink::draw("circle", style.into(), Shape::Circle { center, radius });
}

/// Counter-clockwise from `start` to `end`; the whole circle when they are equal.
#[inline]
#[track_caller]
pub fn arc(center: Vec2, radius: f32, start: Angle, end: Angle, style: impl Into<Style>) {
    sink::draw("arc", style.into(), Shape::Arc { center, radius, start, end });
}

/// An axis-aligned rectangle between two opposite corners, given in any order.
#[inline]
#[track_caller]
pub fn rectangle(a: Vec2, b: Vec2, style: impl Into<Style>) {
    sink::draw("rectangle", style.into(), Shape::Rectangle { min: a.min(b), max: a.max(b) });
}

#[inline]
#[track_caller]
pub fn triangle(a: Vec2, b: Vec2, c: Vec2, style: impl Into<Style>) {
    sink::draw("triangle", style.into(), Shape::Triangle { corners: [a, b, c] });
}

/// An open line through `points`, at most 8190 of them; a longer one is dropped. Pass a lazy
/// iterator to sample a curve. It does not run while the call site is off, and runs to its end
/// otherwise, so it must be finite. It must not emit anything itself.
#[inline]
#[track_caller]
pub fn polyline(points: impl IntoIterator<Item = Vec2>, style: impl Into<Style>) {
    sink::draw_polyline("polyline", style.into().as_stroke(), points);
}

/// Text `size` mm high, placed by `align` around `at`. Takes `format_args!(...)`, which is
/// formatted only while the call site is on.
#[inline]
#[track_caller]
pub fn text(at: Vec2, size: f32, align: Align, color: Color, text: fmt::Arguments<'_>) {
    if let Some(site) = sink::site(SiteKind::Draw, "text") {
        let line = Line::<MAX_TEXT>::format(text);
        let shape = Shape::Text { at, size, align, text: line.as_str() };
        sink::push_shape(site, Style::filled(color), shape);
    }
}

/// A robot seen from above: a circle with a flat front towards `heading`, or a plain circle
/// without one, and its id if given.
#[inline]
#[track_caller]
pub fn robot(
    at: Vec2,
    radius: f32,
    heading: impl Into<Option<Angle>>,
    id: impl Into<Option<RobotId>>,
    style: impl Into<Style>,
) {
    sink::draw("robot", style.into(), Shape::Robot { at, radius, heading: heading.into(), id: id.into() });
}
