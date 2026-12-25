//! What a ball does when it runs into a robot.

use base::Vec2;
use base::geom::intersect::{line_circle, line_segment};
use base::geom::{Circle, Line, RobotShape};
use config::Config;

#[derive(Config, Clone, Copy, Debug, PartialEq)]
pub struct CollisionCfg {
    /// Distance from the centre of a robot to its flat front
    #[config(default = 75.0, unit = "mm", range = 0.0..=90.0)]
    pub center_to_front: f32,
    /// The part of its speed towards the robot that a ball loses against the round hull
    #[config(default = 0.6, range = 0.0..=1.0)]
    pub max_hull_loss: f32,
    /// The part of its speed towards the robot that a ball loses against the flat front
    #[config(default = 1.0, range = 0.0..=1.0)]
    pub max_front_loss: f32,
    /// A ball higher than this flies over the robots
    #[config(default = 130.0, unit = "mm", range = 0.0..=1000.0)]
    pub max_height: f32,
}

/// A robot in the ball's way.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Obstacle {
    pub shape: RobotShape,
    /// mm/s.
    pub velocity: Vec2,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Hull,
    Front,
}

/// A ball that is inside a robot, which it cannot be.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Hit {
    /// Where the ball came in, or without a `velocity` the side it is about to leave through.
    pub side: Side,
    /// The ball's velocity after the bounce, mm/s. `None` when there is nothing to bounce: the
    /// ball is already on its way out, or moves along with the robot.
    pub velocity: Option<Vec2>,
}

/// Below this speed relative to the robot, in mm/s, the direction of a ball is noise.
const STILL: f32 = 10.0;

/// Whether a ball at `position` moving at `velocity` has run into `robot`, and how it leaves.
///
/// The ball leaves in the mirrored direction, seen from the robot. It loses speed in
/// proportion to how squarely it hits: a head-on ball loses the full `max_*_loss`, a glancing
/// one nothing.
pub fn collide(
    robot: &Obstacle,
    ball_radius: f32,
    position: Vec2,
    velocity: Vec2,
    cfg: &CollisionCfg,
) -> Option<Hit> {
    // They touch as soon as the ball's centre is a ball radius away from the robot, which is
    // where the bounce below happens. But that is also where a dribbled ball sits, and a few
    // millimetres of noise must not make it bounce, so wait until the centre itself is inside.
    if !robot.shape.contains(position) {
        return None;
    }
    let shape = robot.shape.expanded(ball_radius);
    let relative = velocity - robot.velocity;
    let speed = relative.length();
    let path = Line::along(position, relative).filter(|_| speed >= STILL);
    let Some(path) = path else {
        return Some(Hit { side: nearest_side(shape, position), velocity: None });
    };

    // The path crosses the edge of the convex shape once behind the ball and once ahead.
    let hull = line_circle(path, Circle::new(shape.center, shape.radius));
    let mut entry = (path.project(*hull.first()?), Side::Hull);
    let mut exit = (path.project(*hull.last()?), Side::Hull);
    if let Some(front) = line_segment(path, shape.front_line()) {
        let along = path.project(front);
        *(if along < 0.0 { &mut entry } else { &mut exit }) = (along, Side::Front);
    }

    // A ball cannot come through a robot, so one that is closer to the way out has bounced
    // already, or was kicked, and only its position lags behind.
    if exit.0 < -entry.0 {
        return Some(Hit { side: exit.1, velocity: None });
    }
    let (normal, max_loss) = match entry.1 {
        Side::Front => (shape.angle.to_vec(), cfg.max_front_loss),
        Side::Hull => ((path.at(entry.0) - shape.center).normalize_or_zero(), cfg.max_hull_loss),
    };
    // The cosine of the angle of incidence. Only rounding takes it out of this range.
    let squareness = (-path.dir.dot(normal)).clamp(0.0, 1.0);
    let bounced = relative.reflect(normal) * (1.0 - squareness * max_loss);
    Some(Hit { side: entry.1, velocity: Some(bounced + robot.velocity) })
}

fn nearest_side(shape: RobotShape, inside: Vec2) -> Side {
    let offset = inside - shape.center;
    let to_front = shape.front - shape.angle.to_vec().dot(offset);
    if to_front < shape.radius - offset.length() { Side::Front } else { Side::Hull }
}

#[cfg(test)]
mod tests {
    use super::*;
    use base::Angle;
    use base::geom::Vec2Ext;
    use base::rng::Rng;
    use testkit::{assert_close, for_seeds};

