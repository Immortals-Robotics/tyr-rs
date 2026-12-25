//! Skills that put the robot behind the ball and kick it.

use base::ball;
use base::geom::Line;
use base::msg::{BallState, Kick};
use base::{Angle, Duration, Vec2, Vec3};
use config::Config as ConfigDerive;
use nav::BallKeepOut;
use nav::traj::Profile;
use record::{Color, Style, draw};

use crate::ctx::{Ctx, Me};
use crate::know::open_angle::{self, CenterFilter};
use crate::order::Order;

#[derive(ConfigDerive, Clone, Copy, PartialEq, Debug)]
pub struct Cfg {
    /// How far ahead of the plan the robot aims for the ball when it goes to kick it
    #[config(default = Duration::from_millis(200), range = Duration::ZERO..=Duration::from_secs(1))]
    pub prediction: Duration,
    /// The kick is armed when the robot faces the kick's direction at least this well
    #[config(default = Angle::from_deg(3.0), range = 0.5..=30.0, step = 0.5)]
    pub max_angle_error: Angle,
    /// The dribbler runs while the ball is closer to the kicker than this
    #[config(default = 200.0, unit = "mm", range = 0.0..=1000.0, step = 10.0)]
    pub dribble_distance: f32,
    /// Surface speed of the dribbler near the ball
    #[config(default = 2000.0, unit = "mm/s", range = 0.0..=10000.0, step = 100.0)]
    pub dribble_speed: f32,
    /// Force of the dribbler near the ball
    #[config(default = 1.0, unit = "N", range = 0.0..=10.0, step = 0.1)]
    pub dribble_force: f32,
    /// One-touch: the share of the ball's sideways speed that friction at the kicker leaves
    #[config(default = 0.4, range = 0.0..=1.0, step = 0.01)]
    pub one_touch_friction: f32,
    /// One-touch: the share of the ball's speed that it keeps by bouncing off the kicker
    #[config(default = 0.14, range = 0.0..=1.0, step = 0.01)]
    pub one_touch_bounce: f32,
    /// One-touch: the speed the kicker adds when the kick itself has none, as for a chip
    #[config(default = 4000.0, unit = "mm/s", range = 500.0..=8000.0, step = 100.0)]
    pub one_touch_kick_speed: f32,
}

/// Closer to the ball than this, robots are no longer kept apart by more than their size, mm.
const CLOSE_TO_BALL: f32 = 500.0;
/// The robot is on top of the predicted ball, mm: it is pushing it and has to be faster.
const ON_THE_BALL: f32 = 30.0;
/// How much the distance behind the ball grows or shrinks with how far round the ball the
/// robot still has to go, mm.
const ROUND_THE_BALL: f32 = 120.0;

/// Get behind the ball and kick it in the direction `angle`. `keeper` is for the
/// goalkeeper, which may enter our penalty area and keeps facing the ball.
pub fn kick_ball(ctx: &Ctx<'_>, me: &Me, angle: Angle, kick: Kick, keeper: bool, order: &mut Order) {
    let cfg = &ctx.cfg.skills.kick;
    let (base_gap, max_push) = if keeper { (70.0, 200.0) } else { (50.0, 300.0) };
    let ball = ctx.ball_in(cfg.prediction).position.truncate();
    let direction = angle.to_vec();
    let to_ball = ball - me.position;

    // 1 straight behind the ball, 0 beside it, -1 on the side it is kicked to.
    let behind = direction.dot(to_ball.normalize_or_zero()).clamp(-1.0, 1.0);
    // Wide on the way round, and negative once behind it, so that the robot drives in.
    let gap = base_gap + ROUND_THE_BALL * (2.0 * ((1.0 - behind) / 2.0).sqrt() - 1.0);
    let distance = ctx.robot_radius() + gap;

    // Within that distance the target moves ahead through the ball.
    let axial = direction.dot(to_ball);
    let push = max_push * behind.max(0.0) * smooth_step(1.0 - axial / distance);
    let target = ball + direction * (push - distance);

    let profiles = &ctx.cfg.profiles;
    let profile = if to_ball.length() < ON_THE_BALL { profiles.fast } else { profiles.normal };
    let drive = order.go(target, profile);
    drive.ball = BallKeepOut::AtLeast { radius: gap.max(0.0) };
    drive.enter_own_penalty_area = keeper;
    if ctx.game.running() && me.position.distance(ctx.ball_pos()) < CLOSE_TO_BALL {
        drive.exact_margins = true;
        drive.no_brake = true;
    }

    if keeper {
        order.look_at(me, ball);
    } else {
        order.face = angle;
    }
    dribble_near_ball(ctx, me, ball, order);
    if me.angle.distance(angle) < cfg.max_angle_error.abs_rad() && ball_in_front(ctx, me, direction) {
        order.kick = kick;
    }

    draw::circle(ball, 50.0, Style::outline(Color::BLUE, 10.0));
    draw::arrow(ball, ball + direction * 300.0, Color::RED);
}

