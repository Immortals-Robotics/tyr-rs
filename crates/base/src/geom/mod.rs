//! 2D geometry: vector helpers, shapes, intersections. Everything is millimetres.
//!
//! Shapes have no margin parameters. A test with a margin is a test against the grown shape:
//! `area.expanded(110.0).contains(p)`.
//!
//! NaN is never turned into an answer: with NaN in a point or a shape there is no hit,
//! `contains` and `hits_segment` say `false`, and distances and closest points are NaN.

pub mod intersect;
mod shapes;
mod vec;

pub use shapes::{Circle, Line, Rect, RobotShape, Segment};
pub use vec::{Vec2Ext, farthest_from, nearest_to};

/// Two positions closer than this are the same place. `f32` resolves about 0.0005 mm at the
/// edge of a division A field, so this is some twenty rounding steps, and still far below
/// what the cameras see.
pub const TOUCH_MM: f32 = 0.01;

#[cfg(test)]
mod testing {
    use glam::Vec2;

    use crate::rng::Rng;

    /// A point within `half` of the origin on each axis.
    pub(super) fn point(rng: &mut Rng, half: f32) -> Vec2 {
        rng.in_rect(Vec2::splat(-half), Vec2::splat(half))
    }

    #[track_caller]
    pub(super) fn assert_near(a: Vec2, b: Vec2, tolerance: f32) {
        assert!(a.distance(b) <= tolerance, "{a} is not within {tolerance} of {b}");
    }
}
