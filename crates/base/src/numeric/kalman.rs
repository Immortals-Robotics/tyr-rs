//! Constant-velocity Kalman filters for a position in the plane and for a heading.

use glam::Vec2;

use crate::Record;
use crate::angle::Angle;
use crate::time::{Duration, Timestamp};

/// A prediction further from the last frame than this is not worth making: the filter
/// answers with its last position instead.
const MAX_EXTRAPOLATION: Duration = Duration::from_secs(1);

/// Position and velocity on `N` independent axes, measured by position only.
///
/// The axes share the noise settings and are always measured together, so they share one
/// covariance and never correlate. This is the usual 2N-state filter without the zeros.
///
/// Noise is given per call and not stored, so a changed setting applies at once.
///
/// `correct` skips a measurement that is not finite, or whose variance is not positive and
/// finite. The values given to `new` and `set_velocity` are not checked: a filter that starts
/// with NaN keeps it.
#[derive(Clone, Copy, PartialEq, Debug, Record)]
#[repr(C)]
pub struct PosVelFilter<const N: usize> {
    pos: [f64; N],
    vel: [f64; N],
    /// Covariance of one axis: position variance, position-velocity, velocity variance.
    cov: [f64; 3],
    /// The time `pos` is for.
    time: Timestamp,
}

/// Millimetres and mm/s.
pub type PositionFilter = PosVelFilter<2>;
/// Radians and rad/s.
pub type HeadingFilter = PosVelFilter<1>;

impl<const N: usize> PosVelFilter<N> {
    /// Moves the state to `time`. Does nothing when that is not later than the last one.
    ///
    /// `step_variance` is the position variance that unmodelled acceleration adds in *one
    /// call*, whatever the time step. The matching velocity variance is
    /// `3 step_variance / dt²`, so a filter fed at a higher rate follows changes in velocity
    /// faster.
    pub fn predict(&mut self, time: Timestamp, step_variance: f64) {
        if time <= self.time {
            return;
        }
        let dt = (time - self.time).as_secs_f64();
        self.time = time;
        for i in 0..N {
            self.pos[i] += self.vel[i] * dt;
        }
        // White-noise acceleration of density q adds q·[dt³/3, dt²/2, dt] over a step, here
        // with q = 3 step_variance / dt³.
        let [pp, pv, vv] = self.cov;
        self.cov = [
            pp + 2.0 * dt * pv + dt * dt * vv + step_variance,
            pv + dt * vv + 1.5 * step_variance / dt,
            vv + 3.0 * step_variance / (dt * dt),
        ];
    }

    /// Forgets how well position and velocity were known, for when something outside the
    /// model happened, such as the ball hitting a robot. The state itself stays.
    pub fn reset_covariance(&mut self, pos_variance: f64, vel_variance: f64) {
        self.cov = [pos_variance, 0.0, vel_variance];
    }

    /// The time the state is for.
    pub fn time(&self) -> Timestamp {
        self.time
    }

    /// Standard deviation of the position along one axis.
    pub fn pos_std(&self) -> f32 {
        self.cov[0].sqrt() as f32
    }

    /// Standard deviation of the velocity along one axis.
    pub fn vel_std(&self) -> f32 {
        self.cov[2].sqrt() as f32
    }

    /// Applies a measurement that differs from the state by `innovation`.
    /// `variance` is that of the measurement.
    fn update(&mut self, innovation: [f64; N], variance: f64) {
        // One NaN in the state would never leave it again.
        let usable = variance > 0.0 && variance.is_finite() && innovation.iter().all(|i| i.is_finite());
        if !usable {
            return;
        }
        let [pp, pv, vv] = self.cov;
        let (pos_gain, vel_gain) = (pp / (pp + variance), pv / (pp + variance));
        for (i, innovation) in innovation.into_iter().enumerate() {
            self.pos[i] += pos_gain * innovation;
            self.vel[i] += vel_gain * innovation;
        }
        // The first two are (1 - pos_gain)·[pp, pv], written so that they cannot lose digits or
        // go negative. The third can cancel to below zero when a very short step, which makes
        // `vv` huge, is followed by a long one.
        self.cov = [pos_gain * variance, vel_gain * variance, (vv - vel_gain * pv).max(0.0)];
    }

    fn extrapolate(&self, time: Timestamp) -> [f64; N] {
        let ahead = time - self.time;
        let dt = if ahead.abs() > MAX_EXTRAPOLATION { 0.0 } else { ahead.as_secs_f64() };
        core::array::from_fn(|i| self.pos[i] + self.vel[i] * dt)
    }
}

