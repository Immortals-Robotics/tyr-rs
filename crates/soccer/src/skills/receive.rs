//! Skills that meet a moving ball: intercept it, wait for a pass, or take a slow ball onto
//! the dribbler.

use base::ball::{self, PathPoint};
use base::geom::Line;
use base::{Angle, Duration, Record, Vec2};
use config::Config as ConfigDerive;
use nav::BallKeepOut;
use record::item::Align;
use record::{Color, Style, draw};

use crate::ctx::{Ctx, Me};
use crate::know::intercept::{self, Plan};
use crate::know::receive;
use crate::order::Order;
use crate::tactics::toward;

#[derive(ConfigDerive, Clone, Copy, PartialEq, Debug)]
pub struct Cfg {
    /// Surface speed of the dribbler while receiving a moving ball
    #[config(default = 2000.0, unit = "mm/s", range = 0.0..=10000.0, step = 100.0)]
    pub dribbler_speed: f32,
    /// Force of the dribbler while receiving a moving ball
    #[config(default = 1.0, unit = "N", range = 0.0..=10.0, step = 0.1)]
    pub dribbler_force: f32,
    /// The dribbler starts this long before the ball arrives
    #[config(default = Duration::from_millis(200), range = Duration::ZERO..=Duration::from_secs(1))]
    pub dribbler_lead: Duration,
    /// A ball that arrives sooner than this is blocked where it comes, without planning
    #[config(default = Duration::from_millis(300), range = Duration::ZERO..=Duration::from_secs(1))]
    pub impact_time: Duration,
    /// How far from the kicker the ball's path may pass for that
    #[config(default = 150.0, unit = "mm", range = 0.0..=500.0, step = 10.0)]
    pub impact_distance: f32,
    /// With no way to intercept, the distance from the ball towards our goal at which the
    /// robot goes to stand
    #[config(default = 500.0, unit = "mm", range = 100.0..=3000.0, step = 50.0)]
    pub fallback_distance: f32,
    pub capture: CaptureCfg,
}

/// Taking a ball that is at rest or slow.
#[derive(ConfigDerive, Clone, Copy, PartialEq, Debug)]
pub struct CaptureCfg {
    /// Surface speed of the dribbler
    #[config(default = 2000.0, unit = "mm/s", range = 0.0..=10000.0, step = 100.0)]
    pub dribbler_speed: f32,
    /// Force of the dribbler
    #[config(default = 2.0, unit = "N", range = 0.0..=10.0, step = 0.1)]
    pub dribbler_force: f32,
    /// The robot drives into the ball once it faces it to within this
    #[config(default = Angle::from_deg(15.0), range = 1.0..=90.0, step = 1.0)]
    pub facing_tolerance: Angle,
    /// Until then it stays this far from touching the ball, to have room to turn
    #[config(default = 100.0, unit = "mm", range = 0.0..=500.0, step = 10.0)]
    pub approach_gap: f32,
    /// How far past touching the ball it aims when it drives in
    #[config(default = 20.0, unit = "mm", range = 0.0..=200.0, step = 5.0)]
    pub push: f32,
}

/// What [`intercept()`] remembers between ticks, so that it keeps to one plan. Start with a
/// new one when the robot begins to intercept.
#[derive(Record, Clone, Copy, PartialEq, Debug, Default)]
#[repr(C)]
pub struct InterceptMem {
    facing: Option<Angle>,
    plan: Option<Plan>,
}

#[cfg(test)]
impl InterceptMem {
    pub(crate) fn plan(&self) -> Option<Plan> {
        self.plan
    }

    pub(crate) fn with_plan(self, plan: Plan) -> Self {
        Self { plan: Some(plan), ..self }
    }
}

