//! The widest gap between the robots as seen from a point towards the opponent's goal.

use base::geom::{Line, Segment};
use base::{Angle, FixedVec, MAX_ROBOTS, Record, Ring, RobotId, Vec2, math, numeric};

use crate::ctx::Ctx;

/// How far inside each post the goal mouth ends: a ball aimed closer hits the post. A little
/// more than the radius of the ball.
const POST_CLEARANCE: f32 = 25.0;

/// A gap to shoot through.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct OpenAngle {
    /// The direction of the middle of the gap. Of the whole target when it is covered.
    pub center: Angle,
    /// How wide the gap is, in radians. Zero when the target is covered.
    pub width: f32,
}

/// The widest gap towards the opponent's goal as seen from `from`. `ignore` is the robot of
/// ours that shoots, which does not block its own shot.
pub fn to_goal(ctx: &Ctx<'_>, from: Vec2, ignore: Option<RobotId>) -> OpenAngle {
    let [low, high] = ctx.field.opp_goal_posts();
    let clearance = Vec2::new(0.0, POST_CLEARANCE);
    to_segment(ctx, from, Segment::new(low + clearance, high - clearance), ignore)
}

/// The widest gap towards any point of `target` as seen from `from`. Robots beyond the target
/// are not in the way.
pub fn to_segment(ctx: &Ctx<'_>, from: Vec2, target: Segment, ignore: Option<RobotId>) -> OpenAngle {
    let radius = ctx.robot_radius();
    let start = Angle::from_vec(target.start - from);
    let end = Angle::from_vec(target.end - from);
    let center = start.midpoint(end);
    let half = start.distance(end) / 2.0;

    let target_line = target.line();
    // Whether no part of the robot is on the same side of the target as `from`.
    let beyond = |line: Line, robot: Vec2| {
        let side = line.signed_distance(from).signum();
        line.signed_distance(robot) * side <= -radius
    };

    // What each robot covers, as rotations from `center`.
    let mut covered: FixedVec<(f32, f32), { 2 * MAX_ROBOTS }> = FixedVec::new();
    let own = ctx.own().iter().filter(|(id, _)| Some(*id) != ignore);
    for (_, robot) in own.chain(ctx.opp().iter()) {
        if target_line.is_some_and(|line| beyond(line, robot.position)) {
            continue;
        }
        let to_robot = robot.position - from;
        let distance = to_robot.length();
        // Between the two tangents to the robot. From a point inside the robot, everything on
        // the robot's side is covered.
        let reach = math::asin((radius / distance.max(radius)).min(1.0));
        // A robot right on `from` has no direction, and covers the target.
        let middle = if to_robot == Vec2::ZERO { 0.0 } else { (Angle::from_vec(to_robot) - center).rad() };
        // Holds every robot there can be.
        let _ = covered.push((middle - reach, middle + reach));
    }
    covered.as_mut_slice().sort_unstable_by(|a, b| a.0.total_cmp(&b.0));

    // From one end of the target to the other: a gap lies between what is covered so far and
    // the start of the next robot.
    let mut best = (0.0, 0.0);
    let mut free_from = -half;
    for (from, to) in covered.iter().copied().chain([(half, half)]) {
        let gap = (free_from, from.min(half));
        if gap.1 - gap.0 > best.1 - best.0 {
            best = gap;
        }
        free_from = free_from.max(to);
    }
    OpenAngle { center: center + Angle::from_rad((best.0 + best.1) / 2.0), width: best.1 - best.0 }
}

/// Smooths the middle of the gap over the last ticks, so that a robot aiming at it does not
/// follow every flicker. Whoever aims keeps one, and feeds it from one place only.
#[derive(Record, Clone, Copy, PartialEq, Debug, Default)]
#[repr(C)]
pub struct CenterFilter {
    samples: Ring<Angle, 10>,
}

impl CenterFilter {
    /// Adds this tick's middle and gives the smoothed one: the median of the last ten, which
    /// is a direction that was really free, never one between two gaps.
    pub fn add(&mut self, center: Angle) -> Angle {
        // What drops out of the window is no longer of interest.
        let _ = self.samples.push(center);
        numeric::median::median_angle(&self.samples).unwrap_or(center)
    }
}

#[cfg(test)]
mod tests {
    use base::geom::Circle;
    use base::rng::Rng;
    use testkit::{assert_close, for_seeds};

    use super::*;
    use crate::testing::{Scene, id};

    /// The ends of the goal mouth a ball fits through, division A.
    const MOUTH: [Vec2; 2] = [Vec2::new(6000.0, -875.0), Vec2::new(6000.0, 875.0)];

    /// How wide the mouth looks from `from`, by the law of cosines.
    fn mouth_width(from: Vec2) -> f32 {
        let [a, b] = MOUTH.map(|post| (post - from).normalize());
        math::acos(a.dot(b))
    }

    #[test]
    fn an_empty_field_leaves_the_whole_mouth() {
        let scene = Scene::new();
        for from in [Vec2::ZERO, Vec2::new(5500.0, 3000.0), Vec2::new(-2000.0, -4000.0)] {
            let open = to_goal(&scene.ctx(), from, None);
            assert_close!(open.width, mouth_width(from), 1e-3);
            // As far from one post as from the other, also from the wing.
            for post in MOUTH {
                assert_close!(open.center.distance(Angle::from_vec(post - from)), open.width / 2.0, 1e-4);
            }
        }
    }

