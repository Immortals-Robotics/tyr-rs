//! The estimator for a kick along the ground.
//!
//! Three fits explain the detections since the kick, and the best one counts:
//!
//! - **sliding**: the ball only slides. Linear, so exact and at once, and right for the first
//!   few hundred milliseconds of a kick;
//! - **two-phase**: the full model of [`base::ball`], for a ball that was not spinning;
//! - **redirect**: the full model for a ball that arrived rolling and left with a part of
//!   that spin, which bends its path and brakes it.
//!
//! All of them give the ball at the moment of the first detection, which is therefore the
//! time of the kick.

use base::ball::predict;
use base::msg::{BallModel, BallState};
use base::numeric::line::fit_line;
use base::numeric::lsq::LeastSquares;
use base::numeric::sbplx::{self, Minimum};
use base::{Angle, DVec2, Duration, Ring, Vec2};
use config::Config;

use super::{Ctx, KickEvent, KickFit, Records, Robots, Solver, under_a_robot};
use crate::ball::RawBall;

#[derive(Config, Clone, Copy, Debug, PartialEq)]
pub struct FlatCfg {
    /// A fit that is further than this from the detections, on average, is given up
    #[config(default = 100.0, unit = "mm", range = 0.0..=1000.0)]
    pub max_error: f32,
    /// A fit is given up when the ball moves in a direction that differs by more than this
    /// from the one the fit predicts
    #[config(default = Angle::from_deg(20.0), range = 0.0..=180.0)]
    pub max_direction_error: Angle,
    /// How much of its spin a redirected ball is assumed to keep, before detections show it
    #[config(default = 0.8, range = 0.0..=1.0)]
    pub redirect_spin_factor: f32,
}

/// If the second detection of a kick comes later than this after the first, the first is
/// from before the kick.
const STALE_GAP: Duration = Duration::from_millis(100);
/// Before this the ball is still at the kicker, and the fit is still loose.
const MIN_AGE: Duration = Duration::from_millis(100);
/// A kick that no fit has explained for this long is given up.
const MAX_AGE_WITHOUT_FIT: Duration = Duration::from_secs(1);
/// How many of the newest detections show where the ball is going. [`Records`] never thins
/// out that many.
const NEWEST: usize = 10;
/// With fewer detections than this the fit still changes direction itself.
const MIN_DIRECTION_RECORDS: usize = 20;
/// How far outside the lines the ball is out of play.
const FIELD_MARGIN: f32 = 100.0;

/// The first step of a search, in mm and in mm/s.
const SEARCH_STEP: f64 = 100.0;
const SEARCH_TOLERANCE: f64 = 1e-3;
const TWO_PHASE_EVALS: u32 = 200;
const REDIRECT_EVALS: u32 = 50;

/// A ball that arrives with less spin than this is not redirected but kicked. As the speed at
/// which a ball with that spin rolls, mm/s.
const MIN_REDIRECT_SPIN: f32 = 1000.0;
/// With this many detections from one camera, the direction of a redirect is settled. Later
/// ones would add the bend of the path to it.
const DIRECTION_RECORDS: usize = 5;
/// How much of the old value remains when a new spin factor is measured.
const SPIN_FACTOR_SMOOTHING: f64 = 0.95;
/// Two spin factors this far to either side are compared to see which way is better.
const SPIN_FACTOR_PROBE: f64 = 0.001;
/// The redirect fit wins unless another one has less than this part of its error. With
/// little spin left all three are close.
const REDIRECT_PREFERENCE: f64 = 0.5;

/// What the fits search for: the position at the first detection, mm, and the speed along the
/// direction of the kick, mm/s.
type Unknowns = [f64; 3];

/// Fits flat kicks to the detections since one kick.
#[derive(base::Record, Clone, Copy, Debug, Default, PartialEq)]
#[repr(C)]
pub struct FlatEstimator {
    /// The first one is the time of the kick and always stays.
    records: Records,
    /// The last two-phase solution, where the next search starts.
    two_phase: Option<Unknowns>,
    redirect: Option<Redirect>,
    fit: Option<KickFit>,
}

/// The redirect fit between detections.
#[derive(base::Record, Clone, Copy, Debug, Default, PartialEq)]
#[repr(C)]
struct Redirect {
    /// Of the ball as it arrived, rad/s.
    spin: Vec2,
    /// The part of it that the ball kept, smoothed over the detections.
    factor: f64,
    /// The direction of the kick once it is settled.
    direction: Option<Vec2>,
    /// The last solution, where the next search starts.
    solution: Option<Unknowns>,
}

