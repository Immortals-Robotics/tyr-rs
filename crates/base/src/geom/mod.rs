//! 2D geometry: vector helpers, shapes, intersections. Everything is millimetres.
//!
//! Shapes have no margin parameters. A test with a margin is a test against the grown shape:
//! `area.expanded(110.0).contains(p)`.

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

    /// Xorshift64*, enough to scatter test points.
    pub(super) struct Rand(u64);

    impl Rand {
        pub(super) fn new(seed: u64) -> Self {
            Self(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1)
        }
        pub(super) fn range(&mut self, min: f32, max: f32) -> f32 {
            self.0 ^= self.0 >> 12;
            self.0 ^= self.0 << 25;
            self.0 ^= self.0 >> 27;
            let bits = self.0.wrapping_mul(0x2545_f491_4f6c_dd1d) >> 40;
            min + (max - min) * (bits as f32 / (1 << 24) as f32)
        }
        /// A point within `half` of the origin on each axis.
        pub(super) fn point(&mut self, half: f32) -> Vec2 {
            Vec2::new(self.range(-half, half), self.range(-half, half))
        }
    }

    #[track_caller]
    pub(super) fn assert_near(a: Vec2, b: Vec2, tolerance: f32) {
        assert!(a.distance(b) <= tolerance, "{a} is not within {tolerance} of {b}");
    }
}
