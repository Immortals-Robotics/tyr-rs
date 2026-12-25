//! The encoding of debug items, and the iterator that decodes it.
//!
//! A buffer is a run of items with no padding. Numbers are little-endian, lengths are mm.
//!
//! ```text
//! offset  size  header
//!      0     1  kind
//!      1     1  aux: depends on the kind
//!      2     2  payload length in bytes
//!      4     4  call-site id
//!      8        payload
//!
//! kind             aux              payload
//!  1 site          SiteKind         line u32, column u16, name length u16, name, file
//!  2 plot          0 number         index u16 (0xffff: none), value f64
//!                  1 Vec2, 2 Vec3   index u16, 2 or 3 x f32
//!  3 log           Level            text, UTF-8
//! 16 point         0                style, at
//! 17 segment       0                style, from, to
//! 18 line          0                style, through, direction
//! 19 circle        0                style, center, radius
//! 20 arc           0                style, center, radius, start, end
//! 21 rectangle     0                style, min, max
//! 22 triangle      0                style, a, b, c
//! 23 polyline      0                style, points
//! 24 arrow         0                style, from, to
//! 25 text          Align            style, at, size, text in UTF-8
//! 26 robot         id, 0xff: none   style, at, radius, heading (NaN: none)
//!
//! style            fill RGBA 4 x u8, stroke RGBA 4 x u8, stroke width f32
//! position         x f32, y f32
//! angle            radians f32
//! ```
//!
//! `site` items describe the call sites that the others refer to. They travel in runs of their
//! own, which [`Sites`] collects: each thread writes one the first time it meets a site,
//! switched on or not. The same site can be described more than once, and the last one counts.

use std::collections::HashMap;

use base::{Angle, RobotId, Vec2, Vec3};

use crate::buffer::Writer;
use crate::color::{Color, Style};

pub(crate) const HEADER: usize = 8;

pub(crate) const KIND_SITE: u8 = 1;
pub(crate) const KIND_PLOT: u8 = 2;
pub(crate) const KIND_LOG: u8 = 3;
const KIND_POINT: u8 = 16;
const KIND_SEGMENT: u8 = 17;
const KIND_LINE: u8 = 18;
const KIND_CIRCLE: u8 = 19;
const KIND_ARC: u8 = 20;
const KIND_RECTANGLE: u8 = 21;
const KIND_TRIANGLE: u8 = 22;
pub(crate) const KIND_POLYLINE: u8 = 23;
const KIND_ARROW: u8 = 24;
const KIND_TEXT: u8 = 25;
const KIND_ROBOT: u8 = 26;

const NO_ROBOT: u8 = 0xff;
const NO_INDEX: u16 = 0xffff;

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Item<'a> {
    /// Identifies the call site: a hash of its file, kind and name. See [`crate::sink`].
    pub site: u32,
    pub body: Body<'a>,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Body<'a> {
    /// Describes the call site [`Item::site`].
    Site(Site<'a>),
    /// A sample of the series named by its call site. `index` tells apart the series of one
    /// name, for example one per robot.
    Plot {
        index: Option<u16>,
        value: PlotValue,
    },
    Log {
        level: Level,
        text: &'a str,
    },
    Draw {
        style: Style,
        shape: Shape<'a>,
    },
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Site<'a> {
    pub kind: SiteKind,
    /// The format string of a log, the name of a plot, and for layers and draws their path of
    /// layers, a draw's ending in its shape: `candidates/circle`.
    pub name: &'a str,
    /// Relative to the workspace, with forward slashes on every platform.
    pub file: &'a str,
    /// Of the call that was described: calls with the same kind, name and file are one site.
    pub line: u32,
    pub column: u16,
}

/// What a call site emits, so that a viewer can filter draws, plots and logs separately.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SiteKind {
    Layer,
    Draw,
    Plot,
    Log(Level),
}

impl SiteKind {
    /// Whether the site emits when the driver's filter does not mention it.
    #[inline]
    pub const fn on_by_default(self) -> bool {
        match self {
            Self::Draw | Self::Plot => true,
            Self::Layer => false,
            Self::Log(level) => matches!(level, Level::Error | Level::Warn | Level::Info),
        }
    }

    /// Whether the layers around a site are part of its name.
    #[inline]
    pub(crate) const fn is_in_layers(self) -> bool {
        matches!(self, Self::Layer | Self::Draw)
    }

