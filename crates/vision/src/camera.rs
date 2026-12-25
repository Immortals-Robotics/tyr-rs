//! One camera: its clock, its frames in order, and the trackers of what it sees.

use base::field::FieldGeometry;
use base::geom::RobotShape;
use base::msg::raw::{BallDetection, CameraFrame, MAX_BALL_DETECTIONS};
use base::msg::{BallModel, BallState};
use base::numeric::frame_time::FrameTimes;
use base::{FixedVec, MAX_ROBOTS, RobotArray, RobotId, TeamColor, Timestamp, Vec2, Vec3};
use record::{Color, draw, log, plot};

use crate::Config;
use crate::ball::{self, BallTracker, MAX_BALL_TRACKERS, RawBall};
use crate::clock::{Beat, ClockOffset};
use crate::collision::Obstacle;
use crate::kick::detect::History;
use crate::kick::{KickFit, Robots};
use crate::robot::RobotTracker;

/// A frame whose number is this far behind the newest one is a late packet. Further behind,
/// the camera computer has started again.
const MAX_LATE: i32 = 10;

/// A robot detected within this many robot radii of another robot is a misread pattern of
/// that one.
const SAME_ROBOT_RADII: f32 = 1.5;

/// The world as it was last published, for a camera to compare its frame with.
#[derive(Clone, Copy, Debug)]
pub struct Scene<'a> {
    pub robots: &'a Robots,
    pub ball: Option<&'a BallState>,
    /// Whether the cameras saw that ball. A lost ball is published at rest where it was, which
    /// says nothing about how it moves.
    pub ball_tracked: bool,
    pub field: &'a FieldGeometry,
    pub ball_radius: f32,
}

#[derive(base::Record, Clone, Copy, Debug, Default, PartialEq)]
#[repr(C)]
pub struct Camera {
    /// As the camera sends it.
    pub id: u32,
    clock: ClockOffset,
    beat: Beat,
    /// Whether a frame has been taken, so that the fields below mean something.
    started: bool,
    /// Number of the newest frame taken.
    frame: u32,
    /// Its capture time, on the stack's clock.
    time: Timestamp,
    /// When the newest packet arrived, taken or not.
    arrival: Timestamp,
    frame_times: FrameTimes,
    /// Indexed by [`TeamColor::index`].
    robots: [RobotArray<RobotTracker>; 2],
    balls: FixedVec<BallTracker, MAX_BALL_TRACKERS>,
    /// The frames in which this camera saw the ball, for kick detection.
    pub history: History,
}

impl Camera {
    pub fn new(id: u32) -> Self {
        Self { id, ..Default::default() }
    }

    /// Capture time of the newest frame taken.
    pub fn time(&self) -> Timestamp {
        self.time
    }

    /// When the camera was last heard from.
    pub fn arrival(&self) -> Timestamp {
        self.arrival
    }

    /// Whether the trackers hold anything yet.
    pub fn has_frame(&self) -> bool {
        self.started
    }

    pub fn robot(&self, team: TeamColor, id: RobotId) -> Option<&RobotTracker> {
        self.robots[team.index()].get(id)
    }

