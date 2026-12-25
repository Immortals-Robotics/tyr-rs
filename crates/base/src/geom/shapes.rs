use glam::Vec2;
use macros::Record;

use crate::angle::Angle;

/// `a.min(b)`, but NaN on an axis where either is. `Vec2::min` can answer with the other one.
#[inline]
fn min(a: Vec2, b: Vec2) -> Vec2 {
    Vec2::select(a.cmplt(b) | a.is_nan_mask(), a, b)
}

/// `a.max(b)`, but NaN on an axis where either is.
#[inline]
fn max(a: Vec2, b: Vec2) -> Vec2 {
    Vec2::select(a.cmpgt(b) | a.is_nan_mask(), a, b)
}

/// Zero for a negative length. NaN stays, unlike with `f32::max`.
#[inline]
fn at_least_zero(length: f32) -> f32 {
    if length < 0.0 { 0.0 } else { length }
}

/// An infinite line: a point on it and a unit direction.
///
/// The direction makes the two sides distinct (see [`Line::signed_distance`]) and orders the
/// points that intersections return.
#[derive(Clone, Copy, PartialEq, Debug, Record)]
#[repr(C)]
pub struct Line {
    pub point: Vec2,
    /// Unit length.
    pub dir: Vec2,
}

impl Line {
    /// The line through `a` and `b`, pointing from `a` to `b`. `None` when they coincide.
    #[inline]
    pub fn through(a: Vec2, b: Vec2) -> Option<Self> {
        Self::along(a, b - a)
    }
    /// The line through `point` in the direction of `v`, which can have any length, so a
    /// velocity will do. `None` when `v` is zero.
    #[inline]
    pub fn along(point: Vec2, v: Vec2) -> Option<Self> {
        Some(Self { point, dir: v.try_normalize()? })
    }
    #[inline]
    pub fn at_angle(point: Vec2, angle: Angle) -> Self {
        Self { point, dir: angle.to_vec() }
    }
    /// The point a distance `t` from [`Line::point`] along the direction.
    #[inline]
    pub fn at(self, t: f32) -> Vec2 {
        self.point + self.dir * t
    }
    /// How far along the direction the closest point to `p` lies; the inverse of [`Line::at`].
    #[inline]
    pub fn project(self, p: Vec2) -> f32 {
        self.dir.dot(p - self.point)
    }
    #[inline]
    pub fn closest_point(self, p: Vec2) -> Vec2 {
        self.at(self.project(p))
    }
    /// Distance to `p`, positive when `p` is to the left of the direction.
    #[inline]
    pub fn signed_distance(self, p: Vec2) -> f32 {
        self.dir.perp_dot(p - self.point)
    }
    #[inline]
    pub fn distance(self, p: Vec2) -> f32 {
        self.signed_distance(p).abs()
    }
    /// The line through `p` at a right angle to this one.
    #[inline]
    pub fn perpendicular_at(self, p: Vec2) -> Self {
        Self { point: p, dir: self.dir.perp() }
    }
}

#[derive(Clone, Copy, PartialEq, Debug, Default, Record)]
#[repr(C)]
pub struct Segment {
    pub start: Vec2,
    pub end: Vec2,
}

impl Segment {
    #[inline]
    pub const fn new(start: Vec2, end: Vec2) -> Self {
        Self { start, end }
    }
    #[inline]
    pub fn length(self) -> f32 {
        self.start.distance(self.end)
    }
    /// The infinite line from start to end. `None` when the segment has no length.
    #[inline]
    pub fn line(self) -> Option<Line> {
        Line::through(self.start, self.end)
    }
    #[inline]
    pub fn closest_point(self, p: Vec2) -> Vec2 {
        let along = self.end - self.start;
        let length_squared = along.length_squared();
        if length_squared == 0.0 {
            return self.start;
        }
        let t = along.dot(p - self.start) / length_squared;
        self.start + along * t.clamp(0.0, 1.0)
    }
    #[inline]
    pub fn distance(self, p: Vec2) -> f32 {
        self.closest_point(p).distance(p)
    }
}

/// A filled circle. One with a negative or NaN radius is empty.
#[derive(Clone, Copy, PartialEq, Debug, Default, Record)]
#[repr(C)]
pub struct Circle {
    pub center: Vec2,
    pub radius: f32,
}

