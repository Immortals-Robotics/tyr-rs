//! Ball detections, the tracker of one ball on one camera, and the merge across cameras.
//!
//! Most of what a camera calls a ball is not one, so a camera tracks several candidates. A
//! candidate counts once it has been seen a few times, and the merge takes, per camera, the
//! one that is where the ball can be by now.

use base::msg::BallState;
use base::msg::raw::{BallDetection, MAX_CAMERAS};
use base::numeric::kalman::PositionFilter;
use base::{Duration, FixedVec, Timestamp, Vec2, Vec3};
use config::Config;

use crate::collision::{CollisionCfg, Obstacle, collide};

/// The most candidates one camera tracks.
pub const MAX_BALL_TRACKERS: usize = 10;

#[derive(Config, Clone, Copy, Debug, PartialEq)]
pub struct BallCfg {
    /// Variance of the position in a new tracker, and of the velocity when that is taken
    /// from the ball already known
    #[config(default = 1000.0, range = 0.001..=1e9)]
    pub initial_variance: f64,
    /// Variance of the velocity in a new tracker that is not the ball already known: it may
    /// be moving at any speed
    #[config(default = 4e6, unit = "mm²/s²", range = 0.001..=1e9)]
    pub initial_velocity_variance: f64,
    /// Position variance that unmodelled acceleration adds from one frame to the next
    #[config(default = 0.1, unit = "mm²", range = 0.0..=1e6)]
    pub step_variance: f64,
    /// Variance of a detected position
    #[config(default = 100.0, unit = "mm²", range = 0.001..=1e6)]
    pub measurement_variance: f64,
    /// Variance of the velocity after the ball has hit a robot: how little is known about
    /// the bounce
    #[config(default = 1e6, unit = "mm²/s²", range = 0.001..=1e9)]
    pub bounce_velocity_variance: f64,
    /// A detection further from the tracker than a ball at this speed can get is another
    /// ball
    #[config(default = 15000.0, unit = "mm/s", range = 0.0..=50000.0)]
    pub max_speed: f32,
    /// A tracker gains two points of health with each detection and loses one with each
    /// frame, up to this. The less health, the less it counts in the merge
    #[config(default = 20, range = 1..=200)]
    pub max_health: u8,
    /// Detections that a tracker needs before it counts as a ball
    #[config(default = 3, range = 1..=200)]
    pub grown_up_age: u8,
    /// A tracker that has had no detection, or none within the walls, for this long is dropped
    #[config(default = Duration::from_secs(1), range = Duration::ZERO..=Duration::from_secs(60))]
    pub invisible_lifetime: Duration,
    /// The ball is looked for at least this far around where it last was. The distance grows
    /// with the time since it was seen
    #[config(default = 300.0, unit = "mm", range = 0.0..=20000.0)]
    pub min_search_radius: f32,
    /// When a camera has several candidates for the ball, the nearest to where the ball was
    /// is taken, and one counts as this much further away for every second since its last
    /// detection
    #[config(default = 3000.0, unit = "mm/s", range = 0.0..=50000.0)]
    pub unseen_penalty: f32,
    /// How strongly the more certain tracker wins when cameras are merged. Between 1 and 2;
    /// more gives more jitter
    #[config(default = 1.5, range = 0.0..=8.0)]
    pub merge_power: f32,
    pub collision: CollisionCfg,
}

/// One ball detection, with where it comes from.
#[derive(base::Record, Clone, Copy, Debug, Default, PartialEq)]
#[repr(C)]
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
    /// Capture time of the newest detection behind it.
    pub last_seen: Timestamp,
    /// The detection that the frame being processed added, if it added one.
    pub raw: Option<RawBall>,
    /// The trackers it is merged from.
    pub trackers: FixedVec<Picked, MAX_CAMERAS>,
}

/// The tracker of a camera that follows the ball.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Picked {
    pub camera: u32,
    /// Index into the camera's trackers.
    pub tracker: usize,
}

/// One candidate ball as one camera sees it.
#[derive(base::Record, Clone, Copy, Debug, PartialEq)]
#[repr(C)]
pub struct BallTracker {
    filter: PositionFilter,
    health: u8,
    /// Detections taken so far, up to the age of a grown-up.
    age: u8,
    /// The newest detection taken.
    last: RawBall,
    /// Capture time of the newest detection within the walls.
    last_in_field: Timestamp,
    /// Whether the camera's newest frame had a detection for it.
    updated: bool,
}

