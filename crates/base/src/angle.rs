//! A direction in the plane.

use core::fmt;
use core::ops::{Add, AddAssign, Neg, Sub, SubAssign};

use glam::Vec2;

use crate::math::{self, PI, TAU};

/// A direction, or a signed rotation of at most half a turn, in radians within `[-π, π)`.
///
/// Every constructor and operator wraps, so two equal directions always compare equal and
/// `a - b` is the shortest rotation that takes `b` to `a`. An angular *rate* is not an
/// `Angle`: it is a plain `f32` in rad/s, because a rate must not wrap.
///
/// There is no ordering. "Less than" has no meaning on a circle; say which you mean with
/// [`Angle::rad`] on a difference, or [`Angle::is_between`].
#[derive(Clone, Copy, PartialEq, Default)]
#[repr(transparent)]
pub struct Angle(f32);

impl Angle {
    pub const ZERO: Self = Self(0.0);
    /// Half a turn. Stored as `-π`, the wrapped form of `π`.
    pub const HALF_TURN: Self = Self(-PI);
    pub const QUARTER_TURN: Self = Self(PI / 2.0);

    /// Wraps into `[-π, π)`. NaN and infinities become zero so one bad input cannot poison
    /// every later sum. That hides them, so whoever must not act on a bad heading checks
    /// before converting: the robot link halts a robot whose command is not finite.
    #[inline]
    pub fn from_rad(rad: f32) -> Self {
        if !rad.is_finite() {
            return Self::ZERO;
        }
        // Already in range for almost every call; the test also keeps exact values exact.
        if (-PI..PI).contains(&rad) {
            return Self(rad);
        }
        let wrapped = (rad + PI).rem_euclid(TAU) - PI;
        // `rem_euclid` can round up to a whole turn.
        Self(if wrapped < PI { wrapped } else { -PI })
    }

    #[inline]
    pub fn from_deg(deg: f32) -> Self {
        Self::from_rad(deg.to_radians())
    }

    /// The direction of `v`. The zero vector has no direction and gives zero.
    #[inline]
    pub fn from_vec(v: Vec2) -> Self {
        if v == Vec2::ZERO { Self::ZERO } else { Self::from_rad(math::atan2(v.y, v.x)) }
    }

    /// Radians in `[-π, π)`.
    #[inline]
    pub const fn rad(self) -> f32 {
        self.0
    }

    /// Degrees in `[-180, 180)`.
    #[inline]
    pub fn deg(self) -> f32 {
        self.0.to_degrees()
    }

    /// Degrees in `[0, 360)`, the form the robot firmware takes.
    #[inline]
    pub fn deg_positive(self) -> f32 {
        let deg = self.deg();
        let positive = if deg < 0.0 { deg + 360.0 } else { deg };
        // A heading just below zero rounds up to a whole turn.
        if positive < 360.0 { positive } else { 0.0 }
    }

    #[inline]
    pub fn sin(self) -> f32 {
        math::sin(self.0)
    }

    #[inline]
    pub fn cos(self) -> f32 {
        math::cos(self.0)
    }

    #[inline]
    pub fn tan(self) -> f32 {
        math::tan(self.0)
    }

    /// The unit vector in this direction.
    #[inline]
    pub fn to_vec(self) -> Vec2 {
        let (sin, cos) = math::sin_cos(self.0);
        Vec2::new(cos, sin)
    }

    /// The size of the rotation, in radians within `[0, π]`.
    #[inline]
    pub fn abs_rad(self) -> f32 {
        self.0.abs()
    }

    /// The size of the smaller rotation between two directions, in radians within `[0, π]`.
    #[inline]
    pub fn distance(self, other: Self) -> f32 {
        (self - other).abs_rad()
    }

    /// The direction a fraction `t` of the way along the shorter arc from `self` to `other`.
    #[inline]
    pub fn lerp(self, other: Self, t: f32) -> Self {
        self + Self::from_rad((other - self).0 * t)
    }

    /// The direction halfway along the shorter arc between the two.
    #[inline]
    pub fn midpoint(self, other: Self) -> Self {
        self.lerp(other, 0.5)
    }

    /// Whether this direction lies on the shorter arc between `a` and `b`, ends included.
    /// `tolerance` is in radians.
    pub fn is_between(self, a: Self, b: Self, tolerance: f32) -> bool {
        self.distance(a) + self.distance(b) <= a.distance(b) + tolerance
    }

    /// The opposite direction. Exact for every angle that is a multiple of 2⁻²² rad, and
    /// within one rounding step otherwise: it adds or subtracts π towards zero, where
    /// floats are finer, instead of going through ±2π.
    #[inline]
    pub fn opposite(self) -> Self {
        Self::from_rad(if self.0 >= 0.0 { self.0 - PI } else { self.0 + PI })
    }
}

