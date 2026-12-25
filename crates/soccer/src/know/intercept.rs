//! Where and when a robot can meet a moving ball.
//!
//! The search walks along the ball's predicted path in small steps of time. At each step it
//! asks where the robot would have to be, how long it takes to get there and rates the
//! answer. The world a tick sees is already predicted to `ctx.now`, for the ball and for the
//! robot, so both clocks start there.

use base::ball::{self, GRAVITY};
use base::geom::Rect;
use base::msg::BallState;
use base::{Angle, Duration, Record, Vec2};
use config::Config as ConfigDerive;
use nav::traj::Profile;

use crate::ctx::{Ctx, Me};
use crate::know::receive;

#[derive(ConfigDerive, Clone, Copy, PartialEq, Debug)]
pub struct Cfg {
    /// A moving ball counts as at rest once it is slower than this
    #[config(default = 100.0, unit = "mm/s", range = 0.0..=1000.0, step = 10.0)]
    pub stop_speed: f32,
    /// A ball at rest counts as moving once it is faster than this
    #[config(default = 250.0, unit = "mm/s", range = 0.0..=1000.0, step = 10.0)]
    pub start_speed: f32,
    /// How far ahead a meeting with the ball is searched
    #[config(default = Duration::from_secs(5), range = Duration::from_millis(500)..=Duration::from_secs(10))]
    pub horizon: Duration,
    /// Step of that search
    #[config(default = Duration::from_millis(50), range = Duration::from_millis(10)..=Duration::from_millis(500))]
    pub step: Duration,
    /// A ball higher than this passes over a robot
    #[config(default = 120.0, unit = "mm", range = 0.0..=150.0, step = 5.0)]
    pub max_height: f32,
    /// A robot that would be there earlier than this before the ball could meet it sooner,
    /// so such a plan is worth less
    #[config(default = Duration::from_millis(300), range = Duration::ZERO..=Duration::from_secs(2))]
    pub spare_time: Duration,
    /// The goalkeeper wants to be there this long before the ball
    #[config(default = Duration::from_secs(1), range = Duration::ZERO..=Duration::from_secs(3))]
    pub keeper_spare_time: Duration,
    /// What meeting the ball at once is worth, in seconds of slack
    #[config(default = 2.0, unit = "s", range = 0.0..=10.0, step = 0.1)]
    pub early_bonus: f32,
    /// The bonus shrinks to nothing for a meeting this far ahead
    #[config(default = Duration::from_secs(2), range = Duration::ZERO..=Duration::from_secs(10))]
    pub early_window: Duration,
    /// What keeping to the previous plan is worth, in seconds of slack
    #[config(default = 0.15, unit = "s", range = 0.0..=2.0, step = 0.05)]
    pub keep_bonus: f32,
    /// A plan this close to the previous one counts as the same
    #[config(default = 150.0, unit = "mm", range = 0.0..=1000.0, step = 10.0)]
    pub keep_distance: f32,
}

/// A way to meet the ball.
#[derive(Record, Clone, Copy, PartialEq, Debug, Default)]
#[repr(C)]
pub struct Plan {
    /// Seconds from now until the ball is there.
    pub time: f32,
    /// How good the plan is; higher is better.
    pub objective: f32,
    /// Seconds the robot is there before the ball. Never negative in a plan that a search
    /// returns.
    pub slack: f32,
    /// The ball at the meeting.
    pub ball: BallState,
    /// Where the centre of the robot has to be.
    pub destination: Vec2,
    pub facing: Angle,
}

/// Whether the ball counts as moving, given whether it did last tick: it starts to above
/// one speed and stops below a lower one.
pub fn ball_moving(cfg: &Cfg, was_moving: bool, ball_speed: f32) -> bool {
    ball_speed >= if was_moving { cfg.stop_speed } else { cfg.start_speed }
}

/// The best way for `me` to meet the ball with its dribbler, driving with `profile`.
/// `fallback_facing` is where to face when the ball's motion does not say. A plan close to
/// `previous` is preferred, so that the robot does not waver between two.
///
/// `None` when the robot cannot be anywhere in the ball's way in time. A ball at rest is met
/// where it lies.
pub fn find_plan(
    ctx: &Ctx<'_>,
    me: &Me,
    fallback_facing: Angle,
    profile: Profile,
    previous: Option<&Plan>,
) -> Option<Plan> {
    let mut search = Search::new(ctx, me, profile, previous, false)?;
    for (time, ball) in samples(ctx) {
        let (at, velocity) = (ball.position.truncate(), ball.velocity.truncate());
        // The velocity of a ball that counts as at rest is noise.
        let facing = if ctx.ball_moving {
            receive::facing(&ctx.cfg.know.receive, velocity, fallback_facing)
        } else {
            fallback_facing
        };
        let wanted = receive::center_behind(ctx, me, at, facing);
        let destination = receive::legal_destination(ctx, wanted, at, velocity);
        if destination == wanted {
            search.consider(time, ball, destination, facing);
        } else {
            let front = destination + facing.to_vec() * receive::ball_offset(ctx, me);
            if let Some((time, ball)) = arrival(ctx, front) {
                search.consider(time, ball, destination, facing);
            }
        }
    }
    search.best
}

