//! Picks where a robot drives now: straight to its target if the way is clear, else to the
//! best of a set of points around it.
//!
//! A detour starts towards one of the points and turns off to the target as soon as the rest
//! of the way is clear. Each detour gets a penalty, which is its duration in seconds plus
//! what its collisions cost, and the lowest one wins.
//!
//! Working out every detour in full is most of the cost of navigation, and nearly all of it
//! goes into detours that lose. So [`plan`] keeps a lower bound of the penalty of the detour
//! it is working on and drops it once it can no longer win. The answer is the same to the
//! last bit as without the bounds, which the tests check against the full search.

use base::math::{PI, TAU, sin_cos};
use base::rng::Rng;
use base::{Duration, Record, Vec2};
use config::Config;

use crate::map::{Map, Mask};
use crate::traj::{Chained, Path, Profile, Traj2, bang_bang};

/// The most rings of detour points, and the most points on one.
const MAX_RINGS: usize = 8;
const MAX_POINTS_PER_RING: usize = 32;
const MAX_CANDIDATES: usize = MAX_RINGS * MAX_POINTS_PER_RING;

/// The most rings around a blocked point that are searched for a free one. The rings are at
/// least a robot radius apart, so this reaches further than a Division A field is long
/// whatever the spacing is set to.
const MAX_SEARCH_RINGS: f32 = 128.0;

/// What a collision within the lookahead costs, on top of a second for each second it comes
/// before the end of the lookahead. More than any sensible way round, so a detour that hits
/// something is taken only when all of them do.
const COLLISION_PENALTY: f32 = 5.0;
/// What each second costs that a robot which starts inside an obstacle takes to get out.
const BLOCKED_PENALTY: f32 = 3.0;
/// The speed, mm/s, at which the way left after the lookahead is counted.
const BEYOND_LOOKAHEAD_SPEED: f32 = 1000.0;
/// How much better, in seconds, a new detour must be to replace the one the robot is on.
/// This is what keeps it from switching sides in front of an obstacle.
const SWITCH_GAIN: f32 = 1.0;

/// How the planner searches for a way round.
#[derive(Config, Clone, Copy, PartialEq, Debug)]
pub struct PlannerCfg {
    /// How far ahead a path is checked
    #[config(default = Duration::from_secs(3), range = Duration::from_millis(100)..=Duration::from_secs(10))]
    pub lookahead: Duration,
    /// Number of rings of detour points around the robot
    #[config(default = 3, range = 1..=8)]
    pub rings: u32,
    /// Detour points on each ring
    #[config(default = 16, range = 4..=32)]
    pub points_per_ring: u32,
    /// Radius of the innermost ring, before the random offset
    #[config(default = 50.0, unit = "mm", range = 0.0..=2000.0, step = 10.0)]
    pub min_radius: f32,
    /// Distance from one ring to the next, and the size of the random offset of all rings
    #[config(default = 1000.0, unit = "mm", range = 10.0..=5000.0, step = 10.0)]
    pub ring_step: f32,
    /// Time between the points along the way to a detour point from which the rest of the
    /// way to the target is tried
    #[config(default = Duration::from_millis(200), range = Duration::from_millis(50)..=Duration::from_secs(2))]
    pub chain_step: Duration,
    /// Room to leave to the obstacles when a robot that starts inside one picks where to
    /// get out
    #[config(default = 100.0, unit = "mm", range = 0.0..=1000.0, step = 10.0)]
    pub escape_margin: f32,
    pub nearest_free: NearestFreeCfg,
}

/// The search for a free point near a blocked one.
#[derive(Config, Clone, Copy, PartialEq, Debug)]
pub struct NearestFreeCfg {
    /// A free point this close to the blocked one ends the search
    #[config(default = 50.0, unit = "mm", range = 0.0..=1000.0, step = 5.0)]
    pub accept_distance: f32,
    /// Distance between the rings that are searched
    #[config(default = 120.0, unit = "mm", range = 10.0..=1000.0, step = 5.0)]
    pub ring_spacing: f32,
    /// Random points tried after the rings to find a closer one
    #[config(default = 1000, range = 0..=10000)]
    pub random_samples: u32,
}

/// What the planner remembers about one robot between ticks.
#[derive(Record, Clone, Copy, PartialEq, Debug)]
#[repr(C)]
pub struct Memory {
    /// The detour point of the last plan, which is kept while nothing clearly better turns
    /// up, so the robot does not switch sides in front of an obstacle.
    pub waypoint: Option<Vec2>,
    /// The last free point found for a blocked one.
    pub nearest_free: Option<Vec2>,
    pub rng: Rng,
}

impl Memory {
    pub fn new(rng: Rng) -> Self {
        Self { waypoint: None, nearest_free: None, rng }
    }
}

/// How much work a plan took.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Stats {
    /// Trajectories computed.
    pub trajectories: u32,
    /// Paths checked against the map.
    pub traces: u32,
    /// Detours considered.
    pub candidates: u32,
    /// Those of them that were dropped before their penalty was known.
    pub dropped: u32,
}

/// The answer of the planner.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Plan {
    /// Where to drive now.
    pub waypoint: Vec2,
    /// The way to the target through the waypoint, when it is not straight.
    pub detour: Option<Chained>,
    pub stats: Stats,
}

/// One question to the planner: a robot at `start`, last commanded `velocity`, wants to get
/// to `target`.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Query {
    pub start: Vec2,
    pub velocity: Vec2,
    pub target: Vec2,
    pub profile: Profile,
    /// The true radius of the robot. The map's margin is this grown with the robot's speed.
    pub robot_radius: f32,
}