impl Default for BallTracker {
    fn default() -> Self {
        Self::new(RawBall::default(), None, &BallCfg::default())
    }
}

impl BallTracker {
    /// Starts at a detection. `known` is the velocity of the ball already known, if this can
    /// be it: a ball coming into a camera's view is then followed at once.
    pub fn new(raw: RawBall, known: Option<Vec2>, cfg: &BallCfg) -> Self {
        let (velocity, velocity_variance) = match known {
            Some(velocity) => (velocity.clamp_length_max(cfg.max_speed), cfg.initial_variance),
            None => (Vec2::ZERO, cfg.initial_velocity_variance),
        };
        Self {
            filter: PositionFilter::new(
                raw.position,
                velocity,
                cfg.initial_variance,
                velocity_variance,
                raw.captured,
            ),
            health: 2,
            age: 0,
            last: raw,
            last_in_field: raw.captured,
            updated: true,
        }
    }

    /// Whether the tracker has outlived its detections at `time`.
    pub fn is_lost(&self, time: Timestamp, cfg: &BallCfg) -> bool {
        time - self.last.captured > cfg.invisible_lifetime
            || time - self.last_in_field > cfg.invisible_lifetime
    }

    /// Moves on to a frame of the camera captured at `time`. A ball that has run into one of
    /// `robots` bounces off first; pass none while the ball flies over them.
    pub fn predict(&mut self, time: Timestamp, robots: &[Obstacle], ball_radius: f32, cfg: &BallCfg) {
        for robot in robots {
            let (position, velocity) = (self.filter.position(), self.filter.velocity());
            let Some(hit) = collide(robot, ball_radius, position, velocity, &cfg.collision) else {
                continue;
            };
            // A robot can also catch, dribble or kick: the filter has to find out.
            self.filter.reset_covariance(cfg.initial_variance, cfg.bounce_velocity_variance);
            if let Some(velocity) = hit.velocity {
                self.filter.set_velocity(velocity);
            }
        }
        self.filter.predict(time, cfg.step_variance);
        self.health = self.health.saturating_sub(1).max(1);
        self.updated = false;
    }

    /// How far a detection of the frame last predicted to is from where the tracker expects
    /// the ball. `None` when no ball gets that far in the time since the last detection.
    pub fn distance_to(&self, detection: Vec2, cfg: &BallCfg) -> Option<f32> {
        let dt = (self.filter.time() - self.last.captured).as_secs_f32();
        let distance = self.filter.position().distance(detection);
        (distance <= dt * cfg.max_speed).then_some(distance)
    }

    /// Takes a detection of the frame last predicted to.
    pub fn update(&mut self, raw: RawBall, in_field: bool, cfg: &BallCfg) {
        self.health = self.health.saturating_add(2).min(cfg.max_health);
        self.age = self.age.saturating_add(1).min(cfg.grown_up_age);
        self.filter.correct(raw.position, cfg.measurement_variance);
        if in_field {
            self.last_in_field = raw.captured;
        }
        self.last = raw;
        self.updated = true;
    }

    /// Tells the tracker how fast the ball moves, when something knows better than its own
    /// filter: the fit to a kick.
    pub fn set_velocity(&mut self, velocity: Vec2) {
        self.filter.set_velocity(velocity);
    }

    pub fn is_grown_up(&self, cfg: &BallCfg) -> bool {
        self.age >= cfg.grown_up_age
    }

    pub fn position_at(&self, time: Timestamp) -> Vec2 {
        self.filter.position_at(time)
    }

    pub fn last(&self) -> &RawBall {
        &self.last
    }

    /// Low health makes a tracker count as if it knew less.
    fn doubt(&self) -> f32 {
        1.0 / f32::from(self.health)
    }
}