impl Circle {
    #[inline]
    pub const fn new(center: Vec2, radius: f32) -> Self {
        Self { center, radius }
    }
    /// Grown by `margin`, or shrunk by a negative one, down to a point at most.
    #[inline]
    pub fn expanded(self, margin: f32) -> Self {
        Self { center: self.center, radius: at_least_zero(self.radius + margin) }
    }
    /// Distance from the edge, negative inside.
    #[inline]
    pub fn distance(self, p: Vec2) -> f32 {
        self.center.distance(p) - self.radius
    }
    /// The edge counts as inside.
    #[inline]
    pub fn contains(self, p: Vec2) -> bool {
        self.radius >= 0.0 && self.center.distance_squared(p) <= self.radius * self.radius
    }
    /// The closest point that is not in the interior: `p` itself when it is outside, else a
    /// point on the edge. Rounding can leave that point a hair inside, so expand by a little
    /// more than needed when [`Circle::contains`] must then say no. The centre goes to +x.
    #[inline]
    pub fn nearest_outside(self, p: Vec2) -> Vec2 {
        if !self.contains(p) {
            return p;
        }
        self.center + (p - self.center).normalize_or(Vec2::X) * self.radius
    }
    /// Whether any part of the segment is in the circle.
    #[inline]
    pub fn hits_segment(self, segment: Segment) -> bool {
        self.contains(segment.closest_point(self.center))
    }
}

/// A filled axis-aligned rectangle, with `min <= max` on both axes.
#[derive(Clone, Copy, PartialEq, Debug, Default, Record)]
#[repr(C)]
pub struct Rect {
    pub min: Vec2,
    pub max: Vec2,
}

impl Rect {
    /// From any two opposite corners.
    #[inline]
    pub fn from_corners(a: Vec2, b: Vec2) -> Self {
        Self { min: min(a, b), max: max(a, b) }
    }
    #[inline]
    pub fn from_center(center: Vec2, size: Vec2) -> Self {
        Self::from_corners(center - size * 0.5, center + size * 0.5)
    }
    #[inline]
    pub fn center(self) -> Vec2 {
        self.min.midpoint(self.max)
    }
    #[inline]
    pub fn size(self) -> Vec2 {
        self.max - self.min
    }
    /// Every side moved outwards by `margin`, so the corners stay square. A negative margin
    /// shrinks it, and an axis that would turn inside out collapses to its centre.
    #[inline]
    pub fn expanded(self, margin: f32) -> Self {
        let center = self.center();
        Self {
            min: min(self.min - Vec2::splat(margin), center),
            max: max(self.max + Vec2::splat(margin), center),
        }
    }
    /// Distance from the edge, negative inside. Beyond a corner this is the distance to the
    /// corner, so it can exceed `margin` for a point that `expanded(margin)` contains.
    #[inline]
    pub fn distance(self, p: Vec2) -> f32 {
        let beyond = max(self.min - p, p - self.max);
        max(beyond, Vec2::ZERO).length() + beyond.max_element().min(0.0)
    }
    /// The edge counts as inside.
    #[inline]
    pub fn contains(self, p: Vec2) -> bool {
        p.x >= self.min.x && p.x <= self.max.x && p.y >= self.min.y && p.y <= self.max.y
    }
    /// The closest point of the rectangle: `p` itself when it is inside.
    #[inline]
    pub fn nearest_inside(self, p: Vec2) -> Vec2 {
        min(max(p, self.min), self.max)
    }
    /// The closest point that is not in the interior: `p` itself when it is outside, else a
    /// point on the closest side. That point is on the edge, which [`Rect::contains`] counts
    /// as inside; expand by a little more than needed when it must say no.
    #[inline]
    pub fn nearest_outside(self, p: Vec2) -> Vec2 {
        if !self.contains(p) {
            return p;
        }
        let to_min = p - self.min;
        let to_max = self.max - p;
        let nearest = to_min.min_element().min(to_max.min_element());
        if to_min.x == nearest {
            p.with_x(self.min.x)
        } else if to_max.x == nearest {
            p.with_x(self.max.x)
        } else if to_min.y == nearest {
            p.with_y(self.min.y)
        } else {
            p.with_y(self.max.y)
        }
    }
    /// What two rectangles share. `None` when that is nothing; touching sides share a line.
    #[inline]
    pub fn intersection(self, other: Self) -> Option<Self> {
        let (min, max) = (max(self.min, other.min), min(self.max, other.max));
        (min.x <= max.x && min.y <= max.y).then_some(Self { min, max })
    }
    /// Whether any part of the segment is in the rectangle.
    #[inline]
    pub fn hits_segment(self, segment: Segment) -> bool {
        self.clip(segment.start, segment.end - segment.start, 0.0, 1.0).is_some()
    }

