//! How dangerous the ball is to our goal, for the goalkeeper and the defenders.

use base::ball;
use base::msg::{BallModel, BallState};
use base::{Duration, Record, Vec2};
use config::Config as ConfigDerive;
use record::{Color, Style, draw};

use crate::ctx::{Ctx, Game};

/// How far the ball has to be past the halfway line to change sides.
const HALFWAY_MARGIN: f32 = 500.0;
/// A ball slower than this, mm/s, is no shot: it stops within 200 mm, and its direction is
/// mostly noise.
const MIN_SHOT_SPEED: f32 = 300.0;

#[derive(ConfigDerive, Clone, Copy, PartialEq, Debug)]
pub struct Cfg {
    /// How far ahead of the ball the defence positions itself
    #[config(default = Duration::from_millis(150), range = Duration::ZERO..=Duration::from_secs(1))]
    pub prediction: Duration,
    /// The goalkeeper dives when the ball reaches the goal within this time
    #[config(default = Duration::from_secs(3), range = Duration::ZERO..=Duration::from_secs(10))]
    pub dive_time: Duration,
    /// The goalkeeper clears a ball in or near the penalty area that is slower than this
    #[config(default = 1000.0, unit = "mm/s", range = 0.0..=8000.0, step = 50.0)]
    pub clear_max_speed: f32,
    /// How far outside the penalty area the goalkeeper still clears a ball
    #[config(default = 200.0, unit = "mm", range = 0.0..=1000.0, step = 10.0)]
    pub clear_margin: f32,
    /// A ball that crosses the goal line this far beside a post still counts as a shot at the
    /// goal
    #[config(default = 100.0, unit = "mm", range = 0.0..=1000.0, step = 10.0)]
    pub goal_margin: f32,
    /// For how long we stay in defence after the other team took a kickoff or a free kick,
    /// wherever the ball is: it still has it then
    #[config(default = Duration::from_secs(2), range = Duration::ZERO..=Duration::from_secs(10))]
    pub after_their_restart: Duration,
}

/// What is known about the ball and our goal this tick.
#[derive(Clone, Copy, Debug)]
pub struct Defense {
    /// The ball is in our half, with hysteresis around the halfway line, or the other team has
    /// just taken a restart.
    pub is_defending: bool,
    /// The ball will cross our goal line in the goal or just beside it, if nothing stops it.
    /// False for one that comes to rest before the line.
    pub ball_is_goaling: bool,
    /// Where it will cross the goal line. `Some` exactly when `ball_is_goaling`.
    pub goal_line_hit: Option<Vec2>,
    /// Seconds until it crosses the goal line. `f32::MAX` when it is not goaling.
    pub goal_reach_time: f32,
    /// The game state lets the goalkeeper dive and clear.
    pub dive_allowed: bool,
    pub keeper_should_dive: bool,
    pub keeper_should_clear: bool,
    /// The ball a little into the future, kept between the goal lines. Defence positions
    /// are built on this point.
    pub ball_predicted: Vec2,
}

impl Defense {
    /// `ball_predicted` as seen from the middle of our goal. A ball on or behind the goal
    /// line counts as lying just in front of it, so this always points into the field and
    /// is never zero.
    pub fn ball_from_goal(&self, ctx: &Ctx<'_>) -> Vec2 {
        let ball = self.ball_predicted - ctx.field.own_goal();
        ball.with_x(ball.x.max(ctx.ball_radius().max(1.0)))
    }
}

/// What defence knowledge remembers between ticks.
#[derive(Record, Clone, Copy, PartialEq, Debug, Default)]
#[repr(C)]
pub struct Memory {
    pub is_defending: bool,
    /// Open play goes on from a kickoff or a free kick of the other team.
    their_restart: bool,
}

pub fn update(memory: &mut Memory, ctx: &Ctx<'_>) -> Defense {
    let cfg = &ctx.cfg.know.defense;
    let goal = ctx.field.own_goal();

    let changes_side_at = if memory.is_defending { HALFWAY_MARGIN } else { -HALFWAY_MARGIN };
    memory.is_defending = ctx.ball_pos().x < changes_side_at;
    match ctx.game {
        Game::Kickoff { ours: false, .. } | Game::FreeKick { ours: false } => memory.their_restart = true,
        Game::Running => {}
        _ => memory.their_restart = false,
    }
    memory.is_defending |=
        memory.their_restart && ctx.game == Game::Running && ctx.game_elapsed() < cfg.after_their_restart;

    let reach = ctx.field.goal_width / 2.0 + cfg.goal_margin;
    let shot = crossing(&ctx.ball, &ctx.world.ball_model, goal.x).filter(|shot| shot.y.abs() <= reach);
    let goal_line_hit = shot.map(|shot| Vec2::new(goal.x, shot.y));
    let goal_reach_time = shot.map_or(f32::MAX, |shot| shot.after.as_secs_f32());
    let ball_is_goaling = shot.is_some();

    let edge = goal.x.abs() - ctx.ball_radius();
    let ahead = ctx.ball_in(cfg.prediction).position.truncate();
    let ball_predicted = Vec2::new(ahead.x.clamp(-edge, edge), ahead.y);
    let ball_in_extended_area = ctx.field.own_penalty_area(cfg.clear_margin, 0.0).contains(ball_predicted);

    let dive_allowed = matches!(ctx.game, Game::Running | Game::Penalty { ours: false, .. });
    let keeper_should_dive = dive_allowed && ball_is_goaling && goal_reach_time < cfg.dive_time.as_secs_f32();
    let keeper_should_clear =
        dive_allowed && !ball_is_goaling && ball_in_extended_area && ctx.ball_speed() < cfg.clear_max_speed;

    if let Some(hit) = goal_line_hit {
        draw::segment(ctx.ball_pos(), hit, Color::RED);
        draw::circle(hit, 50.0, Color::RED);
    }
    draw::circle(ball_predicted, 100.0, Style::outline(Color::RED, 10.0));

    Defense {
        is_defending: memory.is_defending,
        ball_is_goaling,
        goal_line_hit,
        goal_reach_time,
        dive_allowed,
        keeper_should_dive,
        keeper_should_clear,
        ball_predicted,
    }
}

