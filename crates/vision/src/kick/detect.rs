//! Noticing a kick in the ball's recent detections.
//!
//! Each camera keeps a short [`History`] of the frames in which it saw the ball, and a kick
//! is looked for in the history of one camera at a time. Two detectors read it: a fast one
//! that needs three frames, and a slow one that needs five and checks more.
//!
//! Both work on the camera's own detections and not on the merged ball. The merged ball
//! comes out of filters that take a while to follow a kick, and it mixes in cameras that
//! have not seen the kick yet.

use base::geom::{Line, Vec2Ext, intersect};
use base::numeric::line::fit_line;
use base::numeric::lsq::LeastSquares;
use base::{Angle, Duration, FixedVec, Ring, RobotArray, RobotId, TeamColor, Timestamp, Vec2};
use config::Config;

use super::{KickEvent, MAX_EVENT_BALLS, Pose, Robots};
use crate::ball::{MergedBall, RawBall};

/// The frames a camera's history holds.
pub const HISTORY: usize = 5;

/// The frames the fast detector looks at.
const FAST_FRAMES: usize = 3;

#[derive(Config, Clone, Copy, Debug, PartialEq)]
pub struct DetectCfg {
    /// A camera that has not seen the ball for longer than this starts looking for a kick
    /// afresh
    #[config(default = Duration::from_millis(100), range = Duration::from_millis(10)..=Duration::from_secs(1))]
    pub max_gap: Duration,
    pub slow: SlowCfg,
    pub fast: FastCfg,
}

/// The slow detector: the ball leaves the front of a robot over five frames.
#[derive(Config, Clone, Copy, Debug, PartialEq)]
pub struct SlowCfg {
    /// Two kicks this close in time are one
    #[config(default = Duration::from_millis(100), range = Duration::ZERO..=Duration::from_secs(1))]
    pub min_interval: Duration,
    /// The ball leaves a robot when it is closer than this to the robot's centre in the
    /// first frame and further away in all others
    #[config(default = 130.0, unit = "mm", range = 0.0..=500.0)]
    pub leave_dist: f32,
    /// A second distance that the ball can leave across instead, for a kick that the first
    /// one misses
    #[config(default = 170.0, unit = "mm", range = 0.0..=500.0)]
    pub leave_dist_far: f32,
    /// The ball must get further than this from the robot's centre
    #[config(default = 160.0, unit = "mm", range = 0.0..=500.0)]
    pub reach_dist: f32,
    /// The ball must be faster than this between at least two pairs of frames
    #[config(default = 600.0, unit = "mm/s", range = 0.0..=10_000.0)]
    pub min_speed: f32,
    /// The ball must be at least this far in front of the robot's centre
    #[config(default = 70.0, unit = "mm", range = 0.0..=200.0)]
    pub min_in_front: f32,
    /// How far to the side the ball can be where it is only just far enough in front. It
    /// can be one more to the side for each millimetre further in front
    #[config(default = 40.0, unit = "mm", range = 0.0..=200.0)]
    pub max_beside: f32,
    /// The kick's position and time are traced back to the kicker when the ball leaves
    /// within this angle of where the robot faces
    #[config(default = Angle::from_deg(45.0), range = 0.0..=80.0)]
    pub max_angle_diff: Angle,
    /// From the robot's centre to the centre of a ball that touches the kicker
    #[config(default = 105.0, unit = "mm", range = 0.0..=200.0)]
    pub kicker_dist: f32,
}

/// The fast detector: the ball near a robot changes its velocity between three frames.
#[derive(Config, Clone, Copy, Debug, PartialEq)]
pub struct FastCfg {
    /// The ball must start closer than this to a robot's centre
    #[config(default = 150.0, unit = "mm", range = 0.0..=1000.0)]
    pub max_robot_dist: f32,
    /// A kick makes the ball faster by more than this
    #[config(default = 1000.0, unit = "mm/s", range = 0.0..=10_000.0)]
    pub min_speed_jump: f32,
    /// Or it turns the ball by more than this
    #[config(default = Angle::from_deg(20.0), range = 0.0..=179.0)]
    pub min_turn: Angle,
    /// A turn counts only when the ball is faster than this before and after. A slow ball
    /// seems to turn because of the noise
    #[config(default = 2000.0, unit = "mm/s", range = 0.0..=10_000.0)]
    pub min_turn_speed: f32,
    /// No ball is faster than this, so one that seems to be is a false detection
    #[config(default = 10_000.0, unit = "mm/s", range = 0.0..=50_000.0)]
    pub max_speed: f32,
}

/// One frame in which a camera saw the ball.
#[derive(base::Record, Clone, Copy, Debug, Default, PartialEq)]
#[repr(C)]
pub struct Sample {
    /// This camera's detection.
    pub raw: RawBall,
    /// The merged robots, indexed by `TeamColor::index`.
    pub robots: [RobotArray<Pose>; 2],
}