impl FlatEstimator {
    /// Starts from a detected kick. `before` holds the filtered ball in the time before it,
    /// oldest first.
    pub fn new<const N: usize>(event: &KickEvent, before: &Ring<BallState, N>, ctx: &Ctx<'_>) -> Self {
        // Cameras deliver out of turn, and the first record sets the time of the kick.
        let mut balls = event.balls;
        balls.sort_unstable_by_key(|ball| (ball.captured, ball.camera, ball.frame));
        if balls.len() > 2 && balls[1].captured - balls[0].captured > STALE_GAP {
            balls.remove(0);
        }
        let mut records = Records::default();
        for ball in &balls {
            records.push(*ball, 1);
        }

        let redirect = arrival(before, event.kicker.angle)
            .filter(|ball| ball.spin.length() * ctx.model.radius > MIN_REDIRECT_SPIN)
            .map(|ball| Redirect {
                spin: ball.spin,
                factor: ctx.cfg.flat.redirect_spin_factor.into(),
                ..Default::default()
            });
        let mut estimator = Self { records, redirect, ..Default::default() };
        estimator.solve(ctx);
        estimator
    }

    /// An estimator that has come to `fit`, however.
    #[cfg(test)]
    pub(super) fn with_fit(fit: KickFit) -> Self {
        Self { fit: Some(fit), ..Self::default() }
    }

    /// Takes one more detection and fits again.
    pub fn add(&mut self, ball: &RawBall, ctx: &Ctx<'_>) {
        self.records.push(*ball, 1);
        self.solve(ctx);
    }

    /// The best fit to the detections so far.
    pub fn fit(&self) -> Option<&KickFit> {
        self.fit.as_ref()
    }

    /// Whether this kick is over: the detections no longer follow it, or by now the ball has
    /// stopped, reached a robot or left the field.
    pub fn is_done(&self, robots: &Robots, ctx: &Ctx<'_>) -> bool {
        let records = self.records.as_slice();
        let Some(first) = records.first() else {
            return true;
        };
        let age = ctx.time - first.captured;
        let Some(fit) = &self.fit else {
            return age > MAX_AGE_WITHOUT_FIT;
        };
        if age < MIN_AGE {
            return false;
        }
        let ball = fit.state_at(ctx.model, ctx.time);
        let position = ball.position.truncate();
        fit.error > f64::from(ctx.cfg.flat.max_error)
            || leaves_the_fit(records, fit, ctx)
            || ball.velocity.truncate() == Vec2::ZERO
            || under_a_robot(robots, position, ctx.field.robot_radius)
            || !ctx.field.playing_area(FIELD_MARGIN).contains(position)
    }

    fn solve(&mut self, ctx: &Ctx<'_>) {
        self.fit = None;
        let (records, model) = (self.records.as_slice(), ctx.model);
        let (Some(newest), Some(line)) = (records.last(), fit_line(records.iter().map(|ball| ball.position)))
        else {
            return;
        };
        let direction = line.direction;
        // It has no answer when all detections are from one moment, and then there is no speed
        // for the others to find either.
        let Some(sliding) = fit_sliding(records, direction, model) else {
            return;
        };

        let start = self.two_phase.unwrap_or(sliding);
        let two_phase = fit_two_phase(records, direction, start, model);
        self.two_phase = Some(two_phase);

        let redirect = self.redirect.as_mut().map(|redirect| redirect.fit(records, direction, sliding, ctx));
        let without_spin = |unknowns| kick_state(unknowns, direction, Vec2::ZERO);

        let mut best = f64::INFINITY;
        for (kick, solver, weight) in [
            (Some(without_spin(&sliding)), Solver::FlatSliding, 1.0),
            (Some(without_spin(&two_phase)), Solver::FlatTwoPhase, 1.0),
            (redirect, Solver::FlatRedirect, REDIRECT_PREFERENCE),
        ] {
            let Some(mut kick) = kick else { continue };
            kick.last_seen = newest.captured;
            let error = mean_distance(records, &kick, model);
            if error * weight < best {
                best = error * weight;
                self.fit = Some(KickFit { kick, time: records[0].captured, error, solver });
            }
        }
    }
}