/// The best way for the goalkeeper to get its body into the ball's way without leaving
/// `allowed`. `None` when the ball is at rest, or when it does not come through `allowed` or
/// comes too soon.
pub fn find_goalie_plan(
    ctx: &Ctx<'_>,
    me: &Me,
    profile: Profile,
    allowed: Rect,
    previous: Option<&Plan>,
) -> Option<Plan> {
    if !ctx.ball_moving {
        return None;
    }
    let mut search = Search::new(ctx, me, profile, previous, true)?;
    for (mut time, mut ball) in samples(ctx) {
        let at = ball.position.truncate();
        let destination = receive::inside_area(allowed, at, ball.velocity.truncate());
        if destination != at {
            let Some(there) = arrival(ctx, destination) else { continue };
            (time, ball) = there;
        }
        let to_ball = Angle::from_vec(ctx.ball_pos() - destination);
        let facing = receive::facing(&ctx.cfg.know.receive, ball.velocity.truncate(), to_ball);
        search.consider(time, ball, destination, facing);
    }
    search.best
}

/// The ball at each moment at which a robot could meet it: from now, or from the touchdown
/// when it is in a high hop, until it leaves the field, and only while it is low enough.
fn samples(ctx: &Ctx<'_>) -> impl Iterator<Item = (Duration, BallState)> {
    let cfg = &ctx.cfg.know.intercept;
    let step = cfg.step.max(Duration::from_millis(1));
    let height = ctx.ball.position.z;
    let climb = ctx.ball.velocity.z.max(0.0);
    let passes_over = height + climb * climb / (2.0 * GRAVITY) > cfg.max_height;
    let landing = ball::next_touchdown(&ctx.ball, &ctx.world.ball_model).filter(|_| passes_over);
    let start = landing.map_or(Duration::ZERO, |touchdown| touchdown.after);
    // After the first sample they are at whole steps of the clock, so that successive ticks
    // look at the same points of the field instead of points that wander with the ball.
    let into_step = (ctx.now + start).as_nanos().rem_euclid(step.as_nanos());
    let first_step = start + step - Duration::from_nanos(into_step);

    let field = ctx.field.walled_area(0.0);
    core::iter::once(start)
        .chain(core::iter::successors(Some(first_step), move |time| Some(*time + step)))
        .take_while(move |time| *time <= cfg.horizon)
        .map(|time| (time, ctx.ball_in(time)))
        .take_while(move |(_, ball)| field.contains(ball.position.truncate()))
        .filter(|(_, ball)| ball.position.z <= cfg.max_height)
}

/// When the ball comes to `point`, and the ball then. A robot that had to be moved off the
/// spot it was wanted at meets the ball at another time, or not at all: `None` when the ball
/// does not come close enough to touch it.
fn arrival(ctx: &Ctx<'_>, point: Vec2) -> Option<(Duration, BallState)> {
    let max_height = ctx.cfg.know.intercept.max_height;
    let closest = ball::closest_point_on_path(&ctx.ball, &ctx.world.ball_model, point, max_height);
    (closest.position.distance(point) <= ctx.robot_radius())
        .then(|| (closest.after, ctx.ball_in(closest.after)))
}

/// The best plan so far.
struct Search<'a> {
    cfg: &'a Cfg,
    me: &'a Me,
    profile: Profile,
    previous: Option<&'a Plan>,
    keeper: bool,
    best: Option<Plan>,
}

impl<'a> Search<'a> {
    /// `None` for a profile that cannot move.
    fn new(
        ctx: &Ctx<'a>,
        me: &'a Me,
        profile: Profile,
        previous: Option<&'a Plan>,
        keeper: bool,
    ) -> Option<Self> {
        let moves = profile.speed > 0.0 && profile.accel > 0.0;
        moves.then_some(Self { cfg: &ctx.cfg.know.intercept, me, profile, previous, keeper, best: None })
    }