/// Where the robot drives now.
pub fn plan(map: &Map, memory: &mut Memory, query: &Query, cfg: &PlannerCfg) -> Plan {
    plan_with(map, memory, query, cfg, best_detour)
}

/// A point to go round by and the way through it.
type Detour = (Vec2, Chained);

fn plan_with(
    map: &Map,
    memory: &mut Memory,
    query: &Query,
    cfg: &PlannerCfg,
    choose: impl FnOnce(&Search<'_>, &Candidates, &mut Stats) -> Option<Detour>,
) -> Plan {
    let Query { start, velocity, mut target, profile, robot_radius } = *query;
    let mut mask = Mask::All;
    if map.blocked(start, 0.0, Mask::All) {
        // Get out first. The rules do not count on the way out of an area they close.
        target = nearest_free(map, memory, start, cfg.escape_margin, robot_radius, &cfg.nearest_free);
        mask = Mask::Physical;
    } else if map.blocked(target, 0.0, Mask::All) {
        target = nearest_free(map, memory, target, 0.0, robot_radius, &cfg.nearest_free);
    }

    let search = Search {
        map,
        mask,
        start,
        velocity,
        target,
        profile,
        lookahead: cfg.lookahead.as_secs_f32(),
        // Not zero, with which the search along a path would not end.
        chain_step: cfg.chain_step.as_secs_f32().max(1e-3),
    };
    let mut stats = Stats::default();
    let direct = search.trajectory(start, velocity, target, &mut stats);
    if !search.collides(&direct, &mut stats) {
        memory.waypoint = None;
        return Plan { waypoint: target, detour: None, stats };
    }

    let candidates = Candidates::draw(memory, start, search.chain_step, cfg);
    let Some((waypoint, detour)) = choose(&search, &candidates, &mut stats) else {
        return Plan { waypoint: target, detour: None, stats };
    };
    memory.waypoint = Some(waypoint);
    Plan { waypoint, detour: Some(detour), stats }
}

/// The free point closest to `point` that a coarse search finds, at least `margin` from
/// every obstacle. Without one it is `point` itself.
fn nearest_free(
    map: &Map,
    memory: &mut Memory,
    point: Vec2,
    margin: f32,
    robot_radius: f32,
    cfg: &NearestFreeCfg,
) -> Vec2 {
    let area = map.area();
    let point = area.nearest_inside(point);
    if !map.blocked(point, 0.0, Mask::All) {
        return point;
    }

    let mut result = point;
    let mut min_d2 = f32::MAX;
    // The distance is checked before the map, which costs far more.
    let mut try_point = |candidate: Vec2, min_d2: &mut f32| {
        let d2 = point.distance_squared(candidate);
        let better = d2 < *min_d2 && !map.blocked(candidate, margin, Mask::All);
        if better {
            result = candidate;
            *min_d2 = d2;
        }
        better
    };
    if let Some(cached) = memory.nearest_free {
        try_point(cached, &mut min_d2);
    }

    let accept_d2 = cfg.accept_distance * cfg.accept_distance;
    // Not below a millimetre, with which the rings would not end.
    let spacing = cfg.ring_spacing.max(margin + robot_radius).max(1.0);
    // Rings larger than the field is long find little, and a field of a size that makes no
    // sense must not make the search long. The random points are for what is further away.
    let max_radius = (area.max.max_element() + robot_radius).min(MAX_SEARCH_RINGS * spacing);
    let mut radius = spacing;
    'rings: while radius <= max_radius && radius * radius < min_d2 {
        let samples = ((TAU * radius / spacing).ceil() as u32).max(8);
        let angle_offset = memory.rng.range(0.0, TAU);
        for i in 0..samples {
            let direction = unit(angle_offset + i as f32 * TAU / samples as f32);
            let candidate = area.nearest_inside(point + direction * radius);
            if try_point(candidate, &mut min_d2) && min_d2 <= accept_d2 {
                break 'rings;
            }
        }
        radius += spacing;
    }

    if min_d2 > accept_d2 {
        for _ in 0..cfg.random_samples {
            let x = memory.rng.range(-1.0, 1.0) * area.max.x;
            let y = memory.rng.range(-1.0, 1.0) * area.max.y;
            if try_point(Vec2::new(x, y), &mut min_d2) && min_d2 < accept_d2 {
                break;
            }
        }
    }
    memory.nearest_free = Some(result);
    result
}

/// The unit vector at `angle`, radians, which may be more than a turn.
///
/// Not through [`base::Angle`], which wraps the angle first: that moves the last bits, and
/// points of one ring are as far from its centre as each other but for those bits, so they
/// decide which one is the nearest. The reference data from TyrSharp is matched with this.
#[inline]
fn unit(angle: f32) -> Vec2 {
    let (sin, cos) = sin_cos(angle);
    Vec2::new(cos, sin)
}

/// The points to go round by.
struct Candidates {
    points: [Candidate; MAX_CANDIDATES],
    len: usize,
    /// The point of the last plan.
    last: Option<Candidate>,
}

#[derive(Clone, Copy, Default)]
struct Candidate {
    point: Vec2,
    /// When, on the way to `point`, turning off to the target is first tried. Random, so
    /// that over some ticks every moment gets its turn.
    offset: f32,
}