    /// The part of `origin + delta * t`, for `t` in `[enter, exit]`, that is in the rectangle.
    #[inline]
    pub(super) fn clip(self, origin: Vec2, delta: Vec2, mut enter: f32, mut exit: f32) -> Option<(f32, f32)> {
        for axis in 0..2 {
            let (min, max) = (self.min[axis] - origin[axis], self.max[axis] - origin[axis]);
            if delta[axis] == 0.0 {
                // Parallel to this pair of sides: in between them everywhere or nowhere.
                let between = min <= 0.0 && max >= 0.0;
                if !between {
                    return None;
                }
                continue;
            }
            let (a, b) = (min / delta[axis], max / delta[axis]);
            if a.is_nan() || b.is_nan() {
                return None;
            }
            enter = enter.max(a.min(b));
            exit = exit.min(a.max(b));
        }
        (enter <= exit).then_some((enter, exit))
    }
}

/// A robot seen from above: a circle with a flat front.
#[derive(Clone, Copy, PartialEq, Debug, Default, Record)]
#[repr(C)]
pub struct RobotShape {
    pub center: Vec2,
    pub angle: Angle,
    pub radius: f32,
    /// Distance from the centre to the flat front, at most `radius`.
    pub front: f32,
}

impl RobotShape {
    /// Every side moved outwards by `margin`, the front as much as the round part.
    #[inline]
    pub fn expanded(self, margin: f32) -> Self {
        Self {
            radius: at_least_zero(self.radius + margin),
            front: at_least_zero(self.front + margin),
            ..self
        }
    }
    /// The edge counts as inside.
    #[inline]
    pub fn contains(self, p: Vec2) -> bool {
        Circle::new(self.center, self.radius).contains(p)
            && self.angle.to_vec().dot(p - self.center) <= self.front
    }
    /// The flat front, from its left end to its right end as the robot sees them.
    #[inline]
    pub fn front_line(self) -> Segment {
        let front = if self.front > self.radius { self.radius } else { self.front };
        let forward = self.angle.to_vec();
        let middle = self.center + forward * front;
        let half = forward.perp() * at_least_zero(self.radius * self.radius - front * front).sqrt();
        Segment::new(middle + half, middle - half)
    }
}

#[cfg(test)]
mod tests {
    use super::super::testing::{assert_near, point};
    use super::super::vec::Vec2Ext;
    use super::*;
    use crate::math::PI;
    use crate::rng::Rng;

    fn v(x: f32, y: f32) -> Vec2 {
        Vec2::new(x, y)
    }

    #[test]
    fn line_basics() {
        let line = Line::through(v(0.0, 100.0), v(50.0, 100.0)).unwrap();
        assert_eq!(line.closest_point(v(-7.0, 30.0)), v(-7.0, 100.0));
        assert_eq!(line.signed_distance(v(3.0, 130.0)), 30.0);
        assert_eq!(line.signed_distance(v(3.0, 30.0)), -70.0);
        assert_eq!(line.distance(v(3.0, 30.0)), 70.0);
        assert_eq!(line.project(v(20.0, 0.0)), 20.0);
        assert_eq!(line.perpendicular_at(v(20.0, 0.0)).closest_point(v(500.0, 9.0)), v(20.0, 9.0));
        assert_eq!(Line::through(v(1.0, 2.0), v(1.0, 2.0)), None);
        assert_eq!(Line::along(v(1.0, 2.0), Vec2::ZERO), None);
        assert_eq!(Line::along(v(1.0, 2.0), Vec2::NAN), None);
    }

