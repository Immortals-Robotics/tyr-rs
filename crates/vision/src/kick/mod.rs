//! Kicks: noticing one, and fitting the ball model to the detections after it.
//!
//! A tracker follows the ball with a constant-velocity filter, which lags behind a kick and
//! knows nothing about a ball in the air. So when a kick is [detected](detect), estimators
//! fit the trajectory model of [`base::ball`] to the raw detections since the kick: one for
//! a [flat] kick, one for a [chip]. While a fit is good, the ball's velocity, spin and height
//! come from it.

pub mod chip;
pub mod detect;
pub mod flat;

use base::field::FieldGeometry;
use base::msg::raw::CameraCalibration;
use base::msg::{BallModel, BallState, RobotState};
use base::numeric::line::fit_line;
use base::{Angle, FixedVec, RobotArray, RobotId, TeamColor, Timestamp, Vec2, Vec3};
use config::Config;

use crate::ball::RawBall;

/// The most detections an estimator fits to.
pub const MAX_RECORDS: usize = 50;
/// The most detections a detected kick brings along.
pub const MAX_EVENT_BALLS: usize = 16;

/// The filtered robots of both teams, indexed by [`TeamColor::index`].
pub type Robots = [RobotArray<RobotState>; 2];

#[derive(Config, Clone, Copy, Debug, PartialEq)]
pub struct KickCfg {
    pub detect: detect::DetectCfg,
    pub flat: flat::FlatCfg,
    pub chip: chip::ChipCfg,
}

/// What an estimator needs to know about the moment it is called in.
#[derive(Clone, Copy, Debug)]
pub struct Ctx<'a> {
    /// The time of the frame being built.
    pub time: Timestamp,
    pub model: &'a BallModel,
    pub field: &'a FieldGeometry,
    /// The cameras whose position is known.
    pub cameras: &'a [CameraCalibration],
    pub cfg: &'a KickCfg,
}

/// Where a robot is and where it faces.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Pose {
    pub position: Vec2,
    pub angle: Angle,
}

/// A kick that a detector noticed.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct KickEvent {
    pub team: TeamColor,
    pub robot: RobotId,
    /// The kicking robot at the time of the kick.
    pub kicker: Pose,
    /// Where the ball was kicked from.
    pub position: Vec2,
    pub time: Timestamp,
    /// Noticed from a jump in the ball's velocity, within three frames. That is early, and
    /// too little to tell a chip by.
    pub fast: bool,
    /// The detections since the kick, oldest first.
    pub balls: FixedVec<RawBall, MAX_EVENT_BALLS>,
}

impl KickEvent {
    /// The direction the ball left in, as a unit vector. `None` when the detections do not
    /// show one yet.
    pub fn direction(&self) -> Option<Vec2> {
        fit_line(self.balls.iter().map(|ball| ball.position)).map(|line| line.direction)
    }
}

/// Which fit a [`KickFit`] comes from.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Solver {
    /// Flat, assuming the ball only slides: linear.
    #[default]
    FlatSliding,
    /// Flat, with the slide and the roll.
    FlatTwoPhase,
    /// Flat, for a ball that arrived with spin and was redirected.
    FlatRedirect,
    /// Chip from a known position: velocity and kick time.
    ChipVelocity,
    /// Chip seen by two cameras: position, velocity and kick time.
    ChipPositionVelocity,
    /// Chip after its first bounce: velocity, through the bounces.
    ChipBounces,
}

/// A kick that explains the detections since.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct KickFit {
    /// The ball as it left the kicker: on the ground at the kick position, with the kick
    /// velocity (upwards too for a chip) and its spin.
    pub kick: BallState,
    /// When it left.
    pub time: Timestamp,
    /// The mean distance between the fitted trajectory and the detections, mm.
    pub error: f64,
    pub solver: Solver,
}

impl KickFit {
    /// The ball at `time` if nothing has touched it since the kick.
    pub fn state_at(&self, model: &BallModel, time: Timestamp) -> BallState {
        base::ball::predict(&self.kick, model, time - self.time)
    }
}

