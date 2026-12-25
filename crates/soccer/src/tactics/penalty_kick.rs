//! Taking a penalty kick: wait behind the ball for the referee, push it towards the goal in
//! small kicks, and shoot at the widest gap once it is close enough.

use base::msg::{Kick, PenaltyPhase};
use base::{Angle, Record, Vec2};
use config::Config as ConfigDerive;
use nav::BallKeepOut;

use crate::ctx::{Ctx, Game, Me};
use crate::know::Know;
use crate::know::open_angle::{self, CenterFilter};
use crate::order::Order;
use crate::skills;

#[derive(ConfigDerive, Clone, PartialEq, Debug)]
pub struct Cfg {
    /// How far behind the ball the kicker waits for the referee, from centre to centre
    #[config(default = 160.0, unit = "mm", range = 155.0..=1000.0, step = 5.0)]
    pub wait_distance: f32,
    /// Speed of the kicks that take the ball closer to the goal
    #[config(default = 1800.0, unit = "mm/s", range = 500.0..=6500.0, step = 100.0)]
    pub advance_speed: f32,
    /// Speed of the shot at the goal
    #[config(default = 5000.0, unit = "mm/s", range = 1000.0..=6500.0, step = 100.0)]
    pub shot_speed: f32,
    /// The kicker shoots once the ball is this close to the opponent's goal
    #[config(default = 5500.0, unit = "mm", range = 1000.0..=12000.0, step = 100.0)]
    pub shot_distance: f32,
}

/// How far the path of the waiting kicker stays from the ball, from the ball's centre to the
/// robot's edge, mm.
const WAIT_CLEARANCE: f32 = 60.0;
/// From here on the kicker drives slowly, so that it does not run into the ball, mm.
const NEAR_BALL: f32 = 600.0;
/// A gap narrower than this is not worth aiming at, radians.
const MIN_GAP: f32 = 1.0 * base::math::PI / 180.0;

#[derive(Record, Clone, Copy, PartialEq, Debug, Default)]
#[repr(C)]
pub struct State {
    /// The ball has been close enough to the goal to shoot. From then on every kick is a
    /// shot, also when the ball comes back.
    shooting: bool,
    aim: CenterFilter,
}

pub fn tick(ctx: &Ctx<'_>, _know: &Know, me: &Me, state: &mut State, order: &mut Order) {
    match kick(ctx, me, state) {
        Some((angle, kick)) => skills::kick::kick_ball(ctx, me, angle, kick, false, order),
        None => wait_behind_ball(ctx, me, order),
    }
}

/// Which way to kick the ball and how. `None` until the referee lets us.
fn kick(ctx: &Ctx<'_>, me: &Me, state: &mut State) -> Option<(Angle, Kick)> {
    if !matches!(ctx.game, Game::Penalty { ours: true, phase: PenaltyPhase::Ready | PenaltyPhase::InPlay }) {
        *state = State::default();
        return None;
    }
    let cfg = &ctx.cfg.tactics.penalty_kick;
    let ball = ctx.ball_pos();
    let to_goal = ctx.field.opp_goal() - ball;
    state.shooting |= to_goal.length() <= cfg.shot_distance;
    if !state.shooting {
        return Some((Angle::from_vec(to_goal), Kick::Flat { speed: cfg.advance_speed }));
    }
    let gap = open_angle::to_goal(ctx, ball, Some(me.id));
    let center = state.aim.add(gap.center);
    let angle = if gap.width > MIN_GAP { center } else { Angle::from_vec(to_goal) };
    Some((angle, Kick::Flat { speed: cfg.shot_speed }))
}

/// Gets behind the ball, facing the goal, without touching it.
fn wait_behind_ball(ctx: &Ctx<'_>, me: &Me, order: &mut Order) {
    let ball = ctx.ball_pos();
    let goal = ctx.field.opp_goal();
    let behind = (ball - goal).normalize_or(Vec2::NEG_X);
    order.look_at(me, goal);
    let profiles = &ctx.cfg.profiles;
    let profile = if me.position.distance(ball) > NEAR_BALL { profiles.normal } else { profiles.calm };
    let target = ball + behind * ctx.cfg.tactics.penalty_kick.wait_distance;
    let drive = skills::go_to_point(target, profile, order);
    drive.ball = BallKeepOut::AtLeast { radius: WAIT_CLEARANCE };
}