    #[test]
    fn line_has_no_special_directions() {
        // TyrSharp is off by 0.7 mm at 0.02° and by 2.5 mm at 0.05° and at 89.95°.
        for deg in [0.0_f32, 0.02, 0.05, 1.0, 45.0, 89.0, 89.9, 89.95, 90.0, 135.0, 179.95] {
            let (sin, cos) = deg.to_radians().sin_cos();
            let dir = v(cos, sin);
            let line = Line::at_angle(v(4000.0, 2500.0), Angle::from_deg(deg));
            let foot = v(4000.0, 2500.0) - dir * 3000.0;
            let p = foot + dir.perp() * 100.0;
            assert_near(line.closest_point(p), foot, 0.01);
            assert!((line.signed_distance(p) - 100.0).abs() < 0.01, "{deg}°");
        }
    }

    #[test]
    fn line_closest_point_is_the_closest() {
        let seed = 2;
        let mut rng = Rng::new(seed);
        for _ in 0..500 {
            let (a, b, p) = (point(&mut rng, 6000.0), point(&mut rng, 6000.0), point(&mut rng, 6000.0));
            let line = Line::through(a, b).unwrap();
            assert!(line.distance(b) < 0.01, "seed {seed}: {a} {b}");
            let best = line.closest_point(p).distance(p);
            assert!((best - line.distance(p)).abs() < 0.01, "seed {seed}: {a} {b} {p}");
            for _ in 0..20 {
                let other = line.at(rng.range(-9000.0, 9000.0));
                assert!(other.distance(p) >= best - 0.01, "seed {seed}: {a} {b} {p} {other}");
            }
        }
    }

    #[test]
    fn segment_closest_point() {
        let s = Segment::new(v(0.0, 0.0), v(100.0, 0.0));
        assert_eq!(s.length(), 100.0);
        assert_near(s.closest_point(v(30.0, 40.0)), v(30.0, 0.0), 1e-4);
        assert_eq!(s.closest_point(v(-30.0, 40.0)), v(0.0, 0.0));
        assert_eq!(s.distance(v(130.0, 40.0)), 50.0);
        let dot = Segment::new(v(5.0, 5.0), v(5.0, 5.0));
        assert_eq!(dot.closest_point(v(8.0, 9.0)), v(5.0, 5.0));
        assert_eq!(dot.distance(v(8.0, 9.0)), 5.0);
        assert_eq!(dot.line(), None);

        let seed = 3;
        let mut rng = Rng::new(seed);
        for _ in 0..500 {
            let s = Segment::new(point(&mut rng, 6000.0), point(&mut rng, 6000.0));
            let p = point(&mut rng, 6000.0);
            let best = s.distance(p);
            for i in 0..=20 {
                let other = s.start.lerp(s.end, i as f32 / 20.0);
                assert!(other.distance(p) >= best - 0.01, "seed {seed}: {s:?} {p}");
            }
        }
    }

    #[test]
    fn circle_distance_and_margin() {
        let c = Circle::new(v(100.0, 0.0), 50.0);
        assert_eq!(c.distance(v(200.0, 0.0)), 50.0);
        assert_eq!(c.distance(v(100.0, 0.0)), -50.0);
        assert!(c.contains(v(150.0, 0.0)) && !c.contains(v(150.1, 0.0)));
        assert!(c.expanded(10.0).contains(v(159.0, 0.0)));
        assert!(!c.expanded(-10.0).contains(v(145.0, 0.0)));
        assert_eq!(c.expanded(-80.0).radius, 0.0);
        let dot = Circle::new(v(1.0, 2.0), 0.0);
        assert!(dot.contains(v(1.0, 2.0)) && !dot.contains(v(1.0, 2.1)));
        assert!(!c.contains(Vec2::NAN));
    }

    #[test]
    fn circle_nearest_outside() {
        let c = Circle::new(v(100.0, 0.0), 50.0);
        assert_eq!(c.nearest_outside(v(110.0, 0.0)), v(150.0, 0.0));
        assert_eq!(c.nearest_outside(c.center), v(150.0, 0.0));
        // TyrSharp pulls a point that is already outside back to the edge.
        assert_eq!(c.nearest_outside(v(400.0, 0.0)), v(400.0, 0.0));
    }

    #[test]
    fn rect_construction() {
        let r = Rect::from_corners(v(10.0, -5.0), v(-10.0, 5.0));
        assert_eq!((r.min, r.max), (v(-10.0, -5.0), v(10.0, 5.0)));
        assert_eq!(Rect::from_center(Vec2::ZERO, v(20.0, 10.0)), r);
        assert_eq!((r.center(), r.size()), (Vec2::ZERO, v(20.0, 10.0)));
        assert_eq!(r.expanded(1.0), Rect::from_center(Vec2::ZERO, v(22.0, 12.0)));
        assert_eq!(r.expanded(-6.0), Rect::from_center(Vec2::ZERO, v(8.0, 0.0)));
        assert_eq!(r.expanded(-60.0), Rect::default());
    }

