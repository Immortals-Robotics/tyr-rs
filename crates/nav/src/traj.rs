//! Bang-bang trajectories: how a robot gets from a moving start to rest at a target with
//! limited speed and acceleration.
//!
//! One axis is a sequence of up to three stretches of constant acceleration: speed up,
//! cruise, brake. Two axes share the limits through an angle `alpha`, x getting `cos(alpha)`
//! of each limit and y `sin(alpha)`, and the angle is bisected until both axes take the same
//! time. The method is the one of TIGERs Mannheim, as used by TyrSharp.
//!
//! Every trajectory starts at time 0. Times are seconds as `f32`: they are differences
//! within one plan, never clock readings.

use base::geom::Rect;
use base::math::{self, PI};
use base::{Record, Vec2};
use config::Config;

/// The limits of a move.
#[derive(Config, Record, Clone, Copy, PartialEq, Debug)]
#[repr(C)]
pub struct Profile {
    /// Top speed
    #[config(default = 3300.0, unit = "mm/s", range = 0.0..=8000.0, step = 50.0)]
    pub speed: f32,
    /// Top acceleration, also used for braking
    #[config(default = 4000.0, unit = "mm/s²", range = 0.0..=20000.0, step = 50.0)]
    pub accel: f32,
}

/// Something that moves over time and comes to rest: what the obstacle map can check.
pub trait Path {
    /// When it has arrived, in seconds.
    fn duration(&self) -> f32;
    /// Where it is at `t`. Before 0 it is at the start, after the end at the end.
    fn pos(&self, t: f32) -> Vec2;
    /// How fast it moves at `t`, mm/s. Zero after the end.
    fn vel(&self, t: f32) -> Vec2;
    /// A box around every position from 0 to `until`.
    fn bounds(&self, until: f32) -> Rect;
}

/// Constant acceleration from the end of the piece before it until `end`.
#[derive(Clone, Copy, PartialEq, Debug, Default)]
struct Piece {
    end: f32,
    s0: f32,
    v0: f32,
    a: f32,
}

impl Piece {
    #[inline]
    fn pos(&self, dt: f32) -> f32 {
        self.s0 + self.v0 * dt + self.a * (dt * dt * 0.5)
    }
    #[inline]
    fn vel(&self, dt: f32) -> f32 {
        self.v0 + self.a * dt
    }
}

/// Motion along one axis.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Traj1 {
    pieces: [Piece; 3],
    len: u8,
}

impl Traj1 {
    /// Standing still at `s`.
    pub const fn rest(s: f32) -> Self {
        let piece = Piece { end: 0.0, s0: s, v0: 0.0, a: 0.0 };
        Self { pieces: [piece; 3], len: 1 }
    }

    fn new<const N: usize>(pieces: [Piece; N]) -> Self {
        let mut traj = Self::rest(0.0);
        traj.pieces[..N].copy_from_slice(&pieces);
        traj.len = N as u8;
        traj
    }

    #[inline]
    pub fn duration(&self) -> f32 {
        self.pieces[self.len as usize - 1].end
    }

    /// The piece that `t` falls in and the time since that piece began. Rounding can leave a
    /// piece a hair shorter than nothing; it is then skipped, as the first piece that ends
    /// at or after `t` wins.
    #[inline]
    fn at(&self, t: f32) -> (&Piece, f32) {
        // Not `clamp`, which panics when a duration came out negative or NaN.
        let t = t.min(self.duration()).max(0.0);
        let mut start = 0.0;
        for piece in &self.pieces[..self.len as usize - 1] {
            if t <= piece.end {
                return (piece, t - start);
            }
            start = piece.end;
        }
        (&self.pieces[self.len as usize - 1], t - start)
    }

    #[inline]
    pub fn pos(&self, t: f32) -> f32 {
        let (piece, dt) = self.at(t);
        piece.pos(dt)
    }

    #[inline]
    pub fn vel(&self, t: f32) -> f32 {
        let (piece, dt) = self.at(t);
        piece.vel(dt)
    }

