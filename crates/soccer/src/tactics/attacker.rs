//! The robot on the ball: gets it, by intercepting or receiving it, and kicks it where the
//! attack decision says.

use base::geom::Line;
use base::math::PI;
use base::{Angle, Record, Vec2};
use record::item::Align;
use record::{Color, draw};

use crate::ctx::{Ctx, Me};
use crate::know::Know;
use crate::know::attack::Decision;
use crate::know::open_angle::CenterFilter;
use crate::order::Order;
use crate::skills::kick::{kick_ball, one_touch, turn_and_shoot};
use crate::skills::receive::{InterceptMem, has_imminent_impact, intercept, wait_for_ball};

/// A ball faster than this is met on its way instead of being driven to, mm/s.
const ROLLING_SPEED: f32 = 1000.0;
/// Below this the ball as good as lies still, and the direction of its velocity is noise,
/// mm/s.
const RESTING_SPEED: f32 = 100.0;
/// No robot gets behind a ball that rolls faster than this, mm/s.
const TOO_FAST_TO_KICK: f32 = 5000.0;
/// A rolling ball farther away than this, centre to centre, is no longer being kicked, mm.
const LOST_WHILE_KICKING: f32 = 250.0;
/// A received ball closer than this is on the robot, which turns with it, mm.
const CONTROLLED: f32 = 300.0;
/// While turning, the ball counts as lost only beyond this, mm.
const LOST_WHILE_TURNING: f32 = 500.0;
/// The robot stops waiting for a ball that will pass it farther away than this, mm.
const MAX_WAIT_OFFSET: f32 = 1000.0;
/// The largest angle at the robot between where the ball comes from and where it should go
/// for a one-touch, rad. The front is flat: beyond this the ball slips off it.
const MAX_ONE_TOUCH_ANGLE: f32 = PI / 3.0;
/// An opponent has the ball when it is this close to it, mm, and the ball moves away from it
/// or past it slower than this, mm/s. The robot then goes for the ball where it is: a path
/// that the opponent will change says nothing. A pass of ours that rolls by an opponent is
/// not challenged.
pub const CHALLENGE: (f32, f32) = (500.0, 1000.0);
/// The robot stops challenging beyond these.
const CHALLENGE_OVER: (f32, f32) = (600.0, 1500.0);
/// The ball rolls to its target by itself when its direction is off by less than this, rad.
const ON_TARGET_ANGLE: f32 = PI / 12.0;

#[derive(Record, Clone, Copy, PartialEq, Eq, Debug, Default)]
#[repr(u8)]
enum Phase {
    /// Nothing decided yet: the first tick of the role.
    #[default]
    Start,
    /// Drive to where a rolling ball can be met.
    Intercept,
    /// The ball is about to arrive: hold its line, and redirect it if the angle allows.
    Receive,
    /// The ball was received: turn with it to the target.
    TurnAndShoot,
    /// Get behind a slow ball and kick it.
    Kick,
}

#[derive(Record, Clone, Copy, PartialEq, Debug, Default)]
#[repr(C)]
pub struct State {
    phase: Phase,
    intercept: InterceptMem,
    /// For the middle of the goal's gap during a one-touch.
    aim: CenterFilter,
}

/// `defending` and `allow_passing` are the role's.
pub fn tick(
    ctx: &Ctx<'_>,
    know: &Know,
    me: &Me,
    defending: bool,
    allow_passing: bool,
    state: &mut State,
    order: &mut Order,
) {
    let decision = know.attack.decision(me.id, defending, allow_passing);
    let direction = ball_to_target(ctx, me, &decision);

    // No phase leads back to one already left in the same tick, so this ends by itself; the
    // bound is the number of phases.
    for _ in 0..4 {
        let Some(next) = next_phase(ctx, me, direction, state.phase) else { break };
        *state = State { phase: next, ..State::default() };
    }

    match state.phase {
        Phase::Start | Phase::Kick => kick_ball(ctx, me, direction, decision.kick, false, order),
        Phase::Intercept => intercept(ctx, me, &mut state.intercept, None, order),
        Phase::Receive if one_touch_feasible(ctx, me, decision.target) => {
            one_touch(ctx, me, &mut state.aim, one_touch_target(&decision), decision.kick, order);
        }
        // Stand still should the ball stop short.
        Phase::Receive => wait_for_ball(ctx, me, me.position, order),
        Phase::TurnAndShoot => turn_and_shoot(ctx, me, direction, decision.kick, order),
    }

    let color = if decision.is_pass { Color::CYAN } else { Color::ORANGE };
    draw::arrow(ctx.ball_pos(), decision.target, color);
    let above = me.position + Vec2::new(0.0, 300.0);
    draw::text(
        above,
        100.0,
        Align::BottomCenter,
        Color::LIGHT_GRAY.with_alpha(0.8),
        format_args!("{:?}", state.phase),
    );
}