    #[test]
    fn rect_intersection() {
        let r = Rect::from_corners(v(0.0, 0.0), v(100.0, 50.0));
        let other = Rect::from_corners(v(60.0, -20.0), v(300.0, 20.0));
        let shared = Some(Rect::from_corners(v(60.0, 0.0), v(100.0, 20.0)));
        assert_eq!((r.intersection(other), other.intersection(r)), (shared, shared));
        assert_eq!(r.intersection(r.expanded(-10.0)), Some(r.expanded(-10.0)));
        assert_eq!(r.intersection(Rect::from_corners(v(101.0, 0.0), v(200.0, 50.0))), None);
        assert_eq!(r.intersection(Rect::from_corners(v(0.0, 51.0), v(100.0, 90.0))), None);
    }

    #[test]
    fn rect_distance_beyond_a_corner_is_to_the_corner() {
        let r = Rect::from_corners(Vec2::ZERO, v(100.0, 100.0));
        assert_eq!(r.distance(v(130.0, 50.0)), 30.0);
        assert_eq!(r.distance(v(130.0, 140.0)), 50.0); // TyrSharp: 40
        assert_eq!(r.distance(v(10.0, 50.0)), -10.0);
        assert_eq!(r.distance(v(100.0, 100.0)), 0.0);

        let seed = 4;
        let mut rng = Rng::new(seed);
        for _ in 0..2000 {
            let r = Rect::from_corners(point(&mut rng, 1000.0), point(&mut rng, 1000.0));
            let p = point(&mut rng, 2000.0);
            let expected = if r.contains(p) {
                -p.distance(r.nearest_outside(p))
            } else {
                p.distance(r.nearest_inside(p))
            };
            assert!((r.distance(p) - expected).abs() < 0.01, "seed {seed}: {r:?} {p}");
        }
    }

    #[test]
    fn rect_nearest_inside_with_a_margin_wider_than_the_rect() {
        let r = Rect::from_corners(Vec2::ZERO, v(100.0, 1000.0));
        assert_eq!(r.nearest_inside(v(-5.0, 500.0)), v(0.0, 500.0));
        assert_eq!(r.nearest_inside(v(7.0, 8.0)), v(7.0, 8.0));
        // TyrSharp throws here: it clamps to a range whose ends are swapped.
        assert_eq!(r.expanded(-110.0).nearest_inside(v(-5.0, 20.0)), v(50.0, 110.0));
    }

    #[test]
    fn rect_nearest_outside() {
        let r = Rect::from_corners(Vec2::ZERO, v(1000.0, 1000.0));
        assert_eq!(r.nearest_outside(v(100.0, 500.0)), v(0.0, 500.0));
        assert_eq!(r.nearest_outside(v(900.0, 500.0)), v(1000.0, 500.0));
        assert_eq!(r.nearest_outside(v(500.0, 100.0)), v(500.0, 0.0));
        assert_eq!(r.nearest_outside(v(500.0, 900.0)), v(500.0, 1000.0));
        // TyrSharp moves this point, already far outside, to (-800, 0).
        assert_eq!(r.nearest_outside(v(-800.0, 500.0)), v(-800.0, 500.0));
        // In the margin beyond a corner the way out is 20 up, not 105 to the left: TyrSharp
        // measures to the unexpanded sides and answers (-100, 1080).
        assert_eq!(r.expanded(100.0).nearest_outside(v(5.0, 1080.0)), v(5.0, 1100.0));
        let flat = Rect::from_corners(v(0.0, 5.0), v(10.0, 5.0));
        assert_eq!(flat.nearest_outside(v(5.0, 5.0)), v(5.0, 5.0));
    }