#[cfg(test)]
mod tests {
    use base::msg::GameState;
    use base::rng::Rng;
    use nav::Request;

    use super::*;
    use crate::know;
    use crate::testing::{Scene, US};

    fn scene(ball: Vec2, phase: PenaltyPhase) -> Scene {
        let mut scene = Scene::new();
        scene.us(3, ball.x - 1000.0, ball.y);
        scene.ball(ball, Vec2::ZERO);
        scene.game(GameState::Penalty { team: US, phase });
        scene
    }

    #[test]
    fn waits_behind_the_ball_without_touching_it() {
        let seed = 34;
        let mut rng = Rng::new(seed);
        for _ in 0..500 {
            let ball = rng.in_rect(Vec2::new(-3000.0, -2000.0), Vec2::new(4000.0, 2000.0));
            let scene = scene(ball, PenaltyPhase::Prepare);
            let (ctx, me) = (scene.ctx(), scene.me(3));
            let know = know::update(&mut know::Memory::default(), &ctx, 1, true);
            let mut order = Order::new(&me);
            tick(&ctx, &know, &me, &mut State::default(), &mut order);
            assert_eq!(order.kick, Kick::None);
            assert_eq!(order.dribbler, None);
            let Request::Move(drive) = order.drive else { panic!("told to drive") };
            let clear = ctx.robot_radius() + ctx.ball_radius();
            assert!(drive.target.distance(ball) > clear, "seed {seed}: {ball} {}", drive.target);
            assert!(drive.target.x < ball.x, "seed {seed}: {ball} {}", drive.target);
            let BallKeepOut::AtLeast { radius } = drive.ball else { panic!("goes round the ball") };
            // Or it could never get there.
            assert!(drive.target.distance(ball) >= radius + ctx.robot_radius());
        }
    }

    #[test]
    fn every_kick_goes_towards_the_goal() {
        for x in [-2000.0, 0.0, 400.0, 600.0, 3000.0] {
            let ball = Vec2::new(x, 300.0);
            let far = ball.distance(Vec2::new(6000.0, 0.0)) > 5500.0;
            for phase in [PenaltyPhase::Ready, PenaltyPhase::InPlay] {
                let scene = scene(ball, phase);
                let (angle, kick) = kick(&scene.ctx(), &scene.me(3), &mut State::default()).unwrap();
                let at_goal_line = ball.y + (6000.0 - ball.x) * angle.tan();
                assert!(angle.cos() > 0.0, "{ball}: {angle}");
                assert!(at_goal_line.abs() < 900.0, "{ball}: {angle}");
                let speed = if far { 1800.0 } else { 5000.0 };
                assert_eq!(kick, Kick::Flat { speed });
            }
        }
    }

    #[test]
    fn keeps_shooting_when_the_ball_comes_back() {
        let mut state = State::default();
        let mut speed = |x: f32, phase| {
            let scene = scene(Vec2::new(x, 0.0), phase);
            kick(&scene.ctx(), &scene.me(3), &mut state).map(|(_, kick)| kick)
        };
        assert_eq!(speed(0.0, PenaltyPhase::Ready), Some(Kick::Flat { speed: 1800.0 }));
        assert_eq!(speed(600.0, PenaltyPhase::InPlay), Some(Kick::Flat { speed: 5000.0 }));
        assert_eq!(speed(400.0, PenaltyPhase::InPlay), Some(Kick::Flat { speed: 5000.0 }));
        // The next penalty starts over.
        assert_eq!(speed(600.0, PenaltyPhase::Prepare), None);
        assert_eq!(speed(0.0, PenaltyPhase::Ready), Some(Kick::Flat { speed: 1800.0 }));
    }
}
