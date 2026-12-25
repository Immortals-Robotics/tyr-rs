//! Noticing a kick in the ball's recent detections.
//!
//! Each camera keeps a short [`History`] of the frames in which it saw the ball, and a kick
//! is looked for in the history of one camera at a time. Two detectors read it: a fast one
//! that needs three frames, and a slow one that needs five and checks more.

use base::{Ring, RobotArray, Timestamp, Vec2};
use config::Config;

use super::{KickEvent, Pose, Robots};
use crate::ball::{MergedBall, RawBall};

/// The frames a camera's history holds.
pub const HISTORY: usize = 5;

#[derive(Config, Clone, Copy, Debug, PartialEq)]
pub struct DetectCfg {}

/// The ball and the robots at one frame in which a camera saw the ball.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Sample {
    /// The time the merged values are for.
    pub time: Timestamp,
    /// The merged ball.
    pub position: Vec2,
    /// This camera's detection.
    pub raw: RawBall,
    /// The merged robots, indexed by `TeamColor::index`.
    pub robots: [RobotArray<Pose>; 2],
}

/// The last frames in which one camera saw the ball, oldest first.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct History {
    samples: Ring<Sample, HISTORY>,
}

impl History {
    /// Adds a frame of this camera. Does nothing unless `ball.raw` is a detection of it.
    pub fn push(&mut self, _ball: &MergedBall, _robots: &Robots, _cfg: &DetectCfg) {}

    pub fn samples(&self) -> &Ring<Sample, HISTORY> {
        &self.samples
    }
}

/// Looks for a kick in `own`, the history of the camera that has just seen the ball. `all`
/// are the histories of every camera, `own` included. `last_kick` is the time of the last
/// kick the slow detector found, on any camera; it is updated.
pub fn detect<'a>(
    _own: &History,
    _all: impl Iterator<Item = &'a History> + Clone,
    _last_kick: &mut Option<Timestamp>,
    _cfg: &DetectCfg,
) -> Option<KickEvent> {
    None
}
