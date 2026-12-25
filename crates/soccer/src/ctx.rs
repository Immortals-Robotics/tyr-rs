//! What every part of the AI reads in a tick, and nothing it can write.
//!
//! The world here is already predicted to the time the commands take effect, and our goal is
//! at -x.

use base::ball;
use base::field::FieldGeometry;
use base::msg::{BallState, Feedback, GameState, PenaltyPhase, RobotState, WorldFrame};
use base::{Angle, Duration, MAX_ROBOTS, RobotArray, RobotId, TeamColor, Timestamp, Vec2};
use nav::traj::{Path, Profile, bang_bang};

use crate::Config;
use crate::cfg::RobotCaps;
use crate::role::Role;

/// One tick's view of the world.
#[derive(Clone, Copy)]
pub struct Ctx<'a> {
    /// The moment the world is predicted to: when this tick's commands reach the robots.
    pub now: Timestamp,
    /// Time since the previous tick.
    pub dt: Duration,
    pub team: TeamColor,
    pub cfg: &'a Config,
    pub world: &'a WorldFrame,
    pub field: &'a FieldGeometry,
    pub game: Game,
    /// When the game state last changed.
    pub game_since: Timestamp,
    /// The ball. At the centre and at rest until it is seen for the first time.
    pub ball: BallState,
    pub feedback: &'a Feedback,
    /// The velocity commanded to each of our robots last tick, by id. This is what the robot
    /// is doing now; its filtered velocity lags behind.
    pub commanded: &'a [Vec2; MAX_ROBOTS],
    /// Where each of our robots was told to face last tick, by id.
    pub facing: &'a [Angle; MAX_ROBOTS],
    /// Who plays what. While the roles are being assigned this is last tick's answer, and
    /// from then on this tick's.
    pub roles: &'a [Option<Role>; MAX_ROBOTS],
    /// The ball is rolling, with hysteresis so that a slow ball does not flicker between
    /// "at rest" and "moving".
    pub ball_moving: bool,
}

/// The referee's state from our side: who "we" are is already decided.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Game {
    /// Nobody may move. Also when no referee was ever heard, or the referee went silent.
    Halt,
    Stop,
    Running,
    Timeout {
        ours: bool,
    },
    Kickoff {
        ours: bool,
        ready: bool,
    },
    Penalty {
        ours: bool,
        phase: PenaltyPhase,
    },
    FreeKick {
        ours: bool,
    },
    Placement {
        ours: bool,
        target: Vec2,
    },
}

impl Game {
    pub fn from_referee(game: &GameState, us: TeamColor) -> Self {
        match *game {
            GameState::Unknown | GameState::Lost | GameState::Halt => Self::Halt,
            GameState::Stop => Self::Stop,
            GameState::Running => Self::Running,
            GameState::Timeout { team } => Self::Timeout { ours: team == us },
            GameState::Kickoff { team, ready } => Self::Kickoff { ours: team == us, ready },
            GameState::Penalty { team, phase } => Self::Penalty { ours: team == us, phase },
            GameState::FreeKick { team } => Self::FreeKick { ours: team == us },
            GameState::BallPlacement { team, target } => Self::Placement { ours: team == us, target },
        }
    }

    pub fn running(&self) -> bool {
        matches!(self, Self::Running)
    }

    /// We may touch the ball now: open play, or our kick once the referee has let it go.
    pub fn can_kick_ball(&self) -> bool {
        match *self {
            Self::Running | Self::FreeKick { ours: true } | Self::Kickoff { ours: true, ready: true } => true,
            Self::Penalty { ours: true, phase } => phase != PenaltyPhase::Prepare,
            _ => false,
        }
    }

    /// The rules let us near the ball.
    pub fn allowed_near_ball(&self) -> bool {
        matches!(
            self,
            Self::Running
                | Self::FreeKick { ours: true }
                | Self::Kickoff { ours: true, .. }
                | Self::Penalty { ours: true, .. }
                | Self::Placement { ours: true, .. }
        )
    }