    /// The lowest and the highest position from time 0 to `until`.
    pub fn range(&self, until: f32) -> (f32, f32) {
        let until = until.min(self.duration()).max(0.0);
        let (mut lo, mut hi) = (f32::INFINITY, f32::NEG_INFINITY);
        let mut include = |s: f32| {
            lo = lo.min(s);
            hi = hi.max(s);
        };
        // `from` is where `at` starts to pick this piece, `start` where its clock is 0.
        let (mut from, mut start) = (0.0_f32, 0.0_f32);
        for piece in &self.pieces[..self.len as usize] {
            let to = piece.end.min(until);
            if to >= from {
                let (dt_from, dt_to) = (from - start, to - start);
                include(piece.pos(dt_from));
                include(piece.pos(dt_to));
                // A parabola turns round where its speed is zero.
                let turn = -piece.v0 / piece.a;
                if turn > dt_from && turn < dt_to {
                    include(piece.pos(turn));
                }
                from = to;
            }
            // `at` never gets past a piece that ends after `until`.
            if piece.end >= until {
                break;
            }
            start = piece.end;
        }
        (lo, hi)
    }
}

impl Default for Traj1 {
    fn default() -> Self {
        Self::rest(0.0)
    }
}

/// Where full braking from `v0` comes to rest.
#[inline]
fn stop_position(s0: f32, v0: f32, a_max: f32) -> f32 {
    let a = if v0 <= 0.0 { a_max } else { -a_max };
    let t = -v0 / a;
    s0 + 0.5 * v0 * t
}

/// Where the robot comes to rest when it changes its speed to `v1` and then brakes at once.
/// Only meant for a `v1` it has to speed up to; see the test `faster_than_allowed`.
#[inline]
fn triangle_end(s0: f32, v0: f32, v1: f32, a_max: f32) -> f32 {
    let (a1, a2) = if v1 >= v0 { (a_max, -a_max) } else { (-a_max, a_max) };
    let t1 = (v1 - v0) / a1;
    let s1 = s0 + 0.5 * (v0 + v1) * t1;
    let t2 = -v1 / a2;
    s1 + 0.5 * v1 * t2
}

/// Accelerates with `a` and then brakes with `-a`, so that it rests at `s2`. The sign of `a`
/// is the direction of travel.
#[inline]
fn triangle(s0: f32, v0: f32, s2: f32, a: f32) -> Traj1 {
    let sq = (a * (s2 - s0) + 0.5 * v0 * v0) / (a * a);
    let t2 = if sq > 0.0 { sq.sqrt() } else { 0.0 };
    let v1 = a * t2;
    let t1 = (v1 - v0) / a;
    let s1 = s0 + 0.5 * (v0 + v1) * t1;
    Traj1::new([Piece { end: t1, s0, v0, a }, Piece { end: t1 + t2, s0: s1, v0: v1, a: -a }])
}

/// Changes its speed to `v1`, cruises, and brakes to rest at `s3`.
#[inline]
fn trapezoid(s0: f32, v0: f32, v1: f32, s3: f32, a_max: f32) -> Traj1 {
    let a1 = if v0 > v1 { -a_max } else { a_max };
    let a3 = if v1 > 0.0 { -a_max } else { a_max };
    let t1 = (v1 - v0) / a1;
    let t3 = -v1 / a3;
    let s1 = s0 + 0.5 * (v0 + v1) * t1;
    let s2 = s3 - 0.5 * v1 * t3;
    let t2 = (s2 - s1) / v1;
    Traj1::new([
        Piece { end: t1, s0, v0, a: a1 },
        Piece { end: t1 + t2, s0: s1, v0: v1, a: 0.0 },
        Piece { end: t1 + t2 + t3, s0: s2, v0: v1, a: a3 },
    ])
}