    #[inline]
    pub(crate) const fn to_byte(self) -> u8 {
        match self {
            Self::Layer => 0,
            Self::Draw => 1,
            Self::Plot => 2,
            Self::Log(level) => 3 + level as u8,
        }
    }

    fn from_byte(byte: u8) -> Option<Self> {
        match byte {
            0 => Some(Self::Layer),
            1 => Some(Self::Draw),
            2 => Some(Self::Plot),
            _ => Level::from_byte(byte - 3).map(Self::Log),
        }
    }
}

/// Most severe first.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
#[repr(u8)]
pub enum Level {
    Error,
    Warn,
    Info,
    Debug,
    Trace,
}

impl Level {
    fn from_byte(byte: u8) -> Option<Self> {
        [Self::Error, Self::Warn, Self::Info, Self::Debug, Self::Trace].get(byte as usize).copied()
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum PlotValue {
    Number(f64),
    Vec2(Vec2),
    Vec3(Vec3),
}

macro_rules! plot_number {
    ($($ty:ty),*) => {$(
        impl From<$ty> for PlotValue {
            #[inline]
            fn from(value: $ty) -> Self {
                Self::Number(value as f64)
            }
        }
    )*};
}
plot_number!(f32, f64, u8, u16, u32, u64, usize, i32, i64);

/// Plotted as 0 or 1.
impl From<bool> for PlotValue {
    fn from(value: bool) -> Self {
        Self::Number(value as u8 as f64)
    }
}
impl From<Vec2> for PlotValue {
    fn from(value: Vec2) -> Self {
        Self::Vec2(value)
    }
}
impl From<Vec3> for PlotValue {
    fn from(value: Vec3) -> Self {
        Self::Vec3(value)
    }
}

/// Where the anchor point sits on the text: with `BottomCenter` the text stands on it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum Align {
    TopLeft,
    TopCenter,
    TopRight,
    MiddleLeft,
    Center,
    MiddleRight,
    BottomLeft,
    BottomCenter,
    BottomRight,
}

impl Align {
    const ALL: [Self; 9] = [
        Self::TopLeft,
        Self::TopCenter,
        Self::TopRight,
        Self::MiddleLeft,
        Self::Center,
        Self::MiddleRight,
        Self::BottomLeft,
        Self::BottomCenter,
        Self::BottomRight,
    ];

    /// The anchor on the opposite side of the text.
    const fn opposite(self) -> Self {
        Self::ALL[8 - self as usize]
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Shape<'a> {
    Point {
        at: Vec2,
    },
    Segment {
        from: Vec2,
        to: Vec2,
    },
    /// Endless in both directions.
    Line {
        through: Vec2,
        direction: Angle,
    },
    Circle {
        center: Vec2,
        radius: f32,
    },
    /// Counter-clockwise from `start` to `end`; the whole circle when they are equal.
    Arc {
        center: Vec2,
        radius: f32,
        start: Angle,
        end: Angle,
    },
    Rectangle {
        min: Vec2,
        max: Vec2,
    },
    Triangle {
        corners: [Vec2; 3],
    },
    Polyline(Points<'a>),
    Arrow {
        from: Vec2,
        to: Vec2,
    },
    /// Painted in the fill colour. `size` is the text height in mm.
    Text {
        at: Vec2,
        size: f32,
        align: Align,
        text: &'a str,
    },
    /// A robot seen from above, with its flat front towards `heading`.
    Robot {
        at: Vec2,
        radius: f32,
        heading: Option<Angle>,
        id: Option<RobotId>,
    },
}

/// The points of a polyline, still encoded.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Points<'a>(&'a [[u8; 8]]);

impl<'a> Points<'a> {
    pub fn len(self) -> usize {
        self.0.len()
    }
    pub fn is_empty(self) -> bool {
        self.0.is_empty()
    }
    pub fn iter(self) -> impl ExactSizeIterator<Item = Vec2> + use<'a> {
        self.0.iter().map(|&[x0, x1, x2, x3, y0, y1, y2, y3]| {
            Vec2::new(f32::from_le_bytes([x0, x1, x2, x3]), f32::from_le_bytes([y0, y1, y2, y3]))
        })
    }
}

impl Shape<'_> {
    /// The shape turned half a turn around the field centre. The layout of text around its
    /// anchor turns too (the text stays upright), so a label placed clear of a robot stays
    /// clear of it.
    ///
    /// `draw::polyline` turns its points as it writes them, so a polyline never comes here.
    #[inline]
    pub(crate) fn turned(self) -> Self {
        match self {
            Self::Point { at } => Self::Point { at: -at },
            Self::Segment { from, to } => Self::Segment { from: -from, to: -to },
            Self::Line { through, direction } => {
                Self::Line { through: -through, direction: direction.opposite() }
            }
            Self::Circle { center, radius } => Self::Circle { center: -center, radius },
            Self::Arc { center, radius, start, end } => {
                Self::Arc { center: -center, radius, start: start.opposite(), end: end.opposite() }
            }
            Self::Rectangle { min, max } => Self::Rectangle { min: -max, max: -min },
            Self::Triangle { corners } => Self::Triangle { corners: corners.map(|corner| -corner) },
            Self::Polyline(points) => Self::Polyline(points),
            Self::Arrow { from, to } => Self::Arrow { from: -from, to: -to },
            Self::Text { at, size, align, text } => {
                Self::Text { at: -at, size, align: align.opposite(), text }
            }
            Self::Robot { at, radius, heading, id } => {
                Self::Robot { at: -at, radius, heading: heading.map(Angle::opposite), id }
            }
        }
    }