    const BALL_RADIUS: f32 = 21.5;

    fn v(x: f32, y: f32) -> Vec2 {
        Vec2::new(x, y)
    }

    fn cfg(max_hull_loss: f32, max_front_loss: f32) -> CollisionCfg {
        CollisionCfg { max_hull_loss, max_front_loss, ..Default::default() }
    }

    fn robot(velocity: Vec2) -> Obstacle {
        let shape = RobotShape { center: Vec2::ZERO, angle: Angle::ZERO, radius: 90.0, front: 75.0 };
        Obstacle { shape, velocity }
    }

    /// `position`, `velocity` and the result are in the frame of a robot that faces +x.
    /// Checks on the way that nothing depends on where the robot stands, how it is turned, or
    /// on a velocity that the robot and the ball share.
    #[track_caller]
    fn hit(robot: Obstacle, position: Vec2, velocity: Vec2, cfg: &CollisionCfg) -> Option<Hit> {
        let expected = collide(&robot, BALL_RADIUS, position, velocity, cfg);
        for deg in [30.0, 89.9, 90.0, 135.0, 180.0, 270.0, 300.0] {
            let angle = Angle::from_deg(deg);
            let (center, drift) = (v(4000.0, -2500.0), v(700.0, -300.0));
            let placed = Obstacle {
                shape: RobotShape { center, angle, ..robot.shape },
                velocity: robot.velocity.rotated(angle) + drift,
            };
            let position = center + position.rotated(angle);
            let found = collide(&placed, BALL_RADIUS, position, velocity.rotated(angle) + drift, cfg);
            assert_eq!(found.map(|h| h.side), expected.map(|h| h.side), "{deg}°");
            let local = |h: Hit| h.velocity.map(|v| (v - drift).rotated(-angle));
            match (found.and_then(local), expected.and_then(|h| h.velocity)) {
                (Some(a), Some(b)) => assert!(a.distance(b) < 0.5, "{deg}°: {a} instead of {b}"),
                (a, b) => assert_eq!(a, b, "{deg}°"),
            }
        }
        expected
    }

    #[track_caller]
    fn assert_bounce(found: Option<Hit>, side: Side, velocity: Vec2) {
        let found = found.expect("inside the robot");
        assert_eq!(found.side, side);
        let bounced = found.velocity.expect("on its way in");
        assert!(bounced.distance(velocity) < 0.1, "{bounced} instead of {velocity}");
    }

    #[test]
    fn head_on_against_the_front() {
        let (still, inwards) = (robot(Vec2::ZERO), v(-1000.0, 0.0));
        assert_bounce(hit(still, v(74.0, 0.0), inwards, &cfg(0.6, 0.5)), Side::Front, v(500.0, 0.0));
        assert_bounce(hit(still, v(74.0, 0.0), inwards, &cfg(0.6, 0.0)), Side::Front, v(1000.0, 0.0));
        assert_bounce(hit(still, v(74.0, 0.0), inwards, &cfg(0.6, 1.0)), Side::Front, Vec2::ZERO);
    }

    #[test]
    fn slanted_against_the_front() {
        let still = robot(Vec2::ZERO);
        let found = hit(still, v(70.0, 10.0), v(-1000.0, 1000.0), &cfg(0.6, 0.0));
        assert_bounce(found, Side::Front, v(1000.0, 1000.0));
        // cos 45° = 0.7071, so half of that is lost.
        let found = hit(still, v(70.0, 10.0), v(-1000.0, 1000.0), &cfg(0.6, 0.5));
        assert_bounce(found, Side::Front, v(646.447, 646.447));
        let found = hit(still, v(70.0, 10.0), v(-1000.0, -1000.0), &cfg(0.6, 0.5));
        assert_bounce(found, Side::Front, v(646.447, -646.447));
    }

    #[test]
    fn against_the_hull() {
        let (still, cfg) = (robot(Vec2::ZERO), cfg(0.6, 1.0));
        assert_bounce(hit(still, v(-85.0, 0.0), v(1000.0, 0.0), &cfg), Side::Hull, v(-400.0, 0.0));
        assert_bounce(hit(still, v(0.0, 85.0), v(0.0, -1000.0), &cfg), Side::Hull, v(0.0, 400.0));
        assert_bounce(hit(still, v(0.0, -85.0), v(0.0, 1000.0), &cfg), Side::Hull, v(0.0, -400.0));
        // Half a radius off the middle: the normal is 30° off the path, the ball turns by
        // 120° and keeps 1 - 0.6 cos 30° = 0.4804 of its speed.
        let off = 0.5 * (90.0 + BALL_RADIUS);
        let found = hit(still, v(-65.0, off), v(1000.0, 0.0), &cfg);
        assert_bounce(found, Side::Hull, v(-0.5, 0.75_f32.sqrt()) * 480.385);
    }