/// Drive to where the ball can be met soonest and take it on the dribbler. With no way to
/// meet it, go to `fallback`, or to a point between the ball and our goal.
pub fn intercept(ctx: &Ctx<'_>, me: &Me, mem: &mut InterceptMem, fallback: Option<Vec2>, order: &mut Order) {
    let ball = ctx.ball_pos();
    if hold_the_line(ctx, me, order) {
        mem.facing = Some(order.face);
        return;
    }

    let cfg = &ctx.cfg.skills.receive;
    let normal = ctx.cfg.profiles.normal;
    let facing = mem.facing.unwrap_or(Angle::from_vec(ball - me.position));
    mem.plan = intercept::find_plan(ctx, me, facing, normal, mem.plan.as_ref());
    if let Some(plan) = &mem.plan {
        order.face = plan.facing;
        // A ball at rest is approached from the side the robot faces it from, so the ball is
        // not in the way.
        order.go(plan.destination, normal).ball =
            if ctx.ball_moving { keep_out(ctx, me) } else { BallKeepOut::Never };
        if plan.time < cfg.dribbler_lead.as_secs_f32() {
            order.dribble(cfg.dribbler_speed, cfg.dribbler_force);
        }
        show(plan.ball.position.truncate(), plan.destination, plan.time);
    } else {
        let wanted = fallback.unwrap_or(toward(ball, ctx.field.own_goal(), cfg.fallback_distance));
        let target = receive::legal_destination(ctx, wanted, ball, ctx.ball_vel());
        look_at_ball_from(ctx, target, order);
        order.go(target, normal).ball = keep_out(ctx, me);
    }
    mem.facing = Some(order.face);
}

/// Wait at `position` for a pass, and step into the ball's way once it comes.
pub fn wait_for_ball(ctx: &Ctx<'_>, me: &Me, position: Vec2, order: &mut Order) {
    if hold_the_line(ctx, me, order) {
        return;
    }
    let coming = receive::is_coming_at(ctx, me.position);
    let line = Line::along(ctx.ball_pos(), ctx.ball_vel()).filter(|_| coming);
    let target = line.map_or(position, |line| line.closest_point(me.position));
    look_at_ball_from(ctx, target, order);
    order.go(target, ctx.cfg.profiles.normal);
    if coming {
        let cfg = &ctx.cfg.skills.receive;
        order.dribble(cfg.dribbler_speed, cfg.dribbler_force);
    }
}

/// Take a ball that is at rest or slow onto the dribbler and hold it.
pub fn capture_ball(ctx: &Ctx<'_>, me: &Me, order: &mut Order) {
    let cfg = &ctx.cfg.skills.receive.capture;
    let normal = ctx.cfg.profiles.normal;
    order.dribble(cfg.dribbler_speed, cfg.dribbler_force);
    if me.has_ball {
        order.face = me.angle;
        order.brake(normal.accel);
        return;
    }
    let ball = ctx.ball_pos();
    order.look_at(me, ball);
    let focused = order.face.distance(me.angle) < cfg.facing_tolerance.rad();
    let gap = if focused { -cfg.push } else { cfg.approach_gap };
    let wanted = toward(ball, me.position, receive::ball_offset(ctx, me) + gap);
    let target = receive::legal_destination(ctx, wanted, ball, ctx.ball_vel());
    order.go(target, normal).ball = BallKeepOut::Never;
}

/// The ball is about to hit the robot's kicker: too late to plan, time to hold the line.
/// `facing` is where the robot will face, by default where it was last told to.
pub fn has_imminent_impact(ctx: &Ctx<'_>, me: &Me, facing: Option<Angle>) -> bool {
    impact(ctx, me, facing.unwrap_or(me.facing)).is_some()
}

