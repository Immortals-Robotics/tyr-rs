//! The tracker of one robot on one camera, and the merge across cameras.

use base::msg::RobotState;
use base::msg::raw::RobotDetection;
use base::numeric::kalman::{HeadingFilter, PositionFilter};
use base::{Angle, Duration, Timestamp, Vec2};
use config::Config;

#[derive(Config, Clone, Copy, Debug, PartialEq)]
pub struct RobotCfg {
    /// Variance of the position in a new tracker, and of the velocity when that is taken
    /// from a robot already known
    #[config(default = 100.0, range = 0.001..=1e9)]
    pub initial_variance: f64,
    /// Variance of the velocity in a new tracker for a robot not known before, which may be
    /// driving at any speed
    #[config(default = 1e6, unit = "mm²/s²", range = 0.001..=1e9)]
    pub initial_velocity_variance: f64,
    /// Position variance that unmodelled acceleration adds from one frame to the next
    #[config(default = 0.1, unit = "mm²", range = 0.0..=1e6)]
    pub step_variance: f64,
    /// Variance of a detected position
    #[config(default = 20.0, unit = "mm²", range = 0.001..=1e6)]
    pub measurement_variance: f64,
    /// Variance of heading and of turn rate in a new tracker
    #[config(default = 100.0, range = 0.001..=1e9)]
    pub initial_variance_heading: f64,
    /// Heading variance that unmodelled turning adds from one frame to the next
    #[config(default = 0.1, unit = "rad²", range = 0.0..=1e3)]
    pub step_variance_heading: f64,
    /// Variance of a detected heading
    #[config(default = 2.0, unit = "rad²", range = 0.001..=1e3)]
    pub measurement_variance_heading: f64,
    /// A detection further from the tracker than a robot at this speed can get is not this
    /// robot
    #[config(default = 6000.0, unit = "mm/s", range = 0.0..=20000.0)]
    pub max_speed: f32,
    /// A detected heading further from the tracker than a robot turning this fast can get is
    /// a misread pattern
    #[config(default = 29.67, unit = "rad/s", range = 0.0..=200.0)]
    pub max_turn_rate: f32,
    /// A tracker gains two points of health with each detection and loses one with each
    /// frame, up to this. The less health, the less it counts in the merge
    #[config(default = 20, range = 1..=200)]
    pub max_health: u8,
    /// A tracker that has had no detection for this long is dropped
    #[config(default = Duration::from_secs(2), range = Duration::ZERO..=Duration::from_secs(60))]
    pub invisible_lifetime: Duration,
    /// A tracker for a robot that is already known from another camera starts from its
    /// filtered state when the detection is this close to it
    #[config(default = 200.0, unit = "mm", range = 0.0..=5000.0)]
    pub copy_max_distance: f32,
    /// How strongly the more certain tracker wins when cameras are merged. Between 1 and 2;
    /// more gives more jitter
    #[config(default = 1.5, range = 0.0..=8.0)]
    pub merge_power: f32,
}

/// The frames of a camera that [`RobotTracker::quality`] looks back on.
const QUALITY_FRAMES: u32 = u64::BITS;

/// One robot as one camera sees it.
#[derive(base::Record, Clone, Copy, Debug, PartialEq)]
#[repr(C)]
pub struct RobotTracker {
    position: PositionFilter,
    heading: HeadingFilter,
    health: u8,
    /// One bit per frame of the camera, the newest lowest: whether the robot was in it.
    seen: u64,
    /// Capture time of the newest detection taken.
    last_seen: Timestamp,
}

impl Default for RobotTracker {
    fn default() -> Self {
        Self::new(&RobotDetection::default(), None, Timestamp::ZERO, &RobotCfg::default())
    }
}

impl RobotTracker {
    /// Starts at a detection captured at `time`. `known` is the robot's filtered state when
    /// another camera already tracks it: its velocity saves the filter the time to find it.
    /// Where the robot is, this camera sees for itself.
    pub fn new(
        detection: &RobotDetection,
        known: Option<&RobotState>,
        time: Timestamp,
        cfg: &RobotCfg,
    ) -> Self {
        let (xy, w) = (cfg.initial_variance, cfg.initial_variance_heading);
        let position = detection.position;
        let (velocity, velocity_variance, heading, rate) = match known {
            Some(robot) => {
                (robot.velocity, xy, detection.angle.unwrap_or(robot.angle), robot.angular_velocity)
            }
            None => (Vec2::ZERO, cfg.initial_velocity_variance, detection.angle.unwrap_or(Angle::ZERO), 0.0),
        };
        Self {
            position: PositionFilter::new(position, velocity, xy, velocity_variance, time),
            heading: HeadingFilter::new(heading, rate, w, w, time),
            health: 2,
            seen: 1,
            last_seen: time,
        }
    }