/// Gives the ball detections of one frame to the trackers of its camera, each tracker the
/// nearest one it can reach, and starts trackers for the detections that are left over.
///
/// `in_field` tells for a position whether it is within the walls. A new ball can only
/// appear there, and a tracker that leaves for long is dropped. `known` gives the velocity of the ball already known if a
/// detection at a position can be it.
pub fn assign(
    trackers: &mut FixedVec<BallTracker, MAX_BALL_TRACKERS>,
    detections: &[BallDetection],
    raw: impl Fn(&BallDetection) -> RawBall,
    in_field: impl Fn(Vec2) -> bool,
    known: impl Fn(Vec2) -> Option<Vec2>,
    cfg: &BallCfg,
) {
    // One bit per detection; a frame holds at most 32.
    let mut taken = 0u64;
    loop {
        let mut nearest: Option<(f32, usize, usize)> = None;
        for (t, tracker) in trackers.iter().enumerate().filter(|(_, tracker)| !tracker.updated) {
            for (d, detection) in detections.iter().enumerate().filter(|(d, _)| taken & (1 << d) == 0) {
                if let Some(distance) = tracker.distance_to(detection.position, cfg)
                    && nearest.is_none_or(|(least, ..)| distance < least)
                {
                    nearest = Some((distance, t, d));
                }
            }
        }
        let Some((_, t, d)) = nearest else { break };
        taken |= 1 << d;
        let position = detections[d].position;
        trackers[t].update(raw(&detections[d]), in_field(position), cfg);
    }
    for (d, detection) in detections.iter().enumerate() {
        if taken & (1 << d) == 0 && in_field(detection.position) {
            // More candidates than a camera tracks: the rest wait for a tracker to die.
            if !trackers.push(BallTracker::new(raw(detection), known(detection.position), cfg)) {
                break;
            }
        }
    }
}

/// One camera's trackers, for the merge.
#[derive(Clone, Copy, Debug)]
pub struct View<'a> {
    pub camera: u32,
    /// Where the camera is, if known.
    pub position: Option<Vec3>,
    pub trackers: &'a [BallTracker],
}

/// The ball that the cameras' trackers describe together at `time`: per camera the grown-up
/// tracker that fits `last`, the ball as it was published before, and of those the mean,
/// each weighted by how certain it is. `frame_camera` is the camera whose frame is being
/// processed, if one is. `None` when no tracker fits.
pub fn merge<'a>(
    views: impl Iterator<Item = View<'a>>,
    time: Timestamp,
    last: Option<&BallState>,
    frame_camera: Option<u32>,
    cfg: &BallCfg,
) -> Option<MergedBall> {
    let weight = |std: f32, tracker: &BallTracker| base::math::powf(std * tracker.doubt(), -cfg.merge_power);

    let (mut position, mut velocity, mut total) = (Vec2::ZERO, Vec2::ZERO, [0.0f32; 2]);
    let mut merged = MergedBall { time, last_seen: Timestamp::ZERO, ..Default::default() };
    for view in views {
        let Some(index) = pick(&view, time, last, cfg) else { continue };
        let tracker = &view.trackers[index];
        let pushed = merged.trackers.push(Picked { camera: view.camera, tracker: index });
        debug_assert!(pushed, "one tracker per camera");
        // A position carried forward from an older frame is off by what the velocity is off.
        let carried = (time - tracker.filter.time()).as_secs_f32().abs();
        let (pos_std, vel_std) = (tracker.filter.pos_std(), tracker.filter.vel_std());
        let weights = [weight(pos_std + vel_std * carried, tracker), weight(vel_std, tracker)];
        position += tracker.position_at(time) * weights[0];
        velocity += tracker.filter.velocity() * weights[1];
        total[0] += weights[0];
        total[1] += weights[1];
        merged.last_seen = merged.last_seen.max(tracker.last.captured);
        if frame_camera == Some(view.camera) && tracker.updated {
            merged.raw = Some(tracker.last);
        }
    }
    if total[0] <= 0.0 {
        return None;
    }
    merged.position = position / total[0];
    merged.velocity = velocity / total[1];
    Some(merged)
}

/// The tracker of one camera that is the ball, as an index: grown up, where the ball can have
/// got to since it was last seen, and of those the nearest to where the ball was.
///
/// A tracker without a detection in its camera's newest frames counts as further away, by
/// [`BallCfg::unseen_penalty`]. Without that, a tracker that the ball has left behind would
/// stay the nearest until it dies; with too much of it, one frame without the ball would
/// hand the ball to whatever else is in reach.
fn pick(view: &View<'_>, time: Timestamp, last: Option<&BallState>, cfg: &BallCfg) -> Option<usize> {
    let grown_up = view.trackers.iter().enumerate().filter(|(_, tracker)| tracker.is_grown_up(cfg));
    let Some(last) = last else {
        // No ball yet: the first one that has been seen for a while is it.
        return grown_up
            .min_by_key(|(_, tracker)| core::cmp::Reverse(tracker.last.captured))
            .map(|(index, _)| index);
    };
    let lost_for = (time - last.last_seen).as_secs_f32().abs();
    let radius = (lost_for * cfg.max_speed).max(cfg.min_search_radius);
    // A camera sees a ball in the air where the line through it meets the ground.
    let expected = match view.position {
        Some(camera) if last.position.z > 0.0 && camera.z > last.position.z => {
            crate::kick::project_to_ground(last.position, camera)
        }
        _ => last.position.truncate(),
    };
    grown_up
        .map(|(index, tracker)| (index, tracker, tracker.position_at(time).distance(expected)))
        .filter(|(.., distance)| *distance < radius)
        .map(|(index, tracker, distance)| {
            let unseen = (tracker.filter.time() - tracker.last.captured).as_secs_f32();
            (index, distance + unseen * cfg.unseen_penalty)
        })
        .min_by(|(_, a), (_, b)| a.total_cmp(b))
        .map(|(index, _)| index)
}

