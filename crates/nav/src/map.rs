//! The obstacle map of one robot for one tick: where its centre may not be.
//!
//! Every obstacle is grown by the map's margin, the radius of the robot the map is for, so
//! all questions are about a point (the robot's centre) or a line it travels along.
//! Outside the area a robot can reach, everything counts as blocked.
//!
//! The planner asks for hundreds of paths per robot and tick, and most of them pass few
//! obstacles. So every obstacle has a box around it, and only those whose box meets the box
//! of the question are tested exactly. The boxes never change an answer.

use base::Duration;
use base::Vec2;
use base::geom::{Circle, Rect, Segment, intersect};
use config::Config;

use crate::traj::Path;

/// The most obstacles a map holds. A full team, the opponents, the ball, the goals and the
/// areas closed by the rules come to about 50.
pub const MAX_OBSTACLES: usize = 64;

/// A point this far outside the reachable area is still fine, so that a position clamped to
/// the area's edge does not count as blocked through rounding.
const AREA_SLACK: f32 = 10.0;

/// The boxes around the obstacles are this much too large, mm, so that rounding, in them or
/// in the box of a path, never hides an obstacle that the exact test would hit.
const BOX_SLACK: f32 = 1.0;

/// A set of obstacles: bit `i` stands for the one at index `i`.
type Set = u64;
const _: () = assert!(MAX_OBSTACLES <= Set::BITS as usize);

/// Whether an obstacle is a thing or a rule.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    /// Something to crash into: a robot, the ball, a goal wall.
    Physical,
    /// An area the rules close, which a robot that is already inside may cross to get out.
    Virtual,
}

/// Which obstacles a question is about.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mask {
    All,
    /// Only [`Kind::Physical`].
    Physical,
}

/// The outline of an obstacle, at its true size.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Shape {
    Circle(Circle),
    /// Grows with square corners.
    Rect(Rect),
    /// Everything within `radius` of the segment.
    Capsule {
        from: Vec2,
        to: Vec2,
        radius: f32,
    },
}

impl Shape {
    /// Whether `p` is in the shape grown by `margin`.
    #[inline]
    fn contains(&self, p: Vec2, margin: f32) -> bool {
        match *self {
            Shape::Circle(circle) => within(circle.center.distance_squared(p), circle.radius + margin),
            Shape::Rect(rect) => grown(rect, margin).contains(p),
            Shape::Capsule { from, to, radius } => {
                within(Segment::new(from, to).closest_point(p).distance_squared(p), radius + margin)
            }
        }
    }

    /// Whether any part of `segment` is in the shape grown by `margin`.
    #[inline]
    fn hits(&self, segment: Segment, margin: f32) -> bool {
        match *self {
            Shape::Circle(circle) => within(
                segment.closest_point(circle.center).distance_squared(circle.center),
                circle.radius + margin,
            ),
            Shape::Rect(rect) => grown(rect, margin).hits_segment(segment),
            Shape::Capsule { from, to, radius } => {
                let spine = Segment::new(from, to);
                // Two segments are closest at an end of one of them, unless they cross.
                let gap = |on: Segment, p: Vec2| on.closest_point(p).distance_squared(p);
                let nearest = gap(spine, segment.start)
                    .min(gap(spine, segment.end))
                    .min(gap(segment, from))
                    .min(gap(segment, to));
                within(nearest, radius + margin) || intersect::segment_segment(spine, segment).is_some()
            }
        }
    }
}

/// The box around `shape` grown by `margin`, with some slack.
fn box_around(shape: &Shape, margin: f32) -> Rect {
    let around = |a: Vec2, b: Vec2, reach: f32| grown(Rect::from_corners(a, b), reach.max(0.0) + BOX_SLACK);
    match *shape {
        Shape::Circle(Circle { center, radius }) => around(center, center, radius + margin),
        Shape::Rect(rect) => {
            // A negative margin can turn it inside out, which `hits` does not mind.
            let rect = grown(rect, margin);
            around(rect.min, rect.max, 0.0)
        }
        Shape::Capsule { from, to, radius } => around(from, to, radius + margin),
    }
}

