//! The estimator for a chip kick.
//!
//! A camera sees a ball in the air further out than it is: where the line from the camera
//! through the ball meets the ground. The curve that a chip draws gives away its height, once
//! it is long enough: at first a flat kick that slides looks much the same.
//!
//! With the camera at `C`, the ball at height `h` above `P` and its image at `S`, similar
//! triangles give `(S - C) (C.z - h) = (P - C) C.z`, that is `P + slope h = S` with
//! `slope = (S - C) / C.z`. In the first flight `P = K + V t` and `h = w t - g t² / 2`, so
//! once the time since the kick is assumed each detection is two linear equations in the
//! kick position `K` and the velocity `(V, w)`. The time of the kick is searched for.
//!
//! After the first bounce the ball no longer follows one parabola, and the velocity is fitted
//! by a numeric search through the model of [`base::ball`], bounces included.

use base::ball::{GRAVITY, next_touchdown, predict};
use base::msg::{BallModel, BallState};
use base::numeric::lsq::LeastSquares;
use base::numeric::sbplx;
use base::{DVec2, Duration, FixedVec, Timestamp, Vec2, Vec3};
use config::Config;

use super::{
    Ctx, KickEvent, KickFit, MAX_RECORDS, Records, Robots, Solver, camera_position, project_to_ground,
    under_a_robot,
};
use crate::ball::RawBall;

#[derive(Config, Clone, Copy, Debug, PartialEq)]
pub struct ChipCfg {
    /// Detections needed for the first fit
    #[config(default = 8, range = 4..=50)]
    pub min_records: u32,
    /// The estimator is dropped when no fit has worked for this long
    #[config(default = Duration::from_millis(150), range = Duration::ZERO..=Duration::from_secs(10))]
    pub max_time_failing: Duration,
    /// The estimator is dropped when the detections are further than this from the fit, on
    /// average over all of them or over the newest ten
    #[config(default = 100.0, unit = "mm", range = 1.0..=1000.0)]
    pub max_error: f64,
    /// A fit that rises less than this is not taken for a chip: a hard flat kick hops too, a
    /// chip fits a hop better than a flat kick does, and a robot stops either. A chip already
    /// believed is followed to the ground whatever its height
    #[config(default = 75.0, unit = "mm", range = 0.0..=1000.0)]
    pub min_height: f32,
    /// Also estimate where the ball was kicked from while two cameras see it
    #[config(default = false)]
    pub fit_position: bool,
}

/// A detection this close to the kick position may be from before the kick, mm.
const CLEAR_OF_KICKER: f32 = 50.0;
/// Too early to call a kick over.
const MIN_AGE: Duration = Duration::from_millis(100);
/// A kick without a fit by then will not get one: the ball is out of sight.
const MAX_AGE_WITHOUT_FIT: Duration = Duration::from_secs(1);
/// With fewer detections than this, a fit is not good enough to say when the ball lands.
const MIN_BOUNCE_RECORDS: usize = 13;
/// The part of the first flight that is fitted as a parabola. A single detection from after
/// the bounce spoils such a fit, so it must stop before the ball lands, and the landing time
/// is an estimate. The fit through the bounces is as good for the rest of the flight.
const FIRST_FLIGHT_SHARE: f64 = 0.9;
/// How far outside the lines a kick is still followed, mm.
const FIELD_MARGIN: f32 = 100.0;
/// tan 60°. No kicker chips steeper.
const MAX_STEEPNESS: f32 = 1.732_050_8;

/// Fits chip kicks to the detections since one kick.
#[derive(base::Record, Clone, Copy, Debug, Default, PartialEq)]
#[repr(C)]
pub struct ChipEstimator {
    position: Vec2,
    kicked: Timestamp,
    /// When the first record was taken. The kick time is searched for before this, also
    /// after that record has been thinned out.
    first_seen: Timestamp,
    records: Records,
    phase: Phase,
    fit: Option<KickFit>,
    /// Like the error of the fit, over the newest detections.
    latest_error: f64,
    /// Whether a fit of this kick has been taken for a chip.
    believed: bool,
    /// Since when every fit has failed.
    failing_since: Option<Timestamp>,
}

#[derive(base::Record, Clone, Copy, Debug, Default, PartialEq)]
#[repr(u8)]
enum Phase {
    #[default]
    FirstFlight,
    /// The ball has bounced or is about to. Position and time of the kick are settled; the
    /// velocity is improved from one detection to the next.
    Bounces { kick: BallState, time: Timestamp },
}