#[cfg(test)]
mod tests {
    use super::*;
    use base::geom::RobotShape;
    use base::{Angle, Vec3};
    use testkit::assert_close;

    const T0: Timestamp = Timestamp::from_nanos(7_000_000_000);
    const FRAME: Duration = Duration::from_millis(10);

    fn cfg() -> BallCfg {
        BallCfg::default()
    }

    fn raw(position: Vec2, frame: i64) -> RawBall {
        RawBall { position, captured: T0 + FRAME * frame, camera: 0, frame: frame as u32, confidence: 1.0 }
    }

    fn detection(x: f32, y: f32) -> BallDetection {
        BallDetection { position: Vec2::new(x, y), confidence: 1.0 }
    }

    type Trackers = FixedVec<BallTracker, MAX_BALL_TRACKERS>;

    /// Runs one frame of a camera: predict, then assign `detections`.
    fn frame(trackers: &mut Trackers, frame: i64, detections: &[BallDetection]) {
        for tracker in trackers.iter_mut() {
            tracker.predict(T0 + FRAME * frame, &[], 21.0, &cfg());
        }
        let to_raw = |detection: &BallDetection| raw(detection.position, frame);
        assign(trackers, detections, to_raw, |_| true, |_| None, &cfg());
    }

    fn merged(trackers: &Trackers, at: i64, last: Option<&BallState>) -> Option<MergedBall> {
        let view = View { camera: 0, position: None, trackers };
        merge([view].into_iter(), T0 + FRAME * at, last, Some(0), &cfg())
    }

    #[test]
    fn a_ball_counts_after_three_more_detections() {
        let mut trackers = Trackers::new();
        for step in 0..=3 {
            frame(&mut trackers, step, &[detection(step as f32 * 20.0, 0.0)]);
            assert_eq!(trackers.len(), 1);
            assert_eq!(merged(&trackers, step, None).is_some(), step == 3, "frame {step}");
        }
        let ball = merged(&trackers, 3, None).unwrap();
        assert_eq!(ball.raw, Some(raw(Vec2::new(60.0, 0.0), 3)));
        assert_eq!(ball.last_seen, T0 + FRAME * 3);
        // A frame without the ball: the tracker goes on, and adds no detection.
        frame(&mut trackers, 4, &[]);
        let ball = merged(&trackers, 4, None).unwrap();
        assert_eq!((ball.raw, ball.last_seen), (None, T0 + FRAME * 3));
        assert!(ball.position.x > 60.0);
    }

    #[test]
    fn each_tracker_takes_its_nearest_detection() {
        let mut trackers = Trackers::new();
        for step in 0..10 {
            frame(&mut trackers, step, &[detection(0.0, 0.0)]);
        }
        // A reflection appears 100 mm from the ball, and comes first in the packet. TyrSharp
        // gives the ball's tracker the first detection within reach, the reflection.
        for step in 10..20 {
            frame(&mut trackers, step, &[detection(100.0, 0.0), detection(1.0, 0.0)]);
        }
        assert_eq!(trackers.len(), 2);
        assert!(trackers[0].position_at(T0 + FRAME * 19).length() < 2.0);
        assert!(trackers[1].position_at(T0 + FRAME * 19).distance(Vec2::new(100.0, 0.0)) < 2.0);
    }

