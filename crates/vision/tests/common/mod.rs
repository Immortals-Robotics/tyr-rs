//! A scene for vision to look at: robots and a ball that move as told, seen with noise by
//! cameras that each have their own clock, rate and part of the field.

// Each test binary uses its own part of this.
#![allow(dead_code)]

pub(crate) mod clip;

use base::field::FieldGeometry;
use base::geom::Rect;
use base::msg::raw::{BallDetection, CameraCalibration, CameraFrame, Geometry, RobotDetection, SourceTime};
use base::msg::{BallModel, BallState, RobotState, WorldFrame};
use base::rng::Rng;
use base::{Angle, Duration, RobotId, TeamColor, Timestamp, Vec2, Vec3};
use vision::{Config, Input, State};

/// When every scene begins, on the stack's clock.
pub(crate) const START: Timestamp = Timestamp::from_nanos(100_000_000_000);

pub(crate) fn ms(ms: i64) -> Duration {
    Duration::from_millis(ms)
}

pub(crate) struct SimCamera {
    pub(crate) id: u32,
    pub(crate) position: Vec3,
    /// The part of the field it sees.
    pub(crate) view: Rect,
    pub(crate) period: Duration,
    /// How far its computer's clock is ahead of ours.
    pub(crate) clock: Duration,
    /// From taking the image to sending the packet.
    pub(crate) latency: Duration,
    /// It sends nothing for captures in this time.
    pub(crate) silent: Option<(Timestamp, Timestamp)>,
    next_capture: Timestamp,
    number: u32,
}

