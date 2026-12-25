//! Which opponents are worth marking, and what marking one costs.

use base::{Angle, FixedVec, MAX_ROBOTS, Record, RobotId, Vec2};

use crate::ctx::{Ctx, Me, reach_time};
use crate::tactics::toward;

/// An opponent closer to the ball than this is on it: the attacker and the defenders deal
/// with it, not a marker.
const ON_BALL_DISTANCE: f32 = 500.0;
/// Only opponents deeper in our half than this are marked.
const MIN_DEPTH: f32 = 1000.0;
/// How far ahead a marker looks at its opponent, seconds: about the time it takes to get a
/// robot going.
const MARK_LEAD: f32 = 0.3;

/// An opponent that could score if it got the ball.
#[derive(Record, Clone, Copy, PartialEq, Debug, Default)]
#[repr(C)]
pub struct Threat {
    pub opponent: RobotId,
    /// From 0 to 1.
    pub score: f32,
}

/// The opponents worth marking, the most dangerous first.
pub fn update(ctx: &Ctx<'_>) -> FixedVec<Threat, MAX_ROBOTS> {
    let ball = ctx.ball_pos();
    let posts = ctx.field.own_goal_posts();
    let keeper = ctx.their_keeper();
    let mut threats = FixedVec::new();
    for (opponent, robot) in ctx.opp().iter() {
        let position = robot.position;
        if Some(opponent) == keeper || position.distance(ball) < ON_BALL_DISTANCE || position.x > -MIN_DEPTH {
            continue;
        }
        // Holds a whole team.
        let _ = threats.push(Threat { opponent, score: shot_score(ball, position, posts) });
    }
    threats.as_mut_slice().sort_unstable_by(|a: &Threat, b: &Threat| {
        b.score.total_cmp(&a.score).then(a.opponent.index().cmp(&b.opponent.index()))
    });
    threats
}

/// What it costs `me` to mark `opponent`: the seconds until it stands between the opponent and
/// our goal. `None` when the opponent is gone.
pub fn mark_cost(ctx: &Ctx<'_>, me: &Me, opponent: RobotId) -> Option<f32> {
    let robot = ctx.opp().get(opponent)?;
    let soon = robot.position + robot.velocity * MARK_LEAD;
    let target = toward(soon, ctx.field.own_goal(), ctx.cfg.tactics.mark_distance);
    Some(reach_time(me.position, me.velocity, target, ctx.cfg.profiles.normal))
}

/// How good `from` is for a robot that is passed the ball there and shoots at the goal
/// between `posts`, from 0 to 1. Good is near the goal, with a wide view of it, and neither
/// so near the ball that the pass is pointless nor so far that it does not arrive.
pub fn shot_score(ball: Vec2, from: Vec2, posts: [Vec2; 2]) -> f32 {
    /// Up to here from the goal every distance is as good.
    const NEAR_GOAL: f32 = 3000.0;
    /// Up to here from the ball a pass gets better with its length.
    const SHORT_PASS: f32 = 2000.0;
    /// From here on it gets worse again.
    const LONG_PASS: f32 = 6000.0;
    /// The goal does not have to look wider than this, in degrees.
    const WIDE_GOAL: f32 = 15.0;

    let goal = posts[0].midpoint(posts[1]);
    let beyond_near = (from.distance(goal) - NEAR_GOAL).max(0.0);
    let goal_distance = (1.0 - (beyond_near / NEAR_GOAL).sqrt()).max(0.0);

    let pass = from.distance(ball);
    let ball_distance = if pass < SHORT_PASS {
        (pass / SHORT_PASS) * (pass / SHORT_PASS)
    } else {
        (1.0 - (pass - LONG_PASS) / LONG_PASS).clamp(0.0, 1.0)
    };

    let view = Angle::from_vec(posts[0] - from).distance(Angle::from_vec(posts[1] - from));
    let open_angle = (view.to_degrees() / WIDE_GOAL).min(1.0);

    (ball_distance * goal_distance).min(open_angle)
}

#[cfg(test)]
mod tests {
    use base::rng::Rng;
    use testkit::{assert_close, for_seeds};

    use super::*;
    use crate::testing::{Scene, THEM, id};

    #[test]
    fn who_is_not_worth_marking() {
        let mut scene = Scene::new();
        scene.ball(Vec2::new(-2000.0, 2000.0), Vec2::ZERO);
        scene.them(0, -4000.0, 0.0);
        scene.world.referee.goalkeepers[THEM.index()] = Some(id(0));
        scene.them(1, -2100.0, 2000.0); // On the ball.
        scene.them(2, -900.0, -1000.0); // Not deep enough.
        scene.them(3, 3000.0, 0.0); // In its own half.
        scene.them(4, -3500.0, -1500.0);
        let threats = update(&scene.ctx());
        assert_eq!(threats.len(), 1);
        assert_eq!(threats[0].opponent, id(4));
        // Without a named keeper nobody is left out for being one.
        scene.world.referee.goalkeepers[THEM.index()] = None;
        assert_eq!(update(&scene.ctx()).len(), 2);
    }

    #[test]
    fn the_most_dangerous_comes_first_also_in_a_mirror() {
        for_seeds(100, |seed| {
            let mut rng = Rng::new(seed);
            let (mut scene, mut mirrored) = (Scene::new(), Scene::new());
            let ball = rng.in_rect(Vec2::new(-6000.0, -4500.0), Vec2::new(6000.0, 4500.0));
            scene.ball(ball, Vec2::ZERO);
            mirrored.ball(Vec2::new(ball.x, -ball.y), Vec2::ZERO);
            for robot in 0..11 {
                let at = rng.in_rect(Vec2::new(-6000.0, -4500.0), Vec2::new(0.0, 4500.0));
                scene.them(robot, at.x, at.y);
                mirrored.them(robot, at.x, -at.y);
            }
            let threats = update(&scene.ctx());
            let scores = threats.iter().map(|threat| threat.score);
            assert!(scores.clone().all(|score| (0.0..=1.0).contains(&score)), "seed {seed}");
            assert!(scores.is_sorted_by(|a, b| a >= b), "seed {seed}");
            for threat in update(&mirrored.ctx()).iter() {
                let same = threats.iter().find(|other| other.opponent == threat.opponent);
                assert_close!(same.expect("in both").score, threat.score, 1e-4);
            }
        });
    }

    #[test]
    fn marking_costs_the_time_to_get_there() {
        let mut scene = Scene::new();
        scene.them(4, -3000.0, 1000.0);
        scene.us(1, -2500.0, 1000.0);
        scene.us(2, 1000.0, 1000.0);
        let cost = |robot| mark_cost(&scene.ctx(), &scene.me(robot), id(4)).expect("it is there");
        assert!(cost(1) < cost(2));
        // More than four metres at 3.3 m/s, with the time to speed up and to brake.
        assert!(cost(2) > 4000.0 / 3300.0, "{}", cost(2));
        assert_eq!(mark_cost(&scene.ctx(), &scene.me(1), id(5)), None);
    }
}