impl Candidates {
    /// Draws all random numbers of the search for a detour at once, whatever the search then
    /// leaves out, so that the generator does not depend on how the search is done.
    fn draw(memory: &mut Memory, start: Vec2, chain_step: f32, cfg: &PlannerCfg) -> Self {
        let rings = (cfg.rings as usize).min(MAX_RINGS);
        let per_ring = (cfg.points_per_ring as usize).min(MAX_POINTS_PER_RING);
        let angle_step = 360.0 / per_ring as f32;
        let rng = &mut memory.rng;

        let mut points = [Candidate::default(); MAX_CANDIDATES];
        let radius_offset = rng.range(0.0, cfg.ring_step);
        for ring in 0..rings {
            let radius = cfg.min_radius + cfg.ring_step * ring as f32 + radius_offset;
            let angle_offset = rng.range(0.0, angle_step);
            for i in 0..per_ring {
                let direction = unit((i as f32 * angle_step + angle_offset) * PI / 180.0);
                points[ring * per_ring + i] =
                    Candidate { point: start + direction * radius, offset: rng.range(0.0, chain_step) };
            }
        }
        let last = memory.waypoint.map(|point| Candidate { point, offset: rng.range(0.0, chain_step) });
        Self { points, len: rings * per_ring, last }
    }

    fn new_points(&self) -> &[Candidate] {
        &self.points[..self.len]
    }
}

/// What all detours of one plan have in common.
struct Search<'a> {
    map: &'a Map,
    mask: Mask,
    start: Vec2,
    velocity: Vec2,
    target: Vec2,
    profile: Profile,
    lookahead: f32,
    chain_step: f32,
}

impl Search<'_> {
    fn trajectory(&self, from: Vec2, velocity: Vec2, to: Vec2, stats: &mut Stats) -> Traj2 {
        stats.trajectories += 1;
        bang_bang(from, velocity, to, self.profile)
    }

    fn collides(&self, path: &impl Path, stats: &mut Stats) -> bool {
        stats.traces += 1;
        self.map.first_collision(path, self.lookahead, self.mask).is_some()
    }

    /// The penalty for what is left to do after the lookahead.
    fn beyond_lookahead(&self, detour: &Chained) -> f32 {
        if detour.duration() > self.lookahead {
            detour.pos(self.lookahead).distance(self.target) / BEYOND_LOOKAHEAD_SPEED
        } else {
            0.0
        }
    }
}

/// The detour with the lowest penalty, or the one through the last waypoint if that is not
/// clearly worse. `None` when every one is infinitely bad: the robot is stuck.
///
/// Why dropping detours does not change the answer: let `best` be the lowest penalty of all
/// new detours. The last one is kept if `last < best + SWITCH_GAIN`, otherwise the first new
/// one with penalty `best` wins. A new detour is dropped when its penalty is known to be at
/// least some `bound` with
///
/// 1. `bound > min`, where `min` is the lowest penalty found so far. As `min >= best`, this
///    never drops one with penalty `best`; or
/// 2. `last < bound + SWITCH_GAIN`. If this drops one with penalty `best`, then
///    `bound <= best` gives `last < best + SWITCH_GAIN` (rounding keeps the order of sums),
///    so the last one is kept in any case.
///
/// Hence if a new detour is to win, it and all those that tie with it were worked out and
/// `min` ends as `best`. If the last one is to be kept, then `min >= best` keeps it here too.
/// This holds in any order of evaluation, as long as ties go to the lower index.
fn best_detour(search: &Search<'_>, candidates: &Candidates, stats: &mut Stats) -> Option<Detour> {
    let bounds = Bounds::new(search);
    let mut last_penalty = f32::INFINITY;
    let mut last = None;
    if let Some(candidate) = candidates.last {
        stats.candidates += 1;
        if let Some((penalty, detour)) = evaluate(search, &bounds, candidate, |_| false, stats)
            && penalty < f32::INFINITY
        {
            last_penalty = penalty;
            last = Some((candidate.point, detour));
        }
    }

    let new_points = candidates.new_points();
    stats.candidates += new_points.len() as u32;
    // Before anything about the detours is known: none is faster than the fastest way there.
    let fastest = bounds.penalty(0.0, search.start, search.velocity);
    if last_penalty < fastest + SWITCH_GAIN {
        stats.dropped += new_points.len() as u32;
        return last;
    }

    // Those near the target first. They tend to be the good ones, and the earlier a low
    // penalty is found the more of the others are dropped.
    let mut order = [(0.0_f32, 0_u16); MAX_CANDIDATES];
    let order = &mut order[..new_points.len()];
    for (index, (slot, candidate)) in order.iter_mut().zip(new_points).enumerate() {
        *slot = (candidate.point.distance_squared(search.target), index as u16);
    }
    order.sort_unstable_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));

    let mut min = f32::INFINITY;
    let mut min_index = u16::MAX;
    let mut best = None;
    for &(_, index) in order.iter() {
        let candidate = new_points[index as usize];
        let loses = |bound: f32| bound > min || last_penalty < bound + SWITCH_GAIN;
        let Some((penalty, detour)) = evaluate(search, &bounds, candidate, loses, stats) else {
            stats.dropped += 1;
            continue;
        };
        if penalty < min || (penalty == min && index < min_index && penalty < f32::INFINITY) {
            (min, min_index) = (penalty, index);
            best = Some((candidate.point, detour));
        }
    }
    if last_penalty < min + SWITCH_GAIN { last } else { best }
}