impl Redirect {
    /// Fits the kick and moves `factor` towards the value that fits best.
    ///
    /// Bisection on the spin factor, with a search for position and speed at every step.
    fn fit(&mut self, records: &[RawBall], line: Vec2, sliding: Unknowns, ctx: &Ctx<'_>) -> BallState {
        let direction = self.direction.unwrap_or(line);
        let settled = |record: &RawBall| {
            records.iter().filter(|other| other.camera == record.camera).count() >= DIRECTION_RECORDS
        };
        if self.direction.is_none() && records.iter().any(settled) {
            self.direction = Some(direction);
        }

        let search = |factor: f64, start: Unknowns| {
            fit_with_spin(records, direction, self.spin * factor as f32, start, ctx.model)
        };
        let mut start = self.solution.unwrap_or(sliding);

        let assumed = f64::from(ctx.cfg.flat.redirect_spin_factor);
        let max_factor = assumed + (1.0 - assumed) * 0.3;
        let mut factor = 0.5 * max_factor;
        let mut step = 0.5 * factor;
        while step > 2.0 * SPIN_FACTOR_PROBE {
            // Both from the same start: these searches end at the evaluation cap, so one that
            // continued from the other's result would look better for that alone.
            let low = search(factor - SPIN_FACTOR_PROBE, start);
            let high = search(factor + SPIN_FACTOR_PROBE, start);
            if low.value < high.value {
                factor -= step;
                start = low.x;
            } else {
                factor += step;
                start = high.x;
            }
            step *= 0.5;
        }

        let smoothed = SPIN_FACTOR_SMOOTHING * self.factor + (1.0 - SPIN_FACTOR_SMOOTHING) * factor;
        let solution = search(smoothed, start).x;
        self.factor = smoothed;
        self.solution = Some(solution);
        kick_state(&solution, direction, self.spin * smoothed as f32)
    }
}

/// The ball as it arrived at a kicker that faces `facing`: the newest state in which it did
/// not move away from the kicker yet, and in which it was neither being stopped nor
/// accelerated.
fn arrival<const N: usize>(before: &Ring<BallState, N>, facing: Angle) -> Option<&BallState> {
    let facing = facing.to_vec();
    let earlier = before.iter().rev().skip(1);
    before.iter().rev().zip(earlier).find_map(|(ball, earlier)| {
        let velocity = ball.velocity.truncate();
        let speed_squared = velocity.length_squared();
        let speed_squared_before = earlier.velocity.truncate().length_squared();
        let steady = (speed_squared..=1.25 * speed_squared).contains(&speed_squared_before);
        (steady && velocity.dot(facing) <= 0.0).then_some(ball)
    })
}

/// Whether the newest detections move in another direction than the ball of the fit does over
/// the same time. That is not the direction of the kick: a redirected ball turns.
fn leaves_the_fit(records: &[RawBall], fit: &KickFit, ctx: &Ctx<'_>) -> bool {
    if records.len() <= MIN_DIRECTION_RECORDS {
        return false;
    }
    let newest = &records[records.len() - NEWEST..];
    let at = |ball: &RawBall| fit.state_at(ctx.model, ball.captured).position.truncate();
    let expected = at(&newest[NEWEST - 1]) - at(&newest[0]);
    let Some(line) = fit_line(newest.iter().map(|ball| ball.position)) else {
        return false;
    };
    expected != Vec2::ZERO
        && Angle::from_vec(line.direction).distance(Angle::from_vec(expected))
            > ctx.cfg.flat.max_direction_error.rad()
}

/// The kick that `unknowns` stand for.
fn kick_state(unknowns: &Unknowns, direction: Vec2, spin: Vec2) -> BallState {
    let &[x, y, speed] = unknowns;
    BallState {
        position: DVec2::new(x, y).as_vec2().extend(0.0),
        velocity: (direction * speed as f32).extend(0.0),
        spin,
        ..Default::default()
    }
}

/// Between the detections and the ball of `kick`, which left at the time of the first one.
fn mean_distance(records: &[RawBall], kick: &BallState, model: &BallModel) -> f64 {
    let sum: f64 = records
        .iter()
        .map(|ball| {
            let predicted = predict(kick, model, ball.captured - records[0].captured);
            f64::from(predicted.position.truncate().distance(ball.position))
        })
        .sum();
    sum / records.len() as f64
}