/// How many boxes are compared at a time.
const LANES: usize = 8;
// A chunk of boxes is always whole, and a set of obstacles is the bits of a `u64`.
const _: () = assert!(MAX_OBSTACLES.is_multiple_of(LANES) && MAX_OBSTACLES <= 64);

/// [`LANES`] boxes, one array per side, so that the compiler compares them all at once.
#[derive(Clone, Copy, Debug)]
struct Boxes {
    min_x: [f32; LANES],
    min_y: [f32; LANES],
    max_x: [f32; LANES],
    max_y: [f32; LANES],
}

impl Boxes {
    /// Boxes that meet nothing.
    const NONE: Self = Self {
        min_x: [f32::INFINITY; LANES],
        min_y: [f32::INFINITY; LANES],
        max_x: [f32::NEG_INFINITY; LANES],
        max_y: [f32::NEG_INFINITY; LANES],
    };

    fn set(&mut self, lane: usize, around: Rect) {
        self.min_x[lane] = around.min.x;
        self.min_y[lane] = around.min.y;
        self.max_x[lane] = around.max.x;
        self.max_y[lane] = around.max.y;
    }

    /// Whether the box in `lane` has a point in common with `region`.
    #[inline]
    fn meets(&self, lane: usize, region: Rect) -> bool {
        // Not `&&`, which would keep `meet` from becoming vector code.
        (self.min_x[lane] <= region.max.x)
            & (self.max_x[lane] >= region.min.x)
            & (self.min_y[lane] <= region.max.y)
            & (self.max_y[lane] >= region.min.y)
    }

    /// Bit `i` says whether box `i` has a point in common with `region`.
    #[inline]
    fn meet(&self, region: Rect) -> Set {
        let mut bits = 0_u32;
        for lane in 0..LANES {
            bits |= u32::from(self.meets(lane, region)) << lane;
        }
        Set::from(bits)
    }
}

/// Whether `test` holds for the index of one of the obstacles in `set`.
#[inline]
fn any(mut set: Set, test: impl Fn(usize) -> bool) -> bool {
    while set != 0 {
        if test(set.trailing_zeros() as usize) {
            return true;
        }
        set &= set - 1;
    }
    false
}

/// A squared distance against a radius that may have come out negative or NaN.
#[inline]
fn within(distance_squared: f32, radius: f32) -> bool {
    radius >= 0.0 && distance_squared <= radius * radius
}

#[inline]
fn grown(rect: Rect, margin: f32) -> Rect {
    Rect { min: rect.min - Vec2::splat(margin), max: rect.max + Vec2::splat(margin) }
}

/// One thing or closed area in a [`Map`].
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Obstacle {
    pub shape: Shape,
    pub kind: Kind,
}

/// How finely a path is checked.
#[derive(Config, Clone, Copy, PartialEq, Debug)]
pub struct TraceCfg {
    /// A path is checked in straight pieces no longer than this
    #[config(default = 125.0, unit = "mm", range = 10.0..=1000.0, step = 5.0)]
    pub max_segment: f32,
    /// Shortest time step along a path, which limits the work on a fast one
    #[config(default = Duration::from_millis(10), range = Duration::from_millis(1)..=Duration::from_secs(1))]
    pub min_step: Duration,
    /// Longest time step along a path, which keeps a slow one from being skipped over
    #[config(default = Duration::from_millis(100), range = Duration::from_millis(1)..=Duration::from_secs(1))]
    pub max_step: Duration,
}

/// What one robot must not drive into: the obstacles, each grown by the robot's margin, and
/// everything outside the area a robot can be in.
#[derive(Clone, Copy, Debug)]
pub struct Map {
    area: Rect,
    margin: f32,
    max_segment: f32,
    min_step: f32,
    max_step: f32,
    obstacles: [Obstacle; MAX_OBSTACLES],
    /// Around each obstacle, grown by the margin.
    boxes: [Boxes; MAX_OBSTACLES / LANES],
    /// The obstacles that are [`Kind::Physical`].
    physical: Set,
    len: usize,
    dropped: u32,
}

