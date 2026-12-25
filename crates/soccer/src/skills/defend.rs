//! Skills that keep the ball or an opponent away from our goal.

use base::field::FieldGeometry;
use base::math::PI;
use base::msg::Kick;
use base::{Angle, Duration, RobotId, Vec2};
use config::Config as ConfigDerive;
use nav::traj::Profile;
use nav::{BallKeepOut, Move};

use crate::ctx::{Ctx, Me};
use crate::know::kicker_opp;
use crate::order::Order;
use crate::tactics::toward;

#[derive(ConfigDerive, Clone, Copy, PartialEq, Debug)]
pub struct Cfg {
    /// Distance from the ball to the edge of the robot that stands in the way of their free
    /// kick or kickoff. The rules ask for 500 mm
    #[config(default = 700.0, unit = "mm", range = 520.0..=2000.0, step = 10.0)]
    pub wall_distance: f32,
    /// How far ahead a marking robot looks at the opponent it marks
    #[config(default = Duration::from_millis(150), range = Duration::ZERO..=Duration::from_secs(1))]
    pub mark_prediction: Duration,
    /// Guard the goal at the edge of our penalty area, wherever the opponent is. Off, the
    /// robot stands next to the opponent
    #[config(default = true)]
    pub mark_at_penalty_area: bool,
    /// How far from our penalty area the centre of a robot stays that marks or stands in the
    /// wall
    #[config(default = 100.0, unit = "mm", range = 90.0..=1000.0, step = 10.0)]
    pub penalty_area_margin: f32,
}

/// An opponent this close to the ball is the one that takes the kick, mm.
const KICKER_DISTANCE: f32 = 500.0;

/// Stand in the way of their free kick or kickoff: on the line from the kicker through the
/// ball, on the side of our goal. With nobody at the ball, between the ball and our goal. At
/// their `kickoff` the robot stays in our half.
pub fn defence_wall(ctx: &Ctx<'_>, me: &Me, kickoff: bool, order: &mut Order) {
    order.look_at(me, ctx.ball_pos());
    order.go(wall_target(ctx, kickoff), ctx.cfg.profiles.normal);
}

fn wall_target(ctx: &Ctx<'_>, kickoff: bool) -> Vec2 {
    /// Steps in which the wall swings back towards the goal when it would be off the field.
    const STEPS: i32 = 30;
    let cfg = &ctx.cfg.skills.defend;
    let ball = ctx.ball_pos();
    let radius = ctx.robot_radius();
    let to_goal = Angle::from_vec(ctx.field.own_goal() - ball);
    let shot = kicker_opp(ctx, KICKER_DISTANCE)
        .and_then(|id| ctx.opp().get(id))
        .and_then(|kicker| (ball - kicker.position).try_normalize());
    // How far from our goal the kicker aims, in radians.
    let aside = shot.map_or(0.0, |shot| (Angle::from_vec(shot) - to_goal).rad());
    // A kicker that has yet to walk round the ball points away from our goal, and nobody is
    // needed there. Folding the angle back keeps the wall on our side without a jump.
    let aside = if aside.abs() > PI / 2.0 { PI.copysign(aside) - aside } else { aside };

    let at = |aside: f32| {
        ball + (to_goal + Angle::from_rad(aside)).to_vec() * (cfg.wall_distance.max(500.0) + radius)
    };
    let inside = ctx.field.playing_area(0.0);
    let mut target = (0..STEPS)
        .map(|step| at(aside * (1.0 - step as f32 / STEPS as f32)))
        .find(|target| inside.contains(*target))
        .unwrap_or(at(0.0));
    if kickoff {
        target.x = target.x.min(-radius);
    }
    clear_of_penalty_area(ctx.field, target, cfg.penalty_area_margin)
}

/// Throw the robot into the ball's way at `target`, facing the ball, with the kicker armed
/// so that the ball is cleared when it arrives. The returned move is there to switch
/// obstacles off or on.
pub fn dive<'o>(
    ctx: &Ctx<'_>,
    me: &Me,
    target: Vec2,
    profile: Profile,
    kick: Kick,
    order: &'o mut Order,
) -> &'o mut Move {
    order.look_at(me, ctx.ball_pos());
    order.kick = kick;
    order.go(target, profile)
}

/// Stand `distance` mm from `opponent` on its way to the ball, to take a pass away.
pub fn mark_to_ball(ctx: &Ctx<'_>, me: &Me, opponent: RobotId, distance: f32, order: &mut Order) {
    let Some(opponent) = predicted(ctx, opponent) else { return };
    let target = part_way(opponent, ctx.ball_pos(), distance);
    let margin = ctx.cfg.skills.defend.penalty_area_margin;
    mark(ctx, me, clear_of_penalty_area(ctx.field, target, margin), order);
}