/// The last frames in which one camera saw the ball, oldest first. Each was captured after
/// the one before.
#[derive(base::Record, Clone, Copy, Debug, Default, PartialEq)]
#[repr(C)]
pub struct History {
    samples: Ring<Sample, HISTORY>,
}

impl History {
    /// Adds a frame of this camera, and returns `true`. Does nothing and returns `false`
    /// unless `ball.raw` is a detection of it.
    pub fn push(&mut self, ball: &MergedBall, robots: &Robots, cfg: &DetectCfg) -> bool {
        let Some(raw) = ball.raw.filter(|raw| raw.confidence > 0.0) else {
            return false;
        };
        if let Some(newest) = self.samples.newest() {
            let gap = raw.captured - newest.raw.captured;
            // Time that stands still or runs backwards means that the source has restarted.
            if gap <= Duration::ZERO || gap > cfg.max_gap {
                self.samples.clear();
            }
        }
        let mut sample = Sample { raw, ..Default::default() };
        for (poses, team) in sample.robots.iter_mut().zip(robots) {
            for (id, robot) in team.iter() {
                poses.insert(id, Pose { position: robot.position, angle: robot.angle });
            }
        }
        self.samples.push(sample);
        true
    }

    pub fn samples(&self) -> &Ring<Sample, HISTORY> {
        &self.samples
    }

    /// The newest `N` samples, oldest first. `None` when there are fewer.
    fn newest<const N: usize>(&self) -> Option<[&Sample; N]> {
        let skip = self.samples.len().checked_sub(N)?;
        let mut newest = [self.samples.get(skip)?; N];
        for (slot, sample) in newest.iter_mut().zip(self.samples.iter().skip(skip)) {
            *slot = sample;
        }
        Some(newest)
    }
}

/// Looks for a kick in `own`, the history of the camera that has just seen the ball. `all`
/// are the histories of every camera, `own` included. `last_kick` is the time of the last
/// kick the slow detector found, on any camera; it is updated.
pub fn detect<'a>(
    own: &History,
    all: impl Iterator<Item = &'a History> + Clone,
    last_kick: &mut Option<Timestamp>,
    cfg: &DetectCfg,
) -> Option<KickEvent> {
    let slow = own
        .newest()
        .and_then(|window| slow_kick(&window, &cfg.slow))
        .filter(|kick| last_kick.is_none_or(|last| (kick.time - last).abs() > cfg.slow.min_interval));
    if let Some(kick) = slow {
        *last_kick = Some(kick.time);
        return slow;
    }
    let mut kick = fast_kick(&own.newest()?, &cfg.fast)?;
    kick.balls = balls_since(kick.time, all);
    Some(kick)
}

/// A kick shortly before the first frame of the window, or between it and the second.
fn slow_kick(window: &[&Sample; HISTORY], cfg: &SlowCfg) -> Option<KickEvent> {
    let fast_pairs = window.windows(2).filter(|pair| velocity(pair[0], pair[1]).length() > cfg.min_speed);
    if fast_pairs.count() < 2 {
        return None;
    }
    // Two robots that squeeze the ball out sideways between them can both fit. Either
    // answer is right then, so the first will do.
    robots(window[0]).find_map(|(team, robot, kicker)| {
        if !leaves_robot(window, team, robot, cfg) || !moves_away_in_front(window, kicker, cfg) {
            return None;
        }
        let (position, time) = trace_back(window, kicker, cfg)?;
        let balls = window.iter().map(|sample| sample.raw).collect();
        Some(KickEvent { team, robot, kicker, position, time, fast: false, balls })
    })
}

/// Whether the ball is at the robot in the first frame and away from it in all others.
fn leaves_robot(window: &[&Sample; HISTORY], team: TeamColor, id: RobotId, cfg: &SlowCfg) -> bool {
    let mut distances = [0.0; HISTORY];
    for (distance, sample) in distances.iter_mut().zip(window) {
        let Some(robot) = sample.robots[team.index()].get(id) else {
            return false;
        };
        *distance = robot.position.distance(sample.raw.position);
    }
    let [first, later @ ..] = distances;
    let leaves = |limit| first < limit && later.iter().all(|&distance| distance > limit);
    (leaves(cfg.leave_dist) || leaves(cfg.leave_dist_far))
        && later.iter().any(|&distance| distance > cfg.reach_dist)
}

/// Whether the ball moves away from where the kicker was in the first frame, and stays in
/// front of it.
fn moves_away_in_front(window: &[&Sample; HISTORY], kicker: Pose, cfg: &SlowCfg) -> bool {
    let offsets = window.map(|sample| sample.raw.position - kicker.position);
    let facing = kicker.angle.to_vec();
    offsets.is_sorted_by(|a, b| a.length_squared() < b.length_squared())
        && offsets.iter().all(|offset| in_front(*offset, facing, cfg))
}

