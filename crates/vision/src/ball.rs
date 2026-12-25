//! Ball detections, the tracker of one ball on one camera, and the merge across cameras.

use base::{Timestamp, Vec2};

/// One ball detection, with where it comes from.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct RawBall {
    /// The ball's image projected to the ground, mm. For a ball in the air this is not the
    /// point below it.
    pub position: Vec2,
    /// When the image was taken, on the stack's clock.
    pub captured: Timestamp,
    /// The camera's id as it sends it.
    pub camera: u32,
    /// The camera's frame number.
    pub frame: u32,
    /// From 0 to 1, by vision's own measure.
    pub confidence: f32,
}

/// The ball over all cameras at one moment.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct MergedBall {
    /// The moment `position` is for.
    pub time: Timestamp,
    pub position: Vec2,
    /// mm/s.
    pub velocity: Vec2,
    /// The newest detections of the merged trackers, weighted like `position`.
    pub raw_position: Vec2,
    /// The detection that this frame added to the merge, if it added one.
    pub raw: Option<RawBall>,
}
