//! Pieces of real matches, as the `gamelog` example writes them from a league log with
//! `clip=NAME:FROM-TO`: what the cameras sent in a second or two, with only the robots near
//! the ball.
//!
//! One line per thing, numbers separated by spaces, positions in mm:
//!
//! ```text
//! field <the eleven numbers of FieldGeometry, in its order>
//! camera <id> <x> <y> <z>
//! L <camera> <gap, µs>...                    between the capture times of the camera's frames
//!                                             before its first one below, which ends the last gap
//! F <camera> <frame number> <captured, µs> <sent after capture, µs> <arrival, µs>
//! B <x> <y> <confidence>                      a ball in the frame above
//! R <y|b> <id> <x> <y> <angle, rad or -> <confidence>   a robot in the frame above
//! T <arrival, µs> <x> <y> <z>                 the ball of a league tracker, to compare with
//! ```
//!
//! Capture times count from one moment on the camera computers' clock and arrivals from one
//! on the recorder's. `#` starts a comment.
//!
//! The `L` line stands for the frames before the clip. Vision needs a second or two of a
//! camera's frames to find its rate, so the reader puts an empty frame at each of those
//! times.

use base::field::FieldGeometry;
use base::msg::WorldFrame;
use base::msg::raw::{BallDetection, CameraCalibration, CameraFrame, Geometry, RobotDetection, SourceTime};
use base::{Angle, Duration, RobotId, TeamColor, Timestamp, Vec2, Vec3};
use vision::{Config, Input, State};

/// When a clip begins on our clock, and on the camera computers' clock.
const ARRIVAL: Timestamp = Timestamp::from_nanos(2_000_000_000_000);
const CAPTURED: SourceTime = SourceTime::from_nanos(1_000_000_000_000);

pub(crate) struct Clip {
    pub(crate) geometry: Geometry,
    pub(crate) frames: Vec<CameraFrame>,
    /// A league tracker's ball and when its packet arrived. Another filter over the same
    /// detections: not the truth, but it has been through many matches.
    pub(crate) tracker: Vec<(Timestamp, Vec3)>,
}