/// A detection with the camera it comes from.
#[derive(Clone, Copy, Debug, Default)]
struct Sample {
    seen: Vec2,
    captured: Timestamp,
    camera: Vec3,
}

type Samples = FixedVec<Sample, MAX_RECORDS>;

impl ChipEstimator {
    /// Starts from a detected kick.
    pub fn new(event: &KickEvent, ctx: &Ctx<'_>) -> Self {
        let mut estimator = Self { position: event.position, kicked: event.time, ..Self::default() };
        for ball in &event.balls {
            if ball.position.distance(event.position) > CLEAR_OF_KICKER {
                estimator.record(ball, ctx);
            }
        }
        estimator
    }

    /// An estimator that has come to `fit`, however.
    #[cfg(test)]
    pub(super) fn with_fit(fit: KickFit) -> Self {
        Self { fit: Some(fit), ..Self::default() }
    }

    #[cfg(test)]
    pub(super) fn set_fit(&mut self, fit: Option<KickFit>) {
        self.fit = fit;
    }

    /// Takes one more detection and fits again.
    pub fn add(&mut self, ball: &RawBall, ctx: &Ctx<'_>) {
        if !self.record(ball, ctx) || self.records.as_slice().len() < ctx.cfg.chip.min_records as usize {
            return;
        }
        let mut samples = Samples::new();
        for ball in self.records.as_slice() {
            if let Some(camera) = camera_position(ctx.cameras, ball.camera) {
                let pushed = samples.push(Sample { seen: ball.position, captured: ball.captured, camera });
                debug_assert!(pushed, "there is room for every record");
            }
        }

        if self.phase == Phase::FirstFlight
            && let Some(fit) = &self.fit
            && samples.len() >= MIN_BOUNCE_RECORDS
            && next_touchdown(&fit.kick, ctx.model)
                .is_some_and(|touchdown| ball.captured - fit.time > touchdown.after * FIRST_FLIGHT_SHARE)
        {
            self.phase = Phase::Bounces { kick: fit.kick, time: fit.time };
        }
        self.fit = match &mut self.phase {
            Phase::FirstFlight => fit_first_flight(&samples, self.position, self.first_seen, ctx),
            Phase::Bounces { kick, time } => {
                kick.velocity = fit_bounces(&samples, kick, *time, ctx.model);
                chip(*kick, *time, Solver::ChipBounces, &samples, ctx.model)
            }
        };
        let Some(fit) = &self.fit else {
            self.failing_since.get_or_insert(ball.captured);
            return;
        };
        self.failing_since = None;
        self.latest_error =
            mean_error(&fit.kick, fit.time, &samples[samples.len().saturating_sub(10)..], ctx.model);
    }

    /// The fit to the detections so far.
    pub fn fit(&self) -> Option<&KickFit> {
        self.fit.as_ref()
    }

    /// Remembers that this kick has been taken for a chip.
    pub fn believe(&mut self) {
        self.believed = true;
    }

    /// Whether the fit can be taken for a chip: it rises high enough to be told from the hop of
    /// a flat kick, or this kick has been taken for one before.
    pub fn is_chip(&self, cfg: &ChipCfg) -> bool {
        self.fit.is_some_and(|fit| {
            let climb = fit.kick.velocity.z;
            self.believed || climb * climb >= 2.0 * GRAVITY * cfg.min_height
        })
    }

    /// Whether this kick is over: the detections no longer follow it, or by now the ball has
    /// landed on a robot, come to rest or left the field.
    pub fn is_done(&self, robots: &Robots, ctx: &Ctx<'_>) -> bool {
        let age = ctx.time - self.kicked;
        if age < MIN_AGE {
            return false;
        }
        if let Some(since) = self.failing_since {
            return ctx.time - since > ctx.cfg.chip.max_time_failing;
        }
        let Some(fit) = &self.fit else {
            return age > MAX_AGE_WITHOUT_FIT;
        };
        if fit.error.max(self.latest_error) > ctx.cfg.chip.max_error {
            return true;
        }
        let ball = fit.state_at(ctx.model, ctx.time);
        let position = ball.position.truncate();
        (!base::ball::is_flying(&ball, ctx.model) && under_a_robot(robots, position, ctx.field.robot_radius))
            || ball.velocity.length() < 1.0
            || !ctx.field.playing_area(FIELD_MARGIN).contains(position)
    }

