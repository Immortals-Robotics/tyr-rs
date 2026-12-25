//! The estimator for a chip kick.

use config::Config;

use super::{Ctx, KickEvent, KickFit, Robots};
use crate::ball::RawBall;

#[derive(Config, Clone, Copy, Debug, PartialEq)]
pub struct ChipCfg {}

/// Fits chip kicks to the detections since one kick.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ChipEstimator {}

impl ChipEstimator {
    /// Starts from a detected kick.
    pub fn new(_event: &KickEvent, _ctx: &Ctx<'_>) -> Self {
        Self {}
    }

    /// Takes one more detection and fits again.
    pub fn add(&mut self, _ball: &RawBall, _ctx: &Ctx<'_>) {}

    /// The fit to the detections so far.
    pub fn fit(&self) -> Option<&KickFit> {
        None
    }

    /// Whether this kick is over: the detections no longer follow it, or by now the ball has
    /// landed on a robot, come to rest or left the field.
    pub fn is_done(&self, _robots: &Robots, _ctx: &Ctx<'_>) -> bool {
        true
    }
}