impl Map {
    /// An empty map. `area` is where the centre of the robot can be, and `margin` what every
    /// obstacle grows by: the radius of the robot the map is for.
    pub fn new(area: Rect, margin: f32, trace: &TraceCfg) -> Self {
        let none = Obstacle { shape: Shape::Circle(Circle::new(Vec2::ZERO, 0.0)), kind: Kind::Virtual };
        Self {
            area,
            margin,
            max_segment: trace.max_segment,
            min_step: trace.min_step.as_secs_f32(),
            max_step: trace.max_step.as_secs_f32(),
            obstacles: [none; MAX_OBSTACLES],
            boxes: [Boxes::NONE; MAX_OBSTACLES / LANES],
            physical: 0,
            len: 0,
            dropped: 0,
        }
    }

    /// Adds an obstacle, given at its true size. One too many is dropped and counted.
    pub fn add(&mut self, shape: Shape, kind: Kind) {
        if self.len == MAX_OBSTACLES {
            self.dropped += 1;
            return;
        }
        self.obstacles[self.len] = Obstacle { shape, kind };
        self.boxes[self.len / LANES].set(self.len % LANES, box_around(&shape, self.margin));
        self.physical |= Set::from(kind == Kind::Physical) << self.len;
        self.len += 1;
    }

    /// The obstacles at their true size, in the order they were added.
    pub fn obstacles(&self) -> &[Obstacle] {
        &self.obstacles[..self.len]
    }

    /// How many obstacles did not fit.
    pub fn dropped(&self) -> u32 {
        self.dropped
    }

    pub fn margin(&self) -> f32 {
        self.margin
    }

    /// Where the centre of the robot can be.
    pub fn area(&self) -> Rect {
        self.area
    }

    #[inline]
    fn outside(&self, p: Vec2) -> bool {
        !grown(self.area, AREA_SLACK).contains(p)
    }

    /// The obstacles of the kind that `mask` asks for whose box meets `region`.
    #[inline]
    fn near(&self, region: Rect, mask: Mask) -> Set {
        let mut near = 0;
        for (chunk, boxes) in self.boxes[..self.len.div_ceil(LANES)].iter().enumerate() {
            near |= boxes.meet(region) << (chunk * LANES);
        }
        match mask {
            Mask::All => near,
            Mask::Physical => near & self.physical,
        }
    }

    /// Whether `p` is in one of the obstacles in `set`.
    #[inline]
    fn any_contains(&self, set: Set, p: Vec2, extra: f32) -> bool {
        any(set, |index| self.obstacles[index].shape.contains(p, self.margin + extra))
    }

    /// Whether any part of `segment` is in one of the obstacles in `set`, which was found
    /// for a larger region. Such a set is small, and going through it box by box beats asking
    /// [`Self::near`] again.
    #[inline]
    fn any_hits(&self, set: Set, segment: Segment) -> bool {
        let around = Rect::from_corners(segment.start, segment.end);
        any(set, |index| {
            self.boxes[index / LANES].meets(index % LANES, around)
                && self.obstacles[index].shape.hits(segment, self.margin)
        })
    }

    /// Whether a robot centred on `p` would be in an obstacle, or closer than `extra` to
    /// one, or outside the area.
    pub fn blocked(&self, p: Vec2, extra: f32, mask: Mask) -> bool {
        let around = grown(Rect { min: p, max: p }, extra);
        self.outside(p) || self.any_contains(self.near(around, mask), p, extra)
    }

    /// Whether a robot driving straight from `from` to `to` would touch an obstacle or leave
    /// the area.
    pub fn hits_segment(&self, from: Vec2, to: Vec2, mask: Mask) -> bool {
        if self.outside(from) || self.outside(to) {
            return true;
        }
        let segment = Segment::new(from, to);
        any(self.near(Rect::from_corners(from, to), mask), |index| {
            self.obstacles[index].shape.hits(segment, self.margin)
        })
    }

