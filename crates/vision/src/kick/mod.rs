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
use base::{Angle, Duration, FixedVec, Ring, RobotArray, RobotId, TeamColor, Timestamp, Vec2, Vec3};
use config::Config;

use crate::ball::RawBall;
use chip::ChipEstimator;
use flat::FlatEstimator;

/// The most detections an estimator fits to.
pub const MAX_RECORDS: usize = 50;
/// The most detections a detected kick brings along.
pub const MAX_EVENT_BALLS: usize = 16;

/// The filtered robots of both teams, indexed by [`TeamColor::index`].
pub type Robots = [RobotArray<RobotState>; 2];

#[derive(Config, Clone, Copy, Debug, PartialEq)]
pub struct KickCfg {
    /// The fit of the other estimator takes over when its error is smaller by this part
    #[config(default = 0.2, range = 0.0..=1.0)]
    pub switch_margin: f32,
    /// A detected kick whose direction differs by more than this from the kick being followed
    /// is a new kick
    #[config(default = Angle::from_deg(20.0), range = 0.0..=180.0)]
    pub new_kick_angle: Angle,
    /// A detected kick further than this from where the kick being followed started is a new
    /// kick
    #[config(default = 500.0, unit = "mm", range = 0.0..=5000.0)]
    pub new_kick_distance: f32,
    /// This long after a kick, the estimator that fits it worse is given up
    #[config(default = Duration::from_millis(500), range = Duration::ZERO..=Duration::from_secs(10))]
    pub settle_time: Duration,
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
#[derive(base::Record, Clone, Copy, Debug, Default, PartialEq)]
#[repr(C)]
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
#[derive(base::Record, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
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
#[derive(base::Record, Clone, Copy, Debug, Default, PartialEq)]
#[repr(C)]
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
#[derive(base::Record, Clone, Copy, Debug, Default, PartialEq)]
#[repr(C)]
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

/// How many states of the published ball are kept for an estimator to look back at.
const BEFORE: usize = 20;
/// The least time between two of them.
const BEFORE_INTERVAL: Duration = Duration::from_millis(10);

/// The two ways a ball is kicked, and the two estimators.
#[derive(base::Record, Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Kind {
    Flat,
    Chip,
}

/// The estimators that follow the current kick, and which of them is believed.
#[derive(base::Record, Clone, Copy, Debug, Default, PartialEq)]
#[repr(C)]
pub struct Kicks {
    flat: Option<FlatEstimator>,
    chip: Option<ChipEstimator>,
    /// The estimator whose fit is published.
    best: Option<Kind>,
    /// Time of the newest detected kick that was taken up.
    last_kick: Timestamp,
    /// The published ball of the recent past, oldest first.
    before: Ring<BallState, BEFORE>,
    before_time: Timestamp,
}

impl Kicks {
    /// Keeps the ball published for `time`, for a later kick to look back at.
    pub fn remember(&mut self, ball: &BallState, time: Timestamp) {
        if self.before.is_empty() || time - self.before_time >= BEFORE_INTERVAL {
            self.before.push(*ball);
            self.before_time = time;
        }
    }

    /// Which estimator is believed, if any.
    pub fn best(&self) -> Option<Kind> {
        self.best
    }

    /// Moves on to `ctx.time`. `raw` is the detection of the ball that the frame being
    /// processed added, and `event` the kick found in it. Returns the fit to publish the ball
    /// from.
    pub fn update(
        &mut self,
        event: Option<&KickEvent>,
        raw: Option<&RawBall>,
        robots: &Robots,
        ctx: &Ctx<'_>,
    ) -> Option<KickFit> {
        if let Some(raw) = raw {
            if let Some(flat) = &mut self.flat {
                flat.add(raw, ctx);
            }
            if let Some(chip) = &mut self.chip {
                chip.add(raw, ctx);
            }
        }

        let flat_done = self.flat.is_some_and(|flat| flat.is_done(robots, ctx));
        let chip_done = self.chip.is_some_and(|chip| chip.is_done(robots, ctx));
        // Both follow the same kick. When the one that explains it says it is over, it is.
        let kick_over = match self.best {
            Some(Kind::Flat) => flat_done,
            Some(Kind::Chip) => chip_done,
            None => false,
        };
        if flat_done || kick_over {
            self.flat = None;
        }
        if chip_done || kick_over {
            self.chip = None;
        }

        if let Some(event) = event {
            self.on_kick(event, ctx);
        }
        self.choose(ctx)
    }

    fn fit(&self, kind: Kind) -> Option<&KickFit> {
        match kind {
            Kind::Flat => self.flat.as_ref()?.fit(),
            Kind::Chip => self.chip.as_ref()?.fit(),
        }
    }

    fn on_kick(&mut self, event: &KickEvent, ctx: &Ctx<'_>) {
        let Some(direction) = event.direction() else {
            return;
        };
        let followed = self.best.and_then(|kind| self.fit(kind));
        // A chipped ball jumps from one camera's view of it to the next, and every bounce
        // turns its velocity. Both look like kicks.
        if self.best == Some(Kind::Chip)
            && followed.is_some_and(|fit| fit.state_at(ctx.model, ctx.time).is_airborne())
        {
            return;
        }
        let new_kick = followed.is_some_and(|fit| {
            let velocity = fit.kick.velocity.truncate();
            velocity == Vec2::ZERO
                || Angle::from_vec(velocity).distance(Angle::from_vec(direction))
                    > ctx.cfg.new_kick_angle.rad()
                || fit.kick.position.truncate().distance(event.position) > ctx.cfg.new_kick_distance
        });
        // A kick found by the jump in velocity has too few detections to tell a chip by. The
        // slow detector finds it again a few frames later.
        if !event.fast && (self.chip.is_none() || new_kick) {
            self.chip = Some(ChipEstimator::new(event, ctx));
        }
        if self.flat.is_none() || new_kick {
            self.flat = Some(FlatEstimator::new(event, &self.before, ctx));
        }
        self.last_kick = event.time;
    }

    /// Decides which fit is believed.
    fn choose(&mut self, ctx: &Ctx<'_>) -> Option<KickFit> {
        let error = |fit: Option<&KickFit>| fit.map(|fit| fit.error);
        let (flat, chip) = (error(self.fit(Kind::Flat)), error(self.fit(Kind::Chip)));
        let of = |kind| match kind {
            Kind::Flat => flat,
            Kind::Chip => chip,
        };
        let better = match (flat, chip) {
            (Some(flat), Some(chip)) if chip < flat => Kind::Chip,
            (Some(_), _) => Kind::Flat,
            (None, Some(_)) => Kind::Chip,
            (None, None) => {
                self.best = None;
                return None;
            }
        };
        // The one believed so far stays unless the other is clearly better.
        let margin = f64::from(1.0 - ctx.cfg.switch_margin);
        let stays = self
            .best
            .and_then(of)
            .is_some_and(|believed| of(better).is_some_and(|error| error >= believed * margin));
        if !stays {
            self.best = Some(better);
        }
        let best = self.best?;
        let fit = *self.fit(best)?;

        if ctx.time - self.last_kick > ctx.cfg.settle_time {
            match best {
                Kind::Flat if chip.is_some_and(|error| error > fit.error) => self.chip = None,
                Kind::Chip if flat.is_some_and(|error| error > fit.error) => self.flat = None,
                _ => {}
            }
        }
        Some(fit)
    }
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
