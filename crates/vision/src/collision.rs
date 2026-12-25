//! What a ball does when it runs into a robot.

use base::Vec2;
use base::geom::RobotShape;
use config::Config;

#[derive(Config, Clone, Copy, Debug, PartialEq)]
pub struct CollisionCfg {
    /// Distance from the centre of a robot to its flat front
    #[config(default = 75.0, unit = "mm", range = 0.0..=90.0)]
    pub center_to_front: f32,
    /// The part of its speed towards the robot that a ball loses against the round hull
    #[config(default = 0.6, range = 0.0..=1.0)]
    pub max_hull_loss: f32,
    /// The part of its speed towards the robot that a ball loses against the flat front
    #[config(default = 1.0, range = 0.0..=1.0)]
    pub max_front_loss: f32,
    /// A ball higher than this flies over the robots
    #[config(default = 130.0, unit = "mm", range = 0.0..=1000.0)]
    pub max_height: f32,
}

/// A robot in the ball's way.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Obstacle {
    pub shape: RobotShape,
    /// mm/s.
    pub velocity: Vec2,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Hull,
    Front,
}

/// A ball that is inside a robot, which it cannot be.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Hit {
    pub side: Side,
    /// The ball's velocity after the bounce, mm/s. `None` when the ball is already on its way
    /// out.
    pub velocity: Option<Vec2>,
}

/// Whether a ball at `position` moving at `velocity` has run into `robot`, and how it leaves.
pub fn collide(
    _robot: &Obstacle,
    _ball_radius: f32,
    _position: Vec2,
    _velocity: Vec2,
    _cfg: &CollisionCfg,
) -> Option<Hit> {
    None
}