    /// The item kind and aux byte.
    #[inline]
    pub(crate) fn kind(&self) -> (u8, u8) {
        match self {
            Self::Point { .. } => (KIND_POINT, 0),
            Self::Segment { .. } => (KIND_SEGMENT, 0),
            Self::Line { .. } => (KIND_LINE, 0),
            Self::Circle { .. } => (KIND_CIRCLE, 0),
            Self::Arc { .. } => (KIND_ARC, 0),
            Self::Rectangle { .. } => (KIND_RECTANGLE, 0),
            Self::Triangle { .. } => (KIND_TRIANGLE, 0),
            Self::Polyline(_) => (KIND_POLYLINE, 0),
            Self::Arrow { .. } => (KIND_ARROW, 0),
            Self::Text { align, .. } => (KIND_TEXT, *align as u8),
            Self::Robot { id, .. } => (KIND_ROBOT, id.map_or(NO_ROBOT, RobotId::get)),
        }
    }

    /// Writes what follows the style.
    #[inline]
    pub(crate) fn write(&self, out: &mut Writer<'_>) {
        match *self {
            Self::Point { at } => out.floats([at.x, at.y]),
            Self::Segment { from, to } | Self::Arrow { from, to } => {
                out.floats([from.x, from.y, to.x, to.y]);
            }
            Self::Line { through, direction } => out.floats([through.x, through.y, direction.rad()]),
            Self::Circle { center, radius } => out.floats([center.x, center.y, radius]),
            Self::Arc { center, radius, start, end } => {
                out.floats([center.x, center.y, radius, start.rad(), end.rad()]);
            }
            Self::Rectangle { min, max } => out.floats([min.x, min.y, max.x, max.y]),
            Self::Triangle { corners: [a, b, c] } => out.floats([a.x, a.y, b.x, b.y, c.x, c.y]),
            Self::Polyline(points) => out.bytes(points.0.as_flattened()),
            Self::Text { at, size, text, .. } => {
                out.floats([at.x, at.y, size]);
                out.bytes(text.as_bytes());
            }
            Self::Robot { at, radius, heading, .. } => {
                out.floats([at.x, at.y, radius, heading.map_or(f32::NAN, Angle::rad)]);
            }
        }
    }
}

#[inline]
pub(crate) fn write_style(out: &mut Writer<'_>, style: Style) {
    out.bytes(&style.fill.to_bytes());
    out.bytes(&style.stroke.to_bytes());
    out.floats([style.width]);
}

pub(crate) fn write_plot(out: &mut Writer<'_>, index: Option<usize>, value: PlotValue) {
    let index = index.map_or(NO_INDEX, |index| index.min(NO_INDEX as usize - 1) as u16);
    out.bytes(&index.to_le_bytes());
    match value {
        PlotValue::Number(number) => out.bytes(&number.to_le_bytes()),
        PlotValue::Vec2(v) => out.floats(v.to_array()),
        PlotValue::Vec3(v) => out.floats(v.to_array()),
    }
}

pub(crate) fn plot_aux(value: PlotValue) -> u8 {
    match value {
        PlotValue::Number(_) => 0,
        PlotValue::Vec2(_) => 1,
        PlotValue::Vec3(_) => 2,
    }
}

/// An item before its payload is looked at.
pub(crate) struct RawItem<'a> {
    pub(crate) kind: u8,
    /// Offset of the header in the run.
    pub(crate) start: usize,
    /// Header and payload.
    pub(crate) bytes: &'a [u8],
}

