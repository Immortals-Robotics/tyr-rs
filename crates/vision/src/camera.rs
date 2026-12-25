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
use crate::clock::ClockOffset;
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
    pub field: &'a FieldGeometry,
    pub ball_radius: f32,
}

#[derive(base::Record, Clone, Copy, Debug, Default, PartialEq)]
#[repr(C)]
pub struct Camera {
    /// As the camera sends it.
    pub id: u32,
    clock: ClockOffset,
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
        let time = self.clock.to_stack(frame.captured);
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
                if cfg.ignored_half.ignores(position) || !area.contains(position) {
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
        self.balls.retain(|tracker| !tracker.is_lost(time, &cfg.ball));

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
        for detection in frame.balls.iter().filter(|ball| !cfg.ignored_half.ignores(ball.position)) {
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
            let ball = scene.ball?;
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
        if !ball.is_airborne()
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