/// The fastest way from `s0` at speed `v0` to rest at `target`, never faster than `v_max`
/// (once below it) and never accelerating harder than `a_max`. Both limits must be positive.
pub fn bang_bang_1d(s0: f32, target: f32, v0: f32, v_max: f32, a_max: f32) -> Traj1 {
    if stop_position(s0, v0, a_max) <= target {
        if triangle_end(s0, v0, v_max, a_max) >= target {
            triangle(s0, v0, target, a_max)
        } else {
            trapezoid(s0, v0, v_max, target, a_max)
        }
    } else if triangle_end(s0, v0, -v_max, a_max) <= target {
        triangle(s0, v0, target, -a_max)
    } else {
        trapezoid(s0, v0, -v_max, target, a_max)
    }
}

/// Motion in the plane, each axis on its own.
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct Traj2 {
    pub x: Traj1,
    pub y: Traj1,
}

impl Traj2 {
    /// Standing still at `p`.
    pub const fn rest(p: Vec2) -> Self {
        Self { x: Traj1::rest(p.x), y: Traj1::rest(p.y) }
    }
}

impl Path for Traj2 {
    /// When both axes have arrived.
    #[inline]
    fn duration(&self) -> f32 {
        self.x.duration().max(self.y.duration())
    }
    #[inline]
    fn pos(&self, t: f32) -> Vec2 {
        Vec2::new(self.x.pos(t), self.y.pos(t))
    }
    #[inline]
    fn vel(&self, t: f32) -> Vec2 {
        Vec2::new(self.x.vel(t), self.y.vel(t))
    }
    fn bounds(&self, until: f32) -> Rect {
        let (x, y) = (self.x.range(until), self.y.range(until));
        Rect { min: Vec2::new(x.0, y.0), max: Vec2::new(x.1, y.1) }
    }
}

/// The axes count as arriving together when their times differ by less than this, seconds.
const SYNC: f32 = 1e-3;

/// From `p0` at velocity `v0` to rest at `target` within `profile`.
///
/// A profile without speed or acceleration cannot move: the result then rests at `p0`.
pub fn bang_bang(p0: Vec2, v0: Vec2, target: Vec2, profile: Profile) -> Traj2 {
    if !(profile.speed > 0.0 && profile.accel > 0.0) {
        return Traj2::rest(p0);
    }
    let mut inc = PI / 8.0;
    let mut alpha = PI / 4.0;
    let mut traj = Traj2::default();
    // When one axis has nothing to do the times never meet. The search then ends with
    // nearly all of the limits on the other axis, which is the right answer.
    while inc > 1e-7 {
        let (sin, cos) = math::sin_cos(alpha);
        traj.x = bang_bang_1d(p0.x, target.x, v0.x, profile.speed * cos, profile.accel * cos);
        traj.y = bang_bang_1d(p0.y, target.y, v0.y, profile.speed * sin, profile.accel * sin);
        let (dx, dy) = (traj.x.duration(), traj.y.duration());
        if (dx - dy).abs() < SYNC {
            break;
        }
        alpha += if dx > dy { -inc } else { inc };
        inc *= 0.5;
    }
    traj
}

/// Braking straight to rest from velocity `v0` with `accel`, which must be positive.
pub fn full_stop(p0: Vec2, v0: Vec2, accel: f32) -> Traj2 {
    let speed = v0.length();
    if !(speed > 1e-3 && accel > 0.0) {
        return Traj2::rest(p0);
    }
    let end = speed / accel;
    let a = v0 / speed * -accel;
    Traj2 {
        x: Traj1::new([Piece { end, s0: p0.x, v0: v0.x, a: a.x }]),
        y: Traj1::new([Piece { end, s0: p0.y, v0: v0.y, a: a.y }]),
    }
}

/// Follows `first` until `cut` and then `second`, whose clock starts at the cut.
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct Chained {
    pub first: Traj2,
    pub second: Traj2,
    pub cut: f32,
}

