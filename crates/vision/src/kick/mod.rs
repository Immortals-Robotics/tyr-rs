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
    /// This long after a kick, the estimator that fits it worse is given up. Until then a
    /// flat kick that ends, at a robot say, leaves the chip estimator to show that the ball
    /// went over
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
    /// The error of the flat fit when it ended before the kick had settled, while the chip
    /// estimator of that kick lives on. A chip fit has to do better than that.
    flat_ended: Option<f64>,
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
        // Except early on: a chip is first taken for a flat kick, and a flat kick ends at the
        // robot in front of the ball that the chip goes over.
        let settled = ctx.time - self.last_kick > ctx.cfg.settle_time;
        let kick_over = match self.best {
            Some(Kind::Flat) if !settled && flat_done && !chip_done && self.chip.is_some() => {
                self.flat_ended = self.fit(Kind::Flat).map(|fit| fit.error);
                false
            }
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
        self.judge_chip_alone(settled, &ctx.cfg.chip);
        self.choose(ctx)
    }

    /// A chip estimator left alone by a flat one that ended early has until the kick settles
    /// to come up with a chip, and its fit has to be better than the flat one was. What
    /// comes off a robot can always be fitted as some chip, but not well.
    fn judge_chip_alone(&mut self, settled: bool, cfg: &chip::ChipCfg) {
        let Some(bar) = self.flat_ended else {
            return;
        };
        let is_chip = self.chip.is_some_and(|chip| chip.is_chip(cfg));
        let lost = self.fit(Kind::Chip).is_some_and(|fit| fit.error >= bar) || (settled && !is_chip);
        if lost {
            self.chip = None;
        }
        if settled || self.chip.is_none() {
            self.flat_ended = None;
        }
    }

    /// What one of the estimators has come to, believed or not.
    pub fn fit(&self, kind: Kind) -> Option<&KickFit> {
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
            && followed
                .is_some_and(|fit| base::ball::is_flying(&fit.state_at(ctx.model, ctx.time), ctx.model))
        {
            return;
        }
        let new_kick = match followed {
            Some(fit) => {
                let velocity = fit.kick.velocity.truncate();
                velocity == Vec2::ZERO
                    || Angle::from_vec(velocity).distance(Angle::from_vec(direction))
                        > ctx.cfg.new_kick_angle.rad()
                    || fit.kick.position.truncate().distance(event.position) > ctx.cfg.new_kick_distance
            }
            // Of a kick without a fit only its time is known. The detectors report one kick
            // more than once, at about the same time.
            None => event.time - self.last_kick > ctx.cfg.detect.slow.min_interval,
        };
        if new_kick {
            // Whatever found it, the old estimators follow another kick.
            (self.flat, self.chip, self.flat_ended) = (None, None, None);
        }
        // A kick found by the jump in velocity has too few detections to tell a chip by. The
        // slow detector finds it again a few frames later.
        if !event.fast && self.chip.is_none() {
            self.chip = Some(ChipEstimator::new(event, ctx));
        }
        // The flat estimator of this kick has said that the kick is over. The same kick
        // reported once more does not start it again.
        if self.flat.is_none() && self.flat_ended.is_none() {
            self.flat = Some(FlatEstimator::new(event, &self.before, ctx));
        }
        self.last_kick = event.time;
    }

    /// Decides which fit is believed.
    fn choose(&mut self, ctx: &Ctx<'_>) -> Option<KickFit> {
        let error = |fit: Option<&KickFit>| fit.map(|fit| fit.error);
        let (flat, chip_fit) = (error(self.fit(Kind::Flat)), error(self.fit(Kind::Chip)));
        // The hop of a flat kick fits a chip better too.
        let chip = chip_fit.filter(|_| self.chip.is_some_and(|chip| chip.is_chip(&ctx.cfg.chip)));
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
        if best == Kind::Chip
            && let Some(chip) = &mut self.chip
        {
            chip.believe();
        }
        let fit = *self.fit(best)?;

        if ctx.time - self.last_kick > ctx.cfg.settle_time {
            match best {
                Kind::Flat if chip_fit.is_some_and(|error| error > fit.error) => self.chip = None,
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
    use core::ops::Range;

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

    const START: Timestamp = Timestamp::from_nanos(5_000_000_000);
    const FRAME: Duration = Duration::from_millis(10);

    /// One camera above the centre of a division B field.
    struct World {
        model: BallModel,
        field: FieldGeometry,
        cameras: [CameraCalibration; 1],
        cfg: KickCfg,
    }

    impl World {
        fn new() -> Self {
            Self {
                model: BallModel::default(),
                field: FieldGeometry::DIVISION_B,
                cameras: [CameraCalibration { camera: 0, position: Vec3::new(0.0, 0.0, 4000.0) }],
                cfg: KickCfg::default(),
            }
        }

        fn at(&self, frame: i64) -> Ctx<'_> {
            let time = START + FRAME * frame;
            Ctx { time, model: &self.model, field: &self.field, cameras: &self.cameras, cfg: &self.cfg }
        }

        /// What the camera sees in `frame` of a ball that was `kick` in frame `kicked`.
        fn seen(&self, kick: &BallState, kicked: i64, frame: i64) -> RawBall {
            let ball = base::ball::predict(kick, &self.model, FRAME * (frame - kicked));
            RawBall {
                position: project_to_ground(ball.position, self.cameras[0].position),
                captured: START + FRAME * frame,
                camera: 0,
                frame: frame as u32,
                confidence: 1.0,
            }
        }

        /// The kick as a detector reports it in frame `kicked + balls - 1`.
        fn event(&self, kick: &BallState, kicked: i64, balls: i64, fast: bool) -> KickEvent {
            KickEvent {
                position: kick.position.truncate(),
                time: START + FRAME * kicked,
                fast,
                balls: (kicked..kicked + balls).map(|frame| self.seen(kick, kicked, frame)).collect(),
                ..Default::default()
            }
        }

        /// Runs `kicks` over the frames, one detection each.
        fn follow(
            &self,
            kicks: &mut Kicks,
            kick: &BallState,
            kicked: i64,
            frames: Range<i64>,
        ) -> Option<KickFit> {
            let mut fit = None;
            for frame in frames {
                let raw = self.seen(kick, kicked, frame);
                fit = kicks.update(None, Some(&raw), &Robots::default(), &self.at(frame));
            }
            fit
        }
    }

    fn flat(from: Vec2, velocity: Vec2) -> BallState {
        BallState { position: from.extend(0.0), velocity: velocity.extend(0.0), ..Default::default() }
    }

    fn chip(from: Vec2, velocity: Vec3) -> BallState {
        BallState { position: from.extend(0.0), velocity, ..Default::default() }
    }

    #[test]
    fn a_fast_kick_starts_the_flat_estimator_and_a_slow_one_the_chip_estimator_too() {
        let world = World::new();
        let kick = flat(Vec2::new(-1000.0, 0.0), Vec2::new(4000.0, 1000.0));
        let mut kicks = Kicks::default();
        assert_eq!(kicks.update(None, None, &Robots::default(), &world.at(0)), None);

        let fast = world.event(&kick, 0, 3, true);
        let fit = kicks.update(Some(&fast), None, &Robots::default(), &world.at(2)).expect("a flat fit");
        assert!(fit.kick.velocity.distance(kick.velocity) < 50.0, "{fit:?}");
        assert!(kicks.flat.is_some() && kicks.chip.is_none());
        assert_eq!(kicks.best(), Some(Kind::Flat));

        // The slow detector finds the same kick two frames later. The flat estimator goes on.
        let flat = kicks.flat;
        let slow = world.event(&kick, 0, 5, false);
        kicks.update(Some(&slow), None, &Robots::default(), &world.at(4));
        assert_eq!(kicks.flat, flat);
        assert_eq!(kicks.chip, Some(ChipEstimator::new(&slow, &world.at(4))));

        // A second later the ball has rolled on as fitted, and the chip estimator, which never
        // had a fit, has given up.
        let fit = world.follow(&mut kicks, &kick, 0, 5..100).expect("still followed");
        assert!(fit.kick.velocity.distance(kick.velocity) < 5.0, "{fit:?}");
        assert!(fit.error < 1.0);
        assert_eq!((kicks.best(), kicks.chip), (Some(Kind::Flat), None));
    }

    #[test]
    fn a_kick_back_the_way_the_ball_came_is_a_new_kick() {
        let world = World::new();
        let out = flat(Vec2::new(-1000.0, 0.0), Vec2::new(2000.0, 0.0));
        let mut kicks = Kicks::default();
        kicks.update(Some(&world.event(&out, 0, 5, false)), None, &Robots::default(), &world.at(4));
        world.follow(&mut kicks, &out, 0, 5..20);

        // A robot 400 mm on sends it straight back. TyrSharp compares the directions without
        // their sign, sees the same kick, and goes on fitting the old one.
        let back = flat(Vec2::new(-600.0, 0.0), Vec2::new(-3000.0, 0.0));
        let event = world.event(&back, 20, 5, false);
        let fit = kicks.update(Some(&event), None, &Robots::default(), &world.at(24)).expect("a fit");
        assert_eq!(fit.time, START + FRAME * 20);
        assert!(fit.kick.velocity.distance(back.velocity) < 50.0, "{fit:?}");
        assert_eq!(kicks.chip, Some(ChipEstimator::new(&event, &world.at(24))));
    }

    #[test]
    fn a_kick_somewhere_else_is_a_new_kick() {
        let world = World::new();
        let first = flat(Vec2::new(-1000.0, 0.0), Vec2::new(2000.0, 0.0));
        let mut kicks = Kicks::default();
        kicks.update(Some(&world.event(&first, 0, 5, false)), None, &Robots::default(), &world.at(4));
        world.follow(&mut kicks, &first, 0, 5..10);
        // The same direction, but 600 mm to the side: another ball, or one that was moved.
        let second = flat(Vec2::new(-1000.0, 600.0), Vec2::new(2000.0, 0.0));
        let event = world.event(&second, 10, 5, false);
        let fit = kicks.update(Some(&event), None, &Robots::default(), &world.at(14)).expect("a fit");
        assert_eq!(fit.time, START + FRAME * 10);
        // The same kick reported again, as the detectors do, changes nothing.
        let (flat, chip) = (kicks.flat, kicks.chip);
        kicks.update(Some(&world.event(&second, 10, 5, true)), None, &Robots::default(), &world.at(14));
        assert_eq!((kicks.flat, kicks.chip), (flat, chip));
    }

    #[test]
    fn a_chip_takes_over_when_it_fits_clearly_better_and_its_bounces_are_no_kicks() {
        let world = World::new();
        let kick = chip(Vec2::new(-1500.0, 500.0), Vec3::new(2500.0, -800.0, 3500.0));
        let mut kicks = Kicks::default();
        let event = world.event(&kick, 0, 5, false);
        kicks.update(Some(&event), None, &Robots::default(), &world.at(4));
        assert_eq!(kicks.best(), Some(Kind::Flat));

        let mut switched = None;
        for frame in 5..60 {
            let before = (kicks.fit(Kind::Flat).map(|fit| fit.error), kicks.best());
            let raw = world.seen(&kick, 0, frame);
            let fit = kicks.update(None, Some(&raw), &Robots::default(), &world.at(frame));
            if before.1 == Some(Kind::Flat) && kicks.best() == Some(Kind::Chip) {
                // The flat fit was believed, and is given up only for one clearly better.
                let (flat, chip) =
                    (kicks.fit(Kind::Flat).map_or(f64::INFINITY, |fit| fit.error), fit.unwrap().error);
                assert!(chip < 0.8 * flat, "frame {frame}: {chip} against {flat}");
                switched = Some(frame);
            }
        }
        // A camera sees a chip as a ball that speeds up along the ground. Twenty frames are
        // enough to tell.
        assert!(switched.is_some_and(|frame| frame < 20), "{switched:?}");
        let fit = *kicks.fit(Kind::Chip).unwrap();
        assert!(fit.kick.velocity.distance(kick.velocity) < 100.0, "{fit:?}");
        // The flat estimator, which fits worse, went half a second after the kick.
        assert!(kicks.flat.is_none());

        // In the air the ball's image jumps and turns as cameras change, which the detectors
        // take for kicks.
        let chip = kicks.chip;
        let false_alarm = world.event(&flat(Vec2::new(0.0, 0.0), Vec2::new(0.0, 3000.0)), 55, 5, false);
        let after = kicks.update(Some(&false_alarm), None, &Robots::default(), &world.at(60));
        assert_eq!((kicks.flat, kicks.chip, after), (None, chip, Some(fit)));

        // So does a bounce: the ball comes down after 0.71 s and goes on slower.
        world.follow(&mut kicks, &kick, 0, 60..75).expect("still the chip");
        let chip = kicks.chip;
        let landed = base::ball::predict(&kick, &world.model, FRAME * 72);
        assert!(landed.velocity.z > 0.0, "{landed:?}");
        let bounce = world.event(&flat(landed.position.truncate(), Vec2::new(900.0, 1500.0)), 72, 4, false);
        let after = kicks.update(Some(&bounce), None, &Robots::default(), &world.at(75));
        assert_eq!((kicks.flat, kicks.chip, kicks.best()), (None, chip, Some(Kind::Chip)));
        assert_eq!(after.map(|fit| fit.solver), Some(Solver::ChipBounces));
    }

    #[test]
    fn the_believed_fit_stays_unless_the_other_is_clearly_better() {
        let world = World::new();
        let fit = |error| KickFit {
            kick: chip(Vec2::ZERO, Vec3::new(3000.0, 0.0, 2000.0)),
            time: START,
            error,
            solver: Solver::default(),
        };
        let mut kicks = Kicks { last_kick: START, ..Default::default() };
        let mut choose = |flat: f64, chip: f64| {
            kicks.flat = Some(FlatEstimator::with_fit(fit(flat)));
            kicks.chip = Some(ChipEstimator::with_fit(fit(chip)));
            kicks.choose(&world.at(1)).map(|fit| fit.error);
            kicks.best()
        };
        // Nothing is believed yet: the one that fits better.
        assert_eq!(choose(10.0, 11.0), Some(Kind::Flat));
        // The two errors go up and down with the noise. A fifth better is not noise.
        assert_eq!(choose(10.0, 9.0), Some(Kind::Flat));
        assert_eq!(choose(10.0, 8.1), Some(Kind::Flat));
        assert_eq!(choose(10.0, 7.9), Some(Kind::Chip));
        assert_eq!(choose(7.0, 7.9), Some(Kind::Chip));
        assert_eq!(choose(6.4, 7.9), Some(Kind::Chip));
        assert_eq!(choose(6.2, 7.9), Some(Kind::Flat));
    }

    #[test]
    fn the_hop_of_a_flat_kick_is_not_a_chip() {
        let world = World::new();
        let at_height = |height: f32| {
            let climb = (2.0 * base::ball::GRAVITY * height).sqrt();
            chip(Vec2::new(-1500.0, 500.0), Vec3::new(4500.0, 0.0, climb))
        };
        for (height, believed) in [(40.0, false), (65.0, false), (100.0, true), (300.0, true)] {
            let kick = at_height(height);
            let mut kicks = Kicks::default();
            let event = world.event(&kick, 0, 5, false);
            kicks.update(Some(&event), None, &Robots::default(), &world.at(4));
            let mut chips = 0;
            for frame in 5..16 {
                world.follow(&mut kicks, &kick, 0, frame..frame + 1);
                chips += u32::from(kicks.best() == Some(Kind::Chip));
            }
            // As a chip it fits better either way.
            let error = |kind| kicks.fit(kind).map_or(f64::INFINITY, |fit| fit.error);
            assert!(error(Kind::Chip) < 0.8 * error(Kind::Flat), "{height} mm");
            assert_eq!(chips > 0, believed, "{height} mm");
        }

        // More detections bring the height of a chip down below that. It stays a chip, also
        // after a frame in which nothing fitted.
        let fit = |height, error| KickFit {
            kick: at_height(height),
            time: START,
            error,
            solver: Solver::default(),
        };
        let mut kicks = Kicks { last_kick: START, ..Default::default() };
        kicks.flat = Some(FlatEstimator::with_fit(fit(0.0, 10.0)));
        kicks.chip = Some(ChipEstimator::default());
        let mut choose = |height: Option<f32>| {
            kicks.chip.as_mut().unwrap().set_fit(height.map(|height| fit(height, 1.0)));
            kicks.choose(&world.at(1));
            kicks.best()
        };
        assert_eq!(
            [Some(70.0), Some(80.0), Some(70.0), None, Some(70.0)].map(&mut choose),
            [Kind::Flat, Kind::Chip, Kind::Chip, Kind::Flat, Kind::Chip].map(Some)
        );
    }

    #[test]
    fn a_low_chip_that_fits_worse_is_given_up_once_the_kick_has_settled() {
        let world = World::new();
        let fit = |error| KickFit {
            kick: chip(Vec2::ZERO, Vec3::new(3000.0, 0.0, 500.0)),
            time: START,
            error,
            solver: Solver::default(),
        };
        for (frame, error, kept) in [(40, 11.0, true), (60, 11.0, false), (60, 9.0, true)] {
            let mut kicks = Kicks {
                last_kick: START,
                flat: Some(FlatEstimator::with_fit(fit(10.0))),
                chip: Some(ChipEstimator::with_fit(fit(error))),
                ..Default::default()
            };
            kicks.choose(&world.at(frame));
            assert_eq!((kicks.best(), kicks.chip.is_some()), (Some(Kind::Flat), kept), "{frame} {error}");
        }
    }

    #[test]
    fn a_hop_that_ends_at_a_robot_is_given_up_once_the_kick_has_settled() {
        let world = World::new();
        for (climb, kept) in [(500.0, false), (2000.0, true)] {
            let fit = KickFit {
                kick: chip(Vec2::ZERO, Vec3::new(3000.0, 0.0, climb)),
                time: START,
                error: 1.0,
                solver: Solver::default(),
            };
            let alone = Kicks {
                chip: Some(ChipEstimator::with_fit(fit)),
                flat_ended: Some(10.0),
                ..Default::default()
            };
            for settled in [false, true] {
                let mut kicks = alone;
                kicks.judge_chip_alone(settled, &world.cfg.chip);
                assert_eq!(kicks.chip.is_some(), kept || !settled, "{climb} mm/s, settled {settled}");
            }
        }
    }

    #[test]
    fn a_new_kick_found_by_the_fast_detector_ends_the_old_chip_estimator() {
        let world = World::new();
        let first = flat(Vec2::new(-1000.0, 0.0), Vec2::new(2000.0, 0.0));
        let mut kicks = Kicks::default();
        kicks.update(Some(&world.event(&first, 0, 5, false)), None, &Robots::default(), &world.at(4));
        world.follow(&mut kicks, &first, 0, 5..20);
        assert!(kicks.chip.is_some());

        // The ball is sent back. The fast detector is the first to notice, and it starts no
        // chip estimator. The old one must not go on, with its detections of the old kick,
        // until the slow detector has found the new kick too.
        let back = flat(Vec2::new(-600.0, 0.0), Vec2::new(-3000.0, 0.0));
        let fast = world.event(&back, 20, 3, true);
        let fit = kicks.update(Some(&fast), None, &Robots::default(), &world.at(22)).expect("a fit");
        assert_eq!(fit.time, START + FRAME * 20);
        assert_eq!(kicks.chip, None);
        let slow = world.event(&back, 20, 5, false);
        kicks.update(Some(&slow), None, &Robots::default(), &world.at(24));
        assert_eq!(kicks.chip, Some(ChipEstimator::new(&slow, &world.at(24))));
    }

    #[test]
    fn a_kick_that_ends_is_followed_no_longer() {
        let world = World::new();
        let kick = flat(Vec2::new(-1000.0, 0.0), Vec2::new(1500.0, 0.0));
        let mut kicks = Kicks::default();
        kicks.update(Some(&world.event(&kick, 0, 5, false)), None, &Robots::default(), &world.at(4));
        assert!(world.follow(&mut kicks, &kick, 0, 5..60).is_some());

        // The ball arrives at a robot.
        let mut robots = Robots::default();
        let at = base::ball::predict(&kick, &world.model, FRAME * 60).position.truncate();
        robots[0].insert(RobotId::from_index(0), RobotState { position: at, ..Default::default() });
        assert_eq!(kicks.update(None, None, &robots, &world.at(60)), None);
        assert_eq!((kicks.flat, kicks.chip, kicks.best()), (None, None, None));
    }

    #[test]
    fn a_kick_without_a_fit_is_told_from_the_next_by_its_time() {
        let world = World::new();
        let kick = flat(Vec2::new(-1000.0, 0.0), Vec2::new(3000.0, 0.0));
        let mut kicks = Kicks::default();
        let event = world.event(&kick, 0, 5, false);
        kicks.update(Some(&event), None, &Robots::default(), &world.at(4));
        world.follow(&mut kicks, &kick, 0, 5..15);
        // The ball arrives at a robot, 150 ms after the kick. That may be a chip that goes
        // over the robot, so the chip estimator, which has no fit yet, is left to find out.
        let mut robots = Robots::default();
        let at = base::ball::predict(&kick, &world.model, FRAME * 15).position.truncate();
        robots[0].insert(RobotId::from_index(0), RobotState { position: at, ..Default::default() });
        assert_eq!(kicks.update(None, None, &robots, &world.at(15)), None);
        let chip = kicks.chip;
        assert!(kicks.flat.is_none() && chip.is_some_and(|chip| chip.fit().is_none()));

        // The same kick reported once more is not a reason to start either again.
        let again = KickEvent { time: event.time + FRAME * 2, ..event };
        assert_eq!(kicks.update(Some(&again), None, &robots, &world.at(16)), None);
        assert_eq!((kicks.flat, kicks.chip), (None, chip));
        // The robot kicks the ball back at once. That is another kick, and the old
        // detections say nothing about it.
        let back = flat(at, Vec2::new(-3000.0, 0.0));
        let second = world.event(&back, 15, 5, false);
        kicks.update(Some(&second), None, &Robots::default(), &world.at(19));
        assert_eq!(kicks.chip, Some(ChipEstimator::new(&second, &world.at(19))));
        assert_eq!(kicks.fit(Kind::Flat).map(|fit| fit.time), Some(START + FRAME * 15));
    }

    #[test]
    fn the_ball_of_the_past_is_kept_at_most_every_10_ms() {
        let mut kicks = Kicks::default();
        for ms in [0, 4, 8, 12, 15, 30] {
            let ball = BallState { position: Vec3::new(ms as f32, 0.0, 0.0), ..Default::default() };
            kicks.remember(&ball, START + Duration::from_millis(ms));
        }
        let kept: Vec<f32> = kicks.before.iter().map(|ball| ball.position.x).collect();
        assert_eq!(kept, [0.0, 12.0, 30.0]);
    }

    #[test]
    fn a_ball_in_the_air_projects_away_from_the_camera() {
        let camera = Vec3::new(0.0, 0.0, 4000.0);
        assert_eq!(project_to_ground(Vec3::new(1000.0, -500.0, 0.0), camera), Vec2::new(1000.0, -500.0));
        // Halfway up, the line from the camera reaches the ground twice as far out.
        assert_eq!(project_to_ground(Vec3::new(1000.0, -500.0, 2000.0), camera), Vec2::new(2000.0, -1000.0));
    }
}