    /// The ball trackers, with where the camera is if `position` knows.
    pub fn balls(&self, position: Option<Vec3>) -> ball::View<'_> {
        ball::View { camera: self.id, position, trackers: &self.balls }
    }

    /// Takes in a frame of this camera. Returns `false` when the frame was left out: a
    /// repeated or late packet, or one whose time does not follow the frame before.
    pub fn on_frame(&mut self, frame: &CameraFrame, scene: &Scene<'_>, cfg: &Config) -> bool {
        self.arrival = self.arrival.max(frame.arrival);
        let mut frames = 1;
        if self.started {
            // Signed: packets overtake each other, and the counter wraps.
            let step = frame.number.wrapping_sub(self.frame) as i32;
            if (-MAX_LATE..=0).contains(&step) {
                log::debug!("camera {}: frame {} came after frame {}", self.id, frame.number, self.frame);
                return false;
            }
            if step < 0 {
                log::warn!(
                    "camera {}: frame {} after frame {}, it has started again",
                    self.id,
                    frame.number,
                    self.frame
                );
                *self = Self { id: self.id, arrival: self.arrival, ..Default::default() };
            } else {
                frames = step as u32;
            }
        }
        if self.started {
            self.clock.update(frame.sent, frame.arrival, &cfg.clock);
        } else {
            self.clock = ClockOffset::new(frame.sent, frame.arrival);
        }
        let captured = match cfg.clock.regular_frames {
            true => self.beat.on_frame(frame.captured),
            false => Some(frame.captured),
        };
        let Some(captured) = captured else {
            log::debug!("camera {}: frame {} is on the beat of the one before", self.id, frame.number);
            return false;
        };
        let time = self.clock.to_stack(captured);
        if self.started && time <= self.time {
            // The sender's clock was set back, or the first packets were slow ones. The clock
            // estimate finds the new offset; until then the trackers keep the time they have.
            log::debug!("camera {}: frame {} is not newer than the one before", self.id, frame.number);
            return false;
        }
        self.started = true;
        self.frame = frame.number;
        self.time = time;
        self.frame_times.add(frame.number, time);

        self.track_robots(frame, frames, scene, cfg);
        self.track_balls(frame, scene, cfg);

        plot!("camera delay [ms]"[self.id as usize], (frame.arrival - time).as_millis_f32());
        plot!(
            "camera rate [Hz]"[self.id as usize],
            self.frame_times.interval().map_or(0.0, |interval| 1.0 / interval.as_secs_f32())
        );
        true
    }

    fn track_robots(&mut self, frame: &CameraFrame, frames: u32, scene: &Scene<'_>, cfg: &Config) {
        let (time, area) = (self.time, scene.field.walled_area(0.0));
        for team in TeamColor::BOTH {
            let trackers = &mut self.robots[team.index()];
            for id in RobotId::all() {
                let gone = trackers.get(id).is_some_and(|tracker| {
                    time - tracker.last_seen() > cfg.robot.invisible_lifetime
                        || !area.contains(tracker.position_at(time))
                        || !cfg.roi.contains(tracker.position_at(time), scene.field.robot_radius)
                });
                if gone {
                    trackers.remove(id);
                }
            }
            for (_, tracker) in trackers.iter_mut() {
                tracker.predict(time, frames, &cfg.robot);
            }
            for detection in &frame.robots[team.index()] {
                let position = detection.position;
                // Beyond the walls is a robot on its way to or from the field, in someone's
                // hands.
                if !cfg.roi.contains(position, 0.0) || !area.contains(position) {
                    continue;
                }
                let reach = scene.field.robot_radius * SAME_ROBOT_RADII;
                let on_another = all(scene.robots).any(|(other_team, other, robot)| {
                    (other_team, other) != (team, detection.id) && robot.distance(position) < reach
                });
                if on_another {
                    log::debug!(
                        "camera {}: {team} {} detected on top of another robot",
                        self.id,
                        detection.id
                    );
                    continue;
                }
                if let Some(tracker) = trackers.get_mut(detection.id) {
                    tracker.update(detection, &cfg.robot);
                    continue;
                }
                // A robot that another camera tracks brings its velocity along.
                let known = scene.robots[team.index()].get(detection.id).filter(|robot| {
                    area.contains(robot.position)
                        && robot.position.distance(position) < cfg.robot.copy_max_distance
                });
                trackers.insert(detection.id, RobotTracker::new(detection, known, time, &cfg.robot));
            }
        }
    }

    fn track_balls(&mut self, frame: &CameraFrame, scene: &Scene<'_>, cfg: &Config) {
        let time = self.time;
        self.balls.retain(|tracker| {
            !tracker.is_lost(time, &cfg.ball)
                && cfg.roi.contains(tracker.position_at(time), scene.field.robot_radius)
        });

        let mut obstacles = FixedVec::<Obstacle, { 2 * MAX_ROBOTS }>::new();
        let flies_over = scene.ball.is_some_and(|ball| ball.position.z > cfg.ball.collision.max_height);
        if !flies_over {
            let radius = scene.field.robot_radius;
            let front = cfg.ball.collision.center_to_front.min(radius);
            for robot in scene.robots.iter().flat_map(|team| team.iter()).map(|(_, robot)| robot) {
                let shape = RobotShape { center: robot.position, angle: robot.angle, radius, front };
                let pushed = obstacles.push(Obstacle { shape, velocity: robot.velocity });
                debug_assert!(pushed, "there is room for both teams");
            }
        }
        for tracker in self.balls.iter_mut() {
            tracker.predict(time, &obstacles, scene.ball_radius, &cfg.ball);
        }

        let mut detections = FixedVec::<BallDetection, MAX_BALL_DETECTIONS>::new();
        for detection in frame.balls.iter().filter(|ball| cfg.roi.contains(ball.position, 0.0)) {
            let pushed = detections.push(*detection);
            debug_assert!(pushed, "no more than the frame holds");
        }
        let walled = scene.field.walled_area(0.0);
        let raw = |detection: &BallDetection| RawBall {
            position: detection.position,
            captured: time,
            camera: frame.camera,
            frame: frame.number,
            confidence: detection.confidence,
        };
        // A detection near the ball we know is that ball coming into this camera's view.
        let known = |position: Vec2| {
            let ball = scene.ball.filter(|_| scene.ball_tracked)?;
            let near = ball.position.truncate().distance(position) < cfg.ball.min_search_radius;
            near.then_some(ball.velocity.truncate())
        };
        ball::assign(
            &mut self.balls,
            &detections,
            raw,
            |position| walled.contains(position),
            known,
            &cfg.ball,
        );
    }

    /// Gives the tracker with this index the velocity of the kick that `fit` describes. A
    /// kick changes the ball's velocity in an instant, and the tracker's own filter would
    /// take a fifth of a second to follow, with the ball a hand's width ahead of it meanwhile.
    pub fn follow_kick(&mut self, tracker: usize, fit: &KickFit, model: &BallModel) {
        let ball = fit.state_at(model, self.time);
        // In the air the camera sees the ball move over the ground at another speed.
        if !base::ball::is_flying(&ball, model)
            && let Some(tracker) = self.balls.get_mut(tracker)
        {
            tracker.set_velocity(ball.velocity.truncate());
        }
    }

    /// Draws what the camera tracks, at `time`.
    pub fn draw(&self, time: Timestamp, robot_radius: f32, cfg: &Config) {
        for tracker in self.balls.iter() {
            let color = if tracker.is_grown_up(&cfg.ball) { Color::ORANGE } else { Color::GRAY };
            draw::circle(tracker.position_at(time), 30.0, color);
        }
        for (team, color) in TeamColor::BOTH.into_iter().zip([Color::YELLOW, Color::BLUE]) {
            for (id, tracker) in self.robots[team.index()].iter() {
                draw::robot(tracker.position_at(time), robot_radius, None, id, color);
            }
        }
    }
}