impl PositionFilter {
    pub fn new(pos: Vec2, vel: Vec2, pos_variance: f64, vel_variance: f64, time: Timestamp) -> Self {
        Self {
            pos: pos.as_dvec2().to_array(),
            vel: vel.as_dvec2().to_array(),
            cov: [pos_variance, 0.0, vel_variance],
            time,
        }
    }

    /// `variance` is that of the measurement along one axis.
    pub fn correct(&mut self, measured: Vec2, variance: f64) {
        let measured = measured.as_dvec2().to_array();
        self.update(core::array::from_fn(|i| measured[i] - self.pos[i]), variance);
    }

    pub fn position(&self) -> Vec2 {
        Vec2::new(self.pos[0] as f32, self.pos[1] as f32)
    }
    pub fn velocity(&self) -> Vec2 {
        Vec2::new(self.vel[0] as f32, self.vel[1] as f32)
    }
    pub fn set_velocity(&mut self, vel: Vec2) {
        self.vel = vel.as_dvec2().to_array();
    }

    /// The position at a time near the filter's own, moving at constant velocity.
    pub fn position_at(&self, time: Timestamp) -> Vec2 {
        let [x, y] = self.extrapolate(time);
        Vec2::new(x as f32, y as f32)
    }
}

impl HeadingFilter {
    /// `rate` is in rad/s.
    pub fn new(heading: Angle, rate: f32, pos_variance: f64, vel_variance: f64, time: Timestamp) -> Self {
        Self { pos: [heading.rad() as f64], vel: [rate as f64], cov: [pos_variance, 0.0, vel_variance], time }
    }

    /// Turns towards the measurement the short way round. `variance` is that of the
    /// measurement. [`Angle::from_rad`] turns NaN into zero, so a heading from the wire must
    /// be checked before it becomes an `Angle`: here it is too late.
    pub fn correct(&mut self, measured: Angle, variance: f64) {
        self.update([wrap(measured.rad() as f64 - self.pos[0])], variance);
        // Counting turns would cost precision in a long match and tell nobody anything.
        self.pos[0] = wrap(self.pos[0]);
    }

    pub fn heading(&self) -> Angle {
        Angle::from_rad(self.pos[0] as f32)
    }
    /// The angular velocity in rad/s.
    pub fn rate(&self) -> f32 {
        self.vel[0] as f32
    }

    /// The heading at a time near the filter's own, turning at a constant rate.
    pub fn heading_at(&self, time: Timestamp) -> Angle {
        Angle::from_rad(self.extrapolate(time)[0] as f32)
    }
}