/// The phase to change to, or `None` to stay.
fn next_phase(ctx: &Ctx<'_>, me: &Me, direction: Angle, phase: Phase) -> Option<Phase> {
    let speed = ctx.ball_speed();
    let rolling = speed > ROLLING_SPEED;
    let distance = ctx.ball_pos().distance(me.position);
    // A rolling ball that is already on its way to the target can be kicked on from behind.
    let kickable = !rolling || rolls_to_target(ctx, me, direction);
    let arriving = || ball_comes(ctx, me) && has_imminent_impact(ctx, me, None);

    match phase {
        Phase::Start | Phase::Intercept if opponent_has_ball(ctx, CHALLENGE) => Some(Phase::Kick),

        Phase::Start if kickable => Some(Phase::Kick),
        Phase::Start if arriving() => Some(Phase::Receive),
        Phase::Start => Some(Phase::Intercept),

        Phase::Intercept if speed <= RESTING_SPEED => Some(Phase::Kick),
        Phase::Intercept if arriving() => Some(Phase::Receive),
        Phase::Intercept => None,

        Phase::Receive if ball_comes(ctx, me) => None,
        Phase::Receive if !rolling && distance < CONTROLLED => Some(Phase::TurnAndShoot),
        Phase::Receive if kickable => Some(Phase::Kick),
        Phase::Receive => Some(Phase::Intercept),

        Phase::TurnAndShoot if distance <= LOST_WHILE_TURNING => None,
        Phase::TurnAndShoot if rolling => Some(Phase::Intercept),
        Phase::TurnAndShoot => Some(Phase::Kick),

        Phase::Kick if opponent_has_ball(ctx, CHALLENGE_OVER) => None,
        Phase::Kick if speed > TOO_FAST_TO_KICK => Some(Phase::Intercept),
        Phase::Kick if !kickable && distance > LOST_WHILE_KICKING => Some(Phase::Intercept),
        Phase::Kick => None,
    }
}

/// The direction to kick in. With the ball on its target, towards the goal.
fn ball_to_target(ctx: &Ctx<'_>, me: &Me, decision: &Decision) -> Angle {
    const TOO_CLOSE: f32 = 1.0;
    [decision.target, ctx.field.opp_goal()]
        .into_iter()
        .map(|target| target - ctx.ball_pos())
        .find(|way| way.length() > TOO_CLOSE)
        .map_or(me.angle, Angle::from_vec)
}

/// An opponent is within `reach` of the ball, and the ball no faster than `speed` relative to
/// it.
pub fn opponent_has_ball(ctx: &Ctx<'_>, (reach, speed): (f32, f32)) -> bool {
    ctx.opp().iter().any(|(_, robot)| {
        robot.position.distance(ctx.ball_pos()) < reach && robot.velocity.distance(ctx.ball_vel()) < speed
    })
}

/// The ball rolls towards the robot's side and will pass within reach.
fn ball_comes(ctx: &Ctx<'_>, me: &Me) -> bool {
    let velocity = ctx.ball_vel();
    let to_me = me.position - ctx.ball_pos();
    velocity.length() > RESTING_SPEED
        && velocity.dot(to_me) > 0.0
        && Line::along(ctx.ball_pos(), velocity)
            .is_some_and(|way| way.distance(me.position) <= MAX_WAIT_OFFSET)
}

/// The ball rolls roughly in `direction`, and away from the robot.
fn rolls_to_target(ctx: &Ctx<'_>, me: &Me, direction: Angle) -> bool {
    let velocity = ctx.ball_vel();
    let away = velocity.dot(ctx.ball_pos() - me.position) >= 0.0;
    away && Angle::from_vec(velocity).distance(direction) < ON_TARGET_ANGLE
}

/// The robot can send the arriving ball to `target` without stopping it first.
fn one_touch_feasible(ctx: &Ctx<'_>, me: &Me, target: Vec2) -> bool {
    let from = Angle::from_vec(-ctx.ball_vel());
    from.distance(Angle::from_vec(target - me.position)) < MAX_ONE_TOUCH_ANGLE
}

/// What to aim a one-touch at. For a shot the skill finds the gap itself, as seen from where
/// it meets the ball: the decision's target is the gap as seen from the ball.
fn one_touch_target(decision: &Decision) -> Option<Vec2> {
    decision.is_pass.then_some(decision.target)
}

#[cfg(test)]
mod tests {
    use base::msg::Kick;
    use base::rng::Rng;