impl Clip {
    pub(crate) fn parse(text: &str) -> Self {
        let mut clip = Self { geometry: Geometry::default(), frames: Vec::new(), tracker: Vec::new() };
        let mut leads: Vec<(u32, Vec<i64>)> = Vec::new();
        for (number, line) in text.lines().enumerate() {
            let line = line.split('#').next().unwrap_or_default();
            let mut words = line.split_whitespace();
            let Some(kind) = words.next() else {
                continue;
            };
            let mut next =
                || -> &str { words.next().unwrap_or_else(|| panic!("line {}: too short", number + 1)) };
            let mut number_of = |what: &str| -> f64 {
                let word = next();
                word.parse().unwrap_or_else(|_| panic!("line {}: {what} is {word:?}", number + 1))
            };
            let micros = |micros: f64| Duration::from_nanos((micros * 1e3) as i64);
            match kind {
                "field" => {
                    let mut f = || number_of("a field size") as f32;
                    clip.geometry.field = FieldGeometry {
                        length: f(),
                        width: f(),
                        goal_width: f(),
                        goal_depth: f(),
                        penalty_area_depth: f(),
                        penalty_area_width: f(),
                        boundary_width: f(),
                        boundary_width_goal_line: f(),
                        center_circle_radius: f(),
                        line_thickness: f(),
                        robot_radius: f(),
                    };
                }
                "camera" => {
                    let camera = number_of("the camera") as u32;
                    let mut f = || number_of("a camera position") as f32;
                    let position = Vec3::new(f(), f(), f());
                    assert!(clip.geometry.cameras.push(CameraCalibration { camera, position }));
                }
                "L" => {
                    let camera = number_of("the camera") as u32;
                    let gaps = words.by_ref().map(|gap| gap.parse().expect("a gap")).collect();
                    leads.push((camera, gaps));
                }
                "F" => {
                    let camera = number_of("the camera") as u32;
                    let number = number_of("the frame number") as u32;
                    let captured = SourceTime::from_nanos(
                        CAPTURED.as_nanos() + micros(number_of("the capture time")).as_nanos(),
                    );
                    let sent = SourceTime::from_nanos(
                        captured.as_nanos() + micros(number_of("the delay")).as_nanos(),
                    );
                    let arrival = ARRIVAL + micros(number_of("the arrival"));
                    clip.frames.push(CameraFrame {
                        camera,
                        number,
                        captured,
                        sent,
                        arrival,
                        ..Default::default()
                    });
                }
                "B" => {
                    let mut f = || number_of("a ball") as f32;
                    let ball = BallDetection { position: Vec2::new(f(), f()), confidence: f() };
                    let frame = clip.frames.last_mut().expect("a ball follows its frame");
                    assert!(frame.balls.push(ball));
                }
                "R" => {
                    let team = match next() {
                        "y" => TeamColor::Yellow,
                        "b" => TeamColor::Blue,
                        other => panic!("line {}: team {other:?}", number + 1),
                    };
                    let id = RobotId::from_index(next().parse().expect("a robot id"));
                    let x = next().parse().expect("x");
                    let y = next().parse().expect("y");
                    let angle = match next() {
                        "-" => None,
                        angle => Some(Angle::from_rad(angle.parse().expect("an angle"))),
                    };
                    let confidence = next().parse().expect("a confidence");
                    let robot = RobotDetection { id, position: Vec2::new(x, y), angle, confidence };
                    let frame = clip.frames.last_mut().expect("a robot follows its frame");
                    assert!(frame.robots[team.index()].push(robot));
                }
                "T" => {
                    let arrival = ARRIVAL + micros(number_of("the arrival"));
                    let mut f = || number_of("the tracker's ball") as f32;
                    clip.tracker.push((arrival, Vec3::new(f(), f(), f())));
                }
                other => panic!("line {}: what is {other:?}", number + 1),
            }
        }
        for (camera, gaps) in leads {
            let first = *clip.frames.iter().find(|frame| frame.camera == camera).expect("a lead has a frame");
            let mut before = Duration::ZERO;
            for (frames, gap) in gaps.iter().rev().enumerate() {
                before += Duration::from_micros(*gap);
                let earlier = |time: SourceTime| SourceTime::from_nanos(time.as_nanos() - before.as_nanos());
                clip.frames.push(CameraFrame {
                    camera,
                    number: first.number.wrapping_sub(frames as u32 + 1),
                    captured: earlier(first.captured),
                    sent: earlier(first.sent),
                    arrival: first.arrival - before,
                    ..Default::default()
                });
            }
        }
        // Stable, so that the frames of the clip stay in the order they were recorded in.
        clip.frames.sort_by_key(|frame| frame.arrival);
        assert!(!clip.frames.is_empty(), "a clip has frames");
        assert!(!clip.geometry.cameras.is_empty(), "a clip says where its cameras are");
        clip
    }

    /// Runs vision over the clip and hands every published frame to `each`, with the camera
    /// frame it followed.
    pub(crate) fn replay(&self, cfg: &Config, mut each: impl FnMut(&WorldFrame, &CameraFrame)) {
        let mut state = Box::<State>::default();
        let mut world = WorldFrame::default();
        vision::tick(&mut state, &Input { geometry: Some(&self.geometry), detection: None }, cfg, &mut world);
        for frame in &self.frames {
            vision::tick(&mut state, &Input { detection: Some(frame), geometry: None }, cfg, &mut world);
            each(&world, frame);
        }
    }

    /// The clip as it would be if `camera` had not seen the ball.
    pub(crate) fn without_balls_of(mut self, camera: u32) -> Self {
        for frame in self.frames.iter_mut().filter(|frame| frame.camera == camera) {
            frame.balls.clear();
        }
        self
    }

    /// The tracker's ball nearest in time to `time`, if it is within 20 ms.
    pub(crate) fn tracker_at(&self, time: Timestamp) -> Option<Vec3> {
        let (arrival, ball) = self.tracker.iter().min_by_key(|(arrival, _)| (*arrival - time).abs())?;
        ((*arrival - time).abs() < Duration::from_millis(20)).then_some(*ball)
    }

    /// Seconds from the start of the clip.
    pub(crate) fn seconds(&self, time: Timestamp) -> f64 {
        (time - ARRIVAL).as_secs_f64()
    }
}