/// Splits a run into items. Stops at the first one that is cut short, because nothing after
/// it can be located.
pub(crate) fn raw_items(bytes: &[u8]) -> impl Iterator<Item = RawItem<'_>> {
    let mut start = 0;
    core::iter::from_fn(move || {
        let rest = &bytes[start..];
        let &[kind, _, size_0, size_1, ..] = rest.first_chunk::<HEADER>()?;
        let item = rest.get(..HEADER + u16::from_le_bytes([size_0, size_1]) as usize)?;
        let raw = RawItem { kind, start, bytes: item };
        start += item.len();
        Some(raw)
    })
}

/// Decodes a buffer's bytes. Items of an unknown kind or with a malformed payload are
/// skipped, and a truncated tail ends the iteration; no input makes it panic.
pub fn decode(bytes: &[u8]) -> impl Iterator<Item = Item<'_>> {
    decode_with_offsets(bytes).map(|(_, item)| item)
}

/// Like [`decode`], and tells for each item the offset in `bytes` where it starts, which
/// [`decode_at`] takes.
pub fn decode_with_offsets(bytes: &[u8]) -> impl Iterator<Item = (usize, Item<'_>)> {
    raw_items(bytes).filter_map(|raw| Some((raw.start, decode_item(raw.bytes)?)))
}

/// Decodes the one item that starts at `offset` in a buffer's bytes. `None` when no item starts
/// there, or one that [`decode`] skips.
///
/// Steps over the headers of the items before it, because bytes inside an item can look like
/// an item. To visit many items of one buffer, use [`decode_with_offsets`].
pub fn decode_at(bytes: &[u8], offset: usize) -> Option<Item<'_>> {
    let raw = raw_items(bytes).find(|raw| raw.start >= offset)?;
    if raw.start == offset { decode_item(raw.bytes) } else { None }
}

/// `bytes` is one item, header and payload.
fn decode_item(bytes: &[u8]) -> Option<Item<'_>> {
    let (&[kind, aux, _, _, site @ ..], payload) = bytes.split_first_chunk::<HEADER>()?;
    let body = match kind {
        KIND_SITE => Body::Site(read_site(aux, payload)?),
        KIND_PLOT => read_plot(aux, payload)?,
        KIND_LOG => Body::Log { level: Level::from_byte(aux)?, text: str::from_utf8(payload).ok()? },
        _ => read_draw(kind, aux, payload)?,
    };
    Some(Item { site: u32::from_le_bytes(site), body })
}

/// The call sites known so far, by id.
#[derive(Clone, Debug, Default)]
pub struct Sites(HashMap<u32, Box<[u8]>>);

impl Sites {
    /// Takes in a run of descriptions. Allocates, but only if there are any.
    pub fn add(&mut self, bytes: &[u8]) {
        for raw in raw_items(bytes) {
            if let Some(Item { site, body: Body::Site(_) }) = decode_item(raw.bytes) {
                self.0.insert(site, raw.bytes.into());
            }
        }
    }

    /// `None` until the description has arrived, which can be a few ticks after the first item.
    pub fn get(&self, site: u32) -> Option<Site<'_>> {
        described(self.0.get(&site)?)
    }

    /// In no particular order.
    pub fn iter(&self) -> impl Iterator<Item = (u32, Site<'_>)> {
        self.0.iter().filter_map(|(id, bytes)| Some((*id, described(bytes)?)))
    }
}

fn described(item: &[u8]) -> Option<Site<'_>> {
    match decode_item(item)?.body {
        Body::Site(site) => Some(site),
        _ => None,
    }
}

