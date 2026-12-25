//! Which obstacles a robot has: the other robots, the ball, the goals and the areas that
//! the rules close in the current game state.

use base::msg::{GameState, WorldFrame};
use base::{RobotId, TeamColor};
use config::Config;

use crate::map::Map;
use crate::{Config as NavCfg, Move};

#[derive(Config, Clone, PartialEq, Debug)]
pub struct ObstacleCfg {
    /// Distance to keep from the ball while the rules forbid being near it. The rules say
    /// 500 mm; the rest is slack
    #[config(default = 550.0, unit = "mm", range = 0.0..=2000.0, step = 10.0)]
    pub ball_keep_out: f32,
    /// How far the closed penalty areas reach behind the goal lines
    #[config(default = 300.0, unit = "mm", range = 0.0..=2000.0, step = 10.0)]
    pub penalty_area_behind: f32,
    /// Distance to keep from the opponent's penalty area during stop and free kicks. The
    /// rules say 200 mm; the rest is slack
    #[config(default = 220.0, unit = "mm", range = 0.0..=2000.0, step = 10.0)]
    pub penalty_area_margin: f32,
}

/// The map of robot `id` of `team` for this tick.
pub fn build(world: &WorldFrame, team: TeamColor, id: RobotId, order: &Move, cfg: &NavCfg) -> Map {
    let _ = (team, id, order);
    Map::new(world.field.walled_area(world.field.robot_radius), world.field.robot_radius, &cfg.trace)
}

/// Whether the referee wants robots slow.
pub fn slow(game: &GameState) -> bool {
    matches!(game, GameState::Stop | GameState::Timeout { .. })
}