/// Redirect a ball that is rolling towards the robot without stopping it. With a `target`
/// the ball is sent there; without one it goes into the widest gap of the opponent's goal,
/// and `filter` smooths where that is.
pub fn one_touch(
    ctx: &Ctx<'_>,
    me: &Me,
    filter: &mut CenterFilter,
    target: Option<Vec2>,
    kick: Kick,
    order: &mut Order,
) {
    let cfg = &ctx.cfg.skills.kick;
    let ball = ctx.ball_pos();
    // Where the ball's centre is when it touches the middle of the kicker.
    let reach = me.front + ctx.ball_radius();

    let aim = target.unwrap_or(ctx.field.opp_goal());
    let path = Line::along(ball, ctx.ball_vel());
    let on_path = |kicker: Vec2| path.map_or(ball, |path| path.closest_point(kicker));

    // Roughly where the ball is met, to aim from.
    let meet = on_path(me.position + (aim - me.position).normalize_or_zero() * reach);
    let to_target = match target {
        Some(target) => Angle::from_vec(target - meet),
        None => filter.add(open_angle::to_goal(ctx, meet, Some(me.id)).center),
    };
    let kick_speed = match kick {
        Kick::Flat { speed } => speed,
        Kick::Chip { .. } | Kick::None => cfg.one_touch_kick_speed,
    };
    order.face = redirect_facing(cfg, ctx.ball_vel(), kick_speed, to_target);
    // The robot moves the shortest way that puts its kicker, turned as it will be, into the
    // ball's path. Once it is there this is where it stands, so it waits at rest.
    let meet = on_path(me.position + order.face.to_vec() * reach);
    order.go(meet - order.face.to_vec() * reach, ctx.cfg.profiles.fast);
    // The ball stays at the kicker for an instant only: waiting for the angle would miss it.
    order.kick = kick;

    draw::arrow(meet, meet + to_target.to_vec() * 500.0, Color::PINK);
}

/// The ball's velocity after it hit the kicker of a robot that faces `facing`. The kicker
/// adds its speed straight ahead, the ball bounces a little, and it keeps some of its speed
/// along the kicker's surface.
fn redirected(cfg: &Cfg, incoming: Vec2, kick_speed: f32, facing: Angle) -> Vec2 {
    let ahead = facing.to_vec();
    let along = ahead.perp();
    let bounced = incoming - 2.0 * incoming.dot(ahead) * ahead;
    kick_speed * ahead + cfg.one_touch_friction * incoming.dot(along) * along + cfg.one_touch_bounce * bounced
}

/// Where a robot has to face so that a ball coming in with `incoming` leaves in the
/// direction `to_target`.
fn redirect_facing(cfg: &Cfg, incoming: Vec2, kick_speed: f32, to_target: Angle) -> Angle {
    /// Halvings of at most half a turn: down to far less than a robot can hold.
    const STEPS: usize = 16;
    if incoming.length() < 1.0 {
        return to_target;
    }
    // The ball drifts on in its old direction. So facing the target sends it past the target
    // on the far side, and facing the ball sends it back where it came from. The answer is
    // in between.
    let to_ball = Angle::from_vec(-incoming);
    let side = (to_ball - to_target).rad().signum();
    let (mut near_target, mut near_ball) = (0.0, 1.0);
    for _ in 0..STEPS {
        let middle = (near_target + near_ball) / 2.0;
        let leaves = redirected(cfg, incoming, kick_speed, to_target.lerp(to_ball, middle));
        if (Angle::from_vec(leaves) - to_target).rad() * side < 0.0 {
            near_target = middle;
        } else {
            near_ball = middle;
        }
    }
    to_target.lerp(to_ball, near_target)
}