    /// Of two equally good plans the first one stays.
    fn consider(&mut self, time: Duration, ball: BallState, destination: Vec2, facing: Angle) {
        let time = time.as_secs_f32();
        // No trajectory is faster than a straight line at top speed. This spares most of the
        // plans that are too late the search for one.
        let top_speed = self.profile.speed.max(self.me.commanded.length());
        if self.me.position.distance(destination) > top_speed * time {
            return;
        }
        let slack = time - self.me.reach_time(destination, self.profile);
        if slack.is_nan() || slack < 0.0 {
            return;
        }
        let kept = self
            .previous
            .is_some_and(|previous| previous.destination.distance(destination) < self.cfg.keep_distance);
        let objective = objective(self.cfg, self.keeper, time, slack, kept);
        if self.best.is_none_or(|best| objective > best.objective) {
            self.best = Some(Plan { time, objective, slack, ball, destination, facing });
        }
    }
}

/// How good it is to meet the ball in `time` seconds with `slack` to spare. A field player
/// should not wait for a ball it could go and get, so slack counts against it. For the
/// goalkeeper slack is safety. Both prefer to meet the ball early.
fn objective(cfg: &Cfg, keeper: bool, time: f32, slack: f32, kept: bool) -> f32 {
    let (spare, slack_value) = if keeper { (cfg.keeper_spare_time, slack) } else { (cfg.spare_time, -slack) };
    let missing = (spare.as_secs_f32() - slack).max(0.0);
    let window = cfg.early_window.as_secs_f32();
    let early = if time < window { (1.0 - time / window) * cfg.early_bonus } else { 0.0 };
    slack_value - missing + early + if kept { cfg.keep_bonus } else { 0.0 }
}

#[cfg(test)]
mod tests {
    use base::Vec3;
    use base::rng::Rng;
    use testkit::{assert_close, for_seeds};

    use super::*;
    use crate::testing::Scene;

    fn v(x: f32, y: f32) -> Vec2 {
        Vec2::new(x, y)
    }

    fn plan(scene: &Scene, previous: Option<&Plan>) -> Option<Plan> {
        let ctx = scene.ctx();
        let me = scene.me(1);
        find_plan(&ctx, &me, Angle::from_vec(ctx.ball_pos() - me.position), ctx.cfg.profiles.normal, previous)
    }

    fn keeper_plan(scene: &Scene) -> Option<Plan> {
        let ctx = scene.ctx();
        let allowed = ctx.field.own_penalty_area(0.0, 0.0);
        find_goalie_plan(&ctx, &scene.me(1), ctx.cfg.profiles.fast, allowed, None)
    }

    /// The ball is at the meeting when the plan says, the robot is there before it, and the
    /// ball touches it.
    #[track_caller]
    fn check(scene: &Scene, plan: &Plan, profile: Profile, front: f32) {
        let ctx = scene.ctx();
        let ball = ctx.ball_in(Duration::from_secs_f32(plan.time)).position;
        assert_close!(ball.distance(plan.ball.position), 0.0, 0.1);
        assert!(ball.z <= ctx.cfg.know.intercept.max_height, "over the robot at {}", ball.z);
        let reach = scene.me(1).reach_time(plan.destination, profile);
        assert_close!(plan.time - reach, plan.slack, 1e-4);
        assert!(plan.slack >= 0.0, "late: {plan:?}");
        let contact = plan.destination + plan.facing.to_vec() * front;
        assert!(contact.distance(ball.truncate()) <= ctx.robot_radius() + 0.1, "out of reach: {plan:?}");
    }

    #[test]
    fn moving_has_hysteresis() {
        let cfg = Cfg::default();
        assert!(!ball_moving(&cfg, false, 200.0));
        assert!(ball_moving(&cfg, false, 260.0));
        assert!(ball_moving(&cfg, true, 200.0));
        assert!(!ball_moving(&cfg, true, 90.0));
    }

