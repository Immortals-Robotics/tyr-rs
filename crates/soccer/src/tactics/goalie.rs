//! The goalkeeper: stands in the ball's way to the goal, dives into a shot, and clears a
//! ball that lies in our penalty area.

use base::geom::Line;
use base::msg::{Kick, PenaltyPhase};
use base::{Angle, Duration, Record, Timestamp, Vec2};
use config::Config as ConfigDerive;
use nav::traj::Profile;
use nav::{BallKeepOut, Move, Request};
use record::{Color, Style, draw};

use crate::ctx::{Ctx, Game, Me};
use crate::know::{Know, defense, intercept};
use crate::order::Order;
use crate::skills;

#[derive(ConfigDerive, Clone, Copy, PartialEq, Debug)]
pub struct Cfg {
    /// From this far before a ball right beside the goal, the keeper pulls in from its usual
    /// distance to the post that is closer to the ball
    #[config(default = Angle::from_deg(25.0), range = 1.0..=90.0)]
    pub tight_start_angle: Angle,
    /// How far the edge of the keeper's own area is inside the edge of our penalty area
    #[config(default = 900.0, unit = "mm", range = 0.0..=1800.0, step = 50.0)]
    pub box_notch: f32,
    /// How far a cleared or saved ball is chipped, to its first touchdown
    #[config(default = 5734.0, unit = "mm", range = 300.0..=10000.0, step = 50.0)]
    pub clear_distance: f32,
    /// Acceleration of a dive, in times of the fast profile's: overshooting costs nothing
    #[config(default = 3.0, range = 1.0..=5.0, step = 0.1)]
    pub dive_accel_factor: f32,
    /// The keeper keeps diving this long after the ball has stopped rolling at the goal
    #[config(default = Duration::from_millis(100), range = Duration::ZERO..=Duration::from_secs(2))]
    pub dive_hold: Duration,
    /// The keeper keeps clearing this long after the ball has stopped asking for it
    #[config(default = Duration::from_millis(300), range = Duration::ZERO..=Duration::from_secs(2))]
    pub clear_hold: Duration,
}

/// Room between a keeper that is not on its line and the goal line, so that it turns
/// without touching the goal, mm.
const GOAL_LINE_GAP: f32 = 20.0;
/// The share of its distance from the goal that the keeper gives up per mm/s of ball speed:
/// from closer to the line it has more time for a fast ball. All of it at 6.5 m/s.
const RETREAT_PER_SPEED: f32 = 1.0 / 6500.0;
const MAX_RETREAT: f32 = 0.9;

#[derive(Record, Clone, Copy, PartialEq, Debug, Default)]
#[repr(u8)]
enum Phase {
    /// Stand between the ball and the goal.
    #[default]
    Block,
    Dive,
    Clear,
}

#[derive(Record, Clone, Copy, PartialEq, Debug, Default)]
#[repr(C)]
pub struct State {
    phase: Phase,
    /// When the ball last asked for the phase we are in.
    needed: Timestamp,
    /// The dive's plan of last tick, which the next one stays close to.
    plan: Option<intercept::Plan>,
}

impl State {
    fn enter(&mut self, phase: Phase, now: Timestamp) {
        *self = Self { phase, needed: now, plan: None };
    }

    fn advance(&mut self, ctx: &Ctx<'_>, know: &Know) {
        let cfg = &ctx.cfg.tactics.goalie;
        let defense = &know.defense;
        if !defense.dive_allowed {
            // The rules do not let us at the ball any more, so there is nothing to hold on to.
            self.enter(Phase::Block, ctx.now);
            return;
        }
        let (needed, hold) = match self.phase {
            Phase::Block => (false, Duration::ZERO),
            Phase::Dive => (defense.keeper_should_dive, cfg.dive_hold),
            Phase::Clear => (defense.keeper_should_clear, cfg.clear_hold),
        };
        if needed {
            self.needed = ctx.now;
        } else if self.phase == Phase::Clear && defense.keeper_should_dive {
            // A shot does not wait until the clearance is over.
            self.enter(Phase::Dive, ctx.now);
        } else if self.phase == Phase::Block || ctx.now - self.needed >= hold {
            let next = match (defense.keeper_should_dive, defense.keeper_should_clear) {
                (true, _) => Phase::Dive,
                (false, true) => Phase::Clear,
                (false, false) => Phase::Block,
            };
            self.enter(next, ctx.now);
        }
    }
}

