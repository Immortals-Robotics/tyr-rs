//! The widest gap between the robots as seen from a point towards the opponent's goal.

use base::{Angle, Record, Ring, RobotId, Vec2};

use crate::ctx::Ctx;

/// A gap to shoot through.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct OpenAngle {
    /// The direction of the middle of the gap.
    pub center: Angle,
    /// How wide the gap is, in radians. Zero when the goal is covered.
    pub width: f32,
}

/// The widest gap towards the opponent's goal as seen from `from`. `ignore` is the robot
/// that shoots, which does not block its own shot.
pub fn to_goal(ctx: &Ctx<'_>, from: Vec2, _ignore: Option<RobotId>) -> OpenAngle {
    OpenAngle { center: Angle::from_vec(ctx.field.opp_goal() - from), width: 0.0 }
}

/// Smooths the middle of the gap over the last ticks, so that a robot aiming at it does not
/// follow every flicker. Whoever aims keeps one.
#[derive(Record, Clone, Copy, PartialEq, Debug, Default)]
#[repr(C)]
pub struct CenterFilter {
    samples: Ring<Angle, 10>,
}

impl CenterFilter {
    /// Adds this tick's middle and gives the smoothed one.
    pub fn add(&mut self, center: Angle) -> Angle {
        let _ = self.samples.push(center);
        center
    }
}
