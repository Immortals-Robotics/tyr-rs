//! Geometry of receiving a ball: where the kicker has to be, where the centre then is, and
//! how to keep that point where a robot may stand.

use base::geom::intersect::line_rect;
use base::geom::{Line, Rect, nearest_to};
use base::{Angle, Vec2};
use config::Config as ConfigDerive;

use crate::ctx::{Ctx, Me};

#[derive(ConfigDerive, Clone, Copy, PartialEq, Debug)]
pub struct Cfg {
    /// Distance to keep between the centre of a receiving robot and a penalty area
    #[config(default = 110.0, unit = "mm", range = 0.0..=500.0, step = 10.0)]
    pub penalty_area_margin: f32,
    /// A ball slower than this does not say which way to face to receive it
    #[config(default = 50.0, unit = "mm/s", range = 0.0..=500.0, step = 10.0)]
    pub min_facing_speed: f32,
}

/// How far inside the limit a moved point ends up, so that rounding cannot put it back over.
const CLEARANCE: f32 = 1.0;

/// How far a penalty area reaches behind its goal line when a robot has to leave it. Longer
/// than any field, so that the way out is never through the goal.
const BEHIND_GOAL: f32 = 20_000.0;

/// Closer to the ball than this, the line from a robot to the ball says little about the
/// path of the ball, and the velocity is the better guide.
const NEAR_BALL: f32 = 100.0;

/// The direction to face to take a ball that rolls with `velocity` on the dribbler:
/// against it. `fallback` for a ball that hardly moves.
pub fn facing(cfg: &Cfg, velocity: Vec2, fallback: Angle) -> Angle {
    if velocity.length() < cfg.min_facing_speed { fallback } else { Angle::from_vec(-velocity) }
}

/// From the centre of the robot to the centre of a ball that touches its front, mm.
pub fn ball_offset(ctx: &Ctx<'_>, me: &Me) -> f32 {
    me.front + ctx.ball_radius()
}

/// Where the centre of the robot is when it faces `facing` with the ball at its front.
pub fn center_behind(ctx: &Ctx<'_>, me: &Me, ball: Vec2, facing: Angle) -> Vec2 {
    ball - facing.to_vec() * ball_offset(ctx, me)
}

/// The ball is moving, and in the direction in which `point` lies, however far to the side.
pub fn is_coming_at(ctx: &Ctx<'_>, point: Vec2) -> bool {
    ctx.ball_moving && ctx.ball_vel().dot(point - ctx.ball_pos()) > 0.0
}

/// The closest place to `destination` where the centre of a robot other than the goalkeeper
/// may be: between the walls and out of both penalty areas. Leaves a penalty area along the
/// line to the ball if it can, so that the robot stays in the ball's way. `ball` and
/// `velocity` are those at the moment the robot is there.
pub fn legal_destination(ctx: &Ctx<'_>, destination: Vec2, ball: Vec2, velocity: Vec2) -> Vec2 {
    let bounds = ctx.field.walled_area(ctx.robot_radius());
    let margin = ctx.cfg.know.receive.penalty_area_margin;
    let mut legal = bounds.nearest_inside(destination);
    for area in [
        |ctx: &Ctx<'_>, margin| ctx.field.own_penalty_area(margin, BEHIND_GOAL),
        |ctx: &Ctx<'_>, margin| ctx.field.opp_penalty_area(margin, BEHIND_GOAL),
    ] {
        if !area(ctx, margin).contains(legal) {
            continue;
        }
        let outline = area(ctx, margin + CLEARANCE);
        legal = path_line(&ctx.cfg.know.receive, legal, ball, velocity)
            .and_then(|line| nearest_crossing(line, outline, bounds, legal))
            .unwrap_or_else(|| outline.nearest_outside(legal));
    }
    bounds.nearest_inside(legal)
}

/// The place in `area` from which a robot can best get to a ball that is at `ball` with
/// `velocity`: the ball itself when it is inside, else where its line crosses the edge, else
/// the closest point.
pub fn inside_area(area: Rect, ball: Vec2, velocity: Vec2) -> Vec2 {
    if area.contains(ball) {
        return ball;
    }
    let inner = area.expanded(-CLEARANCE);
    Line::along(ball, velocity)
        .and_then(|line| nearest_crossing(line, inner, area, ball))
        .unwrap_or_else(|| inner.nearest_inside(ball))
}

/// Where `line` crosses the edge of `rect` within `bounds`, the closest to `reference`.
fn nearest_crossing(line: Line, rect: Rect, bounds: Rect, reference: Vec2) -> Option<Vec2> {
    let mut crossings = line_rect(line, rect);
    crossings.retain(|point| bounds.contains(*point));
    nearest_to(reference, crossings.as_slice())
}

/// The line on which a robot at `position` stays in the way of the ball.
fn path_line(cfg: &Cfg, position: Vec2, ball: Vec2, velocity: Vec2) -> Option<Line> {
    if position.distance(ball) > NEAR_BALL || velocity.length() < cfg.min_facing_speed {
        Line::through(position, ball)
    } else {
        Line::along(position, velocity)
    }
}

#[cfg(test)]
mod tests {
    use base::rng::Rng;
    use testkit::{assert_close, for_seeds};

    use super::*;
    use crate::testing::Scene;

    #[test]
    fn a_legal_destination_is_legal() {
        let scene = Scene::new();
        let ctx = scene.ctx();
        let field = ctx.field;
        let bounds = field.walled_area(field.robot_radius);
        for_seeds(3000, |seed| {
            let mut rng = Rng::new(seed);
            let any = Vec2::new(7000.0, 5500.0);
            let (wanted, ball) = (rng.in_rect(-any, any), rng.in_rect(-any, any));
            let velocity = if seed % 4 == 0 { Vec2::ZERO } else { rng.in_circle(Vec2::ZERO, 6000.0) };
            let legal = legal_destination(&ctx, wanted, ball, velocity);
            assert!(bounds.contains(legal), "{legal}");
            // The strip behind the penalty area is the goal and what surrounds it.
            for area in [field.own_penalty_area(110.0, 700.0), field.opp_penalty_area(110.0, 700.0)] {
                assert!(!area.contains(legal), "{wanted} went to {legal}");
            }
            if legal != wanted {
                let again = legal_destination(&ctx, legal, ball, velocity);
                assert_close!(again.distance(legal), 0.0, 1e-3);
            }
        });
    }

    #[test]
    fn leaves_the_penalty_area_in_front_of_the_goal() {
        // The ball rolls into our goal, and the robot is asked to stand close to the goal
        // line. The nearest crossing of the ball's path is the one behind the goal line.
        let scene = Scene::new();
        let (ball, velocity) = (Vec2::new(-5800.0, 0.0), Vec2::new(-3000.0, 0.0));
        let legal = legal_destination(&scene.ctx(), Vec2::new(-5890.0, 0.0), ball, velocity);
        assert_close!(legal.x, -6000.0 + 1800.0 + 111.0, 0.1);
        assert_close!(legal.y, 0.0, 0.1);
    }

    #[test]
    fn stays_in_the_way_when_leaving_the_penalty_area() {
        let scene = Scene::new();
        let velocity = Vec2::new(-2000.0, 1000.0);
        let ball = Vec2::new(-4300.0, 0.0);
        let wanted = ball + velocity.normalize() * 96.0;
        let legal = legal_destination(&scene.ctx(), wanted, ball, velocity);
        assert!(Line::along(ball, velocity).unwrap().distance(legal) < 0.1, "{legal}");
    }
}