/// Whether a point at `offset` from a robot is in the cone in front of it.
fn in_front(offset: Vec2, facing: Vec2, cfg: &SlowCfg) -> bool {
    let further = facing.dot(offset) - cfg.min_in_front;
    further >= 0.0 && facing.perp_dot(offset).abs() <= cfg.max_beside + further
}

/// Where and when the ball left the kicker. `None` when its path does not start there.
fn trace_back(window: &[&Sample; HISTORY], kicker: Pose, cfg: &SlowCfg) -> Option<(Vec2, Timestamp)> {
    // The first frame can show the ball before the kick, the others cannot.
    let [first, after @ ..] = window;
    let path = fit_line(after.iter().map(|sample| sample.raw.position))?;
    let facing = kicker.angle.to_vec();
    let front = Line { point: kicker.position + facing * cfg.kicker_dist, dir: facing.perp() };
    let origin = intersect::line_line(Line { point: path.center, dir: path.direction }, front)?;
    // A ball that rolls past a front corner of the robot gets this far.
    if !in_front(origin - kicker.position, facing, cfg) {
        return None;
    }
    // At a large angle a small error in the path moves its origin far along the front.
    if facing.rotation_to(path.direction).abs_rad() > cfg.max_angle_diff.abs_rad() {
        return Some((first.raw.position, first.raw.captured));
    }

    // time = distance / speed + time at the origin
    let start = after[0].raw.captured;
    let mut fit = LeastSquares::<2>::new();
    for sample in after {
        let distance = f64::from(path.direction.dot(sample.raw.position - origin));
        fit.add([distance, 1.0], (sample.raw.captured - start).as_secs_f64());
    }
    let [_, time] = fit.solve()?;
    Some((origin, start + Duration::from_secs_f64(time)))
}

/// A kick near the middle one of three frames. The event has no balls yet.
fn fast_kick(window: &[&Sample; FAST_FRAMES], cfg: &FastCfg) -> Option<KickEvent> {
    let [first, middle, last] = *window;
    let (before, after) = (velocity(first, middle), velocity(middle, last));
    let (speed_before, speed_after) = (before.length(), after.length());
    if speed_before.max(speed_after) > cfg.max_speed {
        return None;
    }
    let sped_up = speed_after - speed_before > cfg.min_speed_jump;
    let turned = speed_before.min(speed_after) > cfg.min_turn_speed
        && before.rotation_to(after).abs_rad() > cfg.min_turn.abs_rad();
    if !sped_up && !turned {
        return None;
    }

    // Nearest to the ball before the kick. By the middle frame a fast ball can already be
    // closer to the robot it was kicked at.
    let distance = |robot: Pose| robot.position.distance(first.raw.position);
    let (team, robot, pose) = robots(first)
        .filter(|&(.., pose)| distance(pose) < cfg.max_robot_dist)
        .min_by(|a, b| distance(a.2).total_cmp(&distance(b.2)))?;
    let kicker = middle.robots[team.index()].get(robot).copied().unwrap_or(pose);
    Some(KickEvent {
        team,
        robot,
        kicker,
        position: middle.raw.position,
        time: middle.raw.captured,
        fast: true,
        balls: FixedVec::new(),
    })
}

/// The detections of all cameras from `time` on in the order of their capture, or the
/// earliest when they are too many.
fn balls_since<'a>(
    time: Timestamp,
    histories: impl Iterator<Item = &'a History>,
) -> FixedVec<RawBall, MAX_EVENT_BALLS> {
    let mut balls = FixedVec::<RawBall, MAX_EVENT_BALLS>::new();
    let detections = histories.flat_map(|history| history.samples.iter()).map(|sample| sample.raw);
    for ball in detections.filter(|ball| ball.captured >= time) {
        // Cameras can share a capture time. Their ids keep the order defined then.
        let key = |ball: &RawBall| (ball.captured, ball.camera);
        let index = balls.partition_point(|other| key(other) <= key(&ball));
        if index == MAX_EVENT_BALLS {
            continue;
        }
        if balls.is_full() {
            balls.pop();
        }
        let inserted = balls.insert(index, ball);
        debug_assert!(inserted, "room was made above");
    }
    balls
}

/// Yellow robots first, each team by id.
fn robots(sample: &Sample) -> impl Iterator<Item = (TeamColor, RobotId, Pose)> {
    TeamColor::BOTH
        .into_iter()
        .flat_map(|team| sample.robots[team.index()].iter().map(move |(id, pose)| (team, id, *pose)))
}

/// The ball's velocity between two samples of one history, mm/s.
fn velocity(from: &Sample, to: &Sample) -> Vec2 {
    (to.raw.position - from.raw.position) / (to.raw.captured - from.raw.captured).as_secs_f32()
}