/// The same angle within half a turn of zero.
fn wrap(rad: f64) -> f64 {
    const TURN: f64 = core::f64::consts::TAU;
    rad - TURN * (rad / TURN).round()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rng::Rng;

    const T0: Timestamp = Timestamp::from_nanos(1_700_000_000_000_000_000);

    type Mat4 = [[f64; 4]; 4];

    fn mul(a: &Mat4, b: &Mat4) -> Mat4 {
        core::array::from_fn(|i| core::array::from_fn(|j| (0..4).map(|k| a[i][k] * b[k][j]).sum()))
    }
    fn transposed(a: &Mat4) -> Mat4 {
        core::array::from_fn(|i| core::array::from_fn(|j| a[j][i]))
    }

    /// The textbook filter with the state [x, y, vx, vy], as TyrSharp writes it.
    struct Full {
        x: [f64; 4],
        p: Mat4,
    }

    impl Full {
        fn predict(&mut self, dt: f64, model_error: f64) {
            let a = [[1.0, 0.0, dt, 0.0], [0.0, 1.0, 0.0, dt], [0.0, 0.0, 1.0, 0.0], [0.0, 0.0, 0.0, 1.0]];
            self.x = core::array::from_fn(|i| (0..4).map(|k| a[i][k] * self.x[k]).sum());
            self.p = mul(&mul(&a, &self.p), &transposed(&a));
            let sigma = (3.0 * model_error / dt).sqrt() / dt;
            let (d3, d2, d1) =
                (dt * dt * dt * sigma * sigma / 3.0, dt * dt * sigma * sigma / 2.0, dt * sigma * sigma);
            for axis in 0..2 {
                self.p[axis][axis] += d3;
                self.p[axis][axis + 2] += d2;
                self.p[axis + 2][axis] += d2;
                self.p[axis + 2][axis + 2] += d1;
            }
        }

        fn correct(&mut self, z: [f64; 2], variance: f64) {
            let p = self.p;
            // S = H P Hᵀ + R, inverted as a full 2x2 matrix.
            let (s00, s01, s10, s11) = (p[0][0] + variance, p[0][1], p[1][0], p[1][1] + variance);
            let det = s00 * s11 - s01 * s10;
            let inverse = [[s11 / det, -s01 / det], [-s10 / det, s00 / det]];
            let innovation = [z[0] - self.x[0], z[1] - self.x[1]];
            let mut keep: Mat4 = core::array::from_fn(|i| core::array::from_fn(|j| (i == j) as u8 as f64));
            for i in 0..4 {
                for j in 0..2 {
                    let gain = p[i][0] * inverse[0][j] + p[i][1] * inverse[1][j];
                    self.x[i] += gain * innovation[j];
                    keep[i][j] -= gain;
                }
            }
            self.p = mul(&keep, &p);
        }
    }

    #[test]
    fn equals_the_full_four_state_filter() {
        let seed = 8;
        let mut rng = Rng::new(seed);
        let p = core::array::from_fn(|i| core::array::from_fn(|j| if i == j { 1000.0 } else { 0.0 }));
        let mut full = Full { x: [100.0, 200.0, 0.0, 0.0], p };
        let mut filter = PositionFilter::new(Vec2::new(100.0, 200.0), Vec2::ZERO, 1000.0, 1000.0, T0);
        let mut time = T0;
        for step in 0..100_000 {
            let dt = Duration::from_nanos(5_000_000 + rng.below(15_000_000) as i64);
            time += dt;
            let measured = rng.in_circle(Vec2::new((step % 5000) as f32, 800.0 - (step % 3000) as f32), 5.0);
            full.predict(dt.as_secs_f64(), 0.1);
            filter.predict(time, 0.1);
            // Some frames are missed.
            if rng.below(10) != 0 {
                full.correct(measured.as_dvec2().to_array(), 100.0);
                filter.correct(measured, 100.0);
            }
            let state = [filter.pos[0], filter.pos[1], filter.vel[0], filter.vel[1]];
            for i in 0..4 {
                assert!((state[i] - full.x[i]).abs() < 1e-8, "seed {seed} step {step} state {i}");
            }
            for (got, want) in filter.cov.into_iter().zip([full.p[1][1], full.p[1][3], full.p[3][3]]) {
                assert!((got - want).abs() <= 1e-9 * want.abs(), "seed {seed} step {step}: {got} {want}");
            }
        }
    }

    #[test]
    fn follows_a_moving_ball() {
        let velocity = Vec2::new(3000.0, -1500.0);
        let at = |time: Timestamp| velocity * (time - T0).as_secs_f32();
        let mut filter = PositionFilter::new(Vec2::ZERO, Vec2::ZERO, 1000.0, 1000.0, T0);
        let mut time = T0;
        for _ in 0..200 {
            time += Duration::from_millis(10);
            filter.predict(time, 0.1);
            filter.correct(at(time), 100.0);
        }
        assert!(filter.position().distance(at(time)) < 0.1);
        assert!(filter.velocity().distance(velocity) < 0.1);
        let later = time + Duration::from_millis(100);
        assert!(filter.position_at(later).distance(at(later)) < 0.2);
        assert!(filter.pos_std() < 10.0, "better than one measurement");
    }

    #[test]
    fn time_never_runs_backwards_or_far_ahead() {
        let mut filter = PositionFilter::new(Vec2::ONE, Vec2::X * 100.0, 1.0, 1.0, T0);
        let before = filter;
        filter.predict(T0, 0.1);
        filter.predict(T0 - Duration::from_secs(1), 0.1);
        assert_eq!(filter, before);
        assert_eq!(filter.position_at(T0 + Duration::from_secs(1)), Vec2::new(101.0, 1.0));
        assert_eq!(filter.position_at(T0 - Duration::from_millis(500)), Vec2::new(-49.0, 1.0));
        assert_eq!(filter.position_at(T0 + Duration::from_millis(1001)), Vec2::ONE);
        // TyrSharp has that limit for the position only, so a lost robot would stand still
        // and go on turning.
        let turning = HeadingFilter::new(Angle::ZERO, 2.0, 1.0, 1.0, T0);
        assert_eq!(turning.heading_at(T0 + Duration::from_millis(1001)), Angle::ZERO);
    }

    #[test]
    fn heading_takes_the_short_way_from_the_first_measurement() {
        // A robot turning slowly passes from one camera to the next near ±180°: the filter
        // starts from the merged heading and the first measurement is on the other side.
        // TyrSharp only counts turns between two measurements, so it sees a step of -358°.
        let mut filter = HeadingFilter::new(Angle::from_deg(179.0), 0.1, 100.0, 100.0, T0);
        filter.predict(T0 + Duration::from_millis(10), 0.1);
        filter.correct(Angle::from_deg(-179.0), 2.0);
        assert!(filter.heading().distance(Angle::from_deg(-179.0)) < 0.01, "{}", filter.heading());
        // The two degrees barely change the rate. A step of -358° makes it -0.88 rad/s.
        assert!((filter.rate() - 0.1).abs() < 0.02, "{}", filter.rate());
    }

    #[test]
    fn heading_follows_a_spin_through_many_turns() {
        for rate in [-12.0f64, 12.0] {
            let at = |time: Timestamp| Angle::from_rad(wrap((time - T0).as_secs_f64() * rate) as f32);
            let mut filter = HeadingFilter::new(Angle::ZERO, 0.0, 100.0, 100.0, T0);
            let mut time = T0;
            for step in 0..100_000 {
                time += Duration::from_millis(13);
                filter.predict(time, 0.1);
                filter.correct(at(time), 2.0);
                if step > 200 {
                    assert!(filter.heading().distance(at(time)) < 1e-3, "{rate} step {step}");
                }
            }
            assert!((filter.rate() as f64 - rate).abs() < 1e-3);
            let later = time + Duration::from_millis(300);
            assert!(filter.heading_at(later).distance(at(later)) < 1e-3);
        }
    }

    #[test]
    fn reset_covariance_trusts_the_next_measurements() {
        // A ball bounces off a robot: 3 m/s one way, then 1 m/s back.
        let speed_after_bounce = |reset: Option<(f64, f64)>| {
            let mut filter = PositionFilter::new(Vec2::ZERO, Vec2::X * 3000.0, 1000.0, 1000.0, T0);
            let mut x = 0.0;
            for frame in 1..=110 {
                if let (101, Some((pos_variance, vel_variance))) = (frame, reset) {
                    filter.reset_covariance(pos_variance, vel_variance);
                    assert!((filter.velocity().x - 3000.0).abs() < 1.0, "the state stays");
                }
                x += if frame <= 100 { 30.0 } else { -10.0 };
                filter.predict(T0 + Duration::from_millis(10) * frame, 0.1);
                filter.correct(Vec2::X * x, 100.0);
            }
            filter.velocity().x
        };
        let speed = speed_after_bounce(Some((1e3, 1e6)));
        assert!((speed + 1000.0).abs() < 100.0, "{speed}");
        // Neither no reset nor TyrSharp's number without its square is enough.
        for reset in [None, Some((1e3, 1e3))] {
            let speed = speed_after_bounce(reset);
            assert!(speed > -600.0, "{reset:?}: {speed}");
        }

        let mut filter = PositionFilter::new(Vec2::ZERO, Vec2::ZERO, 1.0, 1.0, T0);
        filter.reset_covariance(1e4, 1e6);
        assert_eq!((filter.pos_std(), filter.vel_std()), (1e2, 1e3));
        filter.set_velocity(Vec2::Y * 500.0);
        assert_eq!(filter.velocity(), Vec2::Y * 500.0);
    }

    #[test]
    fn unusable_measurements_are_skipped() {
        let mut filter = PositionFilter::new(Vec2::ZERO, Vec2::X, 1000.0, 1000.0, T0);
        filter.predict(T0 + Duration::from_millis(10), 0.1);
        let before = filter;
        for bad in [Vec2::new(f32::NAN, 1.0), Vec2::new(1.0, f32::INFINITY)] {
            filter.correct(bad, 100.0);
            assert_eq!(filter, before, "{bad}");
        }
        for variance in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            filter.correct(Vec2::ONE, variance);
            assert_eq!(filter, before, "{variance}");
        }
        filter.correct(Vec2::ONE, 100.0);
        assert!(filter.position().distance(Vec2::ONE) < 0.2);

        let mut turning = HeadingFilter::new(Angle::ZERO, 0.0, 1.0, 1.0, T0);
        let before = turning;
        for variance in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            turning.correct(Angle::from_deg(5.0), variance);
            assert_eq!(turning, before, "{variance}");
        }
    }

    #[test]
    fn variances_stay_positive_when_the_time_step_varies_wildly() {
        let seed = 17;
        let mut rng = Rng::new(seed);
        let mut filter = PositionFilter::new(Vec2::ZERO, Vec2::ZERO, 1000.0, 1000.0, T0);
        let mut time = T0;
        for step in 0..100_000 {
            // From 1 ns to 2 s, as many short steps as long ones.
            time += Duration::from_nanos(2e9f64.powf(rng.f64()) as i64);
            filter.predict(time, 0.1);
            filter.correct(rng.in_circle(Vec2::ZERO, 5.0), 20.0);
            let [pp, _, vv] = filter.cov;
            assert!(pp > 0.0 && vv >= 0.0, "seed {seed} step {step}: {:?}", filter.cov);
        }
        assert!(filter.position().is_finite() && filter.velocity().is_finite());
    }
}