/// Least squares for `position + direction (speed t - slide t² / 2)`. `None` when the
/// detections do not determine it.
fn fit_sliding(records: &[RawBall], direction: Vec2, model: &BallModel) -> Option<Unknowns> {
    let direction = direction.as_dvec2();
    let slide = f64::from(model.slide_deceleration);
    let mut lsq = LeastSquares::<3>::new();
    for ball in records {
        let t = (ball.captured - records[0].captured).as_secs_f64();
        let without_friction = ball.position.as_dvec2() + direction * (0.5 * slide * t * t);
        lsq.add([1.0, 0.0, direction.x * t], without_friction.x);
        lsq.add([0.0, 1.0, direction.y * t], without_friction.y);
    }
    lsq.solve()
}

/// The smallest mean distance over the slide and the roll.
fn fit_two_phase(records: &[RawBall], direction: Vec2, start: Unknowns, model: &BallModel) -> Unknowns {
    sbplx::minimize(start, SEARCH_STEP, SEARCH_TOLERANCE, TWO_PHASE_EVALS, |unknowns| {
        mean_distance(records, &kick_state(unknowns, direction, Vec2::ZERO), model)
    })
    .x
}

/// The smallest mean squared distance for a kick that leaves with `spin`.
fn fit_with_spin(
    records: &[RawBall],
    direction: Vec2,
    spin: Vec2,
    start: Unknowns,
    model: &BallModel,
) -> Minimum {
    // The shape of the path does not depend on where it starts. So for one speed, one pass
    // over the records gives the best position and the error there, and the error anywhere
    // else follows. A search often moves the position alone.
    let count = records.len() as f64;
    let (mut speed, mut center, mut error) = (f64::NAN, DVec2::ZERO, 0.0);
    sbplx::minimize(start, SEARCH_STEP, SEARCH_TOLERANCE, REDIRECT_EVALS, |unknowns| {
        if unknowns[2] != speed {
            speed = unknowns[2];
            let kick = kick_state(&[0.0, 0.0, speed], direction, spin);
            let (mut sum, mut squares) = (DVec2::ZERO, 0.0);
            for ball in records {
                let moved = predict(&kick, model, ball.captured - records[0].captured).position.truncate();
                // From the first record, to keep the numbers small.
                let offset = ball.position.as_dvec2() - records[0].position.as_dvec2() - moved.as_dvec2();
                sum += offset;
                squares += offset.length_squared();
            }
            let mean = sum / count;
            center = records[0].position.as_dvec2() + mean;
            error = squares / count - mean.length_squared();
        }
        error + center.distance_squared(DVec2::new(unknowns[0], unknowns[1]))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kick::{KickCfg, MAX_EVENT_BALLS, Pose};
    use base::field::FieldGeometry;
    use base::msg::RobotState;
    use base::rng::Rng;
    use base::{RobotId, Timestamp};
    use testkit::{assert_close, for_seeds};

    type Before = Ring<BallState, 20>;

    const START: Timestamp = Timestamp::from_nanos(5_000_000_000);

    fn secs(s: f64) -> Duration {
        Duration::from_secs_f64(s)
    }

    /// What a [`Ctx`] borrows.
    #[derive(Default)]
    struct World {
        model: BallModel,
        field: FieldGeometry,
        cfg: KickCfg,
    }

    impl World {
        fn at(&self, time: Timestamp) -> Ctx<'_> {
            Ctx { time, model: &self.model, field: &self.field, cameras: &[], cfg: &self.cfg }
        }

        /// The estimator after all of `balls`, the way the manager drives it.
        fn run(&self, balls: &[RawBall], before: &Before, facing: Angle) -> FlatEstimator {
            let (first, later) = balls.split_at(balls.len().min(8));
            let mut estimator = FlatEstimator::new(&event(first, facing), before, &self.at(START));
            for ball in later {
                estimator.add(ball, &self.at(ball.captured));
            }
            estimator
        }
    }

    fn event(balls: &[RawBall], facing: Angle) -> KickEvent {
        assert!(balls.len() <= MAX_EVENT_BALLS);
        KickEvent {
            kicker: Pose { angle: facing, ..Default::default() },
            balls: balls.iter().copied().collect(),
            ..Default::default()
        }
    }

    fn kicked(position: Vec2, velocity: Vec2, spin: Vec2) -> BallState {
        BallState {
            position: position.extend(0.0),
            velocity: velocity.extend(0.0),
            spin,
            ..Default::default()
        }
    }

    fn rolling(velocity: Vec2) -> BallState {
        kicked(Vec2::ZERO, velocity, velocity / BallModel::default().radius)
    }

    /// Detections of `ball`, kicked at [`START`], up to `noise` mm off on both axes.
    fn seen(rng: &mut Rng, ball: &BallState, times: impl Iterator<Item = f64>, noise: f32) -> Vec<RawBall> {
        times
            .enumerate()
            .map(|(i, t)| RawBall {
                position: predict(ball, &BallModel::default(), secs(t)).position.truncate()
                    + rng.in_rect(Vec2::splat(-noise), Vec2::splat(noise)),
                captured: START + secs(t),
                frame: i as u32,
                ..Default::default()
            })
            .collect()
    }

    fn every_10_ms(count: usize) -> impl Iterator<Item = f64> {
        (0..count).map(|i| i as f64 * 0.01)
    }

    #[track_caller]
    fn assert_fits(fit: &KickFit, kick: &BallState, mm: f32, mm_per_s: f32) {
        assert_eq!(fit.time, START);
        assert!(fit.kick.position.distance(kick.position) < mm, "{fit:?}\n{kick:?}");
        assert!(fit.kick.velocity.distance(kick.velocity) < mm_per_s, "{fit:?}\n{kick:?}");
        assert_eq!((fit.kick.position.z, fit.kick.velocity.z), (0.0, 0.0));
    }

    #[test]
    fn straight_kicks_in_every_direction() {
        let world = World::default();
        for_seeds(72, |seed| {
            let mut rng = Rng::new(seed);
            let facing = Angle::from_deg(seed as f32 * 5.0);
            let position = facing.to_vec() * -3000.0 + rng.in_circle(Vec2::ZERO, 500.0);
            let kick = kicked(position, facing.to_vec() * rng.range(1500.0, 6500.0), Vec2::ZERO);
            for (count, mm, mm_per_s) in [(8, 3.0, 150.0), (20, 3.0, 50.0), (100, 6.0, 30.0)] {
                let balls = seen(&mut rng, &kick, every_10_ms(count), 1.0);
                let estimator = world.run(&balls, &Before::new(), facing);
                let fit = estimator.fit().unwrap();
                assert_fits(fit, &kick, mm, mm_per_s);
                assert!(fit.error < 1.5, "{fit:?}");
                assert_eq!(fit.kick.last_seen, balls[count - 1].captured);
                assert_eq!(fit.kick.spin, Vec2::ZERO);
                let last = balls[count - 1].captured;
                assert!(!estimator.is_done(&Robots::default(), &world.at(last)), "{fit:?}");
            }
        });
    }

    #[test]
    fn the_sliding_fit_is_exact_while_the_ball_slides() {
        let (model, direction) = (BallModel::default(), Vec2::new(0.6, 0.8));
        let kick = kicked(Vec2::new(200.0, -50.0), direction * 1800.0, Vec2::ZERO);
        let balls = seen(&mut Rng::new(0), &kick, every_10_ms(10), 0.0);
        let [x, y, speed] = fit_sliding(&balls, direction, &model).unwrap();
        assert_close!(x, 200.0, 0.01);
        assert_close!(y, -50.0, 0.01);
        assert_close!(speed, 1800.0, 0.05);
    }

    #[test]
    fn the_two_phase_fit_sees_the_ball_roll() {
        // It rolls after 0.2 s.
        let (model, direction) = (BallModel::default(), Vec2::new(0.6, 0.8));
        let kick = kicked(Vec2::new(200.0, -50.0), direction * 1800.0, Vec2::ZERO);
        let balls = seen(&mut Rng::new(0), &kick, every_10_ms(50), 0.0);
        let [x, y, speed] = fit_two_phase(&balls, direction, [275.0, -90.0, 1450.0], &model);
        // The search ends when it moves by less than a thousandth of the unknowns' size.
        assert_close!(x, 200.0, 3.0);
        assert_close!(y, -50.0, 3.0);
        assert_close!(speed, 1800.0, 15.0);
        let estimator = World::default().run(&balls, &Before::new(), Angle::from_vec(direction));
        assert_eq!(estimator.fit().unwrap().solver, Solver::FlatTwoPhase);
    }

    #[test]
    fn two_cameras_with_interleaved_times() {
        let world = World::default();
        for_seeds(20, |seed| {
            let mut rng = Rng::new(seed);
            let kick = kicked(Vec2::new(-400.0, 100.0), Vec2::new(4000.0, 1500.0), Vec2::ZERO);
            // The second camera is 4 ms behind and its picture 3 mm off.
            let mut balls = seen(&mut rng, &kick, every_10_ms(20), 0.5);
            for mut ball in seen(&mut rng, &kick, every_10_ms(20).map(|t| t + 0.004), 0.5) {
                ball.position.y += 3.0;
                ball.camera = 1;
                balls.push(ball);
            }
            balls.sort_by_key(|ball| ball.captured);
            // One arrives late. The event is sorted, so the kick keeps its time.
            balls.swap(0, 1);
            let estimator = world.run(&balls, &Before::new(), Angle::ZERO);
            assert_fits(estimator.fit().unwrap(), &kick, 4.0, 60.0);
        });
    }

    #[test]
    fn nothing_to_fit() {
        let world = World::default();
        let ctx = world.at(START + secs(1.0));
        let ball = |x: f32, ms: i64| RawBall {
            position: Vec2::new(x, 40.0),
            captured: START + Duration::from_millis(ms),
            ..Default::default()
        };
        let fails = [
            vec![],
            vec![ball(100.0, 0)],
            // It does not move.
            vec![ball(100.0, 0), ball(100.0, 20), ball(100.0, 40)],
            // All from one moment: a direction, but no speed.
            vec![ball(100.0, 0), ball(110.0, 0), ball(120.0, 0)],
        ];
        for balls in fails {
            let estimator = FlatEstimator::new(&event(&balls, Angle::ZERO), &Before::new(), &ctx);
            assert_eq!(estimator.fit(), None, "{balls:?}");
            // With nothing to go on it is over at once, and else when no fit has come in time.
            assert_eq!(estimator.is_done(&Robots::default(), &ctx), balls.is_empty(), "{balls:?}");
            let later = world.at(START + secs(1.1));
            assert!(estimator.is_done(&Robots::default(), &later), "{balls:?}");
        }
        // It recovers as soon as there is something.
        let mut estimator = FlatEstimator::default();
        for i in 0..5 {
            estimator.add(&ball(i as f32 * 20.0, i64::from(i) * 10), &ctx);
        }
        assert_close!(estimator.fit().unwrap().kick.velocity.x, 2060.0, 5.0);
    }

    #[test]
    fn a_detection_from_long_before_the_kick_is_left_out() {
        let kick = kicked(Vec2::ZERO, Vec2::new(0.0, 3000.0), Vec2::ZERO);
        let mut balls = seen(&mut Rng::new(0), &kick, every_10_ms(8), 0.0);
        balls.insert(0, RawBall { captured: START - secs(0.12), ..Default::default() });
        let estimator = World::default().run(&balls[..8], &Before::new(), Angle::QUARTER_TURN);
        assert_fits(estimator.fit().unwrap(), &kick, 1.0, 10.0);
    }

    /// A pass that arrives and leaves in another direction, with half of its spin.
    struct RedirectCase {
        facing: Angle,
        arriving: BallState,
        before: Before,
        kick: BallState,
        balls: Vec<RawBall>,
    }

    fn redirect_case(seed: u64, count: usize, noise: f32) -> RedirectCase {
        let mut rng = Rng::new(seed);
        let facing = Angle::from_deg(rng.range(-180.0, 180.0));
        let towards = facing.opposite() + Angle::from_deg(rng.range(-60.0, 60.0));
        let arriving = rolling(towards.to_vec() * rng.range(2500.0, 5000.0));
        let mut before = Before::new();
        for _ in 0..15 {
            before.push(arriving);
        }
        let velocity = facing.to_vec() * rng.range(3000.0, 6000.0);
        let kick = kicked(rng.in_circle(Vec2::ZERO, 1500.0), velocity, arriving.spin * 0.5);
        let balls = seen(&mut rng, &kick, every_10_ms(count), noise);
        RedirectCase { facing, arriving, before, kick, balls }
    }

    #[test]
    fn redirects_with_incoming_spin() {
        let mut world = World::default();
        world.cfg.flat.redirect_spin_factor = 0.5;
        for_seeds(50, |seed| {
            let case = redirect_case(seed, 40, 0.5);
            let estimator = world.run(&case.balls, &case.before, case.facing);
            let fit = estimator.fit().unwrap();
            assert_eq!(fit.solver, Solver::FlatRedirect);
            assert_fits(fit, &case.kick, 20.0, 250.0);
            assert!(fit.error < 8.0, "{fit:?}");
            // The preference for this fit does not show in its error.
            assert_eq!(fit.error, mean_distance(&case.balls, &fit.kick, &world.model));
        });
    }

    /// The spin factor that one bisection ends at.
    fn measured(case: &RedirectCase, world: &World) -> f64 {
        let direction = case.facing.to_vec();
        let mut redirect =
            Redirect { spin: case.arriving.spin, factor: 0.5, direction: Some(direction), solution: None };
        let sliding = fit_sliding(&case.balls, direction, &world.model).unwrap();
        redirect.fit(&case.balls, direction, sliding, &world.at(START));
        (redirect.factor - SPIN_FACTOR_SMOOTHING * 0.5) / (1.0 - SPIN_FACTOR_SMOOTHING)
    }

    #[test]
    fn the_spin_that_is_left_is_measured() {
        let world = World::default();
        let mut errors: Vec<f64> =
            (0..200).map(|seed| (measured(&redirect_case(seed, 45, 1.0), &world) - 0.5).abs()).collect();
        errors.sort_by(f64::total_cmp);
        // 0.15 when every search continues from the one before, as in TyrSharp.
        assert!(errors[100] < 0.06, "median {}", errors[100]);
    }

    #[test]
    fn little_incoming_spin_is_a_plain_kick() {
        let world = World::default();
        let kick = kicked(Vec2::ZERO, Vec2::new(4000.0, 0.0), Vec2::ZERO);
        let balls = seen(&mut Rng::new(1), &kick, every_10_ms(30), 0.5);
        for (speed, tried) in [(990.0, false), (1010.0, true)] {
            let mut before = Before::new();
            before.push(rolling(Vec2::new(-speed, 0.0)));
            before.push(rolling(Vec2::new(-speed, 0.0)));
            let estimator = world.run(&balls, &before, Angle::ZERO);
            assert_eq!(estimator.redirect.is_some(), tried);
            assert_fits(estimator.fit().unwrap(), &kick, 3.0, 60.0);
        }
    }

    #[test]
    fn finds_the_ball_as_it_arrived() {
        let before = |speeds: &[f32]| -> Before {
            let mut ring = Before::new();
            for &speed in speeds {
                ring.push(rolling(Vec2::new(speed, 100.0)));
            }
            ring
        };
        let speed = |speeds: &[f32]| arrival(&before(speeds), Angle::ZERO).map(|ball| ball.velocity.x);
        // It comes in at -3000, the filter follows the kick with a delay.
        assert_eq!(speed(&[-3010.0, -3005.0, -3000.0, -1500.0, 800.0, 4000.0]), Some(-3000.0));
        // Kicked back faster than it came.
        assert_eq!(speed(&[-3010.0, -3000.0, -3500.0]), Some(-3000.0));
        // It lay at the robot before it was kicked.
        assert_eq!(speed(&[-3000.0, -2900.0, -1000.0, 0.0, 0.0, 900.0]), Some(0.0));
        assert_eq!(speed(&[1000.0, 990.0, 980.0]), None);
        assert_eq!(speed(&[-3000.0]), None);
        assert_eq!(speed(&[]), None);
        // TyrSharp never looks at the two oldest.
        assert_eq!(speed(&[-3010.0, -3000.0]), Some(-3000.0));
    }

    fn robot_at(position: Vec2) -> Robots {
        let mut robots = Robots::default();
        robots[1].insert(RobotId::new(3).unwrap(), RobotState { position, ..Default::default() });
        robots
    }

    #[test]
    fn done_at_a_robot_and_outside_the_field() {
        let world = World::default();
        let kick = kicked(Vec2::ZERO, Vec2::new(5000.0, 0.0), Vec2::ZERO);
        // Seen for a moment, then lost. TyrSharp waits for detections over 100 ms and keeps
        // such a fit for ever.
        let balls = seen(&mut Rng::new(0), &kick, every_10_ms(8), 0.0);
        let estimator = world.run(&balls, &Before::new(), Angle::ZERO);
        let nobody = Robots::default();
        let at = |s: f64| predict(&kick, &world.model, secs(s)).position.truncate();

        let done = |robots: &Robots, s: f64| estimator.is_done(robots, &world.at(START + secs(s)));
        assert!(!done(&robot_at(at(0.05)), 0.05), "it is still at the kicker");
        assert!(!done(&nobody, 0.5));
        assert!(done(&robot_at(at(0.5) + Vec2::new(0.0, 80.0)), 0.5));
        assert!(!done(&robot_at(at(0.5) + Vec2::new(0.0, 100.0)), 0.5));

        let edge = world.field.half_length() + FIELD_MARGIN;
        let mut left = None;
        for ms in 100..3000 {
            let s = f64::from(ms) * 0.001;
            if done(&nobody, s) {
                left = Some(at(s).x);
                break;
            }
        }
        assert_close!(left.unwrap(), edge, 10.0);
    }

    #[test]
    fn done_when_the_ball_has_stopped() {
        let world = World::default();
        let kick = kicked(Vec2::ZERO, Vec2::new(500.0, 0.0), Vec2::ZERO);
        let balls = seen(&mut Rng::new(0), &kick, every_10_ms(30), 0.0);
        let estimator = world.run(&balls, &Before::new(), Angle::ZERO);
        let done = |s: f64| estimator.is_done(&Robots::default(), &world.at(START + secs(s)));
        assert!(!done(1.0));
        assert!(done(2.0));
    }

    /// When the estimator gives up on detections that follow `kick` for 0.3 s and then `next`.
    fn done_after(kick: &BallState, next: impl Fn(&BallState) -> Vec2) -> Option<f64> {
        let world = World::default();
        let mut rng = Rng::new(7);
        let mut balls = seen(&mut rng, kick, every_10_ms(31), 0.5);
        let bounce = predict(kick, &world.model, secs(0.3));
        let after = kicked(bounce.position.truncate(), next(&bounce), Vec2::ZERO);
        for mut ball in seen(&mut rng, &after, every_10_ms(30).skip(1), 0.5) {
            ball.captured += secs(0.3);
            balls.push(ball);
        }
        let facing = Angle::from_vec(kick.velocity.truncate());
        let mut estimator = FlatEstimator::new(&event(&balls[..8], facing), &Before::new(), &world.at(START));
        for ball in &balls[8..] {
            estimator.add(ball, &world.at(ball.captured));
            if estimator.is_done(&Robots::default(), &world.at(ball.captured)) {
                return Some((ball.captured - START).as_secs_f64() - 0.3);
            }
        }
        None
    }

    #[test]
    fn done_when_the_ball_bounces_off() {
        let kick = kicked(Vec2::ZERO, Vec2::new(4000.0, 0.0), Vec2::ZERO);
        let sideways = done_after(&kick, |ball| ball.velocity.truncate().perp() * 0.7).unwrap();
        assert!(sideways > 0.0 && sideways < 0.1, "{sideways}");
        // Straight back is the same line. TyrSharp notices only when the error is large.
        let back = done_after(&kick, |ball| ball.velocity.truncate() * -0.5).unwrap();
        assert!(back > 0.0 && back < 0.1, "{back}");
        assert_eq!(done_after(&kick, |ball| ball.velocity.truncate()), None);
    }

    #[test]
    fn a_redirect_that_turns_as_predicted_is_not_done() {
        // The spin turns this ball by more than `max_direction_error` from its kick.
        let mut world = World::default();
        world.cfg.flat.redirect_spin_factor = 0.8;
        let arriving = rolling(Vec2::new(-500.0, -5000.0));
        let mut before = Before::new();
        before.push(arriving);
        before.push(arriving);
        let kick = kicked(Vec2::ZERO, Vec2::new(3000.0, 0.0), arriving.spin * 0.8);
        let balls = seen(&mut Rng::new(3), &kick, every_10_ms(100), 0.5);
        let after = predict(&kick, &world.model, secs(0.9)).velocity.truncate();
        assert!(Angle::from_vec(after).abs_rad() > world.cfg.flat.max_direction_error.rad());

        let estimator = world.run(&balls, &before, Angle::ZERO);
        assert_eq!(estimator.fit().unwrap().solver, Solver::FlatRedirect);
        let ctx = world.at(balls[99].captured);
        assert!(!estimator.is_done(&Robots::default(), &ctx), "{:?}", estimator.fit());
    }

    #[test]
    fn done_when_no_fit_is_close() {
        // Going round in a circle: every fit is far off, but the newest few are not turned
        // against it yet.
        let mut world = World::default();
        world.cfg.flat.max_direction_error = Angle::from_deg(180.0);
        let balls: Vec<_> = (0..15)
            .map(|i| RawBall {
                position: Angle::from_deg(i as f32 * 20.0).to_vec() * 600.0,
                captured: START + secs(f64::from(i) * 0.01),
                ..Default::default()
            })
            .collect();
        let estimator = world.run(&balls, &Before::new(), Angle::ZERO);
        let ctx = world.at(balls[14].captured);
        assert!(estimator.fit().unwrap().error > 100.0);
        assert!(estimator.is_done(&Robots::default(), &ctx));
        world.cfg.flat.max_error = 1000.0;
        assert!(!estimator.is_done(&Robots::default(), &world.at(balls[14].captured)));
    }
}