#[cfg(test)]
mod tests {
    use super::*;
    use base::msg::{BallModel, BallState, RobotState};
    use base::numeric::kalman::PositionFilter;
    use base::rng::Rng;
    use testkit::{assert_close, for_seeds};

    const YELLOW: TeamColor = TeamColor::Yellow;
    const BLUE: TeamColor = TeamColor::Blue;

    fn cfg() -> DetectCfg {
        DetectCfg::default()
    }

    fn id(id: usize) -> RobotId {
        RobotId::from_index(id)
    }

    fn at_ms(ms: f64) -> Timestamp {
        Timestamp::from_nanos(1_700_000_000_000_000_000 + (ms * 1e6).round() as i64)
    }

    fn pose(x: f32, y: f32, deg: f32) -> Pose {
        Pose { position: Vec2::new(x, y), angle: Angle::from_deg(deg) }
    }

    /// From the robot's own frame, x to its front, to the field.
    fn in_field(robot: Pose, local: Vec2) -> Vec2 {
        robot.position + local.rotated(robot.angle)
    }

    fn field_robots(list: &[(TeamColor, usize, Pose)]) -> Robots {
        let mut robots = Robots::default();
        for &(team, robot, Pose { position, angle }) in list {
            robots[team.index()].insert(id(robot), RobotState { position, angle, ..Default::default() });
        }
        robots
    }

    fn merged(camera: u32, ms: f64, position: Vec2) -> MergedBall {
        let raw = RawBall { position, captured: at_ms(ms), camera, frame: ms as u32, confidence: 1.0 };
        MergedBall { time: raw.captured, position, raw: Some(raw), ..Default::default() }
    }

    /// One camera with everything it has noticed.
    #[derive(Default)]
    struct Watch {
        history: History,
        last_kick: Option<Timestamp>,
        events: Vec<KickEvent>,
    }

    impl Watch {
        fn see(&mut self, ms: f64, ball: Vec2, robots: &Robots) -> Option<KickEvent> {
            self.see_merged(&merged(0, ms, ball), robots)
        }
        fn see_merged(&mut self, ball: &MergedBall, robots: &Robots) -> Option<KickEvent> {
            self.history.push(ball, robots, &cfg());
            let event = detect(&self.history, [&self.history].into_iter(), &mut self.last_kick, &cfg());
            self.events.extend(event);
            event
        }
        fn slow(&self) -> Vec<KickEvent> {
            self.events.iter().copied().filter(|event| !event.fast).collect()
        }
    }

    /// A ball that lies at the kicker and is then kicked.
    #[derive(Clone, Copy, Debug)]
    struct Kick {
        robot: Pose,
        /// Where the ball lies, in the robot's frame.
        from: Vec2,
        /// Its direction, relative to where the robot faces.
        turn: Angle,
        speed: f32,
        ms: f64,
    }

    impl Kick {
        fn position(&self) -> Vec2 {
            in_field(self.robot, self.from)
        }
        fn ball_at(&self, ms: f64) -> Vec2 {
            let velocity = (self.robot.angle + self.turn).to_vec() * self.speed;
            let kick = BallState {
                position: self.position().extend(0.0),
                velocity: velocity.extend(0.0),
                ..Default::default()
            };
            let since = Duration::from_secs_f64((ms - self.ms).max(0.0) * 1e-3);
            base::ball::predict(&kick, &BallModel::default(), since).position.truncate()
        }
        fn random(rng: &mut Rng) -> Self {
            Self {
                robot: pose(rng.range(-4000.0, 4000.0), rng.range(-3000.0, 3000.0), rng.range(-180.0, 180.0)),
                from: Vec2::new(105.0, rng.range(-25.0, 25.0)),
                turn: Angle::from_deg(rng.range(-15.0, 15.0)),
                speed: rng.range(1500.0, 6500.0),
                ms: f64::from(rng.range(100.0, 117.0)),
            }
        }
    }

    fn noise(rng: &mut Rng) -> Vec2 {
        rng.in_circle(Vec2::ZERO, 2.0)
    }

    /// The ball seen every `period` ms from 0 to `end`, by one camera.
    fn watch(robots: &Robots, period: f64, end: f64, mut ball_at: impl FnMut(f64) -> Vec2) -> Watch {
        let mut watch = Watch::default();
        for ms in (0..).map(|frame| period * f64::from(frame)).take_while(|ms| *ms <= end) {
            watch.see(ms, ball_at(ms), robots);
        }
        watch
    }

    #[track_caller]
    fn assert_no_kick(watch: &Watch) {
        assert!(watch.events.is_empty(), "{:?}", watch.events);
    }

