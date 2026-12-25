//! Seeded random streams, one per concern, so changing one feature's use of
//! randomness never perturbs another's.

use base::rng::Rng;

/// All random streams used by the core.
#[derive(Debug, Clone)]
pub struct Rngs {
    /// Gaussian measurement noise (positions, angles, area).
    pub vision_noise: Rng,
    /// Detection dropouts, spurious detections, occlusion sampling jitter.
    pub vision_dropout: Rng,
    /// Robot command / response loss (used by the net layer through the world).
    pub packet_loss: Rng,
    /// Ordering shuffles (multiple balls in one frame).
    pub shuffle: Rng,
    /// Physics imperfections: kick direction/speed error, per-robot dribbler draws.
    pub physics: Rng,
    /// Static per-camera calibration warps and phases (drawn once per camera rig).
    pub calibration: Rng,
}

impl Rngs {
    /// Every stream from one seed, each independent of the others.
    pub fn from_seed(seed: u64) -> Self {
        // `Rng::stream(seed, n)` is also what job `n` of a planner gets. A simulator that runs
        // in the stack's process on the stack's seed must not draw the planner's numbers.
        const SIMULATOR: u64 = 0x5349_4d55_4c41_5445;
        let mk = |stream| Rng::stream(seed ^ SIMULATOR, stream);
        Self {
            vision_noise: mk(1),
            vision_dropout: mk(2),
            packet_loss: mk(3),
            shuffle: mk(4),
            physics: mk(5),
            calibration: mk(6),
        }
    }
}

/// Draw a standard normal sample (Box-Muller, deterministic given the stream).
///
/// Consumes exactly two uniforms per call (plus retries for the degenerate
/// `u1 == 0` draw, which cannot happen in practice), so a given stream always
/// produces the same sequence for the same sequence of calls.
pub fn normal(rng: &mut Rng, stddev: f64) -> f64 {
    if stddev <= 0.0 {
        return 0.0;
    }
    // `f64()` is in [0, 1); reject 0 so `ln` stays finite.
    let mut u1 = rng.f64();
    while u1 <= f64::MIN_POSITIVE {
        u1 = rng.f64();
    }
    let u2 = rng.f64();
    let r = (-2.0 * u1.ln()).sqrt();
    r * (std::f64::consts::TAU * u2).cos() * stddev
}

/// Draw a 2D vector of independent normal samples (x first, then y).
pub fn normal_vec2(rng: &mut Rng, stddev: f64) -> crate::types::Vec2 {
    let x = normal(rng, stddev);
    let y = normal(rng, stddev);
    crate::types::Vec2::new(x, y)
}

/// Draw a uniform sample from `[lo, hi)`. Returns `lo` for an empty or
/// degenerate range, and consumes exactly one uniform per call.
pub fn uniform(rng: &mut Rng, lo: f64, hi: f64) -> f64 {
    if lo.is_nan() || hi.is_nan() || hi <= lo {
        return lo;
    }
    lo + rng.f64() * (hi - lo)
}

/// Draw a unit vector with a uniformly distributed direction.
pub fn unit_vec2(rng: &mut Rng) -> crate::types::Vec2 {
    let a = uniform(rng, 0.0, std::f64::consts::TAU);
    crate::types::Vec2::new(a.cos(), a.sin())
}

/// Bernoulli trial with probability `p` (clamped to 0..=1).
pub fn chance(rng: &mut Rng, p: f64) -> bool {
    if p <= 0.0 {
        return false;
    }
    if p >= 1.0 {
        return true;
    }
    rng.f64() < p
}

/// In-place Fisher-Yates shuffle driven by a seeded stream.
pub fn shuffle<T>(rng: &mut Rng, items: &mut [T]) {
    if items.len() < 2 {
        return;
    }
    for i in (1..items.len()).rev() {
        let j = rng.below(i as u32 + 1) as usize;
        items.swap(i, j);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rng_normal_matches_requested_moments() {
        let mut rngs = Rngs::from_seed(7);
        let stddev = 0.0137;
        const N: usize = 100_000;
        let mut sum = 0.0;
        let mut sum_sq = 0.0;
        for _ in 0..N {
            let x = normal(&mut rngs.vision_noise, stddev);
            sum += x;
            sum_sq += x * x;
        }
        let mean = sum / N as f64;
        let var = sum_sq / N as f64 - mean * mean;
        let sd = var.sqrt();
        // Mean is 0; compare against the scale of the distribution.
        assert!(mean.abs() < 0.02 * stddev, "mean {mean} too large for sd {stddev}");
        assert!((sd / stddev - 1.0).abs() < 0.02, "sample stddev {sd} not within 2% of {stddev}");
    }

    #[test]
    fn rng_normal_is_deterministic_and_zero_for_zero_stddev() {
        let a: Vec<f64> = {
            let mut r = Rngs::from_seed(3);
            (0..8).map(|_| normal(&mut r.vision_noise, 1.0)).collect()
        };
        let b: Vec<f64> = {
            let mut r = Rngs::from_seed(3);
            (0..8).map(|_| normal(&mut r.vision_noise, 1.0)).collect()
        };
        assert_eq!(a, b);
        let mut r = Rngs::from_seed(3);
        assert_eq!(normal(&mut r.vision_noise, 0.0), 0.0);
    }

    #[test]
    fn rng_streams_are_independent() {
        let mut r = Rngs::from_seed(11);
        let a = normal(&mut r.vision_noise, 1.0);
        let mut r2 = Rngs::from_seed(11);
        // Consuming the dropout stream must not perturb the noise stream.
        let _ = chance(&mut r2.vision_dropout, 0.5);
        let b = normal(&mut r2.vision_noise, 1.0);
        assert_eq!(a, b);
    }

    #[test]
    fn rng_chance_edges() {
        let mut r = Rngs::from_seed(1);
        assert!(!chance(&mut r.vision_dropout, 0.0));
        assert!(chance(&mut r.vision_dropout, 1.0));
    }

    #[test]
    fn rng_uniform_stays_in_range() {
        let mut r = Rngs::from_seed(9);
        for _ in 0..1000 {
            let x = uniform(&mut r.calibration, -2.0, 5.0);
            assert!((-2.0..5.0).contains(&x), "{x} out of range");
        }
        // Degenerate ranges return the lower bound instead of panicking.
        assert_eq!(uniform(&mut r.calibration, 1.0, 1.0), 1.0);
        assert_eq!(uniform(&mut r.calibration, 2.0, 1.0), 2.0);
        // Unit vectors are unit length and spread over the circle.
        let mut sum = crate::types::Vec2::ZERO;
        for _ in 0..2000 {
            let v = unit_vec2(&mut r.calibration);
            assert!((v.length() - 1.0).abs() < 1e-12);
            sum += v;
        }
        assert!((sum / 2000.0).length() < 0.1, "direction is not biased");
    }

    #[test]
    fn rng_shuffle_is_a_permutation() {
        let mut r = Rngs::from_seed(5);
        let mut v: Vec<u32> = (0..16).collect();
        shuffle(&mut r.shuffle, &mut v);
        let mut sorted = v.clone();
        sorted.sort_unstable();
        assert_eq!(sorted, (0..16).collect::<Vec<_>>());
    }
}