/// How far a ray from the middle of our goal goes until it leaves the box that reaches
/// `depth` into the field and `half_width` to both sides. `direction` is a unit vector.
pub fn reach_in_box(direction: Vec2, depth: f32, half_width: f32) -> f32 {
    let along = |length: f32, part: f32| if part > 0.0 { length / part } else { f32::INFINITY };
    along(depth, direction.x).min(along(half_width, direction.y.abs()))
}

/// The ball on our goal line.
#[derive(Clone, Copy)]
struct Crossing {
    y: f32,
    after: Duration,
}

/// When and where a ball that is shot towards -x gets to `goal_line`. `None` when it stops
/// short of it or is already past it.
fn crossing(ball: &BallState, model: &BallModel, goal_line: f32) -> Option<Crossing> {
    /// Every ball has stopped by now, or is far outside.
    const REST: Duration = Duration::from_secs(60);
    /// Halvings of `REST`, down to 0.06 ms: less than 1 mm for the fastest ball.
    const STEPS: u32 = 20;

    let shot = ball.velocity.x < 0.0 && ball.velocity.truncate().length() >= MIN_SHOT_SPEED;
    let is_past = |ball: &BallState| ball.position.x <= goal_line;
    if !shot || is_past(ball) || !is_past(&ball::predict(ball, model, REST)) {
        return None;
    }
    let (mut before, mut after) = (0, REST.as_nanos());
    for _ in 0..STEPS {
        let middle = (before + after) / 2;
        if is_past(&ball::predict(ball, model, Duration::from_nanos(middle))) {
            after = middle;
        } else {
            before = middle;
        }
    }
    let after = Duration::from_nanos(after);
    Some(Crossing { y: ball::predict(ball, model, after).position.y, after })
}

#[cfg(test)]
mod tests {
    use base::msg::{GameState, PenaltyPhase};
    use base::rng::Rng;
    use testkit::{assert_close, for_seeds};

    use super::*;
    use crate::testing::{Scene, THEM, US};

    fn fresh(scene: &Scene) -> Defense {
        update(&mut Memory::default(), &scene.ctx())
    }

    #[test]
    fn defending_does_not_flicker_at_the_halfway_line() {
        let mut memory = Memory::default();
        let mut at = |x: f32| {
            let mut scene = Scene::new();
            scene.ball(Vec2::new(x, 0.0), Vec2::ZERO);
            update(&mut memory, &scene.ctx()).is_defending
        };
        for _ in 0..5 {
            assert!(!at(-400.0) && !at(400.0));
        }
        assert!(at(-600.0));
        for _ in 0..5 {
            assert!(at(400.0) && at(-400.0));
        }
        assert!(!at(600.0));
    }

    /// Goes through `games`, a second each and with the ball in the other half, and says for how
    /// long we then defend in open play.
    fn defends_for(games: &[GameState]) -> Duration {
        const DT: Duration = Duration::from_millis(100);
        let mut memory = Memory::default();
        let mut scene = Scene::new();
        scene.ball(Vec2::new(2000.0, 0.0), Vec2::ZERO);
        for game in games {
            scene.game(*game);
            scene.world.referee.since = scene.world.time;
            for _ in 0..10 {
                update(&mut memory, &scene.ctx());
                scene.world.time += DT;
            }
        }
        scene.game(GameState::Running);
        scene.world.referee.since = scene.world.time;
        while update(&mut memory, &scene.ctx()).is_defending {
            scene.world.time += DT;
            assert!(scene.ctx().game_elapsed() < Duration::from_secs(60), "{games:?}");
        }
        scene.ctx().game_elapsed()
    }