    /// Keeps a detection, unless it is from a camera whose position is not known: that says
    /// nothing about a ball in the air.
    fn record(&mut self, ball: &RawBall, ctx: &Ctx<'_>) -> bool {
        if camera_position(ctx.cameras, ball.camera).is_none() {
            return false;
        }
        if self.records.as_slice().is_empty() {
            self.first_seen = ball.captured;
        }
        self.records.push(*ball, 0);
        true
    }
}

/// The kick that explains a first flight best, among those from the known position and, if
/// wanted, from anywhere.
fn fit_first_flight(
    samples: &[Sample],
    position: Vec2,
    first_seen: Timestamp,
    ctx: &Ctx<'_>,
) -> Option<KickFit> {
    let known = position.as_dvec2();
    let from_known = fit_linear(samples, first_seen, |sample, t| {
        let [x, y] = equations(sample, t);
        [(last_three(x.0), x.1 - known.x), (last_three(y.0), y.1 - known.y)]
    })
    .and_then(|(time, velocity)| {
        chip(kick(position, velocity), time, Solver::ChipVelocity, samples, ctx.model)
    });

    // One camera cannot tell a kick from further away with more height.
    let two_cameras = samples.iter().any(|sample| sample.camera != samples[0].camera);
    if !(ctx.cfg.chip.fit_position && two_cameras) {
        return from_known;
    }
    let from_anywhere = fit_linear(samples, first_seen, equations).and_then(|(time, [x, y, vx, vy, vz])| {
        let kick = kick(DVec2::new(x, y).as_vec2(), [vx, vy, vz]);
        chip(kick, time, Solver::ChipPositionVelocity, samples, ctx.model)
    });
    match (from_known, from_anywhere) {
        (Some(known), Some(anywhere)) if known.error <= anywhere.error => Some(known),
        (known, anywhere) => anywhere.or(known),
    }
}

/// The two equations of the module documentation for a detection `t` seconds after the kick,
/// each as its coefficients of `(K.x, K.y, V.x, V.y, w)` and its right-hand side, in mm.
fn equations(sample: &Sample, t: f64) -> [([f64; 5], f64); 2] {
    let seen = sample.seen.as_dvec2();
    let camera = sample.camera.as_dvec3();
    let slope = (seen - camera.truncate()) / camera.z;
    let fallen = 0.5 * f64::from(GRAVITY) * t * t;
    [
        ([1.0, 0.0, t, 0.0, slope.x * t], seen.x + slope.x * fallen),
        ([0.0, 1.0, 0.0, t, slope.y * t], seen.y + slope.y * fallen),
    ]
}

fn last_three([_, _, x, y, z]: [f64; 5]) -> [f64; 3] {
    [x, y, z]
}

/// Solves the equations of all samples by least squares, for the kick time that leaves the
/// smallest error. Returns that time and the unknowns.
fn fit_linear<const N: usize>(
    samples: &[Sample],
    first_seen: Timestamp,
    equations: impl Fn(&Sample, f64) -> [([f64; N], f64); 2],
) -> Option<(Timestamp, [f64; N])> {
    let solve = |offset: f64| {
        let rows = || {
            samples
                .iter()
                .flat_map(|sample| equations(sample, (sample.captured - first_seen).as_secs_f64() + offset))
        };
        let mut lsq = LeastSquares::<N>::new();
        for (row, y) in rows() {
            lsq.add(row, y);
        }
        let x = lsq.solve()?;
        let residual = |(row, y): ([f64; N], f64)| (0..N).map(|i| row[i] * x[i]).sum::<f64>() - y;
        // Squared, because that is what the solution has the least of: only then is the error
        // a smooth function of the offset.
        Some((rows().map(residual).map(|r| r * r).sum::<f64>(), x))
    };

    // Between 0 and 0.1 s before the first detection. Later than the detection makes no
    // sense, and the detection is just clear of the kicker. The end has to be sharp: with one
    // camera an offset that is wrong by 1 ms puts the ball 30 mm off.
    let mut offset = 0.05;
    let mut step = 0.025;
    while step > 5e-5 {
        if solve(offset - 1e-5)?.0 > solve(offset + 1e-5)?.0 {
            offset += step;
        } else {
            offset -= step;
        }
        step /= 2.0;
    }
    let (_, x) = solve(offset)?;
    Some((first_seen - Duration::from_secs_f64(offset), x))
}