    /// The time step from `t` that keeps the next straight piece of `path` short enough.
    #[inline]
    fn step(&self, path: &impl Path, t: f32) -> f32 {
        let speed = path.vel(t).length();
        if speed <= 1e-3 {
            return self.max_step;
        }
        // Not `clamp`, which panics on a config with `min_step` above `max_step`.
        (self.max_segment / speed).max(self.min_step).min(self.max_step)
    }

    /// When `path` first touches an obstacle within its first `lookahead` seconds, if it
    /// does. A path that starts in one collides at 0.
    ///
    /// The path is followed in straight pieces, and the time is that of the end of the piece
    /// that hit.
    pub fn first_collision(&self, path: &impl Path, lookahead: f32, mask: Mask) -> Option<f32> {
        let end = path.duration().min(lookahead);
        let bounds = path.bounds(end);
        let near = self.near(bounds, mask);
        let inner = grown(self.area, AREA_SLACK - BOX_SLACK);
        let stays_inside = inner.contains(bounds.min) && inner.contains(bounds.max);
        if near == 0 && stays_inside {
            return None;
        }

        let mut t = 0.0;
        let mut from = path.pos(t);
        if self.outside(from) || self.any_contains(near, from, 0.0) {
            return Some(t);
        }
        while t < end {
            let next = end.min(t + self.step(path, t));
            if next <= t {
                break;
            }
            let to = path.pos(next);
            // `from` was checked as the end of the piece before.
            if (!stays_inside && self.outside(to)) || self.any_hits(near, Segment::new(from, to)) {
                return Some(next);
            }
            (t, from) = (next, to);
        }
        None
    }