/// The positions of all robots of both teams.
fn all(robots: &Robots) -> impl Iterator<Item = (TeamColor, RobotId, Vec2)> {
    TeamColor::BOTH
        .into_iter()
        .flat_map(|team| robots[team.index()].iter().map(move |(id, robot)| (team, id, robot.position)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use base::msg::RobotState;
    use base::msg::raw::{RobotDetection, SourceTime};
    use base::{Angle, Duration};

    const T0: i64 = 50_000;

    /// A frame of camera 0 captured `ms` after the start, numbered by the 10 ms.
    fn frame(ms: i64) -> CameraFrame {
        let at = |ms: i64| SourceTime::from_nanos((T0 + ms) * 1_000_000);
        CameraFrame {
            number: (ms / 10) as u32,
            captured: at(ms),
            sent: at(ms + 5),
            arrival: Timestamp::from_nanos((T0 + ms + 5) * 1_000_000),
            ..Default::default()
        }
    }

    fn with_robot(mut frame: CameraFrame, team: TeamColor, id: usize, position: Vec2) -> CameraFrame {
        let detection = RobotDetection {
            id: RobotId::from_index(id),
            position,
            angle: Some(Angle::ZERO),
            confidence: 1.0,
        };
        assert!(frame.robots[team.index()].push(detection));
        frame
    }

    fn with_ball(mut frame: CameraFrame, position: Vec2) -> CameraFrame {
        assert!(frame.balls.push(BallDetection { position, confidence: 1.0 }));
        frame
    }

    struct World {
        robots: Robots,
        ball: Option<BallState>,
        tracked: bool,
        field: FieldGeometry,
        cfg: Config,
    }

    impl World {
        fn new() -> Self {
            Self {
                robots: Robots::default(),
                ball: None,
                tracked: true,
                field: FieldGeometry::DIVISION_B,
                cfg: Config::default(),
            }
        }

        fn see(&self, camera: &mut Camera, frame: &CameraFrame) -> bool {
            let scene = Scene {
                robots: &self.robots,
                ball: self.ball.as_ref(),
                ball_tracked: self.tracked,
                field: &self.field,
                ball_radius: 21.0,
            };
            camera.on_frame(frame, &scene, &self.cfg)
        }
    }

    #[test]
    fn frames_are_taken_once_and_in_order() {
        let world = World::new();
        let mut camera = Camera::new(0);
        assert!(!camera.has_frame());
        for ms in [0, 10, 20] {
            assert!(world.see(&mut camera, &frame(ms)));
        }
        let taken = camera;
        // TyrSharp runs a late frame as the newest one: its trackers get detections from the
        // past, and a frame is counted as lost.
        for ms in [20, 10, 0] {
            assert!(!world.see(&mut camera, &frame(ms)));
        }
        assert_eq!(Camera { arrival: taken.arrival, ..camera }, taken);
        // One frame was lost on the way.
        assert!(world.see(&mut camera, &frame(40)));
        assert_eq!(camera.time() - taken.time(), Duration::from_millis(20));
    }

    #[test]
    fn a_camera_that_starts_again_starts_from_nothing() {
        let world = World::new();
        let mut camera = Camera::new(0);
        let robot = Vec2::new(1000.0, 0.0);
        for ms in (0..300).step_by(10) {
            assert!(world.see(&mut camera, &with_robot(frame(1000 + ms), YELLOW, 4, robot)));
        }
        assert_eq!(camera.robot(YELLOW, RobotId::from_index(4)).unwrap().quality(), 30.0 / 64.0);
        // The vision software is started again: it counts from zero, and the robot has gone.
        let mut first = frame(1300);
        first.number = 0;
        assert!(world.see(&mut camera, &first));
        assert!(camera.robot(YELLOW, RobotId::from_index(4)).is_none());
        let mut second = frame(1310);
        second.number = 1;
        assert!(world.see(&mut camera, &second));
    }

    #[test]
    fn a_late_capture_time_goes_back_on_the_beat_unless_told_not_to() {
        // Two seconds of frames every 10 ms, then one whose time is 6 ms late.
        let late = |ms: i64| CameraFrame { captured: frame(ms + 6).captured, ..frame(ms) };
        for regular in [true, false] {
            let mut world = World::new();
            world.cfg.clock.regular_frames = regular;
            let mut camera = Camera::new(0);
            for ms in (0..2000).step_by(10) {
                assert!(world.see(&mut camera, &frame(ms)));
            }
            let before = camera.time();
            assert!(world.see(&mut camera, &late(2000)));
            let step = Duration::from_millis(if regular { 10 } else { 16 });
            assert_eq!(camera.time() - before, step, "regular {regular}");

            // The vision software is started again, and the beat is to be found again.
            let first = CameraFrame { number: 0, ..frame(2010) };
            assert!(world.see(&mut camera, &first));
            let before = camera.time();
            assert!(world.see(&mut camera, &CameraFrame { number: 1, ..late(2020) }));
            assert_eq!(camera.time() - before, Duration::from_millis(16), "regular {regular}");
        }
    }

    #[test]
    fn a_frame_on_the_beat_of_the_one_before_is_left_out() {
        use base::rng::Rng;
        let at = |us: i64| SourceTime::from_nanos((T0 * 1000 + us) * 1000);
        for seed in 0..40 {
            let mut rng = Rng::new(seed);
            let world = World::new();
            let mut camera = Camera::new(0);
            for number in 0..400_i64 {
                // One stamp is more than the 10 ms between two images late, and is taken for
                // the image after it. The next frame is that image.
                let behind = match number {
                    300 => 10_500,
                    301 => 6_500,
                    302 => 2_500,
                    _ => 0,
                };
                let captured = number * 10_000 + behind + 100 + i64::from(rng.below(300));
                // Packets take their time, so the estimate of the camera's clock moves a
                // little with each of them.
                let arrival = captured + 5_100 + i64::from(rng.below(300));
                let frame = CameraFrame {
                    number: number as u32,
                    captured: at(captured),
                    sent: at(captured + 5_000),
                    arrival: Timestamp::from_nanos((T0 * 1000 + arrival) * 1000),
                    ..Default::default()
                };
                let before = camera.time();
                let taken = world.see(&mut camera, &frame);
                assert_eq!(taken, number != 301, "seed {seed} frame {number}");
                let step = camera.time() - before;
                let whole = step == Duration::ZERO || step > Duration::from_millis(9);
                assert!(number == 0 || whole, "seed {seed} frame {number}: {step} after the frame before");
            }
        }
    }

    #[test]
    fn a_time_that_does_not_advance_is_not_a_frame() {
        let world = World::new();
        let mut camera = Camera::new(0);
        assert!(world.see(&mut camera, &frame(0)));
        assert!(world.see(&mut camera, &frame(10)));
        // The next number, but captured before the last one.
        let mut odd = frame(5);
        odd.number = 2;
        odd.arrival = frame(20).arrival;
        odd.sent = frame(20).sent;
        assert!(!world.see(&mut camera, &odd));
        assert!(world.see(&mut camera, &frame(30)));
    }

    const YELLOW: TeamColor = TeamColor::Yellow;
    const BLUE: TeamColor = TeamColor::Blue;

    #[test]
    fn a_robot_is_not_seen_inside_another_or_beyond_the_walls() {
        let mut world = World::new();
        let mut camera = Camera::new(0);
        let known = RobotState { position: Vec2::new(1000.0, 0.0), ..Default::default() };
        world.robots[BLUE.index()].insert(RobotId::from_index(1), known);

        let mut packet = frame(0);
        // Blue 1 where it is known to be, its pattern also misread as yellow 7 and as blue 2,
        // a robot next to it, and one being carried off behind the wall.
        for (team, id, position) in [
            (BLUE, 1, Vec2::new(1003.0, 0.0)),
            (YELLOW, 7, Vec2::new(1010.0, 5.0)),
            (BLUE, 2, Vec2::new(990.0, 0.0)),
            (YELLOW, 8, Vec2::new(1190.0, 0.0)),
            (YELLOW, 9, Vec2::new(0.0, 3800.0)),
        ] {
            packet = with_robot(packet, team, id, position);
        }
        assert!(world.see(&mut camera, &packet));
        let seen = |team, id| camera.robot(team, RobotId::from_index(id)).is_some();
        assert!(seen(BLUE, 1) && seen(YELLOW, 8));
        assert!(!seen(YELLOW, 7) && !seen(BLUE, 2) && !seen(YELLOW, 9));
    }

    #[test]
    fn a_ball_coming_into_view_is_followed_at_once_and_another_ball_is_not_given_its_speed() {
        let mut world = World::new();
        let velocity = Vec3::new(3000.0, 0.0, 0.0);
        world.ball =
            Some(BallState { position: Vec3::new(-100.0, 0.0, 0.0), velocity, ..Default::default() });
        let mut camera = Camera::new(0);
        // The known ball comes into view, and something lies in a corner. TyrSharp starts both
        // trackers at 3 m/s.
        let packet = with_ball(with_ball(frame(0), Vec2::new(-70.0, 0.0)), Vec2::new(4000.0, 2500.0));
        assert!(world.see(&mut camera, &packet));
        let balls = camera.balls(None).trackers;
        assert_eq!(balls.len(), 2);
        let later = camera.time() + Duration::from_millis(100);
        assert_eq!(balls[0].position_at(later), Vec2::new(230.0, 0.0));
        assert_eq!(balls[1].position_at(later), Vec2::new(4000.0, 2500.0));
    }

    #[test]
    fn frames_that_never_came_count_against_a_robot() {
        let world = World::new();
        let mut camera = Camera::new(0);
        let robot = Vec2::new(1000.0, 0.0);
        for ms in (0..700).step_by(10) {
            assert!(world.see(&mut camera, &with_robot(frame(ms), YELLOW, 4, robot)));
        }
        let quality = |camera: &Camera| camera.robot(YELLOW, RobotId::from_index(4)).unwrap().quality();
        assert_eq!(quality(&camera), 1.0);
        // Nine frames are lost on the network. The robot was not seen in them.
        assert!(world.see(&mut camera, &with_robot(frame(790), YELLOW, 4, robot)));
        assert_eq!(quality(&camera), 55.0 / 64.0);
    }

    #[test]
    fn a_robot_another_camera_knows_brings_its_velocity() {
        let mut world = World::new();
        let velocity = Vec2::new(2000.0, 0.0);
        let known = RobotState { position: Vec2::new(1000.0, 0.0), velocity, ..Default::default() };
        world.robots[BLUE.index()].insert(RobotId::from_index(1), known);
        let other = RobotState { position: Vec2::new(-2000.0, 0.0), ..known };
        world.robots[BLUE.index()].insert(RobotId::from_index(2), other);
        let mut camera = Camera::new(0);
        // Blue 1 comes into view where it is known to be. Blue 2 is seen 2 m from where it
        // is known: whatever that is, it does not move like the robot over there.
        let packet = with_robot(frame(0), BLUE, 1, Vec2::new(1050.0, 0.0));
        let packet = with_robot(packet, BLUE, 2, Vec2::new(-2000.0, 2000.0));
        assert!(world.see(&mut camera, &packet));
        let later = camera.time() + Duration::from_millis(100);
        let at = |id| camera.robot(BLUE, RobotId::from_index(id)).unwrap().position_at(later);
        assert_eq!(at(1), Vec2::new(1250.0, 0.0));
        assert_eq!(at(2), Vec2::new(-2000.0, 2000.0));
    }

    #[test]
    fn a_robot_that_drives_out_through_the_wall_is_gone() {
        let world = World::new();
        let wall = world.field.walled_area(0.0).max.x;
        let mut camera = Camera::new(0);
        // 3 m/s towards the wall, and then it is carried off before it gets there.
        for step in 0..30 {
            let robot = Vec2::new(wall - 950.0 + 30.0 * step as f32, 0.0);
            assert!(world.see(&mut camera, &with_robot(frame(step * 10), YELLOW, 4, robot)));
        }
        let tracker = camera.robot(YELLOW, RobotId::from_index(4)).unwrap();
        assert!(tracker.position_at(camera.time()).x < wall - 50.0);
        // Its tracker goes on at 3 m/s. No robot is beyond the wall, so it is dropped long
        // before it would be for not being seen.
        for step in 30..35 {
            assert!(world.see(&mut camera, &frame(step * 10)));
        }
        assert!(Duration::from_millis(50) < world.cfg.robot.invisible_lifetime);
        assert!(camera.robot(YELLOW, RobotId::from_index(4)).is_none());
    }

    #[test]
    fn a_ball_in_the_air_does_not_bounce_off_robots() {
        // The ball goes at 2 m/s towards a robot and is lost from sight 200 mm before it.
        let after_the_robot = |height: f32| {
            let mut world = World::new();
            let robot = RobotState { position: Vec2::new(500.0, 0.0), ..Default::default() };
            world.robots[BLUE.index()].insert(RobotId::from_index(1), robot);
            world.ball = Some(BallState { position: Vec3::new(0.0, 0.0, height), ..Default::default() });
            let mut camera = Camera::new(0);
            for step in 0..15 {
                let ball = Vec2::new(20.0 * step as f32, 0.0);
                assert!(world.see(&mut camera, &with_ball(frame(step * 10), ball)));
            }
            for step in 15..40 {
                assert!(world.see(&mut camera, &frame(step * 10)));
            }
            camera.balls(None).trackers[0].position_at(camera.time()).x
        };
        // On the ground it stops at the robot. Known to be above the robots, it carries on:
        // what the camera follows is the flight, seen on the ground.
        let (rolling, flying) = (after_the_robot(0.0), after_the_robot(300.0));
        assert!(rolling < 500.0 - 90.0, "{rolling}");
        assert!(flying > 700.0, "{flying}");
    }

    #[test]
    fn a_lost_ball_says_nothing_about_how_a_new_one_moves() {
        // The ball was lost at the origin, where it is published at rest. It rolls back into
        // view at 2 m/s. A tracker that took "at rest" for knowledge would be slow to give it up.
        let speed_after = |tracked: bool| {
            let mut world = World::new();
            world.ball = Some(BallState::default());
            world.tracked = tracked;
            let mut camera = Camera::new(0);
            for step in 0..6 {
                let ball = Vec2::new(50.0 + 20.0 * step as f32, 0.0);
                assert!(world.see(&mut camera, &with_ball(frame(step * 10), ball)));
            }
            let balls = camera.balls(None).trackers;
            let later = camera.time() + Duration::from_secs(1);
            balls[0].position_at(later).x - balls[0].position_at(camera.time()).x
        };
        let (lost, seen) = (speed_after(false), speed_after(true));
        assert!(lost > 1800.0, "{lost} mm/s after six frames");
        assert!(seen < lost - 500.0, "the test would not notice: {seen} against {lost}");
    }

    #[test]
    fn what_is_outside_the_region_of_interest_is_not_seen() {
        let mut packet = with_ball(with_ball(frame(0), Vec2::new(500.0, 0.0)), Vec2::new(-500.0, 0.0));
        packet = with_robot(packet, BLUE, 1, Vec2::new(1000.0, 0.0));
        packet = with_robot(packet, BLUE, 2, Vec2::new(-1000.0, 0.0));
        packet = with_robot(packet, BLUE, 3, Vec2::new(-1000.0, 2000.0));
        let see = |enabled, area| {
            let mut world = World::new();
            world.cfg.roi = crate::RoiCfg { enabled, area };
            let mut camera = Camera::new(0);
            assert!(world.see(&mut camera, &packet));
            let robots = [1, 2, 3].map(|id| camera.robot(BLUE, RobotId::from_index(id)).is_some());
            (camera.balls(None).trackers.len(), robots)
        };
        let corners = [Vec2::new(-3000.0, -1000.0), Vec2::new(0.0, 1000.0)];
        assert_eq!(see(true, corners), (1, [false, true, false]));
        assert_eq!(see(true, [corners[1], corners[0]]), (1, [false, true, false]), "in either order");
        assert_eq!(see(false, corners), (2, [true; 3]), "switched off");
    }

    #[test]
    fn what_was_tracked_outside_a_new_region_of_interest_is_dropped_at_once() {
        let packet = |ms| {
            let packet = with_ball(with_ball(frame(ms), Vec2::new(500.0, 0.0)), Vec2::new(50.0, 0.0));
            let packet = with_robot(packet, BLUE, 1, Vec2::new(1000.0, 0.0));
            with_robot(packet, BLUE, 2, Vec2::new(50.0, 2000.0))
        };
        let (mut world, mut camera) = (World::new(), Camera::new(0));
        for step in 0..5 {
            assert!(world.see(&mut camera, &packet(step * 10)));
        }
        assert_eq!(camera.balls(None).trackers.len(), 2);
        let area = [Vec2::new(-6000.0, -4500.0), Vec2::new(0.0, 4500.0)];
        world.cfg.roi = crate::RoiCfg { enabled: true, area };
        assert!(world.see(&mut camera, &packet(50)));
        let robot = |camera: &Camera, id| camera.robot(BLUE, RobotId::from_index(id)).is_some();
        // What stands on the edge does not come and go with the noise: it is carried on for as
        // long as any robot or ball that is out of sight.
        assert_eq!((robot(&camera, 1), robot(&camera, 2)), (false, true));
        assert_eq!(camera.balls(None).trackers.len(), 1);
    }
}