impl Path for Chained {
    #[inline]
    fn duration(&self) -> f32 {
        self.cut + self.second.duration()
    }
    #[inline]
    fn pos(&self, t: f32) -> Vec2 {
        if t < self.cut { self.first.pos(t) } else { self.second.pos(t - self.cut) }
    }
    #[inline]
    fn vel(&self, t: f32) -> Vec2 {
        if t < self.cut { self.first.vel(t) } else { self.second.vel(t - self.cut) }
    }
    fn bounds(&self, until: f32) -> Rect {
        let first = self.first.bounds(until.min(self.cut));
        if until < self.cut {
            return first;
        }
        let second = self.second.bounds(until - self.cut);
        Rect { min: first.min.min(second.min), max: first.max.max(second.max) }
    }
}

#[cfg(test)]
mod tests {
    use base::rng::Rng;
    use testkit::{assert_close, for_seeds};

    use super::*;

    const NORMAL: Profile = Profile { speed: 3300.0, accel: 4000.0 };

    fn random_vec(rng: &mut Rng, size: f32) -> Vec2 {
        rng.in_rect(Vec2::splat(-size), Vec2::splat(size))
    }

    /// Checks one axis: starts and ends as asked, is continuous, and keeps the limits.
    #[track_caller]
    fn check_axis(traj: &Traj1, s0: f32, v0: f32, target: f32, v_max: f32, a_max: f32) {
        let end = traj.duration();
        assert!(end.is_finite() && end >= 0.0, "{traj:?}");
        assert_close!(traj.pos(0.0), s0, 1e-3);
        assert_close!(traj.vel(0.0), v0, 1e-3);
        // f32 holds a field position to about a thousandth of a millimetre.
        let tol = 0.02 + 1e-5 * (s0.abs() + target.abs());
        assert_close!(traj.pos(end), target, tol, "{traj:?}");
        assert_close!(traj.vel(end), 0.0, 1e-3 * a_max.max(v_max), "{traj:?}");
        assert_close!(traj.pos(end + 5.0), target, tol);

        let steps = 400;
        let dt = end / steps as f32;
        let speed_limit = v_max.max(v0.abs()) * 1.0001 + 0.01;
        let (mut last_pos, mut last_vel) = (traj.pos(0.0), traj.vel(0.0));
        for step in 1..=steps {
            let t = dt * step as f32;
            let (pos, vel) = (traj.pos(t), traj.vel(t));
            assert!(vel.abs() <= speed_limit, "{vel} at {t}: {traj:?}");
            // Small steps in time are small steps in space and speed.
            assert!((pos - last_pos).abs() <= speed_limit * dt * 1.01 + tol, "jump at {t}: {traj:?}");
            assert!((vel - last_vel).abs() <= a_max * dt * 1.01 + 1e-3 * a_max, "kick at {t}: {traj:?}");
            (last_pos, last_vel) = (pos, vel);
        }
    }

    #[test]
    fn from_rest_far_is_a_trapezoid() {
        let traj = bang_bang_1d(0.0, 6000.0, 0.0, 3000.0, 3000.0);
        // 1 s up to speed over 1.5 m, 1 s cruising 3 m, 1 s down over 1.5 m.
        assert_close!(traj.duration(), 3.0, 1e-5);
        assert_close!(traj.pos(1.0), 1500.0, 1e-2);
        assert_close!(traj.vel(1.5), 3000.0, 1e-2);
        assert_close!(traj.pos(2.0), 4500.0, 1e-2);
        check_axis(&traj, 0.0, 0.0, 6000.0, 3000.0, 3000.0);
    }

    #[test]
    fn from_rest_near_is_a_triangle() {
        let traj = bang_bang_1d(100.0, -650.0, 0.0, 3000.0, 3000.0);
        // 750 mm: half of it speeding up, t = sqrt(375 * 2 / 3000) = 0.5 s each way.
        assert_close!(traj.duration(), 1.0, 1e-5);
        assert_close!(traj.vel(0.5), -1500.0, 1e-2);
        check_axis(&traj, 100.0, 0.0, -650.0, 3000.0, 3000.0);
    }