/// From this much misalignment on, a robot that turns with the ball drives its whole offset
/// to the outside of the turn. [`turn_and_shoot`] leaves the turn to [`kick_ball`] below it.
const ALIGNED_DEG: f32 = 8.0;

/// The speed of a flat kick that would roll `distance` before it stops, by the ball model,
/// and `most` when even that is too little.
pub fn speed_to_roll(ctx: &Ctx<'_>, distance: f32, most: f32) -> f32 {
    let rolls = |speed: f32| {
        let kicked = BallState { velocity: Vec3::new(speed, 0.0, 0.0), ..BallState::default() };
        ball::rest_position(&kicked, &ctx.world.ball_model).x
    };
    if rolls(most) <= distance {
        return most;
    }
    // The distance grows with the speed, so halving finds it: to a millimetre per second.
    let (mut low, mut high) = (0.0, most);
    for _ in 0..14 {
        let middle = 0.5 * (low + high);
        if rolls(middle) < distance {
            low = middle;
        } else {
            high = middle;
        }
    }
    high
}

/// Take the ball on the dribbler, turn with it until the robot faces `angle`, then kick.
pub fn turn_and_shoot(ctx: &Ctx<'_>, me: &Me, angle: Angle, kick: Kick, order: &mut Order) {
    let turn = angle - me.angle;
    if turn.deg().abs() < ALIGNED_DEG {
        kick_ball(ctx, me, angle, kick, false, order);
        return;
    }
    turn_with_ball(ctx, me, turn, ctx.cfg.profiles.fast, order);
    dribble_near_ball(ctx, me, ctx.ball_pos(), order);
}

/// Go round the ball while pointing at it, until robot and ball line up in the direction
/// `direction`. The dribbler stays off.
pub fn dribble_to(ctx: &Ctx<'_>, me: &Me, direction: Angle, order: &mut Order) {
    let to_ball = Angle::from_vec(ball_or_kicker(ctx, me) - me.position);
    turn_with_ball(ctx, me, direction - to_ball, ctx.cfg.profiles.normal, order);
}

/// The last step of circling the ball: drive into it and kick. `away_from` is the direction
/// from the kick's target to the ball, so the robot faces the opposite way.
pub fn circle_kick(ctx: &Ctx<'_>, away_from: Angle, kick: Kick, order: &mut Order) {
    order.face = away_from.opposite();
    order.kick = kick;
    order.go(ctx.ball_pos(), ctx.cfg.profiles.calm);
}

/// Drive round the ball in a tight arc, a little of `turn` at a time.
fn turn_with_ball(ctx: &Ctx<'_>, me: &Me, turn: Angle, profile: Profile, order: &mut Order) {
    /// How far ahead of the direction to the ball the robot steers. More turns tighter.
    const MAX_STEER_DEG: f32 = 15.0;
    /// Room between the robot's hull and the ball's centre, mm.
    const GAP: f32 = 20.0;
    let ball = ball_or_kicker(ctx, me);
    let to_ball = Angle::from_vec(ball - me.position);
    let heading = to_ball + Angle::from_deg(turn.deg().clamp(-MAX_STEER_DEG, MAX_STEER_DEG));

    // Behind the ball, and to the outside of the turn so that the robot wraps round it. The
    // offset fades out with the turn, or it would jump from side to side at the end.
    let ahead = heading.to_vec();
    let outside = -ahead.perp() * (turn.deg() / ALIGNED_DEG).clamp(-1.0, 1.0);
    let radius = ctx.robot_radius();
    let drive = order.go(ball - ahead * (radius + GAP) + outside * (radius / 2.0), profile);
    drive.exact_margins = true;
    drive.no_brake = true;
    order.face = heading;
    draw::arrow(ball, ball + ahead * 300.0, Color::GREEN);
}