/// Improves the velocity of `kick` with all samples, bounces included.
fn fit_bounces(samples: &[Sample], kick: &BallState, time: Timestamp, model: &BallModel) -> Vec3 {
    let velocity = |x: &[f64; 3]| Vec3::new(x[0] as f32, x[1] as f32, x[2] as f32);
    let start = kick.velocity.as_dvec3().to_array();
    let best = sbplx::minimize(start, 10.0, 1e-3, 20, |x| {
        let kick = BallState { velocity: velocity(x), ..*kick };
        let error = mean_error(&kick, time, samples, model);
        // The search cannot leave a start that is not a number.
        if error.is_finite() { error } else { f64::MAX }
    });
    velocity(&best.x)
}

fn kick(position: Vec2, [x, y, z]: [f64; 3]) -> BallState {
    BallState {
        position: position.extend(0.0),
        velocity: Vec3::new(x as f32, y as f32, z as f32),
        ..Default::default()
    }
}

/// The fit, if this is a kick that a robot can make and that leaves the ground.
fn chip(
    kick: BallState,
    time: Timestamp,
    solver: Solver,
    samples: &[Sample],
    model: &BallModel,
) -> Option<KickFit> {
    let climb = kick.velocity.z;
    if climb <= 0.0 || climb > MAX_STEEPNESS * kick.velocity.truncate().length() {
        return None;
    }
    next_touchdown(&kick, model)?;
    let error = mean_error(&kick, time, samples, model);
    error.is_finite().then_some(KickFit { kick, time, error, solver })
}