/// Where and when the ball is about to come past the kicker.
fn impact(ctx: &Ctx<'_>, me: &Me, facing: Angle) -> Option<PathPoint> {
    let cfg = &ctx.cfg.skills.receive;
    if !ctx.ball_moving {
        return None;
    }
    let kicker = me.position + facing.to_vec() * receive::ball_offset(ctx, me);
    // A ball that is past the kicker is gone. One that touches it still counts.
    let ahead = Line::along(ctx.ball_pos(), ctx.ball_vel())?.project(kicker);
    if ahead < -ctx.ball_radius() {
        return None;
    }
    let max_height = ctx.cfg.know.intercept.max_height;
    let closest = ball::closest_point_on_path(&ctx.ball, &ctx.world.ball_model, kicker, max_height);
    let hits = closest.position.distance(kicker) < cfg.impact_distance && closest.after < cfg.impact_time;
    hits.then_some(closest)
}

/// If the ball is about to hit the kicker, put the front where it comes. Tells whether it is.
fn hold_the_line(ctx: &Ctx<'_>, me: &Me, order: &mut Order) -> bool {
    let Some(impact) = impact(ctx, me, me.facing) else { return false };
    let cfg = &ctx.cfg.skills.receive;
    let velocity = ctx.ball_vel();
    order.face = Angle::from_vec(-velocity);
    let wanted = receive::center_behind(ctx, me, impact.position, order.face);
    let target = receive::legal_destination(ctx, wanted, ctx.ball_pos(), velocity);
    order.go(target, ctx.cfg.profiles.normal).ball = BallKeepOut::Never;
    order.dribble(cfg.dribbler_speed, cfg.dribbler_force);
    show(impact.position, target, impact.after.as_secs_f32());
    true
}

/// How far to stay from the ball on the way to where it is going. In front of it, not at
/// all. From anywhere else the robot has to get round it first.
fn keep_out(ctx: &Ctx<'_>, me: &Me) -> BallKeepOut {
    /// A ball slower than this can be passed closely, mm/s.
    const SLOW: f32 = 300.0;
    if receive::is_coming_at(ctx, me.position) {
        BallKeepOut::Never
    } else if ctx.ball_speed() < SLOW {
        BallKeepOut::AtLeast { radius: 230.0 }
    } else {
        BallKeepOut::Full
    }
}

/// Face the ball as seen from `target`. On top of the ball the facing stays as it is.
fn look_at_ball_from(ctx: &Ctx<'_>, target: Vec2, order: &mut Order) {
    let to_ball = ctx.ball_pos() - target;
    if to_ball.length_squared() > 1.0 {
        order.face = Angle::from_vec(to_ball);
    }
}

fn show(meeting: Vec2, destination: Vec2, time: f32) {
    draw::circle(meeting, 40.0, Style::outline(Color::GREEN, 20.0));
    draw::circle(destination, 60.0, Style::outline(Color::ORANGE, 20.0));
    let above = meeting + Vec2::new(0.0, 180.0);
    draw::text(above, 100.0, Align::BottomCenter, Color::BLACK, format_args!("{time:.2} s"));
}

#[cfg(test)]
mod tests {
    use base::Vec3;
    use base::msg::Kick;
    use nav::Request;
    use testkit::assert_close;

    use super::*;
    use crate::testing::Scene;

    fn v(x: f32, y: f32) -> Vec2 {
        Vec2::new(x, y)
    }

