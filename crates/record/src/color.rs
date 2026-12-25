//! Colours and the fill and stroke of a drawing.

use base::TeamColor;

/// Straight (not premultiplied) sRGB with alpha.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(C)]
pub struct Color {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Color {
    pub const TRANSPARENT: Self = Self { r: 0, g: 0, b: 0, a: 0 };
    pub const WHITE: Self = Self::rgb(0xffffff);
    pub const BLACK: Self = Self::rgb(0x000000);
    pub const GRAY: Self = Self::rgb(0x6b7280);
    pub const LIGHT_GRAY: Self = Self::rgb(0xd1d5db);
    pub const RED: Self = Self::rgb(0xef4444);
    pub const ORANGE: Self = Self::rgb(0xfb923c);
    pub const AMBER: Self = Self::rgb(0xf59e0b);
    pub const YELLOW: Self = Self::rgb(0xfde047);
    pub const GREEN: Self = Self::rgb(0x4ade80);
    pub const TEAL: Self = Self::rgb(0x14b8a6);
    pub const CYAN: Self = Self::rgb(0x22d3ee);
    pub const BLUE: Self = Self::rgb(0x3b82f6);
    pub const VIOLET: Self = Self::rgb(0x8b5cf6);
    pub const PINK: Self = Self::rgb(0xec4899);

    /// An opaque colour from `0xRRGGBB`.
    pub const fn rgb(hex: u32) -> Self {
        let [_, r, g, b] = hex.to_be_bytes();
        Self { r, g, b, a: 0xff }
    }

    /// The same colour with opacity `alpha`, 0 to 1.
    pub fn with_alpha(self, alpha: f32) -> Self {
        Self { a: (alpha.clamp(0.0, 1.0) * 255.0).round() as u8, ..self }
    }

    pub const fn team(team: TeamColor) -> Self {
        match team {
            TeamColor::Yellow => Self::YELLOW,
            TeamColor::Blue => Self::BLUE,
        }
    }

    pub(crate) const fn to_bytes(self) -> [u8; 4] {
        [self.r, self.g, self.b, self.a]
    }
    pub(crate) const fn from_bytes([r, g, b, a]: [u8; 4]) -> Self {
        Self { r, g, b, a }
    }
}

/// How a shape is painted. A bare [`Color`] converts to an outline of the default width, so
/// the shortest call is always visible.
#[derive(Clone, Copy, PartialEq, Debug)]
#[repr(C)]
pub struct Style {
    pub fill: Color,
    pub stroke: Color,
    /// Stroke width in mm; zero draws no stroke.
    pub width: f32,
}

impl Style {
    pub const DEFAULT_WIDTH: f32 = 10.0;

    pub const fn filled(color: Color) -> Self {
        Self { fill: color, stroke: Color::TRANSPARENT, width: 0.0 }
    }

    pub const fn outline(color: Color, width: f32) -> Self {
        Self { fill: Color::TRANSPARENT, stroke: color, width }
    }

    /// For shapes without an inside: a style with only a fill becomes a stroke, because it
    /// would draw nothing.
    pub(crate) fn as_stroke(self) -> Self {
        if self.width > 0.0 { self } else { Self::outline(self.fill, Self::DEFAULT_WIDTH) }
    }
}

impl From<Color> for Style {
    fn from(color: Color) -> Self {
        Self::outline(color, Self::DEFAULT_WIDTH)
    }
}