/// The detections an estimator fits to. When full it thins out the older ones, so that a
/// long kick keeps its start and its newest part.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Records {
    balls: FixedVec<RawBall, MAX_RECORDS>,
    /// The next one to go.
    prune: u8,
}

impl Records {
    /// The newest this many are never removed.
    const KEEP_NEWEST: usize = MAX_RECORDS / 5;

    /// Appends `ball`. The oldest `keep_first` records are never removed to make room.
    pub fn push(&mut self, ball: RawBall, keep_first: usize) {
        if self.balls.is_full() {
            // Removing index p, then p + 1 of what is left, and so on drops every second
            // record of the old part.
            let mut prune = self.prune as usize;
            if prune < keep_first || prune >= MAX_RECORDS - Self::KEEP_NEWEST {
                prune = keep_first;
            }
            self.balls.remove(prune);
            self.prune = (prune + 1) as u8;
        }
        let pushed = self.balls.push(ball);
        debug_assert!(pushed, "room was made above");
    }

    pub fn as_slice(&self) -> &[RawBall] {
        &self.balls
    }
}

/// Where a camera at `camera` sees a ball at `ball` on the ground plane. The ball must be
/// below the camera.
pub fn project_to_ground(ball: Vec3, camera: Vec3) -> Vec2 {
    let scale = camera.z / (camera.z - ball.z);
    camera.truncate() + (ball - camera).truncate() * scale
}

/// The position of the camera with this id, if its calibration is known.
pub fn camera_position(cameras: &[CameraCalibration], id: u32) -> Option<Vec3> {
    cameras.iter().find(|camera| camera.camera == id).map(|camera| camera.position)
}

/// Whether a ball on the ground at `position` would be under a robot.
pub fn under_a_robot(robots: &Robots, position: Vec2, robot_radius: f32) -> bool {
    robots
        .iter()
        .flat_map(|team| team.iter())
        .any(|(_, robot)| robot.position.distance_squared(position) < robot_radius * robot_radius)
}

#[cfg(test)]
mod tests {
    use super::*;
    use base::Duration;

    fn ball(frame: u32) -> RawBall {
        RawBall {
            frame,
            captured: Timestamp::ZERO + Duration::from_millis(10) * i64::from(frame),
            ..Default::default()
        }
    }

    #[test]
    fn records_keep_the_start_and_the_newest() {
        for keep_first in [0, 1] {
            let mut records = Records::default();
            for frame in 0..400 {
                records.push(ball(frame), keep_first);
                let frames: Vec<u32> = records.as_slice().iter().map(|ball| ball.frame).collect();
                assert!(frames.is_sorted(), "{frames:?}");
                assert_eq!(frames.len(), (frame as usize + 1).min(MAX_RECORDS));
                // The newest ten are all there.
                let newest = &frames[frames.len().saturating_sub(Records::KEEP_NEWEST)..];
                assert!(newest.iter().rev().zip((0..=frame).rev()).all(|(a, b)| *a == b), "{frames:?}");
                if keep_first == 1 {
                    assert_eq!(frames[0], 0);
                }
            }
            // The old part has become sparse instead of being cut off: it reaches back three
            // times as far as the records would if they were the newest ones.
            let frames: Vec<u32> = records.as_slice().iter().map(|ball| ball.frame).collect();
            assert!(frames[keep_first] + 3 * (MAX_RECORDS as u32) < 399, "{frames:?}");
        }
    }

    #[test]
    fn a_ball_in_the_air_projects_away_from_the_camera() {
        let camera = Vec3::new(0.0, 0.0, 4000.0);
        assert_eq!(project_to_ground(Vec3::new(1000.0, -500.0, 0.0), camera), Vec2::new(1000.0, -500.0));
        // Halfway up, the line from the camera reaches the ground twice as far out.
        assert_eq!(project_to_ground(Vec3::new(1000.0, -500.0, 2000.0), camera), Vec2::new(2000.0, -1000.0));
    }
}