    #[test]
    fn plans_are_true() {
        let mut found = 0;
        for_seeds(2000, |seed| {
            let mut rng = Rng::new(seed);
            let field = v(5900.0, 4400.0);
            let mut scene = Scene::new();
            let robot = rng.in_rect(-field, field);
            scene.us(1, robot.x, robot.y);
            scene.commanded[1] = rng.in_circle(Vec2::ZERO, 2000.0);
            let (ball, velocity) = (rng.in_rect(-field, field), rng.in_circle(Vec2::ZERO, 6000.0));
            if seed % 3 == 0 {
                scene
                    .ball_3d(ball.extend(rng.range(0.0, 400.0)), velocity.extend(rng.range(-3000.0, 4000.0)));
            } else {
                scene.ball(ball, velocity);
            }
            let ctx = scene.ctx();
            if let Some(plan) = plan(&scene, None) {
                found += 1;
                check(&scene, &plan, ctx.cfg.profiles.normal, 75.0 + 21.0);
                assert!(!ctx.field.own_penalty_area(110.0, 700.0).contains(plan.destination), "{plan:?}");
                assert!(!ctx.field.opp_penalty_area(110.0, 700.0).contains(plan.destination), "{plan:?}");
            }
            if let Some(plan) = keeper_plan(&scene) {
                found += 1;
                check(&scene, &plan, ctx.cfg.profiles.fast, 0.0);
                assert!(ctx.field.own_penalty_area(0.0, 0.0).contains(plan.destination), "{plan:?}");
            }
        });
        assert!(found > 300, "only {found} plans");
    }

    #[test]
    fn meets_a_ball_at_rest_where_it_lies() {
        let mut scene = Scene::new();
        scene.us(1, -1500.0, 0.0);
        scene.ball(v(500.0, 0.0), Vec2::ZERO);
        let plan = plan(&scene, None).unwrap();
        assert_close!(plan.ball.position.distance(Vec3::new(500.0, 0.0, 0.0)), 0.0, 1e-3);
        assert_close!(plan.destination.distance(v(500.0 - 96.0, 0.0)), 0.0, 1e-2);
        assert_eq!(plan.facing, Angle::ZERO);
        assert_eq!(keeper_plan(&scene), None);
    }

    #[test]
    fn no_plan_for_a_ball_that_gets_away() {
        let mut scene = Scene::new();
        scene.us(1, -2000.0, 0.0);
        scene.ball(v(0.0, 0.0), v(6500.0, 0.0));
        assert_eq!(plan(&scene, None), None);
    }

    #[test]
    fn a_robot_can_wait_where_a_chip_lands() {
        let mut scene = Scene::new();
        scene.ball_3d(Vec3::ZERO, Vec3::new(2000.0, 0.0, 6000.0));
        let landing = ball::next_touchdown(&scene.ctx().ball, &scene.world.ball_model).unwrap();
        scene.us(1, landing.position.x + 96.0, 0.0);
        let plan = plan(&scene, None).unwrap();
        assert!(plan.slack > 0.45, "{plan:?}");
        assert!(plan.time >= landing.after.as_secs_f32() - 1e-3);
    }

    #[test]
    fn does_not_meet_a_ball_that_bounces_over_the_robot() {
        // The second hop is 220 mm high in the middle, which is the first place on the path
        // where the robot can be in time.
        let mut scene = Scene::new();
        let kick = Vec3::new(3000.0, 0.0, 4430.0);
        scene.ball_3d(Vec3::ZERO, kick);
        let ctx = scene.ctx();
        let touchdown = ball::next_touchdown(&ctx.ball, &ctx.world.ball_model).unwrap();
        let top = ctx.ball_in(touchdown.after + Duration::from_millis(210));
        assert!(top.position.z > 200.0);
        let over = top.position.truncate();
        scene.us(1, over.x + 96.0, -1150.0);
        let plan = plan(&scene, None).unwrap();
        assert!(plan.ball.position.z <= 120.0, "{plan:?}");
    }

    #[test]
    fn a_plan_moved_out_of_the_penalty_area_has_the_time_the_ball_is_there() {
        // The ball rolls into our penalty area. It passes the edge, where the robot has to
        // stay, before the robot can be there, and stops 0.9 m further.
        let mut scene = Scene::new();
        scene.ball(v(-3500.0, 0.0), v(-1000.0, 0.0));
        scene.us(1, -4000.0, 2500.0);
        assert_eq!(plan(&scene, None), None);
        // With less far to go it is there first, and the plan has the time of the edge.
        scene.us(1, -4000.0, 150.0);
        let edge = plan(&scene, None).unwrap();
        check(&scene, &edge, scene.cfg.profiles.normal, 96.0);
        // With the ball already in there and rolling on, no place outside is in its way.
        scene.ball(v(-4400.0, 0.0), v(-1000.0, 0.0));
        scene.us(1, -4000.0, 300.0);
        assert_eq!(plan(&scene, None), None);
    }