impl SimCamera {
    pub(crate) fn new(id: u32, x: (f32, f32), period: Duration) -> Self {
        let view = Rect::from_corners(Vec2::new(x.0, -3300.0), Vec2::new(x.1, 3300.0));
        Self {
            id,
            position: view.center().extend(4000.0),
            view,
            period,
            clock: Duration::ZERO,
            latency: ms(5),
            silent: None,
            // Out of step with each other from the start.
            next_capture: START + ms(1 + 3 * i64::from(id)),
            number: 1000 * id,
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct SimRobot {
    pub(crate) team: TeamColor,
    pub(crate) id: RobotId,
    /// At `since`.
    pub(crate) position: Vec2,
    pub(crate) velocity: Vec2,
    pub(crate) angle: Angle,
    /// rad/s.
    pub(crate) turn_rate: f32,
    since: Timestamp,
}

pub(crate) struct Scene {
    pub(crate) field: FieldGeometry,
    pub(crate) model: BallModel,
    pub(crate) cameras: Vec<SimCamera>,
    pub(crate) robots: Vec<SimRobot>,
    /// The ball as it was at a time; from there it moves by the model.
    pub(crate) ball: Option<(BallState, Timestamp)>,
    /// Things that every camera takes for a ball.
    pub(crate) false_balls: Vec<Vec2>,
    /// Detections are off by up to this, mm.
    pub(crate) noise: f32,
    /// The share of the frames in which a camera misses a robot or a ball that is in its
    /// view.
    pub(crate) dropout: f32,
    /// Arrival of the packet delivered last.
    pub(crate) now: Timestamp,
    rng: Rng,
}

impl Scene {
    /// A division B field under two cameras whose views overlap around the halfway line.
    pub(crate) fn new(seed: u64) -> Self {
        Self {
            field: FieldGeometry::DIVISION_B,
            model: BallModel::default(),
            cameras: vec![
                SimCamera::new(0, (-5200.0, 400.0), ms(14)),
                SimCamera::new(1, (-400.0, 5200.0), ms(15)),
            ],
            robots: vec![],
            ball: None,
            false_balls: vec![],
            noise: 2.0,
            dropout: 0.0,
            now: START,
            rng: Rng::new(seed),
        }
    }

    pub(crate) fn geometry(&self) -> Geometry {
        let mut geometry = Geometry { field: self.field, ..Default::default() };
        for camera in &self.cameras {
            assert!(
                geometry.cameras.push(CameraCalibration { camera: camera.id, position: camera.position })
            );
        }
        geometry
    }

    pub(crate) fn add_robot(&mut self, team: TeamColor, id: usize, position: Vec2, velocity: Vec2) -> usize {
        self.robots.push(SimRobot {
            team,
            id: RobotId::from_index(id),
            position,
            velocity,
            angle: Angle::ZERO,
            turn_rate: 0.0,
            since: self.now,
        });
        self.robots.len() - 1
    }

    /// Changes how a robot moves from now on.
    pub(crate) fn steer(&mut self, robot: usize, velocity: Vec2, turn_rate: f32) {
        let (position, angle) = self.robot_at(robot, self.now);
        self.robots[robot] =
            SimRobot { position, angle, velocity, turn_rate, since: self.now, ..self.robots[robot] };
    }

    /// Puts the ball somewhere now, moving as `ball` says.
    pub(crate) fn set_ball(&mut self, ball: BallState) {
        self.ball = Some((ball, self.now));
    }

    pub(crate) fn robot_at(&self, robot: usize, time: Timestamp) -> (Vec2, Angle) {
        let robot = &self.robots[robot];
        let dt = (time - robot.since).as_secs_f32();
        (robot.position + robot.velocity * dt, Angle::from_rad(robot.angle.rad() + robot.turn_rate * dt))
    }

    pub(crate) fn ball_at(&self, time: Timestamp) -> Option<BallState> {
        let (ball, since) = self.ball.as_ref()?;
        Some(base::ball::predict(ball, &self.model, time - *since))
    }

    fn noise(&mut self) -> Vec2 {
        let noise = self.noise;
        Vec2::new(self.rng.range(-noise, noise), self.rng.range(-noise, noise))
    }

    /// Whether the camera misses something this time.
    fn drops(&mut self) -> bool {
        self.dropout > 0.0 && self.rng.f32() < self.dropout
    }

    /// The next packet to arrive from any camera. Moves `now` to its arrival.
    pub(crate) fn next_frame(&mut self) -> CameraFrame {
        loop {
            let index = (0..self.cameras.len())
                .min_by_key(|&index| self.cameras[index].next_capture + self.cameras[index].latency)
                .expect("a scene has cameras");
            let captured = self.cameras[index].next_capture;
            let camera = &mut self.cameras[index];
            camera.next_capture += camera.period;
            camera.number += 1;
            if camera.silent.is_some_and(|(from, to)| (from..to).contains(&captured)) {
                continue;
            }
            return self.frame(index, captured);
        }
    }

    fn frame(&mut self, index: usize, captured: Timestamp) -> CameraFrame {
        let (id, position, view, clock, latency, number) = {
            let camera = &self.cameras[index];
            (camera.id, camera.position, camera.view, camera.clock, camera.latency, camera.number)
        };
        let on_sender = |time: Timestamp| SourceTime::from_nanos((time + clock).as_nanos());
        let transit = Duration::from_micros(100) + Duration::from_micros(200) * f64::from(self.rng.f32());
        let mut frame = CameraFrame {
            camera: id,
            number,
            captured: on_sender(captured),
            sent: on_sender(captured + latency),
            arrival: captured + latency + transit,
            ..Default::default()
        };
        self.now = self.now.max(frame.arrival);

        for robot in 0..self.robots.len() {
            let (truth, angle) = self.robot_at(robot, captured);
            if !view.contains(truth) || self.drops() {
                continue;
            }
            let detection = RobotDetection {
                id: self.robots[robot].id,
                position: truth + self.noise(),
                angle: Some(Angle::from_rad(angle.rad() + self.rng.range(-0.01, 0.01))),
                confidence: 1.0,
            };
            assert!(frame.robots[self.robots[robot].team.index()].push(detection));
        }
        if let Some(ball) = self.ball_at(captured) {
            // A ball in the air is seen where the line through it meets the ground.
            let seen = vision::kick::project_to_ground(ball.position, position);
            if view.contains(seen) && !self.drops() {
                let position = seen + self.noise();
                assert!(frame.balls.push(BallDetection { position, confidence: 1.0 }));
            }
        }
        for index in 0..self.false_balls.len() {
            let truth = self.false_balls[index];
            if view.contains(truth) && !self.drops() {
                let position = truth + self.noise();
                assert!(frame.balls.push(BallDetection { position, confidence: 0.6 }));
            }
        }
        frame
    }
}

/// Vision with what it has published last.
#[derive(Default)]
pub(crate) struct Vision {
    pub(crate) state: State,
    pub(crate) cfg: Config,
    pub(crate) world: WorldFrame,
}

impl Vision {
    /// Vision that knows the field and the cameras of `scene`.
    pub(crate) fn new(scene: &Scene) -> Box<Self> {
        let mut vision = Box::<Self>::default();
        let geometry = scene.geometry();
        vision.tick(&Input { geometry: Some(&geometry), detection: None });
        vision
    }

    pub(crate) fn tick(&mut self, input: &Input<'_>) {
        vision::tick(&mut self.state, input, &self.cfg, &mut self.world);
    }

    pub(crate) fn see(&mut self, frame: &CameraFrame) {
        self.tick(&Input { detection: Some(frame), geometry: None });
    }

    /// Feeds the packets of `scene` until `end`, and calls `check` after each.
    pub(crate) fn watch(
        &mut self,
        scene: &mut Scene,
        end: Timestamp,
        mut check: impl FnMut(&Scene, &WorldFrame),
    ) {
        while scene.now < end {
            let frame = scene.next_frame();
            self.see(&frame);
            check(scene, &self.world);
        }
    }

    pub(crate) fn robot(&self, team: TeamColor, id: usize) -> Option<&RobotState> {
        self.world.team(team).get(RobotId::from_index(id))
    }
}