    #[test]
    fn nearest_outside_is_outside_and_nearest() {
        let seed = 5;
        let mut rng = Rng::new(seed);
        for _ in 0..500 {
            let r = Rect::from_corners(point(&mut rng, 1000.0), point(&mut rng, 1000.0))
                .expanded(rng.range(0.0, 200.0));
            let c = Circle::new(point(&mut rng, 1000.0), rng.range(0.0, 800.0));
            let p = point(&mut rng, 1500.0);
            let (by_rect, by_circle) = (r.nearest_outside(p), c.nearest_outside(p));
            assert!(r.distance(by_rect) > -0.01, "seed {seed}: {r:?} {p}");
            assert!(c.distance(by_circle) > -0.01, "seed {seed}: {c:?} {p}");
            for _ in 0..50 {
                let other = point(&mut rng, 2000.0);
                if !r.contains(other) {
                    assert!(
                        other.distance(p) >= by_rect.distance(p) - 0.01,
                        "seed {seed}: {r:?} {p} {other}"
                    );
                }
                if !c.contains(other) {
                    assert!(
                        other.distance(p) >= by_circle.distance(p) - 0.01,
                        "seed {seed}: {c:?} {p} {other}"
                    );
                }
            }
        }
    }

    #[test]
    fn segments_against_circle_and_rect() {
        let r = Rect::from_corners(Vec2::ZERO, v(100.0, 100.0));
        let c = Circle::new(v(50.0, 50.0), 50.0);
        let hits =
            |a: Vec2, b: Vec2| (r.hits_segment(Segment::new(a, b)), c.hits_segment(Segment::new(a, b)));
        assert_eq!(hits(v(-50.0, 50.0), v(150.0, 50.0)), (true, true), "straight through");
        assert_eq!(hits(v(40.0, 50.0), v(60.0, 50.0)), (true, true), "all inside");
        assert_eq!(hits(v(-50.0, 50.0), v(-1.0, 50.0)), (false, false), "stops short");
        assert_eq!(hits(v(-10.0, 5.0), v(5.0, -10.0)), (false, false), "passes the corner");
        assert_eq!(hits(v(-1.0, 5.0), v(5.0, -1.0)), (true, false), "cuts the corner only");
        assert_eq!(hits(v(-50.0, 100.0), v(150.0, 100.0)), (true, true), "along the edge");
        assert_eq!(hits(v(50.0, 50.0), v(50.0, 50.0)), (true, true), "a point inside");
        assert_eq!(hits(v(200.0, 50.0), v(200.0, 50.0)), (false, false), "a point outside");
        assert_eq!(hits(v(100.0, 50.0), v(200.0, 50.0)), (true, true), "leaves from the edge");

        let seed = 6;
        let mut rng = Rng::new(seed);
        for _ in 0..3000 {
            let r = Rect::from_corners(point(&mut rng, 500.0), point(&mut rng, 500.0));
            let c = Circle::new(point(&mut rng, 500.0), rng.range(0.0, 300.0));
            let s = Segment::new(point(&mut rng, 1000.0), point(&mut rng, 1000.0));
            // Sampling can miss a graze, so shrink or grow the shape by the sampling step.
            let samples = || (0..=400).map(|i| s.start.lerp(s.end, i as f32 / 400.0));
            let slack = s.length() / 400.0;
            if samples().any(|p| r.contains(p)) {
                assert!(r.expanded(0.01).hits_segment(s), "seed {seed}: {r:?} {s:?}");
            }
            if r.hits_segment(s) {
                assert!(samples().any(|p| r.expanded(slack).contains(p)), "seed {seed}: {r:?} {s:?}");
            }
            if samples().any(|p| c.contains(p)) {
                assert!(c.expanded(0.01).hits_segment(s), "seed {seed}: {c:?} {s:?}");
            }
            if c.hits_segment(s) {
                assert!(samples().any(|p| c.expanded(slack).contains(p)), "seed {seed}: {c:?} {s:?}");
            }
        }
    }