    /// A robot may kick or chip the ball. Besides the states in which we play, this is true
    /// for their penalty kick, where our goalkeeper clears the shot.
    pub fn may_touch_ball(&self) -> bool {
        self.can_kick_ball()
            || matches!(self, Self::Penalty { ours: false, .. } | Self::Placement { ours: true, .. })
    }

    pub fn placement(&self) -> Option<Vec2> {
        match *self {
            Self::Placement { target, .. } => Some(target),
            _ => None,
        }
    }
}

/// One of our robots, as a tactic or a skill sees it.
#[derive(Clone, Copy, Debug)]
pub struct Me {
    pub id: RobotId,
    pub position: Vec2,
    /// Filtered, so it lags. See [`Me::commanded`].
    pub velocity: Vec2,
    pub angle: Angle,
    /// rad/s.
    pub angular_velocity: f32,
    /// The velocity commanded last tick: what the robot is doing now.
    pub commanded: Vec2,
    /// Where the robot was told to face last tick.
    pub facing: Angle,
    pub caps: RobotCaps,
    /// The robot reports the ball at its dribbler.
    pub has_ball: bool,
    /// From the centre to the flat front, mm.
    pub front: f32,
}

impl Me {
    /// The middle of the flat front, where the ball is kicked from.
    pub fn kicker(&self) -> Vec2 {
        self.position + self.angle.to_vec() * self.front
    }
}

impl<'a> Ctx<'a> {
    pub fn own(&self) -> &'a RobotArray<RobotState> {
        self.world.team(self.team)
    }

    pub fn opp(&self) -> &'a RobotArray<RobotState> {
        self.world.team(self.team.opposite())
    }

    /// `None` for a robot that is not on the field.
    pub fn me(&self, id: RobotId) -> Option<Me> {
        let state = self.own().get(id)?;
        let caps = self.cfg.robots[id.index()];
        Some(Me {
            id,
            position: state.position,
            velocity: state.velocity,
            angle: state.angle,
            angular_velocity: state.angular_velocity,
            commanded: self.commanded[id.index()],
            facing: self.facing[id.index()],
            caps,
            has_ball: self.feedback.robots.get(id).is_some_and(|feedback| feedback.ball_contact),
            front: caps.front(self.field.robot_radius),
        })
    }

    /// The ball on the ground plane.
    pub fn ball_pos(&self) -> Vec2 {
        self.ball.position.truncate()
    }

    /// The ball's velocity over the ground, mm/s.
    pub fn ball_vel(&self) -> Vec2 {
        self.ball.velocity.truncate()
    }

    pub fn ball_speed(&self) -> f32 {
        self.ball_vel().length()
    }

    /// The ball `after` from now, if nothing touches it.
    pub fn ball_in(&self, after: Duration) -> BallState {
        ball::predict(&self.ball, &self.world.ball_model, after)
    }

    pub fn ball_radius(&self) -> f32 {
        self.world.ball_model.radius
    }

    pub fn robot_radius(&self) -> f32 {
        self.field.robot_radius
    }

    pub fn our_keeper(&self) -> Option<RobotId> {
        self.world.referee.goalkeeper(self.team)
    }

    pub fn their_keeper(&self) -> Option<RobotId> {
        self.world.referee.goalkeeper(self.team.opposite())
    }

    /// How long the game has been in its current state.
    pub fn game_elapsed(&self) -> Duration {
        self.now - self.game_since
    }

    /// Our robot that plays a role for which `matches` holds.
    pub fn robot_with_role(&self, matches: impl Fn(&Role) -> bool) -> Option<RobotId> {
        RobotId::all().find(|id| self.roles[id.index()].as_ref().is_some_and(&matches))
    }
}

/// Seconds a robot at `position` moving with `velocity` needs to stop at `target`.
pub fn reach_time(position: Vec2, velocity: Vec2, target: Vec2, profile: Profile) -> f32 {
    bang_bang(position, velocity, target, profile).duration()
}

impl Me {
    /// Seconds to stop at `target`, from what the robot is doing now.
    pub fn reach_time(&self, target: Vec2, profile: Profile) -> f32 {
        reach_time(self.position, self.commanded, target, profile)
    }
}