pub fn tick(ctx: &Ctx<'_>, know: &Know, me: &Me, state: &mut State, order: &mut Order) {
    let color = if know.defense.ball_is_goaling { Color::RED } else { Color::YELLOW };
    draw::circle(me.position, 100.0, Style::outline(color, 10.0));

    if let Game::Penalty { ours: false, phase: PenaltyPhase::Prepare | PenaltyPhase::Ready } = ctx.game {
        *state = State::default();
        wait_on_goal_line(ctx, know, me, order);
        return;
    }
    state.advance(ctx, know);
    match state.phase {
        Phase::Block => {
            let target = block_position(ctx, know);
            draw::point(target, Color::BLUE);
            let goal = ctx.field.own_goal();
            // A point far away, so that the facing does not swing while the keeper moves.
            order.look_at(me, super::toward(goal, target, 10_000.0));
            allow_keeper(ctx, know, order.go(target, ctx.cfg.profiles.normal));
        }
        Phase::Dive => dive(ctx, know, me, state, order),
        Phase::Clear => clear(ctx, know, me, order),
    }
}

/// The obstacles that do not hold for the goalkeeper.
fn allow_keeper(ctx: &Ctx<'_>, know: &Know, drive: &mut Move) {
    drive.enter_own_penalty_area = true;
    if know.defense.dive_allowed {
        drive.ball = BallKeepOut::Never;
    }
    drive.exact_margins = matches!(ctx.game, Game::Running | Game::Penalty { ours: false, .. });
    drive.avoid_placement_line = true;
}

/// Before their penalty kick is in play the keeper has to touch its goal line. It may move
/// along it.
fn wait_on_goal_line(ctx: &Ctx<'_>, know: &Know, me: &Me, order: &mut Order) {
    let reach = (ctx.field.goal_width / 2.0 - ctx.robot_radius()).max(0.0);
    let y = block_position(ctx, know).y.clamp(-reach, reach);
    order.look_at(me, ctx.ball_pos());
    let target = ctx.field.own_goal().with_y(y);
    allow_keeper(ctx, know, order.go(target, ctx.cfg.profiles.normal));
}

/// Where the keeper stands against a ball that is not shot at the goal: on the way from the
/// ball to the middle of the goal, on the edge of a rectangle in front of it.
fn block_position(ctx: &Ctx<'_>, know: &Know) -> Vec2 {
    let cfg = &ctx.cfg.tactics.goalie;
    let field = ctx.field;
    let ball = know.defense.ball_from_goal(ctx);
    let direction = ball.normalize_or(Vec2::X);

    let depth = (field.penalty_area_depth - cfg.box_notch).max(0.0);
    let half_width = (field.penalty_area_width / 2.0 - cfg.box_notch).max(0.0);
    // The ball can be closer than the edge: the keeper stays on our side of it.
    let before_ball = (ball.length() - ctx.robot_radius() - ctx.ball_radius()).max(0.0);
    let mut distance = defense::reach_in_box(direction, depth, half_width).min(before_ball);

    distance *= 1.0 - (RETREAT_PER_SPEED * ctx.ball_speed()).clamp(0.0, MAX_RETREAT);

    // From the side only the near post is open.
    let start = cfg.tight_start_angle.rad();
    let tightness = (Angle::from_vec(direction).abs_rad() - (Angle::QUARTER_TURN.rad() - start)) / start;
    if tightness > 0.0 {
        let at_post = field.goal_width / 2.0 - field.robot_radius;
        distance = distance.min(half_width + (at_post - half_width) * tightness.min(1.0));
    }

    let mut target = field.own_goal() + direction * distance;
    target.x = target.x.max(field.own_goal().x + field.robot_radius + GOAL_LINE_GAP);
    target
}