    #[test]
    fn robot_shape() {
        let robot = RobotShape { center: v(1000.0, 0.0), angle: Angle::ZERO, radius: 90.0, front: 75.0 };
        assert!(robot.contains(v(1070.0, 0.0)) && !robot.contains(v(1080.0, 0.0)));
        assert!(robot.contains(v(915.0, 0.0)) && !robot.contains(v(905.0, 0.0)));
        let half = (90.0_f32 * 90.0 - 75.0 * 75.0).sqrt();
        assert_near(robot.front_line().start, v(1075.0, half), 1e-3);
        assert_near(robot.front_line().end, v(1075.0, -half), 1e-3);
        // TyrSharp's WithMargin scales the shape, which moves the front by 17.5 mm only.
        let grown = robot.expanded(21.0);
        assert!(grown.contains(v(1095.9, 0.0)) && !grown.contains(v(1096.1, 0.0)));
        // A front beyond the radius is no front at all.
        let round = RobotShape { front: 200.0, ..robot };
        assert!(round.contains(v(1089.0, 0.0)));
        assert_eq!(round.front_line().length(), 0.0);

        let seed = 7;
        let mut rng = Rng::new(seed);
        for _ in 0..500 {
            let angle = Angle::from_rad(rng.range(-PI, PI));
            let turned = RobotShape { center: point(&mut rng, 6000.0), angle, ..robot };
            let front = turned.front_line();
            for end in [front.start, front.end] {
                assert!((end.distance(turned.center) - 90.0).abs() < 0.01, "seed {seed}: {turned:?}");
            }
            let middle = front.start.midpoint(front.end) - turned.center;
            assert_near(middle, angle.to_vec() * 75.0, 0.01);
            assert!(angle.to_vec().rotation_to(front.start - turned.center).rad() > 0.0);
        }
    }

    #[test]
    fn a_circle_with_a_negative_radius_is_empty() {
        let c = Circle::new(Vec2::ZERO, -50.0);
        assert!(!c.contains(v(30.0, 0.0)) && !c.contains(Vec2::ZERO));
        assert_eq!(c.nearest_outside(v(10.0, 0.0)), v(10.0, 0.0));
        assert!(!c.hits_segment(Segment::new(v(-90.0, 0.0), v(90.0, 0.0))));
        let robot = RobotShape { center: Vec2::ZERO, angle: Angle::ZERO, radius: -90.0, front: 75.0 };
        assert!(!robot.contains(Vec2::ZERO));
    }

    #[test]
    fn nan_is_in_nothing_and_stays_nan() {
        const NAN: f32 = f32::NAN;
        let rect = Rect::from_corners(Vec2::ZERO, v(100.0, 100.0));
        let circle = Circle::new(v(50.0, 50.0), 50.0);
        let inside = v(40.0, 50.0);
        for bad in [v(NAN, 50.0), v(50.0, NAN), Vec2::NAN] {
            for s in [Segment::new(bad, inside), Segment::new(inside, bad), Segment::new(bad, bad)] {
                assert!(!rect.hits_segment(s) && !circle.hits_segment(s), "{s:?}");
            }
            assert!(!rect.contains(bad) && !circle.contains(bad), "{bad}");
            assert!(rect.distance(bad).is_nan() && circle.distance(bad).is_nan(), "{bad}");
            assert!(rect.nearest_inside(bad).is_nan() && rect.nearest_outside(bad).is_nan(), "{bad}");
            assert!(circle.nearest_outside(bad).is_nan(), "{bad}");

            let through = Segment::new(v(-9.0, 50.0), v(109.0, 50.0));
            assert!(!Circle::new(bad, 50.0).hits_segment(through), "{bad}");
            let rects = [Rect::from_corners(bad, inside), Rect::from_corners(inside, bad)];
            for r in rects.into_iter().chain(rects.map(|r| r.expanded(10.0))) {
                assert!(!r.contains(inside) && !r.hits_segment(through), "{r:?}");
                assert!(r.distance(inside).is_nan() && r.nearest_inside(inside).is_nan(), "{r:?}");
            }
        }
        for c in [Circle::new(inside, NAN), circle.expanded(NAN), Circle::new(inside, NAN).expanded(1.0)] {
            assert!(!c.contains(c.center) && !c.hits_segment(Segment::new(inside, v(60.0, 50.0))), "{c:?}");
        }
        assert!(!rect.expanded(NAN).contains(rect.center()));

        let robot = RobotShape { center: inside, angle: Angle::ZERO, radius: 90.0, front: 75.0 };
        let broken = [
            RobotShape { center: v(NAN, 0.0), ..robot },
            RobotShape { radius: NAN, ..robot },
            RobotShape { front: NAN, ..robot },
            robot.expanded(NAN),
        ];
        for r in broken.into_iter().chain(broken.map(|r| r.expanded(1.0))) {
            let front = r.front_line();
            assert!(!r.contains(inside) && front.start.is_nan() && front.end.is_nan(), "{r:?}");
        }
    }
}