/// Finds the detour through `candidate` and its penalty. Gives up when `loses` says so of a
/// lower bound of the penalty.
fn evaluate(
    search: &Search<'_>,
    bounds: &Bounds,
    candidate: Candidate,
    loses: impl Fn(f32) -> bool,
    stats: &mut Stats,
) -> Option<(f32, Chained)> {
    let detour = turn_off(search, bounds, candidate, &loses, stats)?;

    let duration = detour.duration();
    let beyond = search.beyond_lookahead(&detour);
    if loses(bounds.with_collision(duration) + beyond) {
        return None;
    }

    // Every detour starts at `start`, so if that is blocked the first collision is at 0, and
    // if it is not the path is free at 0.
    stats.traces += 1;
    let mut penalty = duration;
    if bounds.start_blocked {
        penalty = bounds.with_collision(penalty);
        match search.map.reach_free(&detour, search.lookahead, search.mask) {
            Some(t) => penalty += BLOCKED_PENALTY * t,
            None => penalty = f32::INFINITY,
        }
    } else if let Some(t) = search.map.first_collision(&detour, search.lookahead, search.mask) {
        penalty = penalty + COLLISION_PENALTY + (search.lookahead - t).max(0.0);
    }
    Some((penalty + beyond, detour))
}

/// Follows the way to `candidate` until the rest of the way to the target is clear, or, if
/// that never happens, until something is in the way, the point is reached or the lookahead
/// ends.
fn turn_off(
    search: &Search<'_>,
    bounds: &Bounds,
    candidate: Candidate,
    loses: &impl Fn(f32) -> bool,
    stats: &mut Stats,
) -> Option<Chained> {
    let first = search.trajectory(search.start, search.velocity, candidate.point, stats);
    let end = search.lookahead.min(first.duration());

    let mut last_pos = first.pos(0.0);
    let mut t = candidate.offset;
    let mut cut = t.min(end);
    let (mut pos, mut vel) = (first.pos(cut), first.vel(cut));
    if loses(bounds.penalty(cut, pos, vel)) {
        return None;
    }
    while t < end {
        let hit = search.map.hits_segment(last_pos, pos, search.mask);
        let second = search.trajectory(pos, vel, search.target, stats);
        let detour = Chained { first, second, cut };
        if hit {
            return Some(detour);
        }

        let next_t = t + search.chain_step;
        let next_cut = next_t.min(end);
        let (next_pos, next_vel) = (first.pos(next_cut), first.vel(next_cut));
        let later_loses = loses(bounds.penalty(next_cut, next_pos, next_vel));
        // Only when turning off here and later both lose does it not matter whether the way
        // from here is clear.
        if later_loses && loses(bounds.with_collision(detour.duration())) {
            return None;
        }
        if !search.collides(&second, stats) {
            return Some(detour);
        }
        if later_loses {
            return None;
        }
        last_pos = pos;
        (t, cut, pos, vel) = (next_t, next_cut, next_pos, next_vel);
    }
    let second = search.trajectory(pos, vel, search.target, stats);
    Some(Chained { first, second, cut })
}

/// Lower bounds of the penalty of a detour of which only the beginning is known.
struct Bounds {
    start_blocked: bool,
    /// With a profile that cannot move, every trajectory is over at once.
    moves: bool,
    lookahead: f32,
    target: Vec2,
    /// The speed no detour exceeds on each axis. A trajectory gives each axis a share of the
    /// speed of the profile, and an axis that starts faster than its share only slows down.
    speed: Vec2,
    /// The acceleration no detour exceeds, in any direction: the shares of the two axes are
    /// the cosine and the sine of one angle.
    accel: f32,
}

impl Bounds {
    fn new(search: &Search<'_>) -> Self {
        Self {
            start_blocked: search.map.blocked(search.start, 0.0, search.mask),
            moves: search.profile.speed > 0.0 && search.profile.accel > 0.0,
            lookahead: search.lookahead,
            target: search.target,
            speed: search.velocity.abs().max(Vec2::splat(search.profile.speed)),
            accel: search.profile.accel,
        }
    }

    /// The penalty of a detour of this duration, but for what its trace may add. A blocked
    /// start counts as a collision at time 0.
    #[inline]
    fn with_collision(&self, duration: f32) -> f32 {
        if self.start_blocked { duration + COLLISION_PENALTY + self.lookahead.max(0.0) } else { duration }
    }

    /// The least penalty of a detour that is at `pos` with `vel` at time `t`, whatever it
    /// does from there.
    #[inline]
    fn penalty(&self, t: f32, pos: Vec2, vel: Vec2) -> f32 {
        self.with_collision(t + self.time_to_target(pos, vel))
    }

    /// The least time from `pos` at `vel` to rest at the target. The motion along any one
    /// direction cannot be faster than the fastest motion in one dimension, so the largest
    /// of these times over some directions is a bound. The axes are good when the robot gets
    /// up to speed, the straight line is good when it does not.
    fn time_to_target(&self, pos: Vec2, vel: Vec2) -> f32 {
        if !self.moves {
            return 0.0;
        }
        let to_target = self.target - pos;
        let along = to_target.normalize_or_zero();
        let line_speed = along.abs().dot(self.speed);
        let time = least_time(to_target.x, vel.x, self.speed.x, self.accel)
            .max(least_time(to_target.y, vel.y, self.speed.y, self.accel))
            .max(least_time(to_target.length(), vel.dot(along), line_speed, self.accel));
        // Room for rounding, here and in the trajectories.
        (time * 0.999 - 1e-3).max(0.0)
    }
}