/// The ball, or the front of the robot when the ball is predicted inside the robot or just
/// behind it. That is what latency does to a ball that is being pushed.
fn ball_or_kicker(ctx: &Ctx<'_>, me: &Me) -> Vec2 {
    let radius = ctx.robot_radius();
    let to_ball = ctx.ball_pos() - me.position;
    let front = me.angle.to_vec();
    let distance = to_ball.length();
    let inside = distance < 0.8 * radius;
    let just_behind = distance < 1.5 * radius && front.dot(to_ball) < 0.0;
    if inside || just_behind { me.position + front * radius } else { ctx.ball_pos() }
}

/// The robot is behind the ball for a kick in `direction`, roughly enough that a ball it
/// touches is one it can kick there.
fn ball_in_front(ctx: &Ctx<'_>, me: &Me, direction: Vec2) -> bool {
    let to_ball = ctx.ball_pos() - me.position;
    let radius = ctx.robot_radius();
    // A ball predicted inside the robot is really at its kicker, late in the prediction.
    let inside = to_ball.length() < radius;
    me.has_ball || inside || (direction.dot(to_ball) > 0.0 && direction.perp_dot(to_ball).abs() < radius)
}

/// Run the dribbler while `ball` is near the place in front of the kicker.
fn dribble_near_ball(ctx: &Ctx<'_>, me: &Me, ball: Vec2, order: &mut Order) {
    let cfg = &ctx.cfg.skills.kick;
    let held = me.kicker() + me.angle.to_vec() * ctx.ball_radius();
    if held.distance(ball) < cfg.dribble_distance {
        order.dribble(cfg.dribble_speed, cfg.dribble_force);
    }
}

/// From 0 to 1 with no jump in slope at either end.
fn smooth_step(x: f32) -> f32 {
    let x = x.clamp(0.0, 1.0);
    x * x * (3.0 - 2.0 * x)
}

#[cfg(test)]
mod tests {
    use base::math::{PI, TAU};
    use base::rng::Rng;
    use nav::{Move, Request};
    use testkit::assert_close;

    use super::*;
    use crate::testing::Scene;

    const SHOT: Kick = Kick::Flat { speed: 6000.0 };

    fn drive(order: &Order) -> Move {
        match order.drive {
            Request::Move(drive) => drive,
            Request::Brake { .. } => panic!("the robot is not told to move"),
        }
    }

    /// Robot 1 at `position` facing `angle`, with the ball at `ball`.
    fn scene(position: Vec2, angle: Angle, ball: Vec2, velocity: Vec2) -> Scene {
        let mut scene = Scene::new();
        scene.us(1, position.x, position.y).angle = angle;
        scene.ball(ball, velocity);
        scene
    }

    fn kicked(position: Vec2, facing: Angle, angle: Angle, keeper: bool) -> Order {
        let scene = scene(position, facing, Vec2::ZERO, Vec2::ZERO);
        let me = scene.me(1);
        let mut order = Order::new(&me);
        kick_ball(&scene.ctx(), &me, angle, SHOT, keeper, &mut order);
        order
    }

    fn any_angle(rng: &mut Rng) -> Angle {
        Angle::from_rad(rng.range(-PI, PI))
    }

    #[test]
    fn the_robot_goes_behind_the_ball() {
        let mut rng = Rng::new(1);
        for case in 0..500 {
            let angle = any_angle(&mut rng);
            let position = any_angle(&mut rng).to_vec() * rng.range(300.0, 3000.0);
            for keeper in [false, true] {
                let order = kicked(position, angle, angle, keeper);
                let target = drive(&order).target;
                let ahead = angle.to_vec();
                assert!(ahead.dot(target) < 0.0, "case {case}: {target} is not behind the ball");
                assert_close!(ahead.perp_dot(target), 0.0, 0.1, "case {case}: off the kick's line");
                assert_eq!(drive(&order).enter_own_penalty_area, keeper);
            }
        }
    }