    use super::*;
    use crate::know;
    use crate::testing::{Scene, id};

    fn run(scene: &Scene, robot: usize, defending: bool, state: &mut State) -> Order {
        let ctx = scene.ctx();
        let know = know::update(&mut know::Memory::default(), &ctx, 1, true);
        let me = scene.me(robot);
        let mut order = Order::new(&me);
        tick(&ctx, &know, &me, defending, !defending, state, &mut order);
        order
    }

    /// The phase the robot is in after a tick that started in `phase`.
    fn after(scene: &Scene, phase: Phase) -> Phase {
        let mut state = State { phase, ..Default::default() };
        run(scene, 1, false, &mut state);
        state.phase
    }

    #[test]
    fn an_interception_remembers_its_plan() {
        let mut scene = Scene::new();
        scene.us(1, 1000.0, -800.0);
        scene.ball(Vec2::new(-1500.0, 0.0), Vec2::new(2500.0, 0.0));
        let intercepting = State { phase: Phase::Intercept, ..Default::default() };
        let mut fresh = intercepting;
        let best = run(&scene, 1, false, &mut fresh).target().unwrap();
        assert_eq!(fresh.phase, Phase::Intercept);
        let plan = fresh.intercept.plan().expect("the tactic keeps what the skill found");

        // The robot was on its way to a meeting a little later on the ball's path. Without a
        // memory that one is worse, and a tactic that forgets would switch to the best.
        let later = scene.ctx().ball_in(base::Duration::from_secs_f32(plan.time + 0.12));
        let destination = later.position.truncate() + Vec2::new(196.0, 0.0);
        assert!(destination.distance(best) > 150.0);
        let previous = crate::know::intercept::Plan { destination, ..plan };
        let mut on_its_way = State { intercept: fresh.intercept.with_plan(previous), ..intercepting };
        let kept = run(&scene, 1, false, &mut on_its_way).target().unwrap();
        assert!(kept.distance(destination) < 150.0, "went to {kept}, was on its way to {destination}");
    }

    #[test]
    fn a_ball_at_rest_is_kicked_and_a_rolling_one_is_met() {
        let mut scene = Scene::new();
        scene.us(1, -2000.0, 0.0);
        assert_eq!(after(&scene, Phase::Start), Phase::Kick);

        // Across the field, away from the way to the goal.
        scene.ball(Vec2::ZERO, Vec2::new(0.0, 2000.0));
        assert_eq!(after(&scene, Phase::Start), Phase::Intercept);
        assert_eq!(after(&scene, Phase::Kick), Phase::Intercept);

        // From the robot to the goal: kicked on, unless nobody can catch up with it.
        scene.ball(Vec2::ZERO, Vec2::new(2000.0, 0.0));
        assert_eq!(after(&scene, Phase::Start), Phase::Kick);
        assert_eq!(after(&scene, Phase::Kick), Phase::Kick);
        scene.ball(Vec2::ZERO, Vec2::new(5500.0, 0.0));
        assert_eq!(after(&scene, Phase::Start), Phase::Intercept);
    }

    #[test]
    fn an_opponent_that_has_the_ball_is_challenged() {
        let mut scene = Scene::new();
        scene.us(1, -2000.0, 0.0);
        let mut phases = |opponent_at: f32, opponent_speed: f32| {
            // Across the field, with the opponent behind the ball.
            scene.ball(Vec2::ZERO, Vec2::new(0.0, 2000.0));
            scene.them(4, 0.0, -opponent_at).velocity = Vec2::new(0.0, opponent_speed);
            [Phase::Start, Phase::Intercept, Phase::Kick].map(|phase| after(&scene, phase))
        };
        assert_eq!(phases(450.0, 2000.0), [Phase::Kick; 3]);
        // Between the limits the robot keeps to what it does.
        assert_eq!(phases(550.0, 2000.0), [Phase::Intercept, Phase::Intercept, Phase::Kick]);
        assert_eq!(phases(450.0, 750.0), [Phase::Intercept, Phase::Intercept, Phase::Kick]);
        assert_eq!(phases(650.0, 2000.0), [Phase::Intercept; 3]);
        // The ball leaves the opponent behind.
        assert_eq!(phases(450.0, 0.0), [Phase::Intercept; 3]);
    }

    #[test]
    fn a_pass_past_an_opponent_is_still_received() {
        let mut scene = Scene::new();
        scene.us(1, 2500.0, 0.0);
        scene.ball(Vec2::ZERO, Vec2::new(3000.0, 0.0));
        let alone = [Phase::Start, Phase::Intercept].map(|phase| after(&scene, phase));
        for beside in [200.0, 300.0, 450.0] {
            scene.them(4, 0.0, beside);
            let phases = [Phase::Start, Phase::Intercept].map(|phase| after(&scene, phase));
            assert_eq!(phases, alone, "opponent {beside} mm beside the ball");
            assert!(!phases.contains(&Phase::Kick));
        }
    }