    /// Runs a skill for robot 1.
    fn run(scene: &Scene, skill: impl FnOnce(&Ctx<'_>, &Me, &mut Order)) -> Order {
        let me = scene.me(1);
        let mut order = Order::new(&me);
        skill(&scene.ctx(), &me, &mut order);
        assert_eq!(order.kick, Kick::None);
        order
    }

    fn intercepting(scene: &Scene) -> Order {
        run(scene, |ctx, me, order| intercept(ctx, me, &mut InterceptMem::default(), None, order))
    }

    fn imminent(scene: &Scene) -> bool {
        has_imminent_impact(&scene.ctx(), &scene.me(1), None)
    }

    #[test]
    fn the_dribbler_faces_the_incoming_ball() {
        // From planning to the moment before the impact.
        for ball in [v(3000.0, 200.0), v(1000.0, 150.0), v(400.0, 60.0)] {
            let mut scene = Scene::new();
            scene.us(1, 0.0, 0.0);
            let velocity = v(-2500.0, 100.0);
            scene.ball(ball, velocity);
            let order = intercepting(&scene);
            assert_close!(order.face.distance(Angle::from_vec(-velocity)), 0.0, 1e-3);
            let front = order.target().unwrap() + order.face.to_vec() * 96.0;
            let path = Line::along(ball, velocity).unwrap();
            assert!(path.distance(front) < 0.5, "the front is off the path at {front}");
        }
    }

    #[test]
    fn intercept_falls_back_between_the_ball_and_our_goal() {
        let mut scene = Scene::new();
        scene.us(1, -3000.0, 2000.0);
        scene.ball(v(0.0, 0.0), v(6000.0, 0.0));
        assert_close!(intercepting(&scene).target().unwrap().distance(v(-500.0, 0.0)), 0.0, 1e-2);
        let asked = v(1000.0, -1000.0);
        let order = run(&scene, |ctx, me, order| {
            intercept(ctx, me, &mut InterceptMem::default(), Some(asked), order);
        });
        assert_eq!(order.target(), Some(asked));
        assert_eq!(order.dribbler, None);
    }

    #[test]
    fn a_ball_that_is_past_is_no_impact() {
        let mut scene = Scene::new();
        scene.us(1, 0.0, 0.0);
        scene.ball(v(600.0, 0.0), v(-3000.0, 0.0));
        assert!(imminent(&scene));
        // The same ball rolling away: its line still runs past the kicker, but behind it.
        scene.ball(v(600.0, 0.0), v(3000.0, 0.0));
        assert!(!imminent(&scene));
        scene.ball(v(200.0, 0.0), v(3000.0, 0.0));
        assert!(!imminent(&scene));
    }

    #[test]
    fn a_ball_overhead_is_no_impact() {
        let mut scene = Scene::new();
        scene.us(1, 0.0, 0.0);
        scene.ball_3d(Vec3::new(600.0, 0.0, 500.0), Vec3::new(-3000.0, 0.0, 2000.0));
        assert!(!imminent(&scene));
    }

    #[test]
    fn waits_until_the_ball_comes() {
        let mut scene = Scene::new();
        scene.us(1, 0.0, 0.0);
        let position = v(0.0, 300.0);
        let wait = |scene: &Scene| run(scene, |ctx, me, order| wait_for_ball(ctx, me, position, order));
        scene.ball(v(2000.0, 200.0), Vec2::ZERO);
        assert_eq!(wait(&scene).target(), Some(position));
        // A ball that rolls away does not draw the robot off its place.
        scene.ball(v(2000.0, 200.0), v(1000.0, 500.0));
        assert_eq!(wait(&scene).target(), Some(position));
        assert_eq!(wait(&scene).dribbler, None);
        scene.ball(v(2000.0, 200.0), v(-3000.0, 0.0));
        let order = wait(&scene);
        assert_close!(order.target().unwrap().distance(v(0.0, 200.0)), 0.0, 0.1);
        assert!(order.dribbler.is_some());
    }

    #[test]
    fn capture_turns_first_then_drives_in_then_holds() {
        let mut scene = Scene::new();
        scene.us(1, 0.0, 0.0).angle = Angle::from_deg(60.0);
        scene.ball(v(1000.0, 0.0), Vec2::ZERO);
        let gap = |order: &Order| 1000.0 - order.target().unwrap().x - 96.0;
        let turning = run(&scene, capture_ball);
        assert!(gap(&turning) > 0.0);
        assert_close!(turning.face.rad(), 0.0, 1e-4);
        scene.us(1, 0.0, 0.0);
        assert!(gap(&run(&scene, capture_ball)) < 0.0);
        scene.has_ball(1);
        let holding = run(&scene, capture_ball);
        assert!(matches!(holding.drive, Request::Brake { .. }));
        assert!(holding.dribbler.is_some());
    }
}