    #[test]
    fn the_keeper_does_not_count_the_time_the_ball_spends_in_the_goal() {
        // The ball needs 0.35 s to the goal line and 0.12 s more to the wall behind it. The
        // keeper is in its line in between: too late.
        let mut scene = Scene::new();
        scene.ball(v(-4000.0, 700.0), v(-6000.0, 0.0));
        let ctx = scene.ctx();
        let line = ball::closest_point_on_path(&ctx.ball, &ctx.world.ball_model, v(-6000.0, 700.0), 120.0);
        let over_the_line = line.after.as_secs_f32();
        let reach = |scene: &Scene| scene.me(1).reach_time(v(-5999.0, 700.0), scene.cfg.profiles.fast);
        let mut y = 700.0;
        scene.us(1, -5999.0, y);
        while reach(&scene) < over_the_line + 0.05 {
            y -= 5.0;
            scene.us(1, -5999.0, y);
        }
        assert!(reach(&scene) < over_the_line + 0.08);
        assert_eq!(keeper_plan(&scene), None);
        // Closer by, it is in time.
        scene.us(1, -5999.0, 640.0);
        assert!(keeper_plan(&scene).is_some());
    }

    #[test]
    fn earlier_is_better_for_everyone() {
        let cfg = Cfg::default();
        for keeper in [false, true] {
            let at = |time| objective(&cfg, keeper, time, 0.2, false);
            assert!(at(0.5) > at(1.0), "keeper: {keeper}");
        }
        assert!(objective(&cfg, true, 1.0, 0.5, false) > objective(&cfg, true, 1.0, 0.2, false));
        assert!(objective(&cfg, false, 1.0, 0.5, false) < objective(&cfg, false, 1.0, 0.2, false));
    }

    #[test]
    fn mirrored_in_y_is_mirrored() {
        for_seeds(300, |seed| {
            let mut rng = Rng::new(seed);
            let field = v(5900.0, 4400.0);
            let (robot, ball) = (rng.in_rect(-field, field), rng.in_rect(-field, field));
            let velocity = rng.in_circle(Vec2::ZERO, 5000.0);
            let plans = [1.0, -1.0].map(|side| {
                let flip = v(1.0, side);
                let mut scene = Scene::new();
                scene.us(1, robot.x, robot.y * side);
                scene.ball(ball * flip, velocity * flip);
                [plan(&scene, None), keeper_plan(&scene)]
            });
            for (a, b) in plans[0].iter().zip(&plans[1]) {
                assert_eq!(a.is_some(), b.is_some(), "{a:?} {b:?}");
                if let (Some(a), Some(b)) = (a, b) {
                    assert_close!(a.time, b.time, 1e-4);
                    assert_close!(a.destination.distance(b.destination * v(1.0, -1.0)), 0.0, 0.1);
                    assert_close!(a.facing.distance(-b.facing), 0.0, 1e-4);
                }
            }
        });
    }

    #[test]
    fn keeps_to_the_previous_plan_when_another_is_barely_better() {
        let mut scene = Scene::new();
        scene.us(1, 1000.0, -800.0);
        scene.ball(v(-1500.0, 0.0), v(2500.0, 0.0));
        let best = plan(&scene, None).unwrap();
        // A little later on the path: worse without a memory, kept with it.
        let later = scene.ctx().ball_in(Duration::from_secs_f32(best.time + 0.12));
        let previous = Plan { destination: later.position.truncate() + v(96.0 + 100.0, 0.0), ..best };
        let kept = plan(&scene, Some(&previous)).unwrap();
        assert!(previous.destination.distance(best.destination) > 150.0);
        assert!(kept.destination.distance(previous.destination) < 150.0, "{kept:?}");
        assert!(kept.time > best.time);
    }

    #[test]
    fn the_meeting_point_stands_still_while_the_robot_follows_the_plan() {
        let mut scene = Scene::new();
        scene.us(1, 1500.0, -1500.0);
        scene.ball(v(-2500.0, 0.0), v(3000.0, 0.0));
        let profile = scene.cfg.profiles.normal;
        let mut previous = plan(&scene, None).unwrap();
        let first = previous.destination;
        // Until the last moments, where a robot that is there early can go to meet the ball.
        for _ in 0..30 {
            let dt = Duration::from_millis(10);
            let me = scene.me(1);
            let drive = nav::traj::bang_bang(me.position, me.commanded, previous.destination, profile);
            use nav::traj::Path;
            let (at, velocity) = (drive.pos(0.01), drive.vel(0.01));
            scene.us(1, at.x, at.y);
            scene.commanded[1] = velocity;
            let ball = scene.ctx().ball_in(dt);
            scene.world.ball = Some(ball);
            scene.world.time += dt;
            let next = plan(&scene, Some(&previous)).unwrap();
            assert!(next.destination.distance(first) < 1.0, "{first} became {}", next.destination);
            previous = next;
        }
    }
}