    /// Moves on to a frame of the camera captured at `time`, `frames` frames after the one
    /// before.
    pub fn predict(&mut self, time: Timestamp, frames: u32, cfg: &RobotCfg) {
        self.position.predict(time, cfg.step_variance);
        self.heading.predict(time, cfg.step_variance_heading);
        self.health = self.health.saturating_sub(1).max(1);
        self.seen = self.seen.checked_shl(frames).unwrap_or(0);
    }

    /// Takes a detection of the frame last predicted to. Returns whether it was plausible
    /// and has been used.
    pub fn update(&mut self, detection: &RobotDetection, cfg: &RobotCfg) -> bool {
        let time = self.position.time();
        let dt = (time - self.last_seen).as_secs_f32();
        if self.position.position().distance(detection.position) > dt * cfg.max_speed {
            return false;
        }
        // A pattern read a quarter turn wrong gives a good position with a bad heading.
        if let Some(angle) = detection.angle
            && self.heading.heading().distance(angle) > dt * cfg.max_turn_rate
        {
            return false;
        }
        self.health = self.health.saturating_add(2).min(cfg.max_health);
        self.position.correct(detection.position, cfg.measurement_variance);
        if let Some(angle) = detection.angle {
            self.heading.correct(angle, cfg.measurement_variance_heading);
        }
        self.seen |= 1;
        self.last_seen = time;
        true
    }

    pub fn last_seen(&self) -> Timestamp {
        self.last_seen
    }

    pub fn position_at(&self, time: Timestamp) -> Vec2 {
        self.position.position_at(time)
    }

    /// The share of the camera's recent frames that showed the robot, in `(0, 1]`.
    pub fn quality(&self) -> f32 {
        (self.seen.count_ones() as f32 / QUALITY_FRAMES as f32).max(0.01)
    }

    /// Low health makes a tracker count as if it knew less.
    fn doubt(&self) -> f32 {
        1.0 / f32::from(self.health)
    }
}

/// The robot that the trackers of several cameras describe together at `time`: their mean,
/// each weighted by how certain it is. `None` without trackers.
pub fn merge<'a>(
    trackers: impl Iterator<Item = &'a RobotTracker> + Clone,
    time: Timestamp,
    cfg: &RobotCfg,
) -> Option<RobotState> {
    let weight = |std: f32, tracker: &RobotTracker| base::math::powf(std * tracker.doubt(), -cfg.merge_power);
    let first = trackers.clone().next()?;

    let (mut position, mut velocity, mut facing, mut rate) = (Vec2::ZERO, Vec2::ZERO, Vec2::ZERO, 0.0);
    let mut total = [0.0f32; 4];
    let mut merged = RobotState { last_seen: first.last_seen, ..Default::default() };
    for tracker in trackers {
        // A pose carried forward from an older frame is off by what the velocity is off.
        let carried = (time - tracker.position.time()).as_secs_f32().abs();
        let (xy, w) = (&tracker.position, &tracker.heading);
        let weights = [
            weight(xy.pos_std() + xy.vel_std() * carried, tracker),
            weight(xy.vel_std(), tracker),
            weight(w.pos_std() + w.vel_std() * carried, tracker),
            weight(w.vel_std(), tracker),
        ];
        position += tracker.position.position_at(time) * weights[0];
        velocity += tracker.position.velocity() * weights[1];
        facing += tracker.heading.heading_at(time).to_vec() * weights[2];
        rate += tracker.heading.rate() * weights[3];
        for (total, weight) in total.iter_mut().zip(weights) {
            *total += weight;
        }
        merged.last_seen = merged.last_seen.max(tracker.last_seen);
        merged.quality = merged.quality.max(tracker.quality());
    }
    merged.position = position / total[0];
    merged.velocity = velocity / total[1];
    // Two cameras that see the robot facing opposite ways leave no direction between them.
    merged.angle = if facing.length_squared() > 1e-12 {
        Angle::from_vec(facing)
    } else {
        first.heading.heading_at(time)
    };
    merged.angular_velocity = rate / total[3];
    Some(merged)
}

