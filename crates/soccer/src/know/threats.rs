//! Which opponents are worth marking, and what marking one costs.

use base::{FixedVec, MAX_ROBOTS, Record, RobotId};

use crate::ctx::{Ctx, Me};

/// An opponent that could score if it got the ball.
#[derive(Record, Clone, Copy, PartialEq, Debug, Default)]
#[repr(C)]
pub struct Threat {
    pub opponent: RobotId,
    /// From 0 to 1.
    pub score: f32,
}

/// The opponents worth marking, the most dangerous first.
pub fn update(_ctx: &Ctx<'_>) -> FixedVec<Threat, MAX_ROBOTS> {
    FixedVec::new()
}

/// What it costs `me` to mark `opponent`, in seconds. `None` when the opponent is gone.
pub fn mark_cost(ctx: &Ctx<'_>, _me: &Me, opponent: RobotId) -> Option<f32> {
    ctx.opp().get(opponent).map(|_| 0.0)
}