    #[test]
    fn a_detection_out_of_reach_starts_a_tracker_where_one_may() {
        let mut trackers = Trackers::new();
        frame(&mut trackers, 0, &[detection(0.0, 0.0)]);
        // 15 m/s for 10 ms are 150 mm.
        frame(&mut trackers, 1, &[detection(151.0, 0.0)]);
        assert_eq!(trackers.len(), 2);
        let to_raw = |detection: &BallDetection| raw(detection.position, 2);
        for tracker in trackers.iter_mut() {
            tracker.predict(T0 + FRAME * 2, &[], 21.0, &cfg());
        }
        assign(&mut trackers, &[detection(5000.0, 0.0)], to_raw, |_| false, |_| None, &cfg());
        assert_eq!(trackers.len(), 2);
        // No more than a camera can hold.
        let many: Vec<BallDetection> = (0..32).map(|i| detection(i as f32 * 400.0, 3000.0)).collect();
        frame(&mut trackers, 3, &many);
        assert_eq!(trackers.len(), MAX_BALL_TRACKERS);
    }

    #[test]
    fn a_tracker_dies_without_detections_on_the_field() {
        let mut tracker = BallTracker::new(raw(Vec2::ZERO, 0), None, &cfg());
        assert!(!tracker.is_lost(T0 + Duration::from_secs(1), &cfg()));
        assert!(tracker.is_lost(T0 + Duration::from_millis(1001), &cfg()));
        // Seen all the time, but beyond the walls: in somebody's hand.
        for step in 1..=101 {
            tracker.predict(T0 + FRAME * step, &[], 21.0, &cfg());
            tracker.update(raw(Vec2::ZERO, step), false, &cfg());
            assert_eq!(tracker.is_lost(T0 + FRAME * step, &cfg()), step == 101);
        }
    }

    #[test]
    fn the_ball_is_looked_for_where_it_can_be() {
        let mut trackers = Trackers::new();
        // The ball lies at the origin; something else lies 2 m away, seen just as well.
        for step in 0..10 {
            frame(&mut trackers, step, &[detection(2000.0, 0.0), detection(0.0, 0.0)]);
        }
        let last = BallState { last_seen: T0 + FRAME * 9, ..Default::default() };
        assert!(merged(&trackers, 9, Some(&last)).unwrap().position.length() < 1.0);
        // The ball is taken off the field. After 100 ms it can be 1.5 m away, not 2 m, so the
        // other thing is not even looked at.
        for step in 10..20 {
            frame(&mut trackers, step, &[detection(2000.0, 0.0)]);
        }
        let ball = merged(&trackers, 19, Some(&last)).unwrap();
        assert!(ball.position.length() < 1.0, "the old tracker is still believed: {}", ball.position);
        assert_eq!(ball.last_seen, T0 + FRAME * 9);
        // Later it is in reach, but a ball that was just here is still more likely under a
        // robot than 2 m away. At 3 m/s of doubt that changes after two thirds of a second.
        for step in 20..90 {
            frame(&mut trackers, step, &[detection(2000.0, 0.0)]);
            let x = merged(&trackers, step, Some(&last)).unwrap().position.x;
            assert_eq!(x > 1000.0, step >= 9 + 67, "frame {step}: {x}");
        }
    }

    #[test]
    fn a_frame_without_the_ball_does_not_hand_it_to_something_else() {
        let mut trackers = Trackers::new();
        // The ball rolls along x at 1 m/s past something that lies 150 mm beside its path.
        let ball = |step: i64| detection(-500.0 + 10.0 * step as f32, 0.0);
        let other = detection(0.0, 150.0);
        let mut last = None;
        for step in 0..150 {
            // Every seventh frame misses the ball, and around the other thing three in a row.
            let missed = step % 7 == 3 || (49..52).contains(&step);
            if step < 10 {
                // Before the other thing appears, so that it is clear which one is the ball.
                frame(&mut trackers, step, &[ball(step)]);
            } else if missed {
                frame(&mut trackers, step, &[other]);
            } else {
                frame(&mut trackers, step, &[other, ball(step)]);
            }
            let Some(merged) = merged(&trackers, step, last.as_ref()) else { continue };
            if step > 10 {
                assert!(merged.position.y.abs() < 20.0, "frame {step}: {}", merged.position);
                assert_close!(merged.position.x, ball(step).position.x, 20.0, "frame {step}");
            }
            last = Some(BallState {
                position: merged.position.extend(0.0),
                last_seen: merged.last_seen,
                ..Default::default()
            });
        }
    }