#[cfg(test)]
mod tests {
    use super::*;
    use base::RobotId;
    use testkit::assert_close;

    const T0: Timestamp = Timestamp::from_nanos(7_000_000_000);
    const FRAME: Duration = Duration::from_millis(10);

    fn cfg() -> RobotCfg {
        RobotCfg::default()
    }

    fn detection(position: Vec2, deg: f32) -> RobotDetection {
        RobotDetection {
            id: RobotId::from_index(3),
            position,
            angle: Some(Angle::from_deg(deg)),
            confidence: 1.0,
        }
    }

    /// A robot that drives along x at `speed` and turns at `rate`, seen in every frame.
    fn follow(speed: f32, rate: f32, frames: i64) -> (RobotTracker, Timestamp) {
        let at = |frame: i64| {
            let t = (FRAME * frame).as_secs_f32();
            detection(Vec2::new(speed * t, 500.0), (rate * t).to_degrees())
        };
        let mut tracker = RobotTracker::new(&at(0), None, T0, &cfg());
        for frame in 1..=frames {
            tracker.predict(T0 + FRAME * frame, 1, &cfg());
            assert!(tracker.update(&at(frame), &cfg()), "frame {frame}");
        }
        (tracker, T0 + FRAME * frames)
    }

    #[test]
    fn follows_a_driving_and_turning_robot() {
        let (tracker, time) = follow(2000.0, 3.0, 200);
        let robot = merge([&tracker].into_iter(), time, &cfg()).unwrap();
        assert!(robot.position.distance(Vec2::new(4000.0, 500.0)) < 1.0, "{}", robot.position);
        assert!(robot.velocity.distance(Vec2::new(2000.0, 0.0)) < 1.0, "{}", robot.velocity);
        assert!(robot.angle.distance(Angle::from_rad(6.0)) < 1e-3, "{}", robot.angle);
        assert_close!(robot.angular_velocity, 3.0, 1e-2);
        assert_eq!((robot.last_seen, robot.quality), (time, 1.0));
    }

    #[test]
    fn a_new_tracker_finds_the_speed_within_a_few_frames() {
        // TyrSharp starts a tracker with a velocity variance of 100 mm²/s²: sure to 10 mm/s
        // that the robot stands still. After five frames it reports a third of this speed.
        let (tracker, time) = follow(2000.0, 0.0, 5);
        let robot = merge([&tracker].into_iter(), time, &cfg()).unwrap();
        assert_close!(robot.velocity.x, 2000.0, 100.0);
        assert!(robot.position.distance(Vec2::new(100.0, 500.0)) < 2.0, "{}", robot.position);
    }

    #[test]
    fn a_tracker_that_has_fallen_behind_counts_for_less() {
        // Two cameras see the robot 30 mm apart and are equally sure. One stops sending.
        let (live, _) = follow(0.0, 0.0, 100);
        let (mut silent, _) = follow(0.0, 0.0, 100);
        let (pos_std, vel_std) = (f64::from(live.position.pos_std()), f64::from(live.position.vel_std()));
        silent.position = PositionFilter::new(
            Vec2::new(30.0, 500.0),
            Vec2::ZERO,
            pos_std * pos_std,
            vel_std * vel_std,
            live.position.time(),
        );
        let mut live = live;
        let mut share = 0.5;
        for frame in 101..=150 {
            let time = T0 + FRAME * frame;
            live.predict(time, 1, &cfg());
            live.update(&detection(Vec2::new(0.0, 500.0), 0.0), &cfg());
            let robot = merge([&live, &silent].into_iter(), time, &cfg()).unwrap();
            // Where the silent one thinks the robot is says less and less.
            assert!(robot.position.x / 30.0 <= share + 1e-3, "frame {frame}: {}", robot.position);
            share = robot.position.x / 30.0;
        }
        assert!(share < 0.02, "{share}");
    }