fn read_site(aux: u8, payload: &[u8]) -> Option<Site<'_>> {
    let (&[l0, l1, l2, l3, c0, c1, n0, n1], text) = payload.split_first_chunk()?;
    let (name, file) = text.split_at_checked(u16::from_le_bytes([n0, n1]) as usize)?;
    Some(Site {
        kind: SiteKind::from_byte(aux)?,
        name: str::from_utf8(name).ok()?,
        file: str::from_utf8(file).ok()?,
        line: u32::from_le_bytes([l0, l1, l2, l3]),
        column: u16::from_le_bytes([c0, c1]),
    })
}

fn read_plot(aux: u8, payload: &[u8]) -> Option<Body<'_>> {
    let (index, value) = payload.split_first_chunk()?;
    let index = u16::from_le_bytes(*index);
    let value = match aux {
        0 => PlotValue::Number(f64::from_le_bytes(value.try_into().ok()?)),
        1 => PlotValue::Vec2(floats(value)?.into()),
        2 => PlotValue::Vec3(floats(value)?.into()),
        _ => return None,
    };
    Some(Body::Plot { index: (index != NO_INDEX).then_some(index), value })
}

fn read_draw(kind: u8, aux: u8, payload: &[u8]) -> Option<Body<'_>> {
    let (fill, rest) = payload.split_first_chunk()?;
    let (stroke, rest) = rest.split_first_chunk()?;
    let (width, rest) = rest.split_first_chunk()?;
    let style = Style {
        fill: Color::from_bytes(*fill),
        stroke: Color::from_bytes(*stroke),
        width: f32::from_le_bytes(*width),
    };
    let shape = match kind {
        KIND_POINT => Shape::Point { at: floats(rest)?.into() },
        KIND_SEGMENT | KIND_ARROW => {
            let [x0, y0, x1, y1] = floats(rest)?;
            let (from, to) = (Vec2::new(x0, y0), Vec2::new(x1, y1));
            if kind == KIND_ARROW { Shape::Arrow { from, to } } else { Shape::Segment { from, to } }
        }
        KIND_LINE => {
            let [x, y, direction] = floats(rest)?;
            Shape::Line { through: Vec2::new(x, y), direction: Angle::from_rad(direction) }
        }
        KIND_CIRCLE => {
            let [x, y, radius] = floats(rest)?;
            Shape::Circle { center: Vec2::new(x, y), radius }
        }
        KIND_ARC => {
            let [x, y, radius, start, end] = floats(rest)?;
            let (start, end) = (Angle::from_rad(start), Angle::from_rad(end));
            Shape::Arc { center: Vec2::new(x, y), radius, start, end }
        }
        KIND_RECTANGLE => {
            let [x0, y0, x1, y1] = floats(rest)?;
            Shape::Rectangle { min: Vec2::new(x0, y0), max: Vec2::new(x1, y1) }
        }
        KIND_TRIANGLE => {
            let [ax, ay, bx, by, cx, cy] = floats(rest)?;
            Shape::Triangle { corners: [Vec2::new(ax, ay), Vec2::new(bx, by), Vec2::new(cx, cy)] }
        }
        KIND_POLYLINE => {
            let (points, rest) = rest.as_chunks();
            if !rest.is_empty() {
                return None;
            }
            Shape::Polyline(Points(points))
        }
        KIND_TEXT => {
            let (head, text) = rest.split_at_checked(12)?;
            let [x, y, size] = floats(head)?;
            let align = *Align::ALL.get(aux as usize)?;
            Shape::Text { at: Vec2::new(x, y), size, align, text: str::from_utf8(text).ok()? }
        }
        KIND_ROBOT => {
            let [x, y, radius, heading] = floats(rest)?;
            let id = if aux == NO_ROBOT { None } else { Some(RobotId::new(aux as u32)?) };
            let heading = (!heading.is_nan()).then(|| Angle::from_rad(heading));
            Shape::Robot { at: Vec2::new(x, y), radius, heading, id }
        }
        _ => return None,
    };
    Some(Body::Draw { style, shape })
}

/// `None` unless `bytes` is exactly `N` floats.
fn floats<const N: usize>(bytes: &[u8]) -> Option<[f32; N]> {
    let (chunks, rest) = bytes.as_chunks::<4>();
    let chunks: &[[u8; 4]; N] = chunks.try_into().ok()?;
    rest.is_empty().then(|| chunks.map(f32::from_le_bytes))
}