    #[test]
    fn the_wider_side_of_a_blocker_wins() {
        let mut scene = Scene::new();
        scene.them(3, 4500.0, 100.0);
        let from = Vec2::new(3000.0, 0.0);
        let open = to_goal(&scene.ctx(), from, None);
        // From the lower post to the lower tangent of the blocker.
        let blocker = Vec2::new(1500.0, 100.0);
        let edge = math::atan2(100.0, 1500.0) - math::asin(90.0 / blocker.length());
        let post = math::atan2(-875.0, 3000.0);
        assert_close!(open.width, edge - post, 1e-4);
        assert_close!(open.center.rad(), (edge + post) / 2.0, 1e-4);
    }

    #[test]
    fn a_robot_covers_everything_between_its_tangents() {
        // 100 mm away the tangents are 64° off the middle, not the 42° of atan(90 / 100).
        let mut scene = Scene::new();
        let from = Vec2::new(5000.0, 0.0);
        let robot = from + Angle::from_deg(30.0).to_vec() * 100.0;
        scene.them(0, robot.x, robot.y);
        let open = to_goal(&scene.ctx(), from, None);
        let tangent = 30.0 - math::asin(0.9).to_degrees();
        let post = math::atan2(-875.0, 1000.0).to_degrees();
        assert_close!(open.width.to_degrees(), tangent - post, 1e-2);
    }

    #[test]
    fn robots_that_are_not_in_the_way() {
        let mut scene = Scene::new();
        let from = Vec2::new(3000.0, 0.0);
        let free = to_goal(&scene.ctx(), from, None);
        scene.us(1, 3040.0, 0.0); // The shooter itself.
        scene.them(1, 2800.0, 0.0); // Behind it.
        scene.them(2, 2950.0, 0.0); // Behind it and on top of the ball.
        scene.them(4, 6300.0, 0.0); // Parked behind the goal.
        assert_eq!(to_goal(&scene.ctx(), from, Some(id(1))), free);
        // The keeper on its line is in the way.
        scene.them(5, 6050.0, 0.0);
        assert!(to_goal(&scene.ctx(), from, Some(id(1))).width < free.width / 2.0);
    }

    #[test]
    fn a_covered_goal_has_no_gap() {
        let mut scene = Scene::new();
        let from = Vec2::new(-1000.0, 0.0);
        scene.them(0, -850.0, 0.0);
        let open = to_goal(&scene.ctx(), from, None);
        assert_eq!(open.width, 0.0);
        assert_close!(open.center.rad(), 0.0, 1e-5);
        // A robot right on the point leaves nothing either.
        scene.them(0, -1000.0, 0.0);
        assert_eq!(to_goal(&scene.ctx(), from, None).width, 0.0);
    }

    #[test]
    fn the_gap_is_free_the_widest_and_the_same_in_a_mirror() {
        for_seeds(300, |seed| {
            let mut rng = Rng::new(seed);
            let from = rng.in_rect(Vec2::new(-5000.0, -4000.0), Vec2::new(5500.0, 4000.0));
            let (mut scene, mut mirrored) = (Scene::new(), Scene::new());
            let mut robots: FixedVec<Vec2, 12> = FixedVec::new();
            for robot in 0..12 {
                let at = if robot < 2 {
                    from + Angle::from_rad(rng.range(-3.0, 3.0)).to_vec() * rng.range(100.0, 400.0)
                } else {
                    rng.in_rect(Vec2::new(-6000.0, -4500.0), Vec2::new(6000.0, 4500.0))
                };
                // From inside a robot no ray is free, which is not what is asked here.
                let at = Circle::new(from, 100.0).nearest_outside(at);
                assert!(robots.push(at));
                scene.them(robot, at.x, at.y);
                mirrored.them(robot, at.x, -at.y);
            }
            let open = to_goal(&scene.ctx(), from, None);
            let flipped = to_goal(&mirrored.ctx(), Vec2::new(from.x, -from.y), None);
            assert_close!(open.width, flipped.width, 1e-4);

            // A hair less than the radius. Close to a robot, that moves its tangent by up to 0.003 rad.
            let blocked = |direction: Angle| {
                let way = Segment::new(from, from + direction.to_vec() * 20_000.0);
                robots.iter().any(|robot| way.distance(*robot) < 89.9)
            };
            const RAYS: i32 = 400;
            let [low, high] = MOUTH.map(|post| Angle::from_vec(post - from));
            let step = low.distance(high) / RAYS as f32;
            let (mut run, mut widest) = (0, 0);
            for ray in 0..=RAYS {
                let direction = low + Angle::from_rad(step * ray as f32);
                let inside = open.center.distance(direction) < open.width / 2.0 - 1e-3;
                assert!(!(inside && blocked(direction)), "seed {seed}: {direction} is blocked");
                run = if blocked(direction) { 0 } else { run + 1 };
                widest = widest.max(run);
            }
            assert!(open.width >= (widest - 1) as f32 * step - 6e-3, "seed {seed}: a wider gap exists");
        });
    }

    #[test]
    fn the_filter_ignores_a_flicker() {
        let mut filter = CenterFilter::default();
        assert_eq!(filter.add(Angle::from_deg(10.0)), Angle::from_deg(10.0));
        for _ in 0..5 {
            filter.add(Angle::from_deg(10.0));
        }
        assert_close!(filter.add(Angle::from_deg(-20.0)).deg(), 10.0, 1e-3);
        for _ in 0..10 {
            filter.add(Angle::from_deg(-20.0));
        }
        assert_close!(filter.add(Angle::from_deg(-20.0)).deg(), -20.0, 1e-3);
    }
}