/// The least time in one dimension from speed `v` to rest at a point `distance` away, never
/// faster than `v_max` (which must not be below `v`) nor accelerating harder than `a`.
#[inline]
fn least_time(distance: f32, v: f32, v_max: f32, a: f32) -> f32 {
    /// Rounding moves the positions of a trajectory by less than this, mm. It matters close
    /// to the target, where the time grows with the root of the distance.
    const SLACK: f32 = 0.05;
    // Where the target is from where braking at once would end.
    let excess = distance - v * v.abs() / (2.0 * a);
    if excess.abs() <= SLACK {
        return v.abs() / a;
    }
    // The speed in the direction to go in after braking or before it, and its peak.
    let v = v * excess.signum();
    let peak2 = a * (excess.abs() - SLACK) + v.max(0.0) * v.max(0.0);
    if peak2 <= v_max * v_max {
        (2.0 * peak2.sqrt() - v) / a
    } else {
        (2.0 * v_max - v) / a + (peak2 - v_max * v_max) / (a * v_max)
    }
}

#[cfg(test)]
mod tests {
    use base::geom::{Circle, Rect, Segment};
    use testkit::for_seeds;

    use super::*;
    use crate::map::{Kind, Shape, TraceCfg};

    /// [`plan`] with every detour worked out in full, in TyrSharp's order: what [`plan`] must
    /// agree with to the last bit.
    fn plan_unpruned(map: &Map, memory: &mut Memory, query: &Query, cfg: &PlannerCfg) -> Plan {
        plan_with(map, memory, query, cfg, best_detour_unpruned)
    }

    /// What [`best_detour`] must agree with: TyrSharp's search, step by step.
    fn best_detour_unpruned(
        search: &Search<'_>,
        candidates: &Candidates,
        stats: &mut Stats,
    ) -> Option<Detour> {
        let mut min = f32::MAX;
        let mut best = None;
        for candidate in candidates.new_points() {
            let detour = turn_off_unpruned(search, *candidate, stats);
            let penalty = penalty_unpruned(search, &detour, stats);
            if penalty < min {
                min = penalty;
                best = Some((candidate.point, detour));
            }
        }
        if let Some(candidate) = &candidates.last {
            let detour = turn_off_unpruned(search, *candidate, stats);
            if penalty_unpruned(search, &detour, stats) < min + SWITCH_GAIN {
                best = Some((candidate.point, detour));
            }
        }
        best
    }

    fn turn_off_unpruned(search: &Search<'_>, candidate: Candidate, stats: &mut Stats) -> Chained {
        stats.candidates += 1;
        let first = search.trajectory(search.start, search.velocity, candidate.point, stats);
        let end = search.lookahead.min(first.duration());
        let mut last_pos = first.pos(0.0);
        let mut hit = false;
        let mut t = candidate.offset;
        while t < end {
            let (pos, vel) = (first.pos(t), first.vel(t));
            hit = hit || search.map.hits_segment(last_pos, pos, search.mask);
            let second = search.trajectory(pos, vel, search.target, stats);
            if !search.collides(&second, stats) || hit {
                return Chained { first, second, cut: t };
            }
            last_pos = pos;
            t += search.chain_step;
        }
        let second = search.trajectory(first.pos(end), first.vel(end), search.target, stats);
        Chained { first, second, cut: end }
    }

    fn penalty_unpruned(search: &Search<'_>, detour: &Chained, stats: &mut Stats) -> f32 {
        stats.traces += 2;
        let mut penalty = detour.duration();
        if let Some(t) = search.map.first_collision(detour, search.lookahead, search.mask) {
            penalty += COLLISION_PENALTY;
            penalty += (search.lookahead - t).max(0.0);
        }
        match search.map.reach_free(detour, search.lookahead, search.mask) {
            Some(t) => penalty += BLOCKED_PENALTY * t,
            None => penalty = f32::INFINITY,
        }
        penalty + search.beyond_lookahead(detour)
    }

    const NORMAL: Profile = Profile { speed: 3300.0, accel: 4000.0 };
    const ROBOT: f32 = 90.0;

    fn v(x: f32, y: f32) -> Vec2 {
        Vec2::new(x, y)
    }

    fn empty() -> Map {
        let area = Rect { min: v(-6610.0, -5110.0), max: v(6610.0, 5110.0) };
        Map::new(area, ROBOT, &TraceCfg::default())
    }

    fn circle(center: Vec2, radius: f32) -> Shape {
        Shape::Circle(Circle::new(center, radius))
    }

    fn with_robots(robots: &[Vec2]) -> Map {
        let mut map = empty();
        for &robot in robots {
            map.add(circle(robot, ROBOT), Kind::Physical);
        }
        map
    }

    fn cfg() -> PlannerCfg {
        PlannerCfg::default()
    }

    fn lookahead() -> f32 {
        cfg().lookahead.as_secs_f32()
    }

    fn memory(seed: u64) -> Memory {
        Memory::new(Rng::new(seed))
    }

    /// Everything in a memory to the last bit; `==` takes 0 and -0 for the same.
    fn bits(memory: &Memory) -> [u8; Memory::SIZE] {
        let mut bytes = [0; Memory::SIZE];
        memory.write(&mut bytes);
        bytes
    }

    fn query(start: Vec2, velocity: Vec2, target: Vec2, profile: Profile) -> Query {
        Query { start, velocity, target, profile, robot_radius: ROBOT }
    }

    fn rest_to_rest(map: &Map, memory: &mut Memory, start: Vec2, target: Vec2) -> Plan {
        plan(map, memory, &query(start, Vec2::ZERO, target, NORMAL), &cfg())
    }