    #[test]
    fn a_flying_ball_is_looked_for_where_the_camera_sees_it() {
        let mut trackers = Trackers::new();
        // 2 m up, halfway to a camera 4 m up: seen 3 m out instead of 1.5 m.
        for step in 0..10 {
            frame(&mut trackers, step, &[detection(3000.0, 0.0)]);
        }
        let last = BallState {
            position: Vec3::new(1500.0, 0.0, 2000.0),
            last_seen: T0 + FRAME * 9,
            ..Default::default()
        };
        let view = |position| View { camera: 0, position, trackers: &trackers };
        let time = T0 + FRAME * 9;
        assert!(merge([view(None)].into_iter(), time, Some(&last), Some(0), &cfg()).is_none());
        let camera = Some(Vec3::new(0.0, 0.0, 4000.0));
        assert!(merge([view(camera)].into_iter(), time, Some(&last), Some(0), &cfg()).is_some());
    }

    #[test]
    fn cameras_are_merged_by_certainty() {
        let (mut old, mut new) = (Trackers::new(), Trackers::new());
        for step in 0..100 {
            frame(&mut old, step, &[detection(0.0, 0.0)]);
        }
        for step in 96..100 {
            frame(&mut new, step, &[detection(30.0, 0.0)]);
        }
        let views = || {
            [
                View { camera: 0, position: None, trackers: &old },
                View { camera: 1, position: None, trackers: &new },
            ]
        };
        let time = T0 + FRAME * 99;
        let ball = merge(views().into_iter(), time, None, Some(1), &cfg()).unwrap();
        assert!(ball.position.x > 0.1 && ball.position.x < 5.0, "{}", ball.position);
        // Only the camera whose frame it is adds a detection.
        assert_eq!(ball.raw.unwrap().position.x, 30.0);
        assert_eq!(
            merge(views().into_iter(), time, None, Some(0), &cfg()).unwrap().raw.unwrap().position.x,
            0.0
        );
        assert_eq!(merge(views().into_iter(), time, None, Some(7), &cfg()).unwrap().raw, None);
    }

    #[test]
    fn a_new_tracker_finds_the_speed_within_a_few_frames() {
        // TyrSharp starts a tracker with a velocity variance of 1000 mm²/s²: sure to 32 mm/s
        // that the ball lies still. After five frames it reports a tenth of this speed.
        let mut trackers = Trackers::new();
        for step in 0..=5 {
            frame(&mut trackers, step, &[detection(step as f32 * 40.0, 0.0)]);
        }
        let ball = merged(&trackers, 5, None).unwrap();
        assert_close!(ball.velocity.x, 4000.0, 400.0);
        assert_close!(ball.position.x, 200.0, 5.0);
    }

    #[test]
    fn a_camera_that_has_fallen_behind_counts_for_less() {
        let (mut live, mut silent) = (Trackers::new(), Trackers::new());
        for step in 0..100 {
            frame(&mut live, step, &[detection(0.0, 0.0)]);
            frame(&mut silent, step, &[detection(30.0, 0.0)]);
        }
        let mut share = 0.51;
        for step in 100..150 {
            frame(&mut live, step, &[detection(0.0, 0.0)]);
            let views = [
                View { camera: 0, position: None, trackers: &live },
                View { camera: 1, position: None, trackers: &silent },
            ];
            let ball = merge(views.into_iter(), T0 + FRAME * step, None, Some(0), &cfg()).unwrap();
            assert!(ball.position.x / 30.0 <= share + 1e-3, "frame {step}: {}", ball.position);
            share = ball.position.x / 30.0;
        }
        assert!(share < 0.05, "{share}");
    }

    #[test]
    fn a_ball_bounces_off_a_robot() {
        let robot = Obstacle {
            shape: RobotShape {
                center: Vec2::new(200.0, 0.0),
                angle: Angle::HALF_TURN,
                radius: 90.0,
                front: 75.0,
            },
            velocity: Vec2::ZERO,
        };
        let mut tracker = BallTracker::new(raw(Vec2::ZERO, 0), Some(Vec2::new(4000.0, 0.0)), &cfg());
        let mut bounced_at = None;
        for step in 1..=10 {
            tracker.predict(T0 + FRAME * step, &[robot], 21.0, &cfg());
            if tracker.filter.velocity().x <= 0.0 && bounced_at.is_none() {
                bounced_at = Some((step, tracker.filter.position().x));
            }
        }
        // The front is at x = 125. The filter notices once it is inside, a frame late.
        let (step, x) = bounced_at.expect("the ball bounces");
        assert!((3..=5).contains(&step) && x > 100.0 && x < 170.0, "frame {step} at {x}");
        assert!(tracker.filter.vel_std() >= 1000.0, "the bounce is not well known");
    }
}