    #[test]
    fn the_kick_is_armed_only_behind_the_ball_and_facing_the_target() {
        for degrees in [0.0, 70.0, 180.0, -130.0] {
            let angle = Angle::from_deg(degrees);
            let (ahead, left) = (angle.to_vec(), angle.to_vec().perp());
            let off = Angle::from_deg(5.0);
            assert_eq!(kicked(-ahead * 97.0, angle, angle, false).kick, SHOT, "right behind");
            assert_eq!(kicked(-ahead * 97.0, angle, angle, true).kick, SHOT, "the keeper right behind");
            assert_eq!(kicked(-ahead * 97.0, angle + off, angle, false).kick, Kick::None, "badly aimed");
            assert_eq!(kicked(-ahead * 97.0, angle.opposite(), angle, false).kick, Kick::None);
            assert_eq!(kicked(ahead * 150.0, angle, angle, false).kick, Kick::None, "in front of it");
            assert_eq!(kicked(left * 150.0, angle, angle, false).kick, Kick::None, "beside it");
        }
    }

    #[test]
    fn a_redirected_ball_goes_to_the_target() {
        // Facing the target itself, as with a ball at rest, misses by more than ten degrees.
        let mut rng = Rng::new(2);
        let cfg = crate::Config::default().skills.kick;
        for case in 0..500 {
            let to_target = any_angle(&mut rng);
            let from = to_target + Angle::from_deg(rng.range(-80.0, 80.0));
            let incoming = -from.to_vec() * rng.range(500.0, 5000.0);
            let speed = rng.range(3000.0, 6500.0);
            let facing = redirect_facing(&cfg, incoming, speed, to_target);
            assert!(facing.is_between(to_target, from, 1e-3), "case {case}: {facing} {to_target} {from}");
            let leaves = Angle::from_vec(redirected(&cfg, incoming, speed, facing));
            assert!(leaves.distance(to_target) < 0.002, "case {case}: {leaves}, wanted {to_target}");
        }
        let across = Vec2::new(-1000.0, 3000.0);
        let naive = Angle::from_vec(redirected(&cfg, across, 6000.0, Angle::ZERO));
        assert!(naive.deg() > 10.0);
        assert_eq!(redirect_facing(&cfg, Vec2::ZERO, 6000.0, Angle::ZERO), Angle::ZERO);
    }

    #[test]
    fn a_one_touch_at_a_target_sends_the_ball_there_and_waits_at_rest() {
        let mut rng = Rng::new(5);
        for case in 0..200 {
            // A ball crossing in front of the robot, and a target well off its line.
            let ball = Vec2::new(rng.range(2000.0, 5000.0), rng.range(-300.0, 300.0));
            let velocity = Vec2::new(-rng.range(1500.0, 4000.0), 0.0);
            let target = Vec2::new(rng.range(-1000.0, 3000.0), rng.range(2500.0, 4000.0));
            let speed = 6000.0;
            let mut position = Vec2::new(rng.range(-100.0, 100.0), rng.range(-100.0, 100.0));
            let mut order = Order::new(&scene(position, Angle::ZERO, ball, velocity).me(1));
            // The robot does as it is told, twice: the second order must be the first.
            for step in 0..2 {
                let scene = scene(position, Angle::ZERO, ball, velocity);
                let me = scene.me(1);
                order = Order::new(&me);
                let kick = Kick::Flat { speed };
                one_touch(&scene.ctx(), &me, &mut CenterFilter::default(), Some(target), kick, &mut order);
                let stand = order.target().expect("a one-touch drives");
                if step == 1 {
                    assert!(stand.distance(position) < 1.0, "case {case}: the place moves on to {stand}");
                }
                position = stand;
            }
            let cfg = &crate::Config::default().skills.kick;
            let scene = scene(position, Angle::ZERO, ball, velocity);
            let meet = position + order.face.to_vec() * (scene.me(1).front + scene.ctx().ball_radius());
            let leaves = Angle::from_vec(redirected(cfg, velocity, speed, order.face));
            let wanted = Angle::from_vec(target - meet);
            assert!(
                leaves.distance(wanted) < Angle::from_deg(1.0).rad(),
                "case {case}: {leaves}, not {wanted}"
            );
            // Facing the target would let the ball's own speed carry it wide.
            assert!(order.face.distance(wanted) > Angle::from_deg(2.0).rad(), "case {case}");
        }
    }