    #[test]
    fn a_kick_is_found_in_every_direction() {
        for_seeds(1000, |seed| {
            let mut rng = Rng::new(seed);
            let mut kick = Kick::random(&mut rng);
            if seed < 40 {
                kick.robot.angle = Angle::from_deg([0.0, 90.0, -90.0, 180.0, 179.9][seed as usize % 5]);
            }
            let robots = field_robots(&[(BLUE, 3, kick.robot)]);
            let period = 1000.0 / f64::from(rng.range(60.0, 100.0));
            let watch = watch(&robots, period, 250.0, |ms| kick.ball_at(ms) + noise(&mut rng));

            let slow = watch.slow();
            assert_eq!(slow.len(), 1, "{kick:?}");
            assert_eq!((slow[0].team, slow[0].robot, slow[0].kicker), (BLUE, id(3), kick.robot));
            assert!(slow[0].position.distance(kick.position()) < 6.0, "{kick:?} {:?}", slow[0]);
            assert_close!((slow[0].time - at_ms(kick.ms)).as_secs_f64(), 0.0, 6e-3, "{kick:?}");
            let direction = slow[0].direction().unwrap().direction();
            assert!(direction.distance(kick.robot.angle + kick.turn) < 0.05, "{kick:?}");

            // The fast detector sees every kick that is fast enough, and sees it first.
            let fast = watch.events.iter().position(|event| event.fast);
            assert!(fast == Some(0) || kick.speed < 2500.0, "{kick:?} {:?}", watch.events);
            for event in watch.events.iter().filter(|event| event.fast) {
                assert_eq!((event.team, event.robot), (BLUE, id(3)));
                assert!(
                    (event.time - at_ms(kick.ms)).abs() < Duration::from_millis(17),
                    "{kick:?} {event:?}"
                );
            }
        });
    }

    #[test]
    fn a_kick_is_traced_back_to_the_kicker() {
        for facing in [0.0, 45.0, 90.0, 135.0, 180.0, -135.0, -90.0, -45.0] {
            for turn in [0.0, 5.0, -5.0, 20.0, -20.0, 40.0, -40.0] {
                let kick = Kick {
                    robot: pose(500.0, -300.0, facing),
                    from: Vec2::new(105.0, if turn > 0.0 { -20.0 } else { 20.0 }),
                    turn: Angle::from_deg(turn),
                    speed: 5000.0,
                    // Long after the frame before it, which must not count as part of the flight.
                    ms: 10.0,
                };
                let robots = field_robots(&[(YELLOW, 7, kick.robot)]);
                let watch = watch(&robots, 16.0, 80.0, |ms| kick.ball_at(ms));
                let slow = watch.slow();
                assert_eq!(slow.len(), 1, "facing {facing}, turned {turn}");
                assert!(slow[0].position.distance(kick.position()) < 0.1, "facing {facing}, turned {turn}");
                // The ball slows down, which the fit does not know.
                assert_close!((slow[0].time - at_ms(kick.ms)).as_secs_f64(), 0.0, 1e-3);
                assert_eq!(slow[0].balls.len(), HISTORY);
            }
        }
    }

    #[test]
    fn a_kick_far_off_the_facing_keeps_the_first_detection() {
        let kick = Kick {
            robot: pose(0.0, 0.0, 30.0),
            from: Vec2::new(105.0, -40.0),
            turn: Angle::from_deg(50.0),
            speed: 3000.0,
            ms: 5.0,
        };
        let robots = field_robots(&[(YELLOW, 7, kick.robot)]);
        let slow = watch(&robots, 10.0, 80.0, |ms| kick.ball_at(ms)).slow();
        assert_eq!(slow.len(), 1);
        assert_eq!(slow[0].position, slow[0].balls[0].position);
        assert_eq!(slow[0].time, slow[0].balls[0].captured);
    }

    /// The filter behind the merged ball follows a kick late, and other cameras hold the
    /// merged ball back.
    #[test]
    fn a_lagging_merged_ball_does_not_delay_a_kick() {
        let kick = Kick {
            robot: pose(0.0, 0.0, 0.0),
            from: Vec2::new(105.0, 0.0),
            turn: Angle::ZERO,
            speed: 5000.0,
            ms: 303.0,
        };
        let robots = field_robots(&[(YELLOW, 7, kick.robot)]);
        let mut filter = PositionFilter::new(kick.position(), Vec2::ZERO, 1e3, 1e3, at_ms(0.0));
        let (mut exact, mut lagging) = (Watch::default(), Watch::default());
        let mut lag = 0.0_f32;
        for ms in (10..=380).step_by(10).map(f64::from) {
            let seen = merged(0, ms, kick.ball_at(ms));
            filter.predict(seen.time, 0.1);
            filter.correct(seen.position, 100.0);
            lag = lag.max(filter.position().distance(seen.position));
            let expected = exact.see_merged(&seen, &robots);
            let got = lagging.see_merged(&MergedBall { position: filter.position(), ..seen }, &robots);
            assert_eq!(got, expected, "at {ms} ms");
        }
        assert!(lag > 50.0, "{lag}");
        assert_eq!(lagging.slow().len(), 1);
    }