/// Take a shot of `opponent` away: stand on its way to our goal, at the edge of our penalty
/// area or, if so configured, `distance` mm from it.
pub fn mark_to_goal(ctx: &Ctx<'_>, me: &Me, opponent: RobotId, distance: f32, order: &mut Order) {
    let cfg = &ctx.cfg.skills.defend;
    let Some(opponent) = predicted(ctx, opponent) else { return };
    let target = if cfg.mark_at_penalty_area {
        penalty_area_edge(ctx.field, opponent, cfg.penalty_area_margin)
    } else {
        let target = part_way(opponent, ctx.field.own_goal(), distance);
        clear_of_penalty_area(ctx.field, target, cfg.penalty_area_margin)
    };
    mark(ctx, me, target, order);
}

fn mark(ctx: &Ctx<'_>, me: &Me, target: Vec2, order: &mut Order) {
    order.look_at(me, ctx.ball_pos());
    order.go(target, ctx.cfg.profiles.normal).ball = BallKeepOut::Full;
}

/// Where the opponent is about to be, on the field. `None` once it has left.
fn predicted(ctx: &Ctx<'_>, opponent: RobotId) -> Option<Vec2> {
    let robot = ctx.opp().get(opponent)?;
    let ahead = ctx.cfg.skills.defend.mark_prediction.as_secs_f32();
    Some(ctx.field.playing_area(0.0).nearest_inside(robot.position + robot.velocity * ahead))
}

/// The point `distance` mm from `from` on the way to `to`, and never past `to`.
fn part_way(from: Vec2, to: Vec2, distance: f32) -> Vec2 {
    toward(from, to, distance.min(from.distance(to)))
}

/// `point`, or the nearest place to it on the field and `margin` outside our penalty area,
/// seen from our goal.
fn clear_of_penalty_area(field: &FieldGeometry, point: Vec2, margin: f32) -> Vec2 {
    let point = field.playing_area(0.0).nearest_inside(point);
    if field.own_penalty_area(margin, 0.0).contains(point) {
        penalty_area_edge(field, point, margin)
    } else {
        point
    }
}

/// Where the way from the middle of our goal to `point` leaves our penalty area grown by
/// `margin`. `point` is on the field.
fn penalty_area_edge(field: &FieldGeometry, point: Vec2, margin: f32) -> Vec2 {
    let goal = field.own_goal();
    let out = (point - goal).try_normalize().unwrap_or(Vec2::X);
    let reach = field.own_penalty_area(margin, 0.0).max - goal;
    // Parallel to a side, that side is infinitely far away.
    goal + out * (reach.x / out.x.abs()).min(reach.y / out.y.abs())
}

#[cfg(test)]
mod tests {
    use base::geom::Segment;
    use base::msg::GameState;
    use base::rng::Rng;
    use testkit::assert_close;

    use super::*;
    use crate::testing::{Scene, THEM, id};