    /// When `path` is first clear of every obstacle within its first `lookahead` seconds, if
    /// it gets clear. A path that starts clear is so at 0.
    pub fn reach_free(&self, path: &impl Path, lookahead: f32, mask: Mask) -> Option<f32> {
        let end = path.duration().min(lookahead);
        let mut t = 0.0;
        if !self.blocked(path.pos(t), 0.0, mask) {
            return Some(t);
        }
        while t < end {
            let next = end.min(t + self.step(path, t));
            if next <= t {
                break;
            }
            if !self.blocked(path.pos(next), 0.0, mask) {
                return Some(next);
            }
            t = next;
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use base::rng::Rng;
    use testkit::for_seeds;

    use super::*;
    use crate::traj::{Chained, Profile, bang_bang};

    const NORMAL: Profile = Profile { speed: 3300.0, accel: 4000.0 };

    fn field() -> Rect {
        Rect { min: Vec2::new(-6610.0, -5110.0), max: Vec2::new(6610.0, 5110.0) }
    }

    fn map(margin: f32) -> Map {
        Map::new(field(), margin, &TraceCfg::default())
    }

    #[test]
    fn every_shape_grows_by_the_margin() {
        let mut map = map(90.0);
        map.add(Shape::Circle(Circle::new(Vec2::new(1000.0, 0.0), 90.0)), Kind::Physical);
        map.add(
            Shape::Rect(Rect { min: Vec2::new(-2000.0, -500.0), max: Vec2::new(-1000.0, 500.0) }),
            Kind::Virtual,
        );
        map.add(
            Shape::Capsule { from: Vec2::new(0.0, 2000.0), to: Vec2::new(1000.0, 3000.0), radius: 500.0 },
            Kind::Virtual,
        );
        let blocked = |x: f32, y: f32| map.blocked(Vec2::new(x, y), 0.0, Mask::All);
        // Circle: 90 + 90.
        assert!(blocked(1179.0, 0.0) && !blocked(1181.0, 0.0));
        // Rectangle: 90 beyond each side, and square at the corner.
        assert!(blocked(-910.5, 0.0) && !blocked(-909.5, 0.0));
        assert!(blocked(-911.0, 589.0) && !blocked(-909.0, 591.0));
        // Capsule: 590 from the spine, round at the ends.
        assert!(blocked(-589.0, 2000.0) && !blocked(-591.0, 2000.0));
        let beyond = Vec2::new(1000.0, 3000.0) + Vec2::splat(0.5_f32.sqrt()) * 589.0;
        assert!(blocked(beyond.x, beyond.y) && !blocked(beyond.x + 2.0, beyond.y + 2.0));

        // `extra` asks for more room still.
        assert!(map.blocked(Vec2::new(1250.0, 0.0), 100.0, Mask::All));
        assert!(!map.blocked(Vec2::new(1290.0, 0.0), 100.0, Mask::All));
    }

    #[test]
    fn a_mask_leaves_rules_out() {
        let mut map = map(90.0);
        map.add(Shape::Circle(Circle::new(Vec2::ZERO, 500.0)), Kind::Virtual);
        map.add(Shape::Circle(Circle::new(Vec2::new(2000.0, 0.0), 90.0)), Kind::Physical);
        assert!(map.blocked(Vec2::new(100.0, 0.0), 0.0, Mask::All));
        assert!(!map.blocked(Vec2::new(100.0, 0.0), 0.0, Mask::Physical));
        assert!(map.blocked(Vec2::new(2100.0, 0.0), 0.0, Mask::Physical));
        assert!(map.hits_segment(Vec2::new(-1000.0, 0.0), Vec2::new(1000.0, 0.0), Mask::All));
        assert!(!map.hits_segment(Vec2::new(-1000.0, 0.0), Vec2::new(1000.0, 0.0), Mask::Physical));
    }

    #[test]
    fn outside_the_area_is_blocked() {
        let map = map(90.0);
        assert!(!map.blocked(Vec2::new(6615.0, 0.0), 0.0, Mask::Physical));
        assert!(map.blocked(Vec2::new(6625.0, 0.0), 0.0, Mask::Physical));
        assert!(map.blocked(Vec2::new(0.0, -5125.0), 0.0, Mask::All));
        assert!(map.hits_segment(Vec2::ZERO, Vec2::new(0.0, 6000.0), Mask::All));
        assert!(!map.hits_segment(Vec2::ZERO, Vec2::new(0.0, 5000.0), Mask::All));
    }

    #[test]
    fn segments_hit_what_lies_between_their_ends() {
        let mut map = map(90.0);
        map.add(Shape::Circle(Circle::new(Vec2::ZERO, 90.0)), Kind::Physical);
        map.add(
            Shape::Rect(Rect { min: Vec2::new(2000.0, -100.0), max: Vec2::new(2100.0, 100.0) }),
            Kind::Physical,
        );
        map.add(
            Shape::Capsule {
                from: Vec2::new(-3000.0, -1000.0),
                to: Vec2::new(-3000.0, 1000.0),
                radius: 100.0,
            },
            Kind::Physical,
        );
        let hits = |a: (f32, f32), b: (f32, f32)| map.hits_segment(a.into(), b.into(), Mask::All);
        assert!(hits((-500.0, 170.0), (500.0, 170.0)) && !hits((-500.0, 190.0), (500.0, 190.0)));
        assert!(hits((1500.0, -500.0), (2500.0, 500.0)) && !hits((1500.0, 300.0), (2500.0, 300.0)));
        // Straight through the capsule, both ends far outside it.
        assert!(hits((-4000.0, 0.0), (-2000.0, 0.0)));
        // Past its end, by less and by more than the 190 mm it reaches.
        assert!(hits((-4000.0, 1180.0), (-2000.0, 1180.0)) && !hits((-4000.0, 1200.0), (-2000.0, 1200.0)));
        // Along it.
        assert!(hits((-3180.0, -2000.0), (-3180.0, 2000.0)) && !hits((-3200.0, -2000.0), (-3200.0, 2000.0)));
    }

    #[test]
    fn a_path_collides_where_it_enters() {
        let mut map = map(90.0);
        map.add(Shape::Circle(Circle::new(Vec2::new(2000.0, 0.0), 90.0)), Kind::Physical);
        let path = bang_bang(Vec2::ZERO, Vec2::ZERO, Vec2::new(4000.0, 0.0), NORMAL);
        let hit = map.first_collision(&path, 3.0, Mask::All).expect("the path goes through the robot");
        // It enters at 2000 - 180, and the piece that enters is at most 125 mm long.
        let entered = path.pos(hit).x;
        assert!((1820.0..1820.0 + 126.0).contains(&entered), "{entered}");
        // Too far ahead to matter yet.
        assert_eq!(map.first_collision(&path, 0.5, Mask::All), None);
        // Passing beside it.
        let beside = bang_bang(Vec2::new(0.0, 200.0), Vec2::ZERO, Vec2::new(4000.0, 200.0), NORMAL);
        assert_eq!(map.first_collision(&beside, 3.0, Mask::All), None);
        // Starting in it.
        let within = bang_bang(Vec2::new(1900.0, 0.0), Vec2::ZERO, Vec2::new(4000.0, 0.0), NORMAL);
        assert_eq!(map.first_collision(&within, 3.0, Mask::All), Some(0.0));
    }

    #[test]
    fn a_path_gets_free_where_it_leaves() {
        let mut map = map(90.0);
        map.add(Shape::Circle(Circle::new(Vec2::ZERO, 500.0)), Kind::Virtual);
        let out = bang_bang(Vec2::new(100.0, 0.0), Vec2::ZERO, Vec2::new(2000.0, 0.0), NORMAL);
        let free = map.reach_free(&out, 3.0, Mask::All).expect("the path leaves the circle");
        let left = out.pos(free).x;
        assert!((590.0..590.0 + 126.0).contains(&left), "{left}");
        assert_eq!(map.reach_free(&out, 3.0, Mask::Physical), Some(0.0));
        // Never, when it stays inside or is not given the time.
        let stay = bang_bang(Vec2::new(100.0, 0.0), Vec2::ZERO, Vec2::new(-100.0, 0.0), NORMAL);
        assert_eq!(map.reach_free(&stay, 3.0, Mask::All), None);
        assert_eq!(map.reach_free(&out, 0.1, Mask::All), None);
    }

    #[test]
    fn too_many_obstacles_are_counted() {
        let mut map = map(0.0);
        for index in 0..MAX_OBSTACLES + 3 {
            map.add(Shape::Circle(Circle::new(Vec2::new(index as f32, 0.0), 1.0)), Kind::Physical);
        }
        assert_eq!((map.obstacles().len(), map.dropped()), (MAX_OBSTACLES, 3));
    }

    /// The map without anything that makes it fast: every obstacle is tested every time.
    struct Plain<'a> {
        map: &'a Map,
        /// Also asks at the end of every piece whether the path is blocked there.
        check_ends: bool,
    }

    impl Plain<'_> {
        fn any(&self, mask: Mask, test: impl Fn(&Shape) -> bool) -> bool {
            self.map.obstacles().iter().any(|obstacle| {
                (mask == Mask::All || obstacle.kind == Kind::Physical) && test(&obstacle.shape)
            })
        }

        fn blocked(&self, p: Vec2, extra: f32, mask: Mask) -> bool {
            self.map.outside(p) || self.any(mask, |shape| shape.contains(p, self.map.margin + extra))
        }

        fn hits_segment(&self, from: Vec2, to: Vec2, mask: Mask) -> bool {
            let segment = Segment::new(from, to);
            self.map.outside(from)
                || self.map.outside(to)
                || self.any(mask, |shape| shape.hits(segment, self.map.margin))
        }

        fn first_collision(&self, path: &impl Path, lookahead: f32, mask: Mask) -> Option<f32> {
            let end = path.duration().min(lookahead);
            let mut t = 0.0;
            let mut from = path.pos(t);
            if self.blocked(from, 0.0, mask) {
                return Some(t);
            }
            while t < end {
                let next = end.min(t + self.map.step(path, t));
                if next <= t {
                    break;
                }
                let to = path.pos(next);
                if self.hits_segment(from, to, mask) || (self.check_ends && self.blocked(to, 0.0, mask)) {
                    return Some(next);
                }
                (t, from) = (next, to);
            }
            None
        }

        fn reach_free(&self, path: &impl Path, lookahead: f32, mask: Mask) -> Option<f32> {
            let end = path.duration().min(lookahead);
            let mut t = 0.0;
            if !self.blocked(path.pos(t), 0.0, mask) {
                return Some(t);
            }
            while t < end {
                let next = end.min(t + self.map.step(path, t));
                if next <= t {
                    break;
                }
                if !self.blocked(path.pos(next), 0.0, mask) {
                    return Some(next);
                }
                t = next;
            }
            None
        }
    }

