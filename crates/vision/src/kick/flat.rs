//! The estimator for a kick along the ground.

use base::Ring;
use base::msg::BallState;
use config::Config;

use super::{Ctx, KickEvent, KickFit, Robots};
use crate::ball::RawBall;

#[derive(Config, Clone, Copy, Debug, PartialEq)]
pub struct FlatCfg {}

/// Fits flat kicks to the detections since one kick.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct FlatEstimator {}

impl FlatEstimator {
    /// Starts from a detected kick. `before` holds the filtered ball in the time before it,
    /// oldest first.
    pub fn new<const N: usize>(_event: &KickEvent, _before: &Ring<BallState, N>, _ctx: &Ctx<'_>) -> Self {
        Self {}
    }

    /// Takes one more detection and fits again.
    pub fn add(&mut self, _ball: &RawBall, _ctx: &Ctx<'_>) {}

    /// The best fit to the detections so far.
    pub fn fit(&self) -> Option<&KickFit> {
        None
    }

    /// Whether this kick is over: the detections no longer follow it, or by now the ball has
    /// reached a robot or left the field.
    pub fn is_done(&self, _robots: &Robots, _ctx: &Ctx<'_>) -> bool {
        true
    }
}