    #[test]
    fn a_clear_way_is_taken_straight() {
        let map = with_robots(&[v(0.0, 1000.0), v(500.0, -800.0)]);
        let mut memory = memory(1);
        memory.waypoint = Some(v(5.0, 6.0));
        let rng = memory.rng;
        let target = v(3000.0, 0.0);
        let plan = rest_to_rest(&map, &mut memory, v(-3000.0, 0.0), target);
        assert_eq!((plan.waypoint, plan.detour, memory.waypoint), (target, None, None));
        assert_eq!(memory.rng, rng);
        assert_eq!((plan.stats.trajectories, plan.stats.traces), (1, 1));
    }

    #[test]
    fn goes_round_an_obstacle() {
        for_seeds(100, |seed| {
            let map = with_robots(&[v(0.0, 0.0), v(100.0, 200.0)]);
            let mut memory = memory(seed);
            let (start, target) = (v(-1500.0, 0.0), v(1500.0, 50.0));
            let plan = rest_to_rest(&map, &mut memory, start, target);
            let detour = plan.detour.expect("the straight way is blocked");
            assert_ne!(plan.waypoint, target);
            assert_eq!(memory.waypoint, Some(plan.waypoint));
            assert!(detour.first.pos(f32::MAX).distance(plan.waypoint) < 0.1);
            // The part of the first leg that the robot follows.
            let turn = detour.cut.min(lookahead());
            assert_eq!(map.first_collision(&detour.first, turn, Mask::All), None);
            assert_eq!(map.first_collision(&detour, lookahead(), Mask::All), None);
            assert!(detour.pos(f32::MAX).distance(target) < 0.1);
        });
    }

    #[test]
    fn a_blocked_target_is_replaced_by_a_free_point_near_it() {
        for_seeds(100, |seed| {
            let target = v(2000.0, 500.0);
            let mut map = empty();
            map.add(circle(target, 500.0), Kind::Virtual);
            let mut memory = memory(seed);
            let aim = target + v(-100.0, 20.0);
            let plan = rest_to_rest(&map, &mut memory, v(-1000.0, 0.0), aim);
            let end = memory.nearest_free.expect("one was searched");
            // Round the area first when the point is on the far side.
            match plan.detour {
                None => assert_eq!(plan.waypoint, end),
                Some(detour) => assert!(detour.pos(f32::MAX).distance(end) < 0.1),
            }
            assert!(!map.blocked(end, 0.0, Mask::All));
            // The nearest is 488 mm away, and the rings are 120 mm apart.
            assert!(end.distance(aim) < 650.0, "{}", end.distance(aim));
        });
    }

    #[test]
    fn a_target_off_the_field_becomes_one_at_its_edge() {
        let plan = rest_to_rest(&empty(), &mut memory(0), Vec2::ZERO, v(9000.0, 100.0));
        assert_eq!(plan.waypoint, v(6610.0, 100.0));
    }

    #[test]
    fn a_start_in_a_closed_area_heads_out() {
        for_seeds(100, |seed| {
            let mut map = empty();
            map.add(circle(Vec2::ZERO, 550.0), Kind::Virtual);
            let start = v(300.0, 0.0);
            // The target asked for does not matter while inside.
            let plan = rest_to_rest(&map, &mut memory(seed), start, v(-3000.0, 0.0));
            assert_eq!(plan.detour, None);
            assert!(!map.blocked(plan.waypoint, cfg().escape_margin, Mask::All));
            // Through the closed area, which does not count on the way out.
            assert!(map.first_collision(&direct(start, plan.waypoint), 3.0, Mask::All).is_some());
            assert!(plan.waypoint.distance(start) < 750.0, "{}", plan.waypoint);

            // A robot in the way to that point does count.
            let between = plan.waypoint - (plan.waypoint - start).normalize() * 270.0;
            map.add(circle(between, 60.0), Kind::Physical);
            let mut memory = memory(seed);
            memory.nearest_free = Some(plan.waypoint);
            // Only the remembered point: the search would find another one straight ahead.
            let mut cfg = cfg();
            cfg.nearest_free.accept_distance = 1000.0;
            cfg.nearest_free.ring_spacing = 1000.0;
            let round = super::plan(&map, &mut memory, &query(start, Vec2::ZERO, Vec2::ZERO, NORMAL), &cfg);
            let detour = round.detour.expect("the robot is in the way");
            assert_eq!(map.first_collision(&detour, 3.0, Mask::Physical), None);
            assert!(map.first_collision(&detour, 3.0, Mask::All).is_some());
        });
    }

    fn direct(start: Vec2, target: Vec2) -> Traj2 {
        bang_bang(start, Vec2::ZERO, target, NORMAL)
    }

    #[test]
    fn stays_calm_when_nothing_can_be_reached() {
        for_seeds(20, |seed| {
            let mut map = empty();
            // The whole field is one robot-solid block.
            map.add(Shape::Rect(map.area().expanded(500.0)), Kind::Physical);
            let mut memory = memory(seed);
            memory.waypoint = Some(v(1.0, 2.0));
            let start = v(300.0, 0.0);
            let plan = rest_to_rest(&map, &mut memory, start, v(-3000.0, 0.0));
            assert_eq!((plan.waypoint, plan.detour), (start, None));
            assert_eq!(memory.waypoint, Some(v(1.0, 2.0)));
        });
    }