    #[test]
    fn a_glancing_ball_keeps_its_speed() {
        let still = robot(Vec2::ZERO);
        // Along the front, so gently that it is hardly slowed down or turned.
        let velocity = v(-10.0, 1000.0);
        let found = collide(&still, 0.1, v(74.95, 0.0), velocity, &cfg(1.0, 1.0));
        let bounced = found.unwrap().velocity.unwrap();
        assert_close!(bounced.length(), 990.05, 0.1);
        assert!(bounced.x > 0.0);
    }

    #[test]
    fn a_moving_robot() {
        let cfg = cfg(0.6, 0.5);
        // Robot and ball run into each other.
        let found = hit(robot(v(500.0, 0.0)), v(74.0, 0.0), v(-1000.0, 0.0), &cfg);
        assert_bounce(found, Side::Front, v(1250.0, 0.0));
        // The robot runs into a ball that lies still.
        let found = hit(robot(v(2000.0, 0.0)), v(70.0, 5.0), Vec2::ZERO, &cfg);
        assert_bounce(found, Side::Front, v(3000.0, 0.0));
        // The ball flees from the robot, but too slowly.
        let found = hit(robot(v(2000.0, 0.0)), v(70.0, 5.0), v(1000.0, 0.0), &cfg);
        assert_bounce(found, Side::Front, v(2500.0, 0.0));
        // With a full loss the front takes the ball along.
        let found = hit(robot(v(500.0, 0.0)), v(74.0, 0.0), v(-1000.0, 0.0), &self::cfg(0.6, 1.0));
        assert_bounce(found, Side::Front, v(500.0, 0.0));
    }

    #[test]
    fn a_ball_on_its_way_out_is_left_alone() {
        let cfg = CollisionCfg::default();
        let still = robot(Vec2::ZERO);
        let leaving = |side| Some(Hit { side, velocity: None });
        // TyrSharp takes these for balls that came in at the far side and turns them back:
        // the first one to (-1300, 0).
        assert_eq!(hit(still, v(30.0, 0.0), v(3250.0, 0.0), &cfg), leaving(Side::Front));
        assert_eq!(hit(still, v(-30.0, 0.0), v(-3250.0, 0.0), &cfg), leaving(Side::Hull));
        // A kick while the robot drives forwards.
        assert_eq!(hit(robot(v(1000.0, 0.0)), v(70.0, 5.0), v(6000.0, 0.0), &cfg), leaving(Side::Front));
    }

    #[test]
    fn a_ball_that_moves_along_with_the_robot() {
        let cfg = CollisionCfg::default();
        let along = |side| Some(Hit { side, velocity: None });
        for velocity in [Vec2::ZERO, v(1500.0, -400.0)] {
            let robot = robot(velocity);
            assert_eq!(hit(robot, v(74.0, 0.0), velocity, &cfg), along(Side::Front));
            assert_eq!(hit(robot, v(-80.0, 0.0), velocity, &cfg), along(Side::Hull));
            assert_eq!(hit(robot, v(0.0, 80.0), velocity + v(3.0, 3.0), &cfg), along(Side::Hull));
            assert_eq!(hit(robot, Vec2::ZERO, velocity, &cfg), along(Side::Front), "at the centre");
        }
    }

    #[test]
    fn a_ball_at_the_centre() {
        let (still, cfg) = (robot(Vec2::ZERO), cfg(0.6, 0.5));
        assert_bounce(hit(still, Vec2::ZERO, v(-1000.0, 0.0), &cfg), Side::Front, v(500.0, 0.0));
        let found = hit(still, Vec2::ZERO, v(1000.0, 0.0), &cfg);
        assert_eq!(found, Some(Hit { side: Side::Front, velocity: None }));
    }