    #[test]
    fn a_one_touch_meets_the_ball_with_the_middle_of_the_kicker() {
        let mut rng = Rng::new(3);
        for case in 0..200 {
            let ball = Vec2::new(rng.range(500.0, 3000.0), rng.range(-2000.0, 2000.0));
            let velocity = (-ball).normalize() * 3000.0;
            let position = Vec2::new(rng.range(-100.0, 100.0), rng.range(-100.0, 100.0));
            let scene = scene(position, Angle::ZERO, ball, velocity);
            let me = scene.me(1);
            for target in [None, Some(Vec2::new(5000.0, 800.0))] {
                let mut order = Order::new(&me);
                one_touch(&scene.ctx(), &me, &mut CenterFilter::default(), target, SHOT, &mut order);
                let held =
                    drive(&order).target + order.face.to_vec() * (me.front + scene.ctx().ball_radius());
                let path = Line::along(ball, velocity).unwrap();
                assert!(path.distance(held) < 0.5, "case {case}: {held} is off the ball's path");
                assert_eq!(order.kick, SHOT);
                let aim = Angle::from_vec(target.unwrap_or(Vec2::new(6000.0, 0.0)) - held);
                let back = Angle::from_vec(-velocity);
                assert!(order.face.is_between(aim, back, 0.01), "case {case}: {order:?}");
            }
        }
    }

    #[test]
    fn turning_with_the_ball_ends_behind_it_without_a_jump() {
        let target = |degrees: f32| {
            let scene = scene(Vec2::new(-111.0, 0.0), Angle::ZERO, Vec2::ZERO, Vec2::ZERO);
            let me = scene.me(1);
            let mut order = Order::new(&me);
            dribble_to(&scene.ctx(), &me, Angle::from_deg(degrees), &mut order);
            (drive(&order).target, order.face)
        };
        let (left, right) = (target(0.1).0, target(-0.1).0);
        assert!(left.distance(right) < 5.0, "{left} {right}: jumps when the turn changes sign");
        // To turn left the robot goes to the right of the ball and heads left.
        let (position, face) = target(90.0);
        assert!(position.x < 0.0 && position.y < 0.0 && face.deg() > 0.0, "{position} {face}");
    }

    #[test]
    fn everything_mirrors() {
        let mut rng = Rng::new(4);
        let mut point = |reach: f32| Vec2::new(rng.range(-reach, reach), rng.range(-reach, reach));
        let flip = Vec2::new(1.0, -1.0);
        for case in 0..300 {
            let (position, ball, velocity) = (point(1000.0), point(1000.0), point(2000.0));
            let (facing, angle) = (Angle::from_vec(point(1.0)), Angle::from_vec(point(1.0)));
            let aim = point(5000.0);
            let run = |side: f32| {
                let m = Vec2::new(1.0, side);
                let turned = |angle: Angle| Angle::from_rad(angle.rad() * side);
                let scene = scene(position * m, turned(facing), ball * m, velocity * m);
                let (ctx, me) = (scene.ctx(), scene.me(1));
                let mut orders = [Order::new(&me); 5];
                kick_ball(&ctx, &me, turned(angle), SHOT, false, &mut orders[0]);
                kick_ball(&ctx, &me, turned(angle), SHOT, true, &mut orders[1]);
                turn_and_shoot(&ctx, &me, turned(angle), SHOT, &mut orders[2]);
                dribble_to(&ctx, &me, turned(angle), &mut orders[3]);
                let mut filter = CenterFilter::default();
                one_touch(&ctx, &me, &mut filter, Some(aim * m), SHOT, &mut orders[4]);
                orders
            };
            for (skill, (a, b)) in run(1.0).iter().zip(&run(-1.0)).enumerate() {
                let (a_target, b_target) = (drive(a).target, drive(b).target * flip);
                assert!(a_target.distance(b_target) < 0.5, "case {case}, skill {skill}: {a:?} {b:?}");
                let faces = (a.face + b.face).rad();
                assert!(faces.abs() < 1e-3 || faces.abs() > TAU - 1e-3, "case {case}, skill {skill}");
                assert_eq!(a.kick, b.kick, "case {case}, skill {skill}");
            }
        }
    }
}