    #[test]
    fn keeps_to_one_side_of_a_symmetric_obstacle() {
        let mut switches = 0;
        for_seeds(20, |seed| {
            let map = with_robots(&[v(0.0, 0.0), v(0.0, 180.0), v(0.0, -180.0)]);
            let mut memory = memory(seed);
            let mut side = 0.0;
            for tick in 0..=200 {
                let plan = rest_to_rest(&map, &mut memory, v(-1500.0, 0.0), v(1500.0, 0.0));
                assert!(plan.detour.is_some(), "the way is blocked");
                let new_side = plan.waypoint.y.signum();
                switches += (tick > 0 && new_side != side) as u32;
                side = new_side;
            }
        });
        // Not never: the turn off is taken when the second leg alone is clear, but the penalty
        // comes from tracing both legs together, whose steps fall elsewhere. When the detour
        // grazes a robot the two can disagree, and the detour the robot is on then counts as
        // a collision. Without the memory the side is a coin toss in each of the 4000 plans.
        assert!(switches <= 2, "{switches} switches");
    }

    struct Scene {
        map: Map,
        memory: Memory,
        start: Vec2,
        velocity: Vec2,
        target: Vec2,
        profile: Profile,
        cfg: PlannerCfg,
    }

    impl Scene {
        fn random(seed: u64) -> Self {
            let mut rng = Rng::new(seed);
            let mut map = empty();
            let area = map.area();
            let anywhere = |rng: &mut Rng| rng.in_rect(area.min, area.max);
            let mut start = anywhere(&mut rng);
            let mut target = match rng.below(3) {
                0 => anywhere(&mut rng),
                // A few robots apart, where the lookahead sees all of the way.
                1 => area.nearest_inside(rng.in_circle(start, 2500.0)),
                _ => rng.in_circle(start, 7000.0),
            };
            if rng.below(8) == 0 {
                // One axis with nothing to do, on round numbers.
                start = (start / 100.0).round() * 100.0;
                target = (target / 100.0).round() * 100.0;
                target.y = start.y;
            }

            // A crowd like in a match, or anything.
            let crowd = rng.below(3) == 0;
            for _ in 0..if crowd { 21 } else { rng.below(41) } {
                if crowd {
                    let robot = rng.in_circle(start.midpoint(target), 2500.0);
                    map.add(circle(robot, ROBOT), Kind::Physical);
                    continue;
                }
                // Half of them where they matter.
                let along = rng.f32();
                let center = match rng.below(4) {
                    0 => rng.in_circle(start.lerp(target, along), 600.0),
                    1 => rng.in_circle(target, 900.0),
                    _ => anywhere(&mut rng),
                };
                let kind = if rng.below(3) == 0 { Kind::Virtual } else { Kind::Physical };
                let shape = match rng.below(10) {
                    0 => circle(center, rng.range(100.0, 700.0)),
                    1 => {
                        let half = v(rng.range(10.0, 900.0), rng.range(10.0, 900.0));
                        Shape::Rect(Rect { min: center - half, max: center + half })
                    }
                    2 => Shape::Capsule {
                        from: center,
                        to: rng.in_circle(center, 1500.0),
                        radius: rng.range(10.0, 500.0),
                    },
                    _ => circle(center, ROBOT),
                };
                map.add(shape, kind);
            }

            let mut memory = Memory::new(Rng::stream(seed, 1));
            if rng.below(2) == 0 {
                memory.waypoint = Some(area.nearest_inside(rng.in_circle(start, 3000.0)));
            }
            if rng.below(2) == 0 {
                memory.nearest_free = Some(rng.in_circle(start, 1500.0));
            }
            let velocity = if rng.below(4) == 0 { Vec2::ZERO } else { rng.in_circle(Vec2::ZERO, 3500.0) };
            let profile = match rng.below(12) {
                0 => Profile { speed: 900.0, accel: 4000.0 },
                1 => Profile { speed: 1500.0, accel: 1000.0 },
                2 => Profile { speed: 4500.0, accel: 6000.0 },
                3 => Profile { speed: 200.0, accel: 300.0 },
                4 => Profile { speed: 0.0, accel: 4000.0 },
                _ => NORMAL,
            };
            let mut cfg = cfg();
            if rng.below(4) == 0 {
                cfg.rings = 1 + rng.below(8);
                cfg.points_per_ring = 4 + rng.below(29);
                cfg.lookahead = Duration::from_millis(500 + rng.below(5000) as i64);
                cfg.chain_step = Duration::from_millis(50 + rng.below(500) as i64);
                cfg.nearest_free.random_samples = rng.below(200);
            }
            Self { map, memory, start, velocity, target, profile, cfg }
        }

        fn run(&mut self, plan: PlanFn) -> Plan {
            let Self { map, memory, start, velocity, target, profile, cfg } = self;
            plan(map, memory, &query(*start, *velocity, *target, *profile), cfg)
        }
    }

    #[test]
    fn a_field_of_no_sensible_size_does_not_make_the_search_long() {
        // A kilometre of field, all of it inside one obstacle.
        let area = Rect { min: Vec2::splat(-1e6), max: Vec2::splat(1e6) };
        let mut map = Map::new(area, 90.0, &TraceCfg::default());
        map.add(Shape::Circle(Circle::new(Vec2::ZERO, 1e7)), Kind::Physical);
        let cfg = NearestFreeCfg::default();
        let mut memory = Memory::new(Rng::new(1));
        let mut rng = memory.rng;
        assert_eq!(nearest_free(&map, &mut memory, Vec2::ZERO, 0.0, 90.0, &cfg), Vec2::ZERO);
        // One random number a ring, two a random point.
        for _ in 0..MAX_SEARCH_RINGS as u32 + 2 * cfg.random_samples {
            rng.next_u64();
        }
        assert_eq!(memory.rng, rng);
    }