    #[test]
    fn too_fast_to_stop_overshoots_and_returns() {
        // Braking from 2 m/s takes 2000² / (2 * 4000) = 500 mm, the target is 100 mm ahead.
        let traj = bang_bang_1d(0.0, 100.0, 2000.0, 3000.0, 4000.0);
        let (lo, hi) = traj.range(traj.duration());
        assert_close!(hi, 500.0, 1e-2);
        assert_close!(lo, 0.0, 1e-2);
        check_axis(&traj, 0.0, 2000.0, 100.0, 3000.0, 4000.0);
    }

    #[test]
    fn faster_than_allowed() {
        // A robot above the speed limit (the profile got slower) brakes to the limit,
        // cruises and stops. `triangle_end` is wrong for this case, too short by v1²/a, but
        // full braking stops short of the target here, so the trapezoid it selects is right.
        let traj = bang_bang_1d(0.0, 4000.0, 3000.0, 900.0, 4000.0);
        check_axis(&traj, 0.0, 3000.0, 4000.0, 900.0, 4000.0);
        assert_close!(traj.vel(1.0), 900.0, 1e-2);
        let moving_away = bang_bang_1d(0.0, 4000.0, -3000.0, 900.0, 4000.0);
        check_axis(&moving_away, 0.0, -3000.0, 4000.0, 900.0, 4000.0);
    }

    #[test]
    fn every_axis_arrives_and_keeps_the_limits() {
        for_seeds(3000, |seed| {
            let mut rng = Rng::new(seed);
            let (s0, target) = (rng.range(-6000.0, 6000.0), rng.range(-6000.0, 6000.0));
            let v0 = if seed % 5 == 0 { 0.0 } else { rng.range(-4500.0, 4500.0) };
            let (v_max, a_max) = (rng.range(50.0, 4500.0), rng.range(200.0, 6000.0));
            let traj = bang_bang_1d(s0, target, v0, v_max, a_max);
            check_axis(&traj, s0, v0, target, v_max, a_max);
        });
    }

    #[test]
    fn range_holds_every_position() {
        for_seeds(2000, |seed| {
            let mut rng = Rng::new(seed);
            let (p0, target) = (random_vec(&mut rng, 6000.0), random_vec(&mut rng, 6000.0));
            let v0 = random_vec(&mut rng, 3000.0);
            let first = bang_bang(p0, v0, target, NORMAL);
            let cut = rng.range(0.0, 1.2) * first.duration();
            let second = bang_bang(first.pos(cut), first.vel(cut), random_vec(&mut rng, 6000.0), NORMAL);
            let chained = Chained { first, second, cut };
            let until = rng.range(0.0, 1.3) * chained.duration();

            fn check(path: impl Fn(f32) -> Vec2, bounds: Rect, until: f32) {
                // The parabola's turning point is computed, not sampled: allow rounding.
                let grown = bounds.expanded(0.05);
                let mut touched = [false; 4];
                for step in 0..=500 {
                    let p = path(until * step as f32 / 500.0);
                    assert!(grown.contains(p), "{p} outside {bounds:?}");
                    let near = |a: f32, b: f32| (a - b).abs() < 2.0;
                    touched[0] |= near(p.x, bounds.min.x);
                    touched[1] |= near(p.x, bounds.max.x);
                    touched[2] |= near(p.y, bounds.min.y);
                    touched[3] |= near(p.y, bounds.max.y);
                }
                assert_eq!(touched, [true; 4], "the box is loose: {bounds:?}");
            }
            check(|t| first.pos(t), first.bounds(until), until);
            check(|t| chained.pos(t), chained.bounds(until), until);
        });
    }