/// Throws the keeper into the shot, without leaving the penalty area.
fn dive(ctx: &Ctx<'_>, know: &Know, me: &Me, state: &mut State, order: &mut Order) {
    let cfg = &ctx.cfg.tactics.goalie;
    let fast = ctx.cfg.profiles.fast;
    let profile = Profile { accel: fast.accel * cfg.dive_accel_factor, ..fast };
    let allowed = ctx.field.own_penalty_area(0.0, 0.0);

    let plan = intercept::find_goalie_plan(ctx, me, profile, allowed, state.plan.as_ref());
    let target = if let Some(plan) = plan {
        state.plan = Some(plan);
        plan.destination
    } else if let Some(hit) = know.defense.goal_line_hit {
        hit
    } else if let Some(path) = Line::along(ctx.ball_pos(), ctx.ball_vel()) {
        path.closest_point(me.position)
    } else {
        block_position(ctx, know)
    };
    let kick = Kick::Chip { distance: cfg.clear_distance };
    let drive = skills::defend::dive(ctx, me, allowed.nearest_inside(target), profile, kick, order);
    allow_keeper(ctx, know, drive);
}

/// Chips the ball up the field.
fn clear(ctx: &Ctx<'_>, know: &Know, me: &Me, order: &mut Order) {
    let angle = Angle::from_vec(ctx.field.opp_goal() - know.defense.ball_predicted);
    let kick = Kick::Chip { distance: ctx.cfg.tactics.goalie.clear_distance };
    skills::kick::kick_ball(ctx, me, angle, kick, true, order);
    // The distance the game state asks of everyone is not for the keeper at a ball in its
    // own area: at their penalty it would keep the keeper off a ball it has saved. The gap
    // the kick itself wants on the way round the ball stays.
    if let Request::Move(drive) = &mut order.drive
        && let BallKeepOut::AtLeast { radius } = drive.ball
    {
        drive.ball = BallKeepOut::Exactly { radius };
    }
}

#[cfg(test)]
mod tests {
    use base::geom::Segment;
    use base::msg::GameState;
    use base::rng::Rng;
    use testkit::assert_close;

    use super::*;
    use crate::know;
    use crate::testing::{Scene, THEM};

    /// Knowledge of the scene, with nothing asked of the keeper.
    fn quiet(scene: &Scene, dive_allowed: bool) -> Know {
        let mut know = know::update(&mut know::Memory::default(), &scene.ctx(), 1, true);
        know.defense.ball_predicted = scene.ctx().ball_pos();
        know.defense.dive_allowed = dive_allowed;
        know.defense.ball_is_goaling = false;
        know.defense.goal_line_hit = None;
        know.defense.keeper_should_dive = false;
        know.defense.keeper_should_clear = false;
        know
    }

    fn shot(scene: &Scene, hit: Vec2) -> Know {
        let mut know = quiet(scene, true);
        know.defense.ball_is_goaling = true;
        know.defense.goal_line_hit = Some(hit);
        know.defense.keeper_should_dive = true;
        know
    }

    fn run(scene: &Scene, know: &Know, state: &mut State) -> Order {
        let me = scene.me(0);
        let mut order = Order::new(&me);
        tick(&scene.ctx(), know, &me, state, &mut order);
        order
    }

    fn scene_with_ball(ball: Vec2, velocity: Vec2) -> Scene {
        let mut scene = Scene::new();
        scene.us(0, -5800.0, 0.0);
        scene.ball(ball, velocity);
        scene
    }

