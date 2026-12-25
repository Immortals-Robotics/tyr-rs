//! A world to test against: build a scene, take a [`Ctx`] of it.

use base::msg::{BallState, Feedback, GameState, RobotFeedback, RobotState, WorldFrame};
use base::{Angle, Duration, MAX_ROBOTS, RobotId, TeamColor, Timestamp, Vec2, Vec3};

use crate::Config;
use crate::ctx::{Ctx, Game, Me};
use crate::role::Role;

pub(crate) const US: TeamColor = TeamColor::Blue;
pub(crate) const THEM: TeamColor = TeamColor::Yellow;

pub(crate) fn id(robot: usize) -> RobotId {
    RobotId::from_index(robot)
}

/// Everything a [`Ctx`] borrows. Division A, open play, the ball at rest in the centre, no
/// robots, until told otherwise.
pub(crate) struct Scene {
    pub(crate) world: WorldFrame,
    pub(crate) cfg: Config,
    pub(crate) feedback: Feedback,
    pub(crate) commanded: [Vec2; MAX_ROBOTS],
    pub(crate) facing: [Angle; MAX_ROBOTS],
    pub(crate) roles: [Option<Role>; MAX_ROBOTS],
    pub(crate) ball_moving: bool,
    pub(crate) restart_kicker: Option<RobotId>,
    pub(crate) placement_pass: bool,
}

impl Scene {
    pub(crate) fn new() -> Self {
        let mut world = WorldFrame { time: Timestamp::ZERO + Duration::from_secs(10), ..Default::default() };
        world.ball = Some(BallState::default());
        world.referee.game = GameState::Running;
        world.referee.since = world.time;
        world.referee.positive_half = THEM;
        Self {
            world,
            cfg: Config::default(),
            feedback: Feedback { team: US, ..Default::default() },
            commanded: [Vec2::ZERO; MAX_ROBOTS],
            facing: [Angle::ZERO; MAX_ROBOTS],
            roles: [None; MAX_ROBOTS],
            ball_moving: false,
            restart_kicker: None,
            placement_pass: false,
        }
    }

    /// Puts one of our robots at rest at (`x`, `y`), facing +x.
    pub(crate) fn us(&mut self, robot: usize, x: f32, y: f32) -> &mut RobotState {
        self.add(US, robot, x, y)
    }

    /// Puts an opponent at rest at (`x`, `y`), facing +x.
    pub(crate) fn them(&mut self, robot: usize, x: f32, y: f32) -> &mut RobotState {
        self.add(THEM, robot, x, y)
    }

    fn add(&mut self, team: TeamColor, robot: usize, x: f32, y: f32) -> &mut RobotState {
        let robots = &mut self.world.robots[team.index()];
        robots
            .insert(id(robot), RobotState { position: Vec2::new(x, y), quality: 1.0, ..Default::default() });
        robots.get_mut(id(robot)).expect("inserted on the line above")
    }

    /// Puts the ball on the ground at `position`, rolling with `velocity`.
    pub(crate) fn ball(&mut self, position: Vec2, velocity: Vec2) {
        self.ball_moving = velocity.length() > 250.0;
        self.world.ball = Some(BallState {
            position: position.extend(0.0),
            velocity: velocity.extend(0.0),
            // Rolling without slipping.
            spin: velocity / self.world.ball_model.radius,
            last_seen: self.world.time,
        });
    }

    /// The ball in the air.
    pub(crate) fn ball_3d(&mut self, position: Vec3, velocity: Vec3) {
        self.ball_moving = velocity.truncate().length() > 250.0;
        self.world.ball =
            Some(BallState { position, velocity, spin: Vec2::ZERO, last_seen: self.world.time });
    }

    pub(crate) fn game(&mut self, game: GameState) {
        self.world.referee.game = game;
    }

    /// Robot `robot` of ours reports the ball at its dribbler.
    pub(crate) fn has_ball(&mut self, robot: usize) {
        let report = RobotFeedback { time: self.world.time, ball_contact: true, ..Default::default() };
        self.feedback.robots.insert(id(robot), report);
    }

    pub(crate) fn ctx(&self) -> Ctx<'_> {
        Ctx {
            now: self.world.time,
            team: US,
            cfg: &self.cfg,
            world: &self.world,
            field: &self.world.field,
            game: Game::from_referee(&self.world.referee.game, US),
            game_since: self.world.referee.since,
            ball: self.world.ball.unwrap_or_default(),
            feedback: &self.feedback,
            commanded: &self.commanded,
            facing: &self.facing,
            roles: &self.roles,
            ball_moving: self.ball_moving,
            restart_kicker: self.restart_kicker,
            placement_pass: self.placement_pass,
        }
    }

    /// Our robot `robot`, which must be in the scene.
    pub(crate) fn me(&self, robot: usize) -> Me {
        self.ctx().me(id(robot)).expect("the robot is in the scene")
    }
}