    #[test]
    fn a_detection_out_of_reach_is_refused() {
        let (mut tracker, time) = follow(0.0, 0.0, 50);
        let before = tracker;
        tracker.predict(time + FRAME, 1, &cfg());
        // 6 m/s for 10 ms are 60 mm.
        assert!(!tracker.update(&detection(Vec2::new(61.0, 500.0), 0.0), &cfg()));
        // 1700°/s for 10 ms are 17°: a pattern read a quarter turn wrong.
        assert!(!tracker.update(&detection(Vec2::new(0.0, 500.0), 90.0), &cfg()));
        assert_eq!((tracker.last_seen(), tracker.health), (before.last_seen(), before.health - 1));
        // The longer nothing fits, the further the robot can have gone.
        tracker.predict(time + FRAME * 2, 1, &cfg());
        assert!(tracker.update(&detection(Vec2::new(61.0, 500.0), 20.0), &cfg()));
    }

    #[test]
    fn a_detection_without_heading_moves_only_the_position() {
        let (mut tracker, time) = follow(0.0, 0.0, 50);
        tracker.predict(time + FRAME, 1, &cfg());
        let unknown = RobotDetection { angle: None, ..detection(Vec2::new(20.0, 500.0), 0.0) };
        assert!(tracker.update(&unknown, &cfg()));
        assert!(tracker.position.position().x > 1.0);
        assert_eq!(tracker.heading.heading(), Angle::ZERO);
    }

    #[test]
    fn quality_is_the_share_of_frames_with_the_robot() {
        let (mut tracker, time) = follow(0.0, 0.0, 200);
        assert_eq!(tracker.quality(), 1.0);
        // Every second frame from here on, and the camera loses one frame in four.
        for frame in 1..=64 {
            tracker.predict(time + FRAME * frame, if frame % 4 == 0 { 2 } else { 1 }, &cfg());
            if frame % 2 == 0 {
                assert!(tracker.update(&detection(Vec2::new(0.0, 500.0), 0.0), &cfg()));
            }
        }
        assert_close!(tracker.quality(), 0.4, 0.02);
        tracker.predict(time + FRAME * 200, 500, &cfg());
        assert_eq!(tracker.quality(), 0.01);
    }

    #[test]
    fn the_surer_tracker_counts_for_more() {
        let (old, time) = follow(0.0, 0.0, 100);
        let mut new = RobotTracker::new(&detection(Vec2::new(30.0, 500.0), 10.0), None, time, &cfg());
        let robot = merge([&old, &new].into_iter(), time, &cfg()).unwrap();
        assert!(robot.position.x < 1.0, "a new tracker is next to nothing: {}", robot.position);
        // With time the two agree to differ by half.
        for frame in 1..=100 {
            new.predict(time + FRAME * frame, 1, &cfg());
            new.update(&detection(Vec2::new(30.0, 500.0), 10.0), &cfg());
        }
        let mut old = old;
        for frame in 1..=100 {
            old.predict(time + FRAME * frame, 1, &cfg());
            old.update(&detection(Vec2::new(0.0, 500.0), 0.0), &cfg());
        }
        let robot = merge([&old, &new].into_iter(), time + FRAME * 100, &cfg()).unwrap();
        assert_close!(robot.position.x, 15.0, 0.1);
        assert_close!(robot.angle.deg(), 5.0, 0.05);
        assert!(merge([].into_iter(), time, &cfg()).is_none());
    }

    #[test]
    fn a_tracker_from_a_known_robot_starts_with_its_velocity() {
        let known = RobotState {
            position: Vec2::new(100.0, 0.0),
            velocity: Vec2::new(1500.0, 0.0),
            angle: Angle::from_deg(170.0),
            angular_velocity: 2.0,
            ..Default::default()
        };
        let tracker = RobotTracker::new(&detection(Vec2::new(110.0, 0.0), -175.0), Some(&known), T0, &cfg());
        let robot = merge([&tracker].into_iter(), T0 + FRAME, &cfg()).unwrap();
        // From where this camera sees it, not from where the others had it a moment ago, as
        // TyrSharp does.
        assert_close!(robot.position.x, 110.0 + 15.0, 1e-3);
        assert_close!(robot.angle.deg(), -175.0 + (2.0f32 * 0.01).to_degrees(), 1e-3);
        assert_close!(robot.angular_velocity, 2.0, 1e-6);
    }
}