    /// Somewhere on the field, or a little outside the area.
    fn random_point(rng: &mut Rng) -> Vec2 {
        rng.in_rect(Vec2::new(-6900.0, -5400.0), Vec2::new(6900.0, 5400.0))
    }

    fn random_path(rng: &mut Rng) -> Chained {
        let profile = Profile { speed: rng.range(300.0, 4500.0), accel: rng.range(1000.0, 6000.0) };
        let v0 = if rng.below(3) == 0 { Vec2::ZERO } else { rng.in_circle(Vec2::ZERO, 3500.0) };
        let start = random_point(rng);
        // Short moves too, which stay clear of nearly everything.
        let reach = [300.0, 2000.0, 8000.0][rng.below(3) as usize];
        let first = bang_bang(start, v0, rng.in_circle(start, reach), profile);
        let cut = rng.range(0.0, 1.1) * first.duration();
        let second = bang_bang(first.pos(cut), first.vel(cut), random_point(rng), profile);
        Chained { first, second, cut }
    }

    /// An obstacle of a size found in a game. Half of them are about `path`: some around a
    /// point of it, some with their edge as good as on it, where rounding decides.
    fn random_shape(rng: &mut Rng, path: &Chained, margin: f32) -> Shape {
        let on_path = path.pos(rng.f32() * path.duration());
        let mut radius = rng.range(20.0, 240.0);
        let center = match rng.below(4) {
            0 => rng.in_circle(on_path, 400.0),
            1 => {
                let center = rng.in_circle(on_path, 1000.0);
                radius = center.distance(on_path) - margin;
                center
            }
            _ => random_point(rng),
        };
        match rng.below(10) {
            0..=5 => Shape::Circle(Circle::new(center, radius)),
            6 => {
                let size = Vec2::new(rng.range(1000.0, 6000.0), rng.range(1000.0, 10000.0));
                Shape::Rect(Rect::from_center(center, size))
            }
            7 | 8 => {
                // A thin wall, whose long side touches the path if the circle would.
                let half = Vec2::new(radius, rng.range(5.0, 20.0));
                let half = if rng.below(2) == 0 { half } else { half.perp().abs() };
                let center = if rng.below(2) == 0 { center } else { on_path + half + Vec2::splat(margin) };
                Shape::Rect(Rect { min: center - half, max: center + half })
            }
            _ => Shape::Capsule { from: center, to: random_point(rng), radius },
        }
    }