    type PlanFn = fn(&Map, &mut Memory, &Query, &PlannerCfg) -> Plan;

    /// The proof that dropping detours early does not change the answer.
    #[test]
    fn agrees_with_the_full_search() {
        let (mut detours, mut kept, mut from_inside, mut stuck, mut dropped) = (0, 0, 0, 0, 0);
        let mut plans = 0;
        for_seeds(6000, |seed| {
            let mut scene = Scene::random(seed);
            let mut reference = Scene { cfg: scene.cfg, ..scene };
            let inside = scene.map.blocked(scene.start, 0.0, Mask::All);
            // The second time from the memory the first one left.
            for _ in 0..2 {
                plans += 1;
                let last = scene.memory.waypoint;
                let (got, expected) = (scene.run(plan), reference.run(plan_unpruned));
                let waypoint_bits = |plan: &Plan| plan.waypoint.to_array().map(f32::to_bits);
                assert_eq!(waypoint_bits(&got), waypoint_bits(&expected));
                assert_eq!(got.detour, expected.detour);
                assert_eq!(bits(&scene.memory), bits(&reference.memory));
                assert!(got.stats.trajectories <= expected.stats.trajectories);
                assert!(got.stats.traces <= expected.stats.traces);

                let detour = got.detour.is_some();
                detours += detour as u32;
                kept += (detour && last == Some(got.waypoint)) as u32;
                from_inside += (detour && inside) as u32;
                stuck += (!detour && got.stats.candidates > 0) as u32;
                dropped += got.stats.dropped;
            }
        });
        println!(
            "{detours} detours, {kept} kept, {from_inside} from inside, {stuck} stuck, {dropped} dropped"
        );
        // Every case was met, unless only one seed was run.
        if plans > 10_000 {
            assert!(detours > 5000 && kept > 2000 && from_inside > 1000 && stuck > 100 && dropped > 50_000);
        }
    }

    #[test]
    fn the_bound_is_below_every_detour() {
        for_seeds(20_000, |seed| {
            let mut scene = Scene::random(seed);
            let mut rng = Rng::stream(seed, 2);
            // Close to the target the time is most sensitive to rounding.
            if rng.below(3) == 0 {
                scene.start = rng.in_circle(scene.target, 20.0);
                scene.velocity *= 0.1 * rng.f32();
            }
            let Scene { map, start, velocity, target, profile, .. } = scene;
            let map = Map::new(map.area(), ROBOT, &TraceCfg::default());
            let (mask, lookahead, chain_step) = (Mask::All, 3.0, 0.2);
            let search = Search { map: &map, mask, start, velocity, target, profile, lookahead, chain_step };
            let bounds = Bounds::new(&search);
            let point = if rng.below(4) == 0 { target } else { rng.in_circle(start, 3000.0) };
            let first = bang_bang(start, velocity, point, profile);
            let cut = rng.range(0.0, 1.1) * first.duration();
            let second = bang_bang(first.pos(cut), first.vel(cut), target, profile);
            let duration = Chained { first, second, cut }.duration();
            for step in 0..=10 {
                let t = (cut * step as f32 / 10.0).min(cut);
                let bound = t + bounds.time_to_target(first.pos(t), first.vel(t));
                assert!(bound <= duration, "{bound} at {t} of {cut}, but it takes {duration}");
            }
        });
    }

    #[test]
    fn the_same_inputs_give_the_same_plan() {
        for_seeds(200, |seed| {
            let (mut a, mut b) = (Scene::random(seed), Scene::random(seed));
            assert_eq!(a.run(plan), b.run(plan));
            assert_eq!(bits(&a.memory), bits(&b.memory));
        });
    }

    #[test]
    fn drives_through_a_crowd_without_touching_it() {
        for_seeds(60, |seed| {
            let mut rng = Rng::new(seed);
            let (start, target) =
                (v(-4000.0, rng.range(-1500.0, 1500.0)), v(4000.0, rng.range(-1500.0, 1500.0)));
            let mut robots = Vec::new();
            let count = 15 + rng.below(6) as usize;
            while robots.len() < count {
                let robot = rng.in_rect(v(-3000.0, -2500.0), v(3000.0, 2500.0));
                // Robots do not overlap.
                if robots.iter().all(|other: &Vec2| other.distance(robot) > 2.0 * ROBOT) {
                    robots.push(robot);
                }
            }
            let map = with_robots(&robots);
            let mut memory = Memory::new(Rng::stream(seed, 1));

            const DT: f32 = 0.01;
            let (mut pos, mut vel) = (start, Vec2::ZERO);
            let (mut closest, mut arrived) = (f32::MAX, None);
            for tick in 0..1000 {
                let plan = plan(&map, &mut memory, &query(pos, vel, target, NORMAL), &cfg());
                vel = bang_bang(pos, vel, plan.waypoint, NORMAL).vel(DT);
                let next = pos + vel * DT;
                for &robot in &robots {
                    closest = closest.min(Segment::new(pos, next).distance(robot));
                }
                pos = next;
                if pos.distance(target) < 10.0 && vel.length() < 50.0 {
                    arrived = Some(tick as f32 * DT);
                    break;
                }
            }
            // The straight way takes 3.3 s.
            let time = arrived.expect("it arrives");
            assert!(time < 5.0, "{time} s");
            assert!(closest > 2.0 * ROBOT - 5.0, "{closest} mm between the centres");
        });
    }
}