    #[test]
    fn a_ball_that_moves_slowly_away_is_not_kicked() {
        let robots = field_robots(&[(YELLOW, 1, pose(0.0, 0.0, 0.0))]);
        assert_no_kick(&watch(&robots, 10.0, 300.0, |ms| Vec2::new(110.0 + 0.5 * ms as f32, 0.0)));
        // The same path at a higher speed is a kick.
        let faster = watch(&robots, 10.0, 300.0, |ms| Vec2::new(110.0 + 0.7 * ms as f32, 0.0));
        assert_eq!(faster.slow().len(), 1);
    }

    /// Of the balls that pass so close that they nearly touch the robot, a few cross the line
    /// in front of the kicker so near to it that nothing tells them from a kick.
    #[test]
    fn a_ball_that_rolls_past_a_robot_is_not_kicked() {
        for_seeds(3000, |seed| {
            let mut rng = Rng::new(seed);
            let robot = pose(0.0, 0.0, rng.range(-180.0, 180.0));
            let robots = field_robots(&[(YELLOW, 1, robot)]);
            let direction = Angle::from_deg(rng.range(-180.0, 180.0));
            let nearest = direction.to_vec().perp() * rng.range(112.0, 160.0);
            let turn = direction - robot.angle;
            // Where the path is level with the kicker, how far to the side of it.
            let beside = (nearest.length() + 105.0 * turn.sin()) / turn.cos();
            if turn.cos() > 0.0 && beside.abs() < 90.0 {
                return;
            }
            // Slower, the noise hides where the path crosses.
            let speed = rng.range(2000.0, 6000.0);
            let period = 1000.0 / f64::from(rng.range(60.0, 100.0));
            let watch = watch(&robots, period, 400.0, |ms| {
                nearest + direction.to_vec() * speed * (ms - 200.0) as f32 * 1e-3 + noise(&mut rng)
            });
            assert_no_kick(&watch);
        });
    }

    #[test]
    fn a_dribbled_ball_is_not_kicked() {
        for_seeds(300, |seed| {
            let mut rng = Rng::new(seed);
            let start = pose(0.0, 0.0, rng.range(-180.0, 180.0));
            let velocity = Angle::from_deg(rng.range(-180.0, 180.0)).to_vec() * rng.range(0.0, 3000.0);
            let spin = rng.range(-3.0, 3.0);
            let mut watch = Watch::default();
            for ms in (0..500).step_by(10).map(|ms| ms as f32) {
                let robot = Pose {
                    position: start.position + velocity * ms * 1e-3,
                    angle: start.angle + Angle::from_rad(spin * ms * 1e-3),
                };
                let robots = field_robots(&[(YELLOW, 1, robot)]);
                watch.see(f64::from(ms), in_field(robot, Vec2::new(100.0, 0.0)) + noise(&mut rng), &robots);
            }
            assert_no_kick(&watch);
        });
    }

    #[test]
    fn a_ball_that_leaves_the_side_or_the_back_is_not_a_slow_kick() {
        for side in [80.0, 120.0, 180.0, -120.0, -80.0] {
            let side = Angle::from_deg(side);
            let kick = Kick {
                robot: pose(200.0, 100.0, 60.0),
                from: side.to_vec() * 112.0,
                turn: side,
                speed: 2000.0,
                ms: 45.0,
            };
            let robots = field_robots(&[(YELLOW, 1, kick.robot)]);
            let watch = watch(&robots, 10.0, 200.0, |ms| kick.ball_at(ms));
            assert_eq!(watch.slow(), [], "{side}");
        }
    }

    #[test]
    fn the_kicker_is_the_robot_that_the_ball_leaves() {
        let kick = Kick {
            robot: pose(0.0, 0.0, 0.0),
            from: Vec2::new(105.0, 0.0),
            turn: Angle::ZERO,
            speed: 3000.0,
            ms: 45.0,
        };
        // The yellow robots come first and are as near to the ball. One stands beside it
        // facing it, one behind the kicker, facing away.
        let others = [(YELLOW, 0, pose(105.0, -105.0, 90.0)), (YELLOW, 1, pose(-10.0, 180.0, 180.0))];
        let robots = field_robots(&[others[0], others[1], (BLUE, 5, kick.robot)]);
        let slow = watch(&robots, 10.0, 200.0, |ms| kick.ball_at(ms)).slow();
        assert_eq!(slow.len(), 1);
        assert_eq!((slow[0].team, slow[0].robot), (BLUE, id(5)));
    }