    fn random_map(rng: &mut Rng, path: &Chained) -> Map {
        let margin = if rng.below(4) == 0 { 0.0 } else { rng.range(50.0, 150.0) };
        let trace =
            TraceCfg { max_segment: [125.0, 40.0, 600.0][rng.below(3) as usize], ..TraceCfg::default() };
        // Now and then the area ends just where the path turns.
        let area = if rng.below(8) == 0 {
            grown(path.bounds(path.duration()), rng.range(-2.0, 2.0) - AREA_SLACK)
        } else {
            field()
        };
        let mut map = Map::new(area, margin, &trace);
        let most = [1, 8, MAX_OBSTACLES as u32 + 1][rng.below(3) as usize];
        for _ in 0..rng.below(most) {
            let kind = if rng.below(3) == 0 { Kind::Virtual } else { Kind::Physical };
            map.add(random_shape(rng, path, margin), kind);
        }
        map
    }

    /// What came out of the queries, to see that the random cases are not all alike.
    #[derive(Default, Debug)]
    struct Seen {
        at_start: u32,
        later: u32,
        never: u32,
    }

    impl Seen {
        fn count(&mut self, answer: Option<f32>) {
            match answer {
                Some(0.0) => self.at_start += 1,
                Some(_) => self.later += 1,
                None => self.never += 1,
            }
        }