    #[test]
    fn both_axes_arrive_together() {
        for_seeds(2000, |seed| {
            let mut rng = Rng::new(seed);
            let (p0, target) = (random_vec(&mut rng, 6000.0), random_vec(&mut rng, 6000.0));
            let v0 = if seed % 4 == 0 { Vec2::ZERO } else { random_vec(&mut rng, 3000.0) };
            let traj = bang_bang(p0, v0, target, NORMAL);
            let end = traj.duration();
            assert!(end.is_finite());
            assert!(traj.pos(end).distance(target) < 0.1, "{:?} for {target}", traj.pos(end));
            assert!(traj.vel(end).length() < 5.0);
            // An axis with next to nothing to do gets limits too small for `alpha` to
            // resolve, and can then be some milliseconds off.
            assert!((traj.x.duration() - traj.y.duration()).abs() < 0.02, "{traj:?}");
            // The two axes share the limits, so together they stay within them.
            if v0 == Vec2::ZERO {
                for step in 0..=100 {
                    let speed = traj.vel(end * step as f32 / 100.0).length();
                    assert!(speed <= NORMAL.speed * 1.001, "{speed}");
                }
            }
        });
    }

    #[test]
    fn straight_along_an_axis_lasts_as_long_as_the_moving_axis() {
        // The y axis has nothing to do and is done at once. TyrSharp took the shorter of
        // the two times as the duration, 0 here, so the obstacle check saw no path at all.
        let traj = bang_bang(Vec2::new(-1000.0, 250.0), Vec2::ZERO, Vec2::new(3000.0, 250.0), NORMAL);
        assert_eq!(traj.y.duration(), 0.0);
        assert!(traj.duration() > 1.5, "{}", traj.duration());
        assert_close!(traj.pos(traj.duration()).x, 3000.0, 1e-2);
        assert_eq!(traj.pos(0.7).y, 250.0);
        // With all of the limits on x it is the 1D answer.
        let alone = bang_bang_1d(-1000.0, 3000.0, 0.0, NORMAL.speed, NORMAL.accel);
        assert_close!(traj.duration(), alone.duration(), 1e-3);
    }

    #[test]
    fn a_profile_that_cannot_move_stays() {
        let p0 = Vec2::new(10.0, 20.0);
        for profile in [
            Profile { speed: 0.0, accel: 4000.0 },
            Profile { speed: 3000.0, accel: 0.0 },
            Profile { speed: f32::NAN, accel: 1.0 },
        ] {
            let traj = bang_bang(p0, Vec2::new(500.0, 0.0), Vec2::ZERO, profile);
            assert_eq!((traj.duration(), traj.pos(1.0), traj.vel(0.0)), (0.0, p0, Vec2::ZERO));
        }
    }

    #[test]
    fn full_stop_brakes_along_the_velocity() {
        let (p0, v0) = (Vec2::new(100.0, -50.0), Vec2::new(3000.0, -4000.0));
        let traj = full_stop(p0, v0, 5000.0);
        assert_close!(traj.duration(), 1.0, 1e-6);
        // 5 m/s over 1 s at constant braking covers 2.5 m.
        let end = traj.pos(traj.duration());
        assert_close!(end.distance(p0), 2500.0, 1e-2);
        assert_close!((end - p0).perp_dot(v0), 0.0, 1.0);
        assert!(traj.vel(1.0).length() < 1e-2);
        assert_close!(traj.vel(0.5).length(), 2500.0, 1e-2);

        // TyrSharp's stop from rest was an empty trajectory, which sat at the field centre.
        let still = full_stop(p0, Vec2::ZERO, 5000.0);
        assert_eq!((still.duration(), still.pos(0.0)), (0.0, p0));
    }

    #[test]
    fn chained_switches_at_the_cut() {
        let first = bang_bang(Vec2::ZERO, Vec2::ZERO, Vec2::new(2000.0, 0.0), NORMAL);
        let cut = 0.4;
        let second = bang_bang(first.pos(cut), first.vel(cut), Vec2::new(0.0, 1500.0), NORMAL);
        let chained = Chained { first, second, cut };
        assert_eq!(chained.pos(0.2), first.pos(0.2));
        assert!(chained.pos(cut).distance(first.pos(cut)) < 1e-3);
        assert!(chained.vel(cut).distance(first.vel(cut)) < 1e-2);
        assert_close!(chained.duration(), cut + second.duration(), 1e-6);
        assert!(chained.pos(chained.duration()).distance(Vec2::new(0.0, 1500.0)) < 0.1);
    }
}
