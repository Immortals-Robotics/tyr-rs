use glam::Vec2;

use crate::angle::Angle;
use crate::math;

/// What `glam::Vec2` lacks. Look there first: `perp_dot` is the 2D cross product,
/// `clamp_length_max` limits a speed, and `move_towards` gives the point some distance along
/// the way to another without passing it.
pub trait Vec2Ext {
    /// The direction this vector points in. Zero for the zero vector.
    fn direction(self) -> Angle;
    /// The direction from this point to `target`: where to face to look at it.
    fn direction_to(self, target: Vec2) -> Angle;
    /// The shortest rotation that turns this vector's direction into that of `other`,
    /// counter-clockwise positive. Zero when either vector is zero.
    fn rotation_to(self, other: Vec2) -> Angle;
    /// This vector turned counter-clockwise by `angle`.
    fn rotated(self, angle: Angle) -> Vec2;
    /// The same direction with another length; a negative one reverses it. The zero vector
    /// has no direction and stays zero.
    fn with_length(self, length: f32) -> Vec2;
}

impl Vec2Ext for Vec2 {
    #[inline]
    fn direction(self) -> Angle {
        Angle::from_vec(self)
    }
    #[inline]
    fn direction_to(self, target: Vec2) -> Angle {
        Angle::from_vec(target - self)
    }
    #[inline]
    fn rotation_to(self, other: Vec2) -> Angle {
        if self == Vec2::ZERO || other == Vec2::ZERO {
            return Angle::ZERO;
        }
        Angle::from_rad(math::atan2(self.perp_dot(other), self.dot(other)))
    }
    #[inline]
    fn rotated(self, angle: Angle) -> Vec2 {
        angle.to_vec().rotate(self)
    }
    #[inline]
    fn with_length(self, length: f32) -> Vec2 {
        self.normalize_or_zero() * length
    }
}

/// The point closest to `reference`. Points with NaN are passed over, and `None` is the answer
/// when none are left.
pub fn nearest_to(reference: Vec2, points: &[Vec2]) -> Option<Vec2> {
    let distance = |p: &Vec2| p.distance_squared(reference);
    let real = points.iter().copied().filter(|p| !distance(p).is_nan());
    real.min_by(|a, b| distance(a).total_cmp(&distance(b)))
}

/// The point farthest from `reference`, otherwise like [`nearest_to`].
pub fn farthest_from(reference: Vec2, points: &[Vec2]) -> Option<Vec2> {
    let distance = |p: &Vec2| p.distance_squared(reference);
    let real = points.iter().copied().filter(|p| !distance(p).is_nan());
    real.max_by(|a, b| distance(a).total_cmp(&distance(b)))
}

#[cfg(test)]
mod tests {
    use super::super::testing::{assert_near, point};
    use super::*;
    use crate::math::PI;
    use crate::rng::Rng;

    #[test]
    fn directions() {
        assert_eq!(Vec2::ZERO.direction(), Angle::ZERO);
        assert!((Vec2::new(0.0, -3.0).direction().deg() + 90.0).abs() < 1e-3);
        let p = Vec2::new(100.0, 100.0);
        assert!((p.direction_to(Vec2::new(0.0, 200.0)).deg() - 135.0).abs() < 1e-3);
        assert_eq!(p.direction_to(p), Angle::ZERO);
    }

    #[test]
    fn rotation_between_directions_is_not_the_direction_between_points() {
        // The kick validator compares a kick direction with a robot's facing. One degree
        // apart must read as one degree; TyrSharp's AngleWith gives about 90 there.
        for deg in (-180..180).step_by(15) {
            let facing = Angle::from_deg(deg as f32);
            let kick = facing + Angle::from_deg(1.0);
            let between = kick.to_vec().rotation_to(facing.to_vec());
            assert!((between.deg() + 1.0).abs() < 1e-2, "{deg}: {between}");
            assert!((kick.to_vec().direction_to(facing.to_vec()) - facing).abs_rad() > 1.5);
        }
        assert_eq!(Vec2::ZERO.rotation_to(Vec2::Y), Angle::ZERO);
        assert_eq!(Vec2::Y.rotation_to(Vec2::ZERO), Angle::ZERO);
        let half = Vec2::X.rotation_to(Vec2::NEG_X);
        assert!((half.abs_rad() - PI).abs() < 1e-6);
    }

    #[test]
    fn rotation_keeps_length_and_adds_angles() {
        assert_near(Vec2::new(2.0, 0.0).rotated(Angle::QUARTER_TURN), Vec2::new(0.0, 2.0), 1e-6);
        assert_eq!(Vec2::ZERO.rotated(Angle::from_deg(30.0)), Vec2::ZERO);
        let seed = 1;
        let mut rng = Rng::new(seed);
        for _ in 0..2000 {
            let v = point(&mut rng, 6000.0);
            let angle = Angle::from_rad(rng.range(-PI, PI));
            let turned = v.rotated(angle);
            assert!((turned.length() - v.length()).abs() < 0.01, "seed {seed} {v} {angle}");
            assert_near(turned.rotated(-angle), v, 0.01);
            if v.length() > 1.0 {
                assert!(v.rotation_to(turned).distance(angle) < 1e-5, "seed {seed} {v} {angle}");
            }
        }
    }

    #[test]
    fn lengths() {
        assert_near(Vec2::new(3.0, 4.0).with_length(10.0), Vec2::new(6.0, 8.0), 1e-5);
        assert_near(Vec2::new(3.0, 4.0).with_length(-5.0), Vec2::new(-3.0, -4.0), 1e-5);
        assert_eq!(Vec2::ZERO.with_length(10.0), Vec2::ZERO);
        // A short vector still has a direction; TyrSharp drops it below 0.03.
        assert_near(Vec2::new(0.0, 0.02).with_length(10.0), Vec2::new(0.0, 10.0), 1e-4);
    }

    #[test]
    fn picking_points() {
        let points = [Vec2::new(5.0, 0.0), Vec2::new(-1.0, 0.0), Vec2::new(0.0, 9.0)];
        assert_eq!(nearest_to(Vec2::ZERO, &points), Some(points[1]));
        assert_eq!(farthest_from(Vec2::ZERO, &points), Some(points[2]));
        assert_eq!(nearest_to(Vec2::ZERO, &[]), None);
        assert_eq!(farthest_from(Vec2::ZERO, &[]), None);
        // A point with NaN is no point, and nothing is near or far from NaN.
        let with_nan = [Vec2::NAN, points[0], -Vec2::NAN, points[2], Vec2::new(0.0, f32::NAN)];
        assert_eq!(nearest_to(Vec2::ZERO, &with_nan), Some(points[0]));
        assert_eq!(farthest_from(Vec2::ZERO, &with_nan), Some(points[2]));
        assert_eq!(nearest_to(Vec2::NAN, &points), None);
        assert_eq!(farthest_from(Vec2::NAN, &points), None);
    }
}