    #[test]
    fn a_robot_has_to_be_there_in_all_frames_of_a_slow_kick() {
        let robot = pose(0.0, 0.0, 0.0);
        for missing in 0..=HISTORY {
            let mut watch = Watch::default();
            for frame in 0..HISTORY {
                let seen: &[_] = if frame == missing { &[] } else { &[(YELLOW, 1, robot)] };
                let x = 110.0 + 25.0 * frame as f32;
                watch.see(10.0 * frame as f64, Vec2::new(x, 0.0), &field_robots(seen));
            }
            assert_eq!(watch.slow().len(), usize::from(missing == HISTORY), "missing in {missing}");
        }
    }

    /// Runs the fast detector alone on three detections 10 ms apart.
    fn fast(balls: [Vec2; 3], robots: &Robots) -> Option<KickEvent> {
        let mut watch = Watch::default();
        for (frame, ball) in balls.into_iter().enumerate() {
            watch.see(10.0 * frame as f64, ball, robots);
        }
        watch.events.first().copied()
    }

    #[test]
    fn a_jump_in_speed_is_a_fast_kick() {
        let robot = pose(0.0, 0.0, 0.0);
        let robots = field_robots(&[(BLUE, 2, robot)]);
        let balls = |after: f32| [100.0, 101.0, 101.0 + after].map(|x| Vec2::new(x, 0.0));

        let kick = fast(balls(30.0), &robots).unwrap();
        assert_eq!((kick.team, kick.robot, kick.kicker, kick.fast), (BLUE, id(2), robot, true));
        assert_eq!((kick.position, kick.time), (Vec2::new(101.0, 0.0), at_ms(10.0)));
        let frames: Vec<u32> = kick.balls.iter().map(|ball| ball.frame).collect();
        assert_eq!(frames, [10, 20]);

        assert_eq!(fast(balls(10.5), &robots), None, "too small a jump");
        assert_eq!(fast(balls(110.0), &robots), None, "too fast for a ball");
        assert_eq!(fast(balls(30.0), &Robots::default()), None, "no robot");
        let far = field_robots(&[(BLUE, 2, pose(-51.0, 0.0, 0.0))]);
        assert_eq!(fast(balls(30.0), &far), None, "no robot near");
    }

    #[test]
    fn a_turn_at_speed_is_a_fast_kick() {
        let robots = field_robots(&[(YELLOW, 0, pose(0.0, 0.0, 0.0))]);
        // The ball comes in from ahead and leaves at the same speed, turned by `turn`.
        let redirect = |incoming: f32, turn: f32, speed: f32| {
            let touch = Vec2::new(105.0, 0.0);
            let step = |angle: f32| Angle::from_deg(angle).to_vec() * speed * 0.01;
            fast([touch - step(incoming), touch, touch + step(incoming + turn)], &robots)
        };
        // Incoming directions on both sides of ±180°, where a difference of angles wraps.
        for incoming in [90.0, 170.0, 180.0, -170.0, -90.0] {
            for turn in [-150.0, -90.0, -21.0, 21.0, 90.0, 150.0] {
                let kick = redirect(incoming, turn, 3000.0);
                assert!(kick.is_some_and(|kick| kick.fast), "{incoming} turned {turn}");
                assert_eq!(redirect(incoming, turn, 1900.0), None, "{incoming} turned {turn}, slow");
            }
            for turn in [-19.0, 0.0, 19.0] {
                assert_eq!(redirect(incoming, turn, 3000.0), None, "{incoming} turned {turn}");
            }
        }
    }

    /// In the middle frame the ball is already nearer to the robot beside its path.
    #[test]
    fn a_fast_kick_belongs_to_the_robot_the_ball_was_at() {
        let kicker = pose(0.0, 0.0, 0.0);
        let robots = field_robots(&[(YELLOW, 4, kicker), (BLUE, 4, pose(230.0, 115.0, -90.0))]);
        let kick = fast([105.0, 148.0, 240.0].map(|x| Vec2::new(x, 0.0)), &robots).unwrap();
        assert_eq!((kick.team, kick.robot, kick.kicker), (YELLOW, id(4), kicker));
    }