    #[test]
    fn blocks_between_ball_and_goal_inside_the_area() {
        let seed = 31;
        let mut rng = Rng::new(seed);
        for round in 0..2000 {
            let ball = rng.in_rect(Vec2::new(-6300.0, -4500.0), Vec2::new(6000.0, 4500.0));
            let velocity = if round % 2 == 0 { Vec2::ZERO } else { rng.in_circle(Vec2::ZERO, 8000.0) };
            let scene = scene_with_ball(ball, velocity);
            let field = scene.world.field;
            let target = run(&scene, &quiet(&scene, true), &mut State::default()).target().unwrap();
            assert!(field.own_penalty_area(-90.0, -90.0).contains(target), "seed {seed}: {ball} {target}");
            // The body covers the way from the ball to the middle of the goal, but for the
            // room to the goal line.
            if ball.x > -5800.0 {
                let way = Segment::new(ball, field.own_goal());
                assert!(way.distance(target) <= 110.5, "seed {seed}: {ball} {target}");
                assert!(target.x < ball.x, "seed {seed}: {ball} {target}");
            }

            let mirrored = scene_with_ball(ball * Vec2::new(1.0, -1.0), velocity * Vec2::new(1.0, -1.0));
            let other = run(&mirrored, &quiet(&mirrored, true), &mut State::default()).target().unwrap();
            assert_close!(target.x, other.x, 0.1, "seed {seed}: {ball}");
            assert_close!(target.y, -other.y, 0.1, "seed {seed}: {ball}");
        }
    }

    #[test]
    fn never_steps_past_a_ball_close_to_the_goal() {
        // The front edge of the keeper's own area is 900 mm out, behind these balls.
        for x in [500.0, 700.0, 850.0] {
            let scene = scene_with_ball(Vec2::new(-6000.0 + x, 0.0), Vec2::ZERO);
            let target = run(&scene, &quiet(&scene, false), &mut State::default()).target().unwrap();
            assert_close!(target.x, -6000.0 + x - 90.0 - scene.ctx().ball_radius(), 0.1);
        }
    }

    #[test]
    fn a_small_area_leaves_the_keeper_at_its_goal() {
        let mut scene = scene_with_ball(Vec2::new(0.0, 2000.0), Vec2::ZERO);
        scene.world.field.penalty_area_depth = 800.0;
        scene.world.field.penalty_area_width = 1600.0;
        let target = run(&scene, &quiet(&scene, true), &mut State::default()).target().unwrap();
        assert_eq!(target, Vec2::new(-5890.0, 0.0));
    }

    #[test]
    fn stays_on_the_goal_line_until_their_penalty_is_in_play() {
        let mut state = State::default();
        let mut penalty = |phase, y: f32| {
            let mut scene = scene_with_ball(Vec2::new(2000.0, y), Vec2::ZERO);
            scene.game(GameState::Penalty { team: THEM, phase });
            // Even with the ball asking for more.
            let order = run(&scene, &shot(&scene, Vec2::new(-6000.0, 500.0)), &mut state);
            let Request::Move(drive) = order.drive else { panic!("told to drive") };
            assert!(drive.enter_own_penalty_area);
            (drive.target, order.kick)
        };
        for phase in [PenaltyPhase::Prepare, PenaltyPhase::Ready] {
            for y in [-4000.0, 0.0, 300.0, 4400.0] {
                let (target, kick) = penalty(phase, y);
                assert_eq!(target.x, -6000.0);
                assert!(target.y.abs() <= 810.0);
                assert_eq!(kick, Kick::None);
            }
        }
        assert_ne!(penalty(PenaltyPhase::InPlay, 0.0).1, Kick::None, "free to dive");
    }