    #[test]
    fn only_a_centre_inside_the_robot_counts() {
        let (still, cfg) = (robot(Vec2::ZERO), CollisionCfg::default());
        for touching in [v(75.5, 0.0), v(-90.5, 0.0), v(0.0, 90.5), v(74.0, 60.0), v(500.0, 0.0)] {
            assert_eq!(hit(still, touching, -touching * 10.0, &cfg), None, "{touching}");
        }
        assert_eq!(collide(&still, BALL_RADIUS, Vec2::NAN, v(1000.0, 0.0), &cfg), None);
    }

    #[test]
    fn front_or_hull_at_the_corner() {
        let (still, cfg) = (robot(Vec2::ZERO), cfg(0.0, 0.0));
        // The ball's centre meets the corner at (96.5, 55.86). Straight back from 0.1 mm on
        // either side of it lie the front and the hull.
        assert_bounce(
            collide(&still, BALL_RADIUS, v(70.0, 55.75), v(-1000.0, 0.0), &cfg),
            Side::Front,
            v(1000.0, 0.0),
        );
        let found = collide(&still, BALL_RADIUS, v(70.0, 55.96), v(-1000.0, 0.0), &cfg).unwrap();
        assert_eq!(found.side, Side::Hull);
        // The hull faces 30.1° away from the front there, so the ball leaves at twice that.
        assert_close!(found.velocity.unwrap().direction().deg(), 60.2, 0.2);
    }

    #[test]
    fn a_round_robot_has_no_front_to_miss() {
        let mut round = robot(Vec2::ZERO);
        round.shape.front = 90.0;
        let found = collide(&round, BALL_RADIUS, v(85.0, 3.0), v(-1000.0, 0.0), &cfg(0.0, 0.0)).unwrap();
        assert!(found.velocity.unwrap().x > 990.0);
    }

    #[test]
    fn random_bounces_lead_out_and_never_speed_up() {
        for_seeds(20_000, |seed| {
            let mut rng = Rng::new(seed);
            let speed_up_to = |rng: &mut Rng, max| rng.in_circle(Vec2::ZERO, max);
            let shape = RobotShape {
                center: rng.in_rect(v(-6000.0, -4500.0), v(6000.0, 4500.0)),
                angle: Angle::from_deg(rng.range(-180.0, 180.0)),
                radius: 90.0,
                front: rng.range(50.0, 90.0),
            };
            let robot = Obstacle { shape, velocity: speed_up_to(&mut rng, 4000.0) };
            let position = rng.in_circle(shape.center, 100.0);
            let velocity = speed_up_to(&mut rng, 8000.0);
            let cfg = cfg(rng.f32(), rng.f32());

            let found = collide(&robot, BALL_RADIUS, position, velocity, &cfg);
            assert_eq!(found.is_some(), shape.contains(position));
            let Some(Hit { side, velocity: Some(bounced) }) = found else {
                return;
            };
            let (before, after) = (velocity - robot.velocity, bounced - robot.velocity);
            assert!(after.length() <= before.length() + 0.01, "{before} became {after}");

            // Walk back to where the ball came in, without the code under test.
            let grown = shape.expanded(BALL_RADIUS);
            let back = -before.normalize();
            let (mut inside, mut outside) = (0.0, 300.0);
            for _ in 0..30 {
                let middle = 0.5 * (inside + outside);
                *(if grown.contains(position + back * middle) { &mut inside } else { &mut outside }) = middle;
            }
            let entry = position + back * inside - shape.center;
            let normal = match side {
                Side::Front => shape.angle.to_vec(),
                Side::Hull => entry.normalize(),
            };
            let edge = match side {
                Side::Front => grown.front,
                Side::Hull => grown.radius,
            };
            assert_close!(entry.dot(normal), edge, 0.05);
            assert!(before.dot(normal) < 1.0, "came in through the {side:?}");
            assert!(after.dot(normal) > -1.0, "points back into the {side:?}");
            // Mirrored: the angle to the surface stays the same.
            if after.length() > 1.0 {
                let (before, after) = (before.normalize(), after.normalize());
                assert_close!(before.dot(normal), -after.dot(normal), 2e-3);
                assert_close!(before.dot(normal.perp()), after.dot(normal.perp()), 2e-3);
            }

            // Still inside in the next frame, the ball does not bounce a second time. Around the
            // middle of the robot, a frame's way in for the fastest balls, the nearer edge can
            // be the wrong one.
            if inside < 80.0 {
                let again = collide(&robot, BALL_RADIUS, position, bounced, &cfg);
                assert!(again.is_some_and(|hit| hit.velocity.is_none()), "{again:?}");
            }
        });
    }
}