        #[track_caller]
        fn check(&self) {
            let total = self.at_start + self.later + self.never;
            // Not when a single seed is run.
            if total > 1000 {
                assert!(self.at_start.min(self.later).min(self.never) > total / 50, "{self:?}");
            }
        }
    }

    fn random_lookahead(rng: &mut Rng) -> f32 {
        if rng.below(2) == 0 { 3.0 } else { rng.range(0.0, 4.0) }
    }

    /// Asserts that `map` answers for `path` as the plain one does, and returns the answers
    /// of `first_collision` and `reach_free`.
    fn check_path(map: &Map, path: &impl Path, lookahead: f32, mask: Mask) -> (Option<f32>, Option<f32>) {
        let plain = Plain { map, check_ends: false };
        let hit = plain.first_collision(path, lookahead, mask);
        assert_eq!(map.first_collision(path, lookahead, mask), hit, "{mask:?}");
        let free = plain.reach_free(path, lookahead, mask);
        assert_eq!(map.reach_free(path, lookahead, mask), free, "{mask:?}");
        // TyrSharp also asks whether the end of each piece is blocked. A piece that ends in
        // an obstacle hits it, so that never finds anything more.
        let as_tyr_sharp = Plain { map, check_ends: true };
        assert_eq!(as_tyr_sharp.first_collision(path, lookahead, mask), hit, "{mask:?}");
        (hit, free)
    }

    #[test]
    fn paths_get_the_plain_answer() {
        let (mut collisions, mut exits) = (Seen::default(), Seen::default());
        for_seeds(20_000, |seed| {
            let mut rng = Rng::new(seed);
            let path = random_path(&mut rng);
            let map = random_map(&mut rng, &path);
            let lookahead = random_lookahead(&mut rng);

            for mask in [Mask::All, Mask::Physical] {
                for (hit, free) in
                    [check_path(&map, &path.first, lookahead, mask), check_path(&map, &path, lookahead, mask)]
                {
                    collisions.count(hit);
                    exits.count(free);
                }
            }
        });
        collisions.check();
        exits.check();
    }

    #[test]
    fn points_and_segments_get_the_plain_answer() {
        let (mut blocked, mut hits, mut total) = (0, 0, 0);
        for_seeds(10_000, |seed| {
            let mut rng = Rng::new(seed);
            let path = random_path(&mut rng);
            let map = random_map(&mut rng, &path);
            let plain = Plain { map: &map, check_ends: false };
            for _ in 0..10 {
                // Points of the path, as obstacles have their edges there.
                let mut point = || match rng.below(2) {
                    0 => path.pos(rng.f32() * path.duration()),
                    _ => random_point(&mut rng),
                };
                let (from, to) = (point(), point());
                let extra = [0.0, rng.range(0.0, 200.0), rng.range(-200.0, 0.0)][rng.below(3) as usize];
                for mask in [Mask::All, Mask::Physical] {
                    let is_blocked = plain.blocked(from, extra, mask);
                    assert_eq!(map.blocked(from, extra, mask), is_blocked, "{from} {extra} {mask:?}");
                    let is_hit = plain.hits_segment(from, to, mask);
                    assert_eq!(map.hits_segment(from, to, mask), is_hit, "{from} {to} {mask:?}");
                    // Of no length, which must be the same as asking about the point.
                    let is_point_hit = plain.hits_segment(from, from, mask);
                    assert_eq!(map.hits_segment(from, from, mask), is_point_hit, "{from} {mask:?}");
                    blocked += u32::from(is_blocked);
                    hits += u32::from(is_hit);
                    total += 1;
                }
            }
        });
        if total > 1000 {
            let common = total / 20..total * 19 / 20;
            assert!(common.contains(&blocked) && common.contains(&hits), "{blocked} {hits} of {total}");
        }
    }
}