/// The mean distance between the detections and where the cameras would have seen this kick.
fn mean_error(kick: &BallState, time: Timestamp, samples: &[Sample], model: &BallModel) -> f64 {
    let distance = |sample: &Sample| {
        let ball = predict(kick, model, sample.captured - time);
        f64::from(project_to_ground(ball.position, sample.camera).distance(sample.seen))
    };
    samples.iter().map(distance).sum::<f64>() / samples.len() as f64
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kick::KickCfg;
    use base::field::FieldGeometry;
    use base::msg::RobotState;
    use base::msg::raw::CameraCalibration;
    use base::rng::Rng;
    use base::{RobotId, TeamColor};
    use testkit::for_seeds;

    const T0: Timestamp = Timestamp::from_nanos(5_000_000_000);
    const NOISE: f32 = 6.0;

    fn secs(s: f64) -> Duration {
        Duration::from_secs_f64(s)
    }

    struct Scene {
        model: BallModel,
        field: FieldGeometry,
        cameras: Vec<CameraCalibration>,
        cfg: KickCfg,
        truth: BallState,
    }

    impl Scene {
        /// As in TyrSharp's tests, with cameras at a height that the ball stays well below.
        fn new(velocity: Vec3, cameras: usize) -> Self {
            let positions = [
                Vec3::new(1200.0, -1800.0, 4600.0),
                Vec3::new(-1400.0, 1600.0, 5500.0),
                Vec3::new(1500.0, 1700.0, 4000.0),
                Vec3::new(-1300.0, -1500.0, 5000.0),
            ];
            Self {
                model: BallModel::default(),
                field: FieldGeometry::DIVISION_A,
                cameras: (1..)
                    .zip(positions)
                    .take(cameras)
                    .map(|(camera, position)| CameraCalibration { camera, position })
                    .collect(),
                cfg: KickCfg::default(),
                truth: BallState { position: Vec3::new(100.0, -40.0, 0.0), velocity, ..Default::default() },
            }
        }

        fn random(rng: &mut Rng, cameras: usize) -> Self {
            let direction = rng.in_circle(Vec2::ZERO, 1.0).normalize();
            let speed = rng.range(1500.0, 5000.0);
            let climb = speed * rng.range(0.5, 1.4);
            let mut scene = Self::new((direction * speed).extend(climb), cameras);
            scene.truth.position = rng.in_circle(Vec2::ZERO, 2000.0).extend(0.0);
            for camera in &mut scene.cameras {
                camera.position = rng.in_circle(Vec2::ZERO, 3000.0).extend(rng.range(4000.0, 6000.0));
            }
            scene
        }

        fn ctx(&self, time: Timestamp) -> Ctx<'_> {
            Ctx { time, model: &self.model, field: &self.field, cameras: &self.cameras, cfg: &self.cfg }
        }

        fn state(&self, time: Timestamp) -> BallState {
            predict(&self.truth, &self.model, time - T0)
        }

        fn landing(&self) -> Timestamp {
            T0 + next_touchdown(&self.truth, &self.model).unwrap().after
        }

        /// What the cameras report until `end`, in turns, each at 75 Hz.
        fn balls(&self, end: Timestamp, rng: &mut Rng, noise: f32) -> Vec<RawBall> {
            let period = 1.0 / 75.0 / self.cameras.len() as f64;
            let phase = rng.f64() * period;
            (0..)
                .map(|i| (i, T0 + secs(phase + f64::from(i) * period)))
                .take_while(|&(_, captured)| captured < end)
                .map(|(i, captured)| {
                    let camera = self.cameras[i as usize % self.cameras.len()];
                    let image = project_to_ground(self.state(captured).position, camera.position);
                    RawBall {
                        position: rng.in_circle(image, noise),
                        captured,
                        camera: camera.camera,
                        frame: i,
                        confidence: 1.0,
                    }
                })
                .collect()
        }

        /// The kick with `count` detections.
        fn event(&self, balls: &[RawBall], count: usize) -> KickEvent {
            let mut event =
                KickEvent { position: self.truth.position.truncate(), time: T0, ..Default::default() };
            assert_eq!(event.balls.extend_from_slice(&balls[..count]), count);
            event
        }

        /// How far the fit has the ball from where it is.
        fn miss(&self, fit: &KickFit, time: Timestamp) -> f32 {
            fit.state_at(&self.model, time).position.distance(self.state(time).position)
        }

        fn run(&self, balls: &[RawBall]) -> ChipEstimator {
            let mut estimator = ChipEstimator::new(&self.event(balls, 5), &self.ctx(T0));
            for ball in &balls[5..] {
                estimator.add(ball, &self.ctx(ball.captured));
            }
            estimator
        }
    }

    fn no_robots() -> Robots {
        Robots::default()
    }

    fn robot_at(position: Vec2) -> Robots {
        let mut robots = no_robots();
        robots[TeamColor::Blue.index()]
            .insert(RobotId::new(3).unwrap(), RobotState { position, ..Default::default() });
        robots
    }

    #[test]
    fn waits_for_enough_records() {
        let scene = Scene::new(Vec3::new(2200.0, 700.0, 1800.0), 1);
        let balls = scene.balls(scene.landing(), &mut Rng::new(1), 0.0);
        // All but the first three are more than 50 mm from the kick position.
        let near = balls.iter().take_while(|b| b.position.distance(Vec2::new(100.0, -40.0)) <= 50.0).count();
        assert!((1..5).contains(&near));
        assert_eq!(scene.run(&balls[..near + 7]).fit(), None);
        assert_eq!(scene.run(&balls[..near + 8]).fit().unwrap().solver, Solver::ChipVelocity);
    }

    #[test]
    fn recovers_an_exact_chip() {
        for cameras in [1, 2] {
            for_seeds(100, |seed| {
                let mut rng = Rng::new(seed);
                let scene = Scene::random(&mut rng, cameras);
                let end = T0 + (scene.landing() - T0) * 0.85;
                let balls = scene.balls(end, &mut rng, 0.0);
                if balls.len() < 14 {
                    return;
                }
                let fit = *scene.run(&balls).fit().unwrap();
                // TyrSharp's coarse search for the kick time is up to 1.5 ms off, which with one
                // camera puts the ball more than 80 mm off in one case of ten.
                assert!((fit.time - T0).abs() < secs(0.2e-3), "{fit:?}");
                assert!(fit.kick.velocity.distance(scene.truth.velocity) < 80.0, "{fit:?} {:?}", scene.truth);
                assert!(scene.miss(&fit, end) < 15.0, "{fit:?} {:?}", scene.truth);
                assert!(fit.error < 0.5, "{fit:?}");
            });
        }
    }

    #[test]
    fn recovers_a_noisy_chip() {
        // One camera sees height and distance mixed up; two tell them apart.
        for (cameras, velocity, position, time) in [(1, 350.0, 150.0, 5e-3), (2, 120.0, 40.0, 2.5e-3)] {
            for_seeds(200, |seed| {
                let mut rng = Rng::new(seed);
                let scene = Scene::random(&mut rng, cameras);
                let end = T0 + (scene.landing() - T0) * 0.85;
                let balls = scene.balls(end, &mut rng, NOISE);
                if balls.len() < 30 {
                    return;
                }
                let fit = *scene.run(&balls).fit().unwrap();
                assert!((fit.time - T0).abs() < secs(time), "{fit:?}");
                assert!(
                    fit.kick.velocity.distance(scene.truth.velocity) < velocity,
                    "{fit:?} {:?}",
                    scene.truth
                );
                assert!(scene.miss(&fit, end) < position, "{fit:?} {:?}", scene.truth);
            });
        }
    }

    #[test]
    fn follows_the_ball_through_the_bounces() {
        // One camera can take a chip for a steeper one than there is, and so miss it.
        for (cameras, expected) in [(1, 180), (2, 200)] {
            let close = (0..200).filter(|&seed| {
                let mut rng = Rng::new(seed);
                let scene = Scene::random(&mut rng, cameras);
                let end = scene.landing() + Duration::from_millis(300);
                let balls = scene.balls(end, &mut rng, NOISE);
                let estimator = scene.run(&balls);
                estimator
                    .fit()
                    .is_some_and(|fit| fit.solver == Solver::ChipBounces && scene.miss(fit, end) < 25.0)
            });
            let close = close.count();
            assert!(close >= expected, "{cameras} cameras: {close} of seeds 0..200");
        }
    }

    #[test]
    fn an_exact_chip_survives_the_landing() {
        // TyrSharp fits a parabola until it finds that the ball has landed, but the first
        // detection after the bounce moves the landing of that parabola later or makes the
        // fit fail, and it can miss the landing for good.
        for_seeds(100, |seed| {
            let mut rng = Rng::new(seed);
            let scene = Scene::random(&mut rng, 1);
            // A shorter hop brings too few detections to fit it before it ends.
            if scene.truth.velocity.z < 1000.0 {
                return;
            }
            let end = scene.landing() + Duration::from_millis(200);
            let estimator = scene.run(&scene.balls(end, &mut rng, 0.0));
            let fit = estimator.fit().unwrap();
            assert_eq!((fit.solver, estimator.failing_since), (Solver::ChipBounces, None));
            assert!(scene.miss(fit, end) < 15.0 && fit.error < 5.0, "{fit:?} {:?}", scene.truth);
        });
    }

    #[test]
    fn a_long_flight_keeps_its_kick_time() {
        // Four cameras fill the records several times over in 1.1 s, and the oldest ones go.
        // TyrSharp searches for the kick within 0.1 s of the oldest one left.
        for_seeds(20, |seed| {
            let mut rng = Rng::new(seed);
            let scene = Scene::new(Vec3::new(3500.0, 500.0, 5400.0), 4);
            let end = T0 + (scene.landing() - T0) * 0.89;
            let balls = scene.balls(end, &mut rng, 0.0);
            let estimator = scene.run(&balls);
            let fit = estimator.fit().unwrap();
            assert!(estimator.records.as_slice()[0].captured - T0 > secs(0.2));
            assert_eq!(fit.solver, Solver::ChipVelocity);
            assert!((fit.time - T0).abs() < secs(0.2e-3), "{fit:?}");
            assert!(scene.miss(fit, end) < 1.0, "{fit:?}");
        });
    }

    #[test]
    fn finds_the_kick_position_with_two_cameras() {
        let mut scene = Scene::new(Vec3::new(2100.0, 500.0, 1700.0), 2);
        let balls = scene.balls(T0 + Duration::from_millis(280), &mut Rng::new(1), 0.0);
        let truth = scene.truth.position.truncate();
        let mut event = scene.event(&balls, 5);
        event.position = truth + Vec2::new(60.0, -40.0);
        let mut run = |fit_position| {
            scene.cfg.chip.fit_position = fit_position;
            let mut estimator = ChipEstimator::new(&event, &scene.ctx(T0));
            for ball in &balls[5..] {
                estimator.add(ball, &scene.ctx(ball.captured));
            }
            *estimator.fit().unwrap()
        };
        let known = run(false);
        assert_eq!((known.solver, known.kick.position.truncate()), (Solver::ChipVelocity, event.position));
        let anywhere = run(true);
        assert_eq!(anywhere.solver, Solver::ChipPositionVelocity);
        assert!(anywhere.kick.position.truncate().distance(truth) < 5.0, "{anywhere:?}");
        assert!(anywhere.error < known.error);
    }

    #[test]
    fn a_flat_kick_fits_worse_as_a_chip() {
        // At first the two look the same: a ball that slides slows down on the image like one
        // that rises and falls. After half a second only a low hop is still possible.
        for cameras in [1, 2] {
            let (mut better, mut similar) = (0, 0);
            for seed in 0..200 {
                let mut rng = Rng::new(seed);
                let mut scene = Scene::random(&mut rng, cameras);
                scene.truth.velocity.z = 0.0;
                let balls = scene.balls(T0 + Duration::from_millis(500), &mut rng, NOISE);
                let estimator = scene.run(&balls);
                let Some(fit) = estimator.fit() else { continue };
                let samples: Vec<Sample> = estimator
                    .records
                    .as_slice()
                    .iter()
                    .map(|ball| Sample {
                        seen: ball.position,
                        captured: ball.captured,
                        camera: camera_position(&scene.cameras, ball.camera).unwrap(),
                    })
                    .collect();
                let flat_error = mean_error(&scene.truth, T0, &samples, &scene.model);
                better += u32::from(fit.error < flat_error);
                if fit.error < 1.2 * flat_error {
                    similar += 1;
                    assert!(fit.kick.velocity.z < 1000.0, "seed {seed}: {fit:?}");
                }
            }
            assert!(better <= 4 && similar <= 20, "{cameras} cameras: {better}, {similar} of 200");
        }
    }

    #[test]
    fn a_camera_without_a_position_is_left_out() {
        // TyrSharp puts it 2 m above the centre of the field, which spoils the fit.
        let mut scene = Scene::new(Vec3::new(2200.0, 700.0, 2500.0), 2);
        let end = T0 + Duration::from_millis(400);
        let balls = scene.balls(end, &mut Rng::new(1), 0.0);
        let seen_by = |camera| balls.iter().copied().filter(|b| b.camera == camera).collect::<Vec<_>>();
        scene.cameras.truncate(1);
        let estimator = scene.run(&balls);
        assert!(estimator.fit().unwrap().error < 0.5);
        assert!(estimator.records.as_slice().iter().all(|ball| ball.camera == 1));
        let blind = scene.run(&seen_by(2));
        assert_eq!((blind.fit(), blind.failing_since), (None, None));
    }

    #[test]
    fn a_ball_that_does_not_chip_is_not_fitted() {
        let scene = Scene::new(Vec3::new(1000.0, 0.0, 3000.0), 2);
        // Steeper than 60°.
        let steep = scene.run(&scene.balls(T0 + Duration::from_millis(400), &mut Rng::new(1), 0.0));
        assert_eq!(steep.fit(), None);
        assert!(steep.failing_since.is_some());
        // Standing still, going back, nonsense.
        let mut balls = scene.balls(T0 + Duration::from_millis(400), &mut Rng::new(1), 0.0);
        for motion in [
            |_: f32| Vec2::new(500.0, 500.0),
            |i: f32| Vec2::new(500.0 - 50.0 * i, 0.0),
            |_: f32| Vec2::NAN,
            |i: f32| Vec2::splat(if i < 12.0 { i * 100.0 } else { f32::INFINITY }),
        ] {
            for (i, ball) in balls.iter_mut().enumerate() {
                ball.position = motion(i as f32);
            }
            if let Some(fit) = scene.run(&balls).fit() {
                assert!(fit.error.is_finite() && fit.kick.velocity.is_finite(), "{fit:?}");
            }
        }
        // All at one moment, so there is no velocity.
        for ball in &mut balls {
            *ball =
                RawBall { position: Vec2::new(500.0, 0.0), captured: T0 + secs(0.03), camera: 1, ..*ball };
        }
        assert_eq!(scene.run(&balls).fit(), None);
    }

    #[test]
    fn a_camera_right_above_the_kick() {
        // Everything then happens on one line through its foot, and the height shows only in
        // how the speed along it changes.
        let mut scene = Scene::new(Vec3::new(2500.0, 0.0, 2500.0), 1);
        scene.cameras[0].position = scene.truth.position + Vec3::new(0.0, 0.0, 5000.0);
        let end = T0 + Duration::from_millis(430);
        let fit = *scene.run(&scene.balls(end, &mut Rng::new(1), 0.0)).fit().unwrap();
        assert!(fit.kick.velocity.distance(scene.truth.velocity) < 30.0, "{fit:?}");
    }

    #[test]
    fn fits_that_keep_failing_end_the_kick_and_one_that_works_starts_the_wait_again() {
        // Steeper than 60°: every fit fails.
        let scene = Scene::new(Vec3::new(1000.0, 0.0, 3000.0), 2);
        let balls = scene.balls(T0 + Duration::from_millis(400), &mut Rng::new(1), 0.0);
        let steep = scene.run(&balls);
        // The wait runs from the first failure, not from the newest.
        let first = steep.failing_since.expect("fits have failed");
        assert!(first < T0 + Duration::from_millis(150), "{first}");
        let patience = scene.cfg.chip.max_time_failing;
        assert!(!steep.is_done(&no_robots(), &scene.ctx(first + patience)));
        assert!(steep.is_done(&no_robots(), &scene.ctx(first + patience + Duration::from_millis(1))));

        // A chip that fits. One failure long ago is forgotten with the next fit that works.
        let scene = Scene::new(Vec3::new(2200.0, 700.0, 2500.0), 2);
        let balls = scene.balls(T0 + Duration::from_millis(400), &mut Rng::new(1), 0.0);
        let (last, before) = balls.split_last().unwrap();
        let mut estimator = scene.run(before);
        estimator.failing_since = Some(T0 + Duration::from_millis(100));
        estimator.add(last, &scene.ctx(last.captured));
        assert!(estimator.fit().is_some());
        assert_eq!(estimator.failing_since, None);
    }

    #[test]
    fn done_when_the_fit_is_lost() {
        let mut scene = Scene::new(Vec3::new(2200.0, 700.0, 2500.0), 2);
        let end = T0 + Duration::from_millis(400);
        let mut balls = scene.balls(end, &mut Rng::new(1), 0.0);
        let good = scene.run(&balls);
        assert!(!good.is_done(&no_robots(), &scene.ctx(end)));

        // Somebody takes the ball away: only the newest detections show it.
        let count = balls.len();
        for ball in &mut balls[count - 10..] {
            ball.position -= Vec2::new(0.0, 600.0);
        }
        scene.cfg.chip.max_error = 200.0;
        let taken = scene.run(&balls);
        assert!(taken.fit().unwrap().error < 200.0 && taken.latest_error > 200.0);
        assert!(taken.is_done(&no_robots(), &scene.ctx(end)));

        scene.cfg.chip.max_error = 100.0;
        // One fit that fails does not end a kick, however old it is: only fits that keep
        // failing do. TyrSharp counts the failures of the whole kick instead.
        let mut failed = ChipEstimator { fit: None, failing_since: Some(end), ..good };
        let late = T0 + Duration::from_secs(2);
        assert!(
            !ChipEstimator { failing_since: Some(late), ..failed }.is_done(&no_robots(), &scene.ctx(late))
        );
        let patience = scene.cfg.chip.max_time_failing;
        failed.failing_since = Some(end - patience);
        assert!(!failed.is_done(&no_robots(), &scene.ctx(end)));
        failed.failing_since = Some(end - patience - Duration::from_millis(1));
        assert!(failed.is_done(&no_robots(), &scene.ctx(end)));
        assert!(!failed.is_done(&no_robots(), &scene.ctx(T0 + Duration::from_millis(90))), "too early");
    }

    #[test]
    fn done_when_the_ball_is_somewhere_else() {
        let scene = Scene::new(Vec3::new(2200.0, 700.0, 2500.0), 2);
        let end = T0 + Duration::from_millis(400);
        let estimator = scene.run(&scene.balls(end, &mut Rng::new(1), 0.0));
        let done = |robots: &Robots, after: f64| estimator.is_done(robots, &scene.ctx(T0 + secs(after)));

        // The ball flies over a robot, and does not roll through one.
        let under = |after: f64| robot_at(scene.state(T0 + secs(after)).position.truncate());
        assert!(!done(&under(0.4), 0.4));
        assert!(!done(&no_robots(), 1.5));
        assert!(!base::ball::is_flying(&scene.state(T0 + secs(1.5)), &scene.model));
        assert!(done(&under(1.5), 1.5));
        assert!(!done(&robot_at(Vec2::new(-3000.0, 0.0)), 1.5));

        // It leaves the field.
        assert!(done(&no_robots(), 6.0));

        // It stops. TyrSharp keeps a kick with so few records for ever.
        let slow = Scene::new(Vec3::new(500.0, 0.0, 600.0), 2);
        let slow_balls = slow.balls(T0 + Duration::from_millis(110), &mut Rng::new(1), 0.0);
        let slow_estimator = slow.run(&slow_balls);
        assert!(!slow_estimator.is_done(&no_robots(), &slow.ctx(T0 + secs(1.0))));
        assert!(slow_estimator.is_done(&no_robots(), &slow.ctx(T0 + secs(4.0))));
    }

    #[test]
    fn done_when_the_ball_stays_out_of_sight() {
        // TyrSharp waits for its records for ever, and a new chip is not followed meanwhile.
        let scene = Scene::new(Vec3::new(2200.0, 700.0, 2500.0), 1);
        let estimator = ChipEstimator::new(&scene.event(&[], 0), &scene.ctx(T0));
        assert!(!estimator.is_done(&no_robots(), &scene.ctx(T0 + secs(0.9))));
        assert!(estimator.is_done(&no_robots(), &scene.ctx(T0 + secs(1.1))));
    }
}