    fn target(scene: &Scene, skill: impl Fn(&Ctx<'_>, &Me, &mut Order)) -> Vec2 {
        let me = scene.me(1);
        let mut order = Order::new(&me);
        skill(&scene.ctx(), &me, &mut order);
        order.target().expect("the robot moves")
    }

    fn to_goal(scene: &Scene) -> Vec2 {
        target(scene, |ctx, me, order| mark_to_goal(ctx, me, id(4), 220.0, order))
    }

    fn to_ball(scene: &Scene) -> Vec2 {
        target(scene, |ctx, me, order| mark_to_ball(ctx, me, id(4), 220.0, order))
    }

    fn wall(scene: &Scene, kickoff: bool) -> Vec2 {
        target(scene, |ctx, me, order| defence_wall(ctx, me, kickoff, order))
    }

    /// Their robot 4 and the ball, ours out of the way.
    fn scene(opponent: Vec2, ball: Vec2) -> Scene {
        let mut scene = Scene::new();
        scene.us(1, 100.0, 4000.0);
        scene.them(4, opponent.x, opponent.y);
        scene.ball(ball, Vec2::ZERO);
        scene
    }

    fn on_field(rng: &mut Rng) -> Vec2 {
        Vec2::new(rng.range(-6000.0, 6000.0), rng.range(-4500.0, 4500.0))
    }

    /// On the field and with the whole robot outside our penalty area.
    fn assert_allowed(scene: &Scene, target: Vec2) {
        let field = &scene.world.field;
        assert!(field.playing_area(0.1).contains(target), "{target} is off the field");
        let distance = field.own_penalty_area(0.0, 0.0).distance(target);
        assert!(distance >= 90.0, "{target} is in our penalty area");
    }

    #[test]
    fn markers_stand_between_the_opponent_and_what_it_wants() {
        let mut rng = Rng::new(1);
        for case in 0..1000 {
            let (opponent, ball) = (on_field(&mut rng), on_field(&mut rng));
            let mut scene = scene(opponent, ball);
            let goal = scene.world.field.own_goal();
            let area = scene.world.field.own_penalty_area(100.0, 0.0);

            let edge = to_goal(&scene);
            assert_allowed(&scene, edge);
            assert_close!(area.distance(edge), 0.0, 0.1, "case {case}: not at the edge");
            if !area.contains(opponent) {
                let way = Segment::new(opponent, goal);
                assert!(way.distance(edge) < 0.1, "case {case}: {edge} is not in the way of {opponent}");
            }

            scene.cfg.skills.defend.mark_at_penalty_area = false;
            for (target, wanted) in [(to_goal(&scene), goal), (to_ball(&scene), ball)] {
                assert_allowed(&scene, target);
                let ideal = opponent + (wanted - opponent).normalize() * 220.0;
                if opponent.distance(wanted) > 220.0 && !area.contains(ideal) {
                    assert!(target.distance(ideal) < 0.1, "case {case}: {target} {ideal}");
                }
            }
        }
    }

    #[test]
    fn a_marker_does_not_stand_behind_the_ball() {
        let (opponent, ball) = (Vec2::new(1000.0, 500.0), Vec2::new(1100.0, 500.0));
        assert_eq!(to_ball(&scene(opponent, ball)), ball);
    }

    #[test]
    fn a_marker_looks_ahead() {
        let mut scene = scene(Vec2::ZERO, Vec2::new(2000.0, 0.0));
        scene.them(4, 0.0, 0.0).velocity = Vec2::new(1000.0, 0.0);
        assert_close!(to_ball(&scene).x, 370.0, 0.1);
    }

    #[test]
    fn the_wall_is_far_enough_and_on_our_side_of_the_ball() {
        let mut rng = Rng::new(2);
        let mut cases = 0;
        while cases < 1000 {
            let ball = on_field(&mut rng);
            let kicker = ball + Angle::from_rad(rng.range(-PI, PI)).to_vec() * 120.0;
            let mut scene = scene(kicker, ball);
            // A free kick is never nearer to our penalty area.
            if scene.world.field.own_penalty_area(1000.0, 0.0).contains(ball) {
                continue;
            }
            cases += 1;
            scene.game(GameState::FreeKick { team: THEM });
            let goal = scene.world.field.own_goal();
            let target = wall(&scene, false);
            assert_allowed(&scene, target);
            assert!(target.distance(ball) >= 590.0, "case {cases}: {target} is too close to {ball}");
            let toward_goal = (target - ball).dot(goal - ball);
            assert!(toward_goal > -1.0, "case {cases}: {target} is behind {ball}");

            scene.world.robots[THEM.index()].remove(id(4));
            let way = Segment::new(ball, goal);
            assert!(way.distance(wall(&scene, false)) < 0.1, "case {cases}: not between ball and goal");
        }
    }

    #[test]
    fn the_wall_blocks_the_kickers_line() {
        // The kicker aims down and towards our goal, with nothing but the wall in the way.
        let scene = scene(Vec2::new(100.0, 1100.0), Vec2::new(0.0, 1000.0));
        let shot = Segment::new(Vec2::new(0.0, 1000.0), Vec2::new(-2000.0, -1000.0));
        assert!(shot.distance(wall(&scene, false)) < 0.1);
    }

    #[test]
    fn at_the_kickoff_the_wall_stays_in_our_half() {
        let mut rng = Rng::new(3);
        for _ in 0..500 {
            let kicker = Angle::from_rad(rng.range(-PI, PI)).to_vec() * 150.0;
            let mut scene = scene(kicker, Vec2::ZERO);
            scene.game(GameState::Kickoff { team: THEM, ready: true });
            let target = wall(&scene, true);
            assert!(target.x <= -90.0, "{target} is not in our half");
            assert!(target.length() >= 590.0, "{target} touches the centre circle");
        }
    }

    #[test]
    fn everything_mirrors() {
        let mut rng = Rng::new(4);
        for case in 0..500 {
            let (opponent, ball) = (on_field(&mut rng), on_field(&mut rng));
            let kicker = ball + (opponent - ball).normalize() * 200.0;
            let run = |side: f32| {
                let m = Vec2::new(1.0, side);
                let marking = scene(opponent * m, ball * m);
                let walling = scene(kicker * m, ball * m);
                [to_goal(&marking), to_ball(&marking), wall(&walling, false), wall(&walling, true)]
            };
            for (a, b) in run(1.0).iter().zip(run(-1.0)) {
                assert!(a.distance(b * Vec2::new(1.0, -1.0)) < 0.5, "case {case}: {a} {b}");
            }
        }
    }
}