impl Add for Angle {
    type Output = Self;
    #[inline]
    fn add(self, rhs: Self) -> Self {
        Self::from_rad(self.0 + rhs.0)
    }
}
impl Sub for Angle {
    type Output = Self;
    #[inline]
    fn sub(self, rhs: Self) -> Self {
        Self::from_rad(self.0 - rhs.0)
    }
}
impl AddAssign for Angle {
    #[inline]
    fn add_assign(&mut self, rhs: Self) {
        *self = *self + rhs;
    }
}
impl SubAssign for Angle {
    #[inline]
    fn sub_assign(&mut self, rhs: Self) {
        *self = *self - rhs;
    }
}
impl Neg for Angle {
    type Output = Self;
    #[inline]
    fn neg(self) -> Self {
        Self::from_rad(-self.0)
    }
}

impl fmt::Display for Angle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:.2}°", self.deg())
    }
}
impl fmt::Debug for Angle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-3
    }

    #[test]
    fn wraps_into_half_open_range() {
        for k in -50..=50 {
            for base in [-3.0_f32, -1.0, 0.0, 0.5, 3.0] {
                let a = Angle::from_rad(base + k as f32 * TAU);
                assert!((-PI..PI).contains(&a.rad()), "{base} + {k} turns gave {}", a.rad());
                assert!(close(a.sin(), base.sin()) && close(a.cos(), base.cos()));
            }
        }
        assert_eq!(Angle::from_rad(PI).rad(), -PI);
        assert_eq!(Angle::from_rad(-PI).rad(), -PI);
        assert!(Angle::from_rad(3.0 * PI).distance(Angle::HALF_TURN) < 1e-5);
        assert_eq!(Angle::from_rad(f32::NAN), Angle::ZERO);
        assert_eq!(Angle::from_rad(f32::INFINITY), Angle::ZERO);
        // Values just below a multiple of 2π must not round up to +π.
        let mut x = PI;
        for _ in 0..1000 {
            x = f32::from_bits(x.to_bits() - 1);
            for k in [1.0_f32, 2.0, 7.0, 100.0] {
                let a = Angle::from_rad(x + k * TAU).rad();
                assert!((-PI..PI).contains(&a));
            }
        }
        // Every magnitude up to the largest: a garbage wire heading is still an angle.
        for bits in (PI.to_bits()..=f32::MAX.to_bits()).step_by(4099) {
            for rad in [f32::from_bits(bits), -f32::from_bits(bits)] {
                let a = Angle::from_rad(rad).rad();
                assert!((-PI..PI).contains(&a), "{rad:e} gave {a}");
            }
        }
        for rad in [f32::MAX, f32::MIN, -2.108_337_6e8, 1e15, 1e30] {
            assert!((-PI..PI).contains(&Angle::from_rad(rad).rad()), "{rad:e}");
        }
    }

    #[test]
    fn difference_is_the_shortest_rotation() {
        let a = Angle::from_deg(170.0);
        let b = Angle::from_deg(-170.0);
        assert!(close((b - a).deg(), 20.0));
        assert!(close((a - b).deg(), -20.0));
        assert!(close(a.distance(b).to_degrees(), 20.0));
        // TyrSharp's Angle.Average added half the raw difference and so returned 0° here.
        assert!(a.midpoint(b).distance(Angle::HALF_TURN) < 1e-5);
        assert!(close(Angle::from_deg(10.0).midpoint(Angle::from_deg(50.0)).deg(), 30.0));
    }

    #[test]
    fn between_uses_the_shorter_arc() {
        let (a, b) = (Angle::from_deg(170.0), Angle::from_deg(-170.0));
        assert!(Angle::from_deg(180.0).is_between(a, b, 1e-4));
        assert!(Angle::from_deg(175.0).is_between(a, b, 1e-4));
        assert!(!Angle::ZERO.is_between(a, b, 1e-4));
        assert!(a.is_between(a, b, 1e-4));
    }

    #[test]
    fn vectors_and_degrees() {
        assert_eq!(Angle::from_vec(Vec2::ZERO), Angle::ZERO);
        assert!(close(Angle::from_vec(Vec2::new(0.0, 2.0)).deg(), 90.0));
        let v = Angle::from_deg(30.0).to_vec();
        assert!(close(v.x, 0.866_025_4) && close(v.y, 0.5));
        assert!(close(Angle::from_deg(-90.0).deg_positive(), 270.0));
        for rad in [-1e-8, -1e-7, -2.6e-7, -1e-6, -0.0, 0.0] {
            let deg = Angle::from_rad(rad).deg_positive();
            assert!((0.0..360.0).contains(&deg), "{rad:e} gave {deg}");
        }
        assert!(close(Angle::from_deg(45.0).opposite().deg(), -135.0));
        assert_eq!(format!("{}", Angle::from_deg(12.345)), "12.35°");
    }
}