    #[test]
    fn after_their_restart_we_stay_in_defence_for_a_while() {
        let kickoff = |team| GameState::Kickoff { team, ready: true };
        let free_kick = |team| GameState::FreeKick { team };
        let hold = crate::Config::default().know.defense.after_their_restart;
        for game in [kickoff(THEM), free_kick(THEM)] {
            assert_eq!(defends_for(&[GameState::Stop, game]), hold, "{game:?}");
            // Whatever came in between, that restart is over.
            for between in [GameState::Stop, GameState::Halt, GameState::Lost, kickoff(US), free_kick(US)] {
                assert_eq!(defends_for(&[game, between]), Duration::ZERO, "{game:?} {between:?}");
            }
        }
    }

    #[test]
    fn a_shot_at_the_goal() {
        let mut scene = Scene::new();
        scene.ball(Vec2::new(-3000.0, 600.0), Vec2::new(-3000.0, -300.0));
        let defense = fresh(&scene);
        assert!(defense.ball_is_goaling && defense.keeper_should_dive && !defense.keeper_should_clear);
        let hit = defense.goal_line_hit.expect("it is goaling");
        assert_close!(hit.x, -6000.0, 1e-3);
        assert_close!(hit.y, 300.0, 0.5);
        // The rolling ball brakes, so it takes longer than at its present speed. By hand, from
        // 3000² t²: s = v t - a t² / 2.
        let (v, s, a) = (Vec2::new(3000.0, 300.0).length(), Vec2::new(3000.0, 300.0).length(), 260.0_f32);
        let time = (v - (v * v - 2.0 * a * s).sqrt()) / a;
        assert_close!(defense.goal_reach_time, time, 1e-3);
        assert!(time > 1.04);
    }

    #[test]
    fn what_is_no_shot_at_the_goal() {
        let mut scene = Scene::new();
        let mut goaling = |x: f32, y: f32, vx: f32, vy: f32| {
            scene.ball(Vec2::new(x, y), Vec2::new(vx, vy));
            let defense = fresh(&scene);
            assert_eq!(defense.ball_is_goaling, defense.goal_line_hit.is_some());
            assert_eq!(defense.ball_is_goaling, defense.goal_reach_time < f32::MAX);
            assert!(defense.ball_is_goaling || !defense.keeper_should_dive);
            defense.ball_is_goaling
        };
        assert!(!goaling(-3000.0, 0.0, -3000.0, 1100.0), "wide");
        assert!(goaling(-3000.0, 0.0, -3000.0, 950.0), "just beside the post");
        assert!(!goaling(-3000.0, 0.0, 3000.0, 0.0), "away from our goal");
        // 1000 mm/s takes a rolling ball 1.9 m.
        assert!(!goaling(-3000.0, 0.0, -1000.0, 0.0), "stops before the line");
        assert!(goaling(-4200.0, 0.0, -1000.0, 0.0), "just gets there");
        assert!(!goaling(-6050.0, 0.0, -1000.0, 0.0), "already behind the line");
        assert!(!goaling(-5900.0, 0.0, -200.0, 0.0), "too slow");
    }

    #[test]
    fn the_keeper_clears_a_ball_that_stops_in_front_of_the_goal() {
        let mut scene = Scene::new();
        // It rolls towards the goal and comes to rest 700 mm from it.
        scene.ball(Vec2::new(-4600.0, 0.0), Vec2::new(-600.0, 0.0));
        let defense = fresh(&scene);
        assert!(defense.keeper_should_clear && !defense.keeper_should_dive);
        scene.game(GameState::Penalty { team: THEM, phase: PenaltyPhase::Ready });
        assert!(fresh(&scene).dive_allowed);
        for game in [GameState::Stop, GameState::Penalty { team: US, phase: PenaltyPhase::Ready }] {
            scene.game(game);
            let defense = fresh(&scene);
            assert!(!defense.dive_allowed && !defense.keeper_should_clear && !defense.keeper_should_dive);
        }
    }

    #[test]
    fn mirrored_balls_are_as_dangerous_and_the_prediction_stays_between_the_goals() {
        for_seeds(300, |seed| {
            let mut rng = Rng::new(seed);
            let at = rng.in_rect(Vec2::new(-6100.0, -4500.0), Vec2::new(6100.0, 4500.0));
            let velocity = rng.in_circle(Vec2::ZERO, 6500.0);
            let (mut scene, mut mirrored) = (Scene::new(), Scene::new());
            scene.ball(at, velocity);
            mirrored.ball(Vec2::new(at.x, -at.y), Vec2::new(velocity.x, -velocity.y));
            let (a, b) = (fresh(&scene), fresh(&mirrored));
            assert_eq!(a.ball_is_goaling, b.ball_is_goaling, "seed {seed}");
            assert_eq!(a.keeper_should_clear, b.keeper_should_clear, "seed {seed}");
            let (from_a, from_b) = (a.ball_from_goal(&scene.ctx()), b.ball_from_goal(&mirrored.ctx()));
            assert!(from_a.distance(Vec2::new(from_b.x, -from_b.y)) < 1e-3, "seed {seed}");
            assert!(a.ball_predicted.x.abs() < 6000.0, "seed {seed}");
            assert!(from_a.x > 0.0, "seed {seed}");
        });
    }
}