    #[test]
    fn dives_into_a_shot_and_stays_in_the_area() {
        let hit = Vec2::new(-6000.0, 600.0);
        let from = Vec2::new(-3000.0, 1500.0);
        let scene = scene_with_ball(from, (hit - from).normalize() * 4000.0);
        let order = run(&scene, &shot(&scene, hit), &mut State::default());
        let target = order.target().unwrap();
        let path = Line::through(from, hit).unwrap();
        assert!(path.distance(target) <= 90.0, "{target} is in the ball's way");
        assert!(target.y > 90.0, "{target} is on the side of the shot");
        assert!(scene.world.field.own_penalty_area(0.0, 0.0).contains(target));
        assert!(matches!(order.kick, Kick::Chip { .. }));
    }

    #[test]
    fn a_shot_ends_a_clearance_at_once() {
        let hit = Vec2::new(-6000.0, 700.0);
        let from = Vec2::new(-4500.0, 700.0);
        let mut scene = scene_with_ball(from, Vec2::ZERO);
        let mut lying = quiet(&scene, true);
        lying.defense.keeper_should_clear = true;
        let mut state = State::default();
        run(&scene, &lying, &mut state);
        assert_eq!(state.phase, Phase::Clear);

        scene.ball(from, Vec2::new(-5000.0, 0.0));
        scene.world.time += Duration::from_millis(10);
        let target = run(&scene, &shot(&scene, hit), &mut state).target().unwrap();
        assert_eq!(state.phase, Phase::Dive);
        assert!((target.y - 700.0).abs() <= 90.0, "{target}");
    }

    #[test]
    fn clears_a_saved_penalty_from_close_by() {
        // TyrSharp's kick kept the distance of the game state (`Skills/KickBall.cs`, the
        // dynamic ball obstacle), which at their penalty holds the keeper half a metre off.
        let ball = Vec2::new(-5200.0, 300.0);
        for game in [GameState::Running, GameState::Penalty { team: THEM, phase: PenaltyPhase::InPlay }] {
            let mut scene = scene_with_ball(ball, Vec2::ZERO);
            scene.game(game);
            let mut lying = quiet(&scene, true);
            lying.defense.keeper_should_clear = true;
            let mut state = State::default();
            let order = run(&scene, &lying, &mut state);
            assert_eq!(state.phase, Phase::Clear);
            let Request::Move(drive) = order.drive else { panic!("the keeper does not drive: {order:?}") };
            assert!(drive.enter_own_penalty_area);
            assert!(drive.target.distance(ball) < 200.0, "{game:?}: {}", drive.target);
            // Nothing that navigation widens to the stop distance.
            let own = matches!(drive.ball, BallKeepOut::Exactly { radius } if radius < 100.0);
            assert!(own || drive.ball == BallKeepOut::Never, "{game:?}: {:?}", drive.ball);
        }
    }

    #[test]
    fn holds_a_dive_for_a_moment_but_not_past_a_stop() {
        let hit = Vec2::new(-6000.0, 0.0);
        let mut scene = scene_with_ball(Vec2::new(-4000.0, 0.0), Vec2::new(-3000.0, 0.0));
        let mut state = State::default();
        run(&scene, &shot(&scene, hit), &mut state);
        // The ball was deflected and rolls out of the area. The keeper does not follow it.
        scene.ball(Vec2::new(-4000.0, 1000.0), Vec2::new(300.0, 3000.0));
        scene.us(0, -5800.0, 1500.0);
        scene.world.time += Duration::from_millis(50);
        let target = run(&scene, &quiet(&scene, true), &mut state).target().unwrap();
        assert_eq!(state.phase, Phase::Dive);
        assert!(scene.world.field.own_penalty_area(0.0, 0.0).contains(target), "{target}");

        let mut stopped = state;
        run(&scene, &quiet(&scene, false), &mut stopped);
        assert_eq!(stopped.phase, Phase::Block);

        scene.world.time += Duration::from_millis(60);
        run(&scene, &quiet(&scene, true), &mut state);
        assert_eq!(state.phase, Phase::Block);
    }
}