    #[test]
    fn a_received_ball_is_turned_with() {
        let mut scene = Scene::new();
        scene.us(1, 0.0, 0.0);
        scene.ball(Vec2::new(110.0, 0.0), Vec2::ZERO);
        assert_eq!(after(&scene, Phase::Receive), Phase::TurnAndShoot);
        assert_eq!(after(&scene, Phase::TurnAndShoot), Phase::TurnAndShoot);
        // It got away.
        scene.ball(Vec2::new(600.0, 0.0), Vec2::ZERO);
        assert_eq!(after(&scene, Phase::TurnAndShoot), Phase::Kick);
        scene.ball(Vec2::new(600.0, 0.0), Vec2::new(0.0, 1500.0));
        assert_eq!(after(&scene, Phase::TurnAndShoot), Phase::Intercept);
    }

    #[test]
    fn a_ball_that_stops_short_is_not_waited_for() {
        let mut scene = Scene::new();
        scene.us(1, 1000.0, 0.0);
        scene.ball(Vec2::ZERO, Vec2::new(800.0, 0.0));
        assert_eq!(after(&scene, Phase::Receive), Phase::Receive);
        // At rest, but for the noise of its estimated velocity.
        scene.ball(Vec2::ZERO, Vec2::new(20.0, 0.0));
        assert_eq!(after(&scene, Phase::Receive), Phase::Kick);
    }

    #[test]
    fn the_one_touch_angle_is_the_one_at_the_robot() {
        let mut scene = Scene::new();
        let goal = scene.world.field.opp_goal();
        // Straight across, past the goal, to a robot that has the goal at 45 degrees. As seen
        // from the ball the goal is almost the way the ball goes.
        scene.us(1, 4500.0, 1500.0);
        scene.ball(Vec2::new(4500.0, -2500.0), Vec2::new(0.0, 4000.0));
        assert!(one_touch_feasible(&scene.ctx(), &scene.me(1), goal));
        // From behind the robot: it has the goal in front of it and the ball in its back.
        scene.ball(Vec2::new(0.0, 1500.0), Vec2::new(4000.0, 0.0));
        assert!(!one_touch_feasible(&scene.ctx(), &scene.me(1), goal));
    }

    #[test]
    fn a_one_touch_shot_leaves_the_aim_to_the_skill() {
        let pass = Decision { target: Vec2::new(1.0, 2.0), kick: Kick::None, is_pass: true };
        assert_eq!(one_touch_target(&pass), Some(pass.target));
        assert_eq!(one_touch_target(&Decision { is_pass: false, ..pass }), None);
    }

    #[test]
    fn a_ball_away_from_the_penalty_areas_never_leads_into_one() {
        let seed = 31;
        let mut rng = Rng::new(seed);
        for case in 0..500 {
            let mut scene = Scene::new();
            let field = scene.world.field;
            let inside = |p: Vec2, margin: f32| {
                field.own_penalty_area(margin, 500.0).contains(p)
                    || field.opp_penalty_area(margin, 500.0).contains(p)
            };
            let mut outside = |margin: f32| loop {
                let p = Vec2::new(rng.range(-6000.0, 6000.0), rng.range(-4500.0, 4500.0));
                if !inside(p, margin) {
                    return p;
                }
            };
            let (ball, robot) = (outside(600.0), outside(100.0));
            scene.ball(ball, Vec2::ZERO);
            scene.us(1, robot.x, robot.y);
            for defending in [false, true] {
                let order = run(&scene, 1, defending, &mut State::default());
                if let Some(target) = order.target() {
                    assert!(!inside(target, 0.0), "seed {seed} case {case}: ball {ball}, target {target}");
                }
            }
        }
    }

    #[test]
    fn a_ball_on_the_robot_or_on_the_target_gives_a_finite_order() {
        let mut scene = Scene::new();
        let goal = scene.world.field.opp_goal();
        scene.us(1, goal.x, goal.y);
        scene.ball(goal, Vec2::ZERO);
        for phase in [Phase::Start, Phase::Intercept, Phase::Receive, Phase::TurnAndShoot, Phase::Kick] {
            let order = run(&scene, 1, false, &mut State { phase, ..Default::default() });
            assert!(order.face.rad().is_finite());
            assert!(order.target().is_none_or(Vec2::is_finite), "{phase:?}: {order:?}");
        }
        assert_eq!(scene.ctx().me(id(1)).map(|me| me.position), Some(goal));
    }
}