    #[test]
    fn a_fast_kick_brings_the_detections_of_all_cameras() {
        let robots = field_robots(&[(YELLOW, 4, pose(0.0, 0.0, 0.0))]);
        let mut cameras = [History::default(); 6];
        for (camera, history) in cameras.iter_mut().enumerate() {
            for frame in 0..5 {
                // The odd cameras take their images with camera 0, the even ones after it.
                let ms = 10 * frame + if camera % 2 == 0 { camera } else { 0 };
                let x = 105.0 + 3.0 * ms.saturating_sub(30) as f32;
                history.push(&merged(camera as u32, ms as f64, Vec2::new(x, 0.0)), &robots, &cfg());
            }
        }
        let balls = |cameras: &[History]| {
            let kick = detect(&cameras[0], cameras.iter(), &mut None, &cfg()).unwrap();
            assert!(kick.fast && kick.time == at_ms(30.0));
            kick.balls.iter().map(|ball| (ball.frame, ball.camera)).collect::<Vec<_>>()
        };
        let expected = [
            (30, 0),
            (30, 1),
            (30, 3),
            (30, 5),
            (32, 2),
            (34, 4),
            (40, 0),
            (40, 1),
            (40, 3),
            (40, 5),
            (42, 2),
            (44, 4),
        ];
        assert_eq!(balls(&cameras), expected);
        // Not in the order of the histories, and the earliest when there are too many.
        let twice = [cameras, cameras].concat();
        let kept = balls(&twice);
        assert_eq!(kept.len(), MAX_EVENT_BALLS);
        assert!(kept.is_sorted() && kept.last() == Some(&(40, 1)), "{kept:?}");
    }

    #[test]
    fn two_slow_kicks_need_time_between_them() {
        let robots = field_robots(&[(YELLOW, 1, pose(0.0, 0.0, 0.0))]);
        let mut history = History::default();
        for frame in 0..HISTORY {
            // Left the kicker at 0 ms.
            let ms = 10.0 + 10.0 * frame as f64;
            history.push(&merged(0, ms, Vec2::new(105.0 + 2.0 * ms as f32, 0.0)), &robots, &cfg());
        }
        let slow = |mut last: Option<f64>| {
            let mut last_kick = last.take().map(at_ms);
            let kick =
                detect(&history, [&history].into_iter(), &mut last_kick, &cfg()).filter(|kick| !kick.fast);
            (kick.is_some(), last_kick)
        };
        let (found, time) = slow(None);
        assert!(found);
        assert!((time.unwrap() - at_ms(0.0)).abs() < Duration::from_micros(10));
        assert_eq!(slow(Some(-101.0)), (true, time));
        assert_eq!(slow(Some(-99.0)), (false, Some(at_ms(-99.0))));
        // Another camera may have found a later kick already.
        assert_eq!(slow(Some(99.0)), (false, Some(at_ms(99.0))));
        assert_eq!(slow(Some(101.0)), (true, time));
    }

    /// A camera that gets to see the ball only after it has rolled away from the kicker for
    /// longer than the minimum time between kicks.
    #[test]
    fn a_slow_kick_that_two_cameras_see_is_one() {
        let robots = field_robots(&[(YELLOW, 1, pose(0.0, 0.0, 0.0))]);
        let mut cameras = [History::default(); 2];
        let mut last_kick = None;
        let mut kicks = Vec::new();
        let mut second_alone = 0;
        for frame in 0..20 {
            let ms = 10.0 * f64::from(frame);
            let x = 105.0 + 0.62 * (ms as f32 - 8.0).max(0.0);
            for camera in 0..2 {
                if camera == 1 && x < 165.0 {
                    continue;
                }
                cameras[camera].push(&merged(camera as u32, ms, Vec2::new(x, 0.0)), &robots, &cfg());
                kicks.extend(detect(&cameras[camera], cameras.iter(), &mut last_kick, &cfg()));
                if camera == 1 && detect(&cameras[1], cameras.iter(), &mut None, &cfg()).is_some() {
                    second_alone += 1;
                }
            }
        }
        assert_eq!(kicks.len(), 1, "{kicks:?}");
        assert_eq!(second_alone, 1);
    }

    #[test]
    fn a_history_starts_over_after_a_gap() {
        let robots = Robots::default();
        let mut history = History::default();
        let mut len_after = |ms: f64| {
            history.push(&merged(0, ms, Vec2::ZERO), &robots, &cfg());
            history.samples().len()
        };
        assert_eq!([0.0, 10.0, 110.0].map(&mut len_after), [1, 2, 3]);
        assert_eq!([210.1, 220.0].map(&mut len_after), [1, 2]);
        // The same image again, and one from before.
        assert_eq!([220.0, 230.0, 225.0].map(&mut len_after), [1, 2, 1]);
        assert_eq!([230.0, 240.0, 250.0, 260.0, 270.0, 280.0].map(&mut len_after), [2, 3, 4, 5, 5, 5]);
    }

    #[test]
    fn only_a_new_detection_enters_the_history() {
        let robots = Robots::default();
        let mut history = History::default();
        let ball = merged(0, 0.0, Vec2::ZERO);
        history.push(&MergedBall { raw: None, ..ball }, &robots, &cfg());
        let doubtful = ball.raw.map(|raw| RawBall { confidence: 0.0, ..raw });
        history.push(&MergedBall { raw: doubtful, ..ball }, &robots, &cfg());
        assert!(history.samples().is_empty());
        history.push(&ball, &robots, &cfg());
        assert_eq!(history.samples().newest().map(|sample| sample.raw), ball.raw);
    }
}
