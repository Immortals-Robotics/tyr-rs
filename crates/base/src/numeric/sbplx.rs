//! Subplex minimisation of a function of three unknowns, without derivatives or bounds.
//!
//! A port of `sbplx.c` and `nldrmd.c` from NLopt 2.9.1, reduced to three unknowns, where
//! the subspace search always yields a two-dimensional and then a one-dimensional
//! Nelder-Mead run. It visits the same points as NLopt and returns the same bits, as long
//! as the function never returns NaN: NLopt then orders its simplex by memory address. That
//! matters: most fits stop at the evaluation cap, so the path decides the answer. Do not
//! reorder the arithmetic.
//!
//! Subplex is due to T. Rowan, "Functional Stability Analysis of Numerical Algorithms",
//! 1990. The notice of the code this is derived from:
//!
//! Copyright (c) 2007-2014 Massachusetts Institute of Technology
//!
//! Permission is hereby granted, free of charge, to any person obtaining
//! a copy of this software and associated documentation files (the
//! "Software"), to deal in the Software without restriction, including
//! without limitation the rights to use, copy, modify, merge, publish,
//! distribute, sublicense, and/or sell copies of the Software, and to
//! permit persons to whom the Software is furnished to do so, subject to
//! the following conditions:
//!
//! The above copyright notice and this permission notice shall be
//! included in all copies or substantial portions of the Software.
//!
//! THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND,
//! EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF
//! MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND
//! NONINFRINGEMENT. IN NO EVENT SHALL THE AUTHORS OR COPYRIGHT HOLDERS BE
//! LIABLE FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION
//! OF CONTRACT, TORT OR OTHERWISE, ARISING FROM, OUT OF OR IN CONNECTION
//! WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE.

/// A Nelder-Mead run ends when its simplex has shrunk by this factor.
const PSI: f64 = 0.25;
/// The step changes by at most this factor, either way, between rounds.
const OMEGA: f64 = 0.1;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Stop {
    /// Neither the point nor the step moves by more than the relative tolerance any more.
    Converged,
    /// The evaluation cap was reached. The result is the best point seen, and usable.
    MaxEvals,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Minimum {
    pub x: [f64; 3],
    pub value: f64,
    pub evals: u32,
    pub stop: Stop,
}

/// Minimises `f` from `start`.
///
/// `step` is the first distance to try along every axis and must not be zero. `xtol_rel` is
/// relative to the size of `x`. `f` is called at least once and at most `max_evals` times.
/// `f` must not return NaN: where it has no value it must return `f64::INFINITY`. At `start`
/// NaN would be the result, because nothing compares as better; later on it is never adopted
/// but the path is no longer NLopt's.
pub fn minimize(
    start: [f64; 3],
    step: f64,
    xtol_rel: f64,
    max_evals: u32,
    mut f: impl FnMut(&[f64; 3]) -> f64,
) -> Minimum {
    let value = f(&start);
    let mut search = Search { f, x: start, value, evals: 1, max_evals };
    let stop = if max_evals <= 1 { Stop::MaxEvals } else { search.run([step; 3], xtol_rel) };
    Minimum { x: search.x, value: search.value, evals: search.evals, stop }
}

struct Search<F> {
    f: F,
    /// The best point so far and its value.
    x: [f64; 3],
    value: f64,
    evals: u32,
    max_evals: u32,
}

impl<F: FnMut(&[f64; 3]) -> f64> Search<F> {
    fn run(&mut self, mut step: [f64; 3], xtol_rel: f64) -> Stop {
        let mut dx = [0.0f64; 3];
        loop {
            let previous = self.x;
            // The two axes with the most progress first, then the third alone.
            let mut axes = [0, 1, 2];
            axes.sort_by(|&a, &b| dx[b].abs().total_cmp(&dx[a].abs()));
            for subspace in [&axes[..2], &axes[2..]] {
                if let Err(stop) = self.nelder_mead(subspace, &step) {
                    return stop;
                }
            }

            for i in 0..3 {
                dx[i] = self.x[i] - previous[i];
            }
            let moved = l1(&dx);
            // The step counts too: with a large one a round can fail to move at all.
            let step_is_small = (0..3).all(|i| {
                let reach = step[i].abs() * PSI;
                reach <= 0.0 || reach <= xtol_rel * self.x[i].abs()
            });
            if moved < xtol_rel * l1(&self.x) && step_is_small {
                return Stop::Converged;
            }

            let scale = (moved / l1(&step)).clamp(OMEGA, 1.0 / OMEGA);
            for i in 0..3 {
                let next = step[i] * scale;
                step[i] = if dx[i] == 0.0 { -next } else { next.copysign(dx[i]) };
            }
        }
    }

    /// Evaluates `f` and keeps the best point. `Err` when that used up the evaluations.
    fn eval(&mut self, point: &[f64; 3]) -> Result<f64, Stop> {
        let value = (self.f)(point);
        self.evals += 1;
        if value <= self.value {
            self.value = value;
            self.x = *point;
        }
        if self.evals >= self.max_evals { Err(Stop::MaxEvals) } else { Ok(value) }
    }

    /// One Nelder-Mead run over `axes` from the best point. `Err` ends the whole search.
    fn nelder_mead(&mut self, axes: &[usize], step: &[f64; 3]) -> Result<(), Stop> {
        let n = axes.len();
        // Whole points, of which only the coordinates in `axes` ever change.
        let mut points = [self.x; 3];
        let mut values = [self.value; 3];
        for (i, &axis) in axes.iter().enumerate() {
            // NLopt starts each corner from the best point so far, not from the first one.
            points[i + 1] = self.x;
            points[i + 1][axis] += step[axis];
            if coincide(points[i + 1][axis], self.x[axis]) {
                return Err(Stop::Converged);
            }
            values[i + 1] = self.eval(&points[i + 1])?;
        }

        let mut first_diameter = 0.0;
        loop {
            // Among equal values the first point is the lowest and the last the highest, as
            // in NLopt's tree.
            let (mut low, mut high) = (0, 0);
            for i in 1..=n {
                if values[i] < values[low] {
                    low = i;
                }
                if values[i] >= values[high] {
                    high = i;
                }
            }
            let mut second_highest = f64::NEG_INFINITY;
            let mut centroid = points[low];
            for &axis in axes {
                centroid[axis] = 0.0;
            }
            for i in (0..=n).filter(|&i| i != high) {
                second_highest = second_highest.max(values[i]);
                for &axis in axes {
                    centroid[axis] += points[i][axis];
                }
            }
            let mut diameter = 0.0;
            for &axis in axes {
                centroid[axis] *= 1.0 / n as f64;
                diameter += (points[low][axis] - points[high][axis]).abs();
            }
            if first_diameter == 0.0 {
                first_diameter = diameter;
            }
            if diameter < PSI * first_diameter {
                return Ok(());
            }

            let Some(reflected) = reflect(axes, &centroid, 1.0, &points[high]) else { return Ok(()) };
            let value = self.eval(&reflected)?;
            if value < values[low] {
                let Some(expanded) = reflect(axes, &centroid, 2.0, &points[high]) else { return Ok(()) };
                let expanded_value = self.eval(&expanded)?;
                (points[high], values[high]) =
                    if expanded_value >= value { (reflected, value) } else { (expanded, expanded_value) };
            } else if value < second_highest {
                (points[high], values[high]) = (reflected, value);
            } else {
                let scale = if values[high] <= value { -0.5 } else { 0.5 };
                let Some(contracted) = reflect(axes, &centroid, scale, &points[high]) else { return Ok(()) };
                let contracted_value = self.eval(&contracted)?;
                if contracted_value < value && contracted_value < values[high] {
                    (points[high], values[high]) = (contracted, contracted_value);
                } else {
                    // Nothing helped: shrink the simplex towards its lowest point.
                    let lowest = points[low];
                    for i in (0..=n).filter(|&i| i != low) {
                        let Some(shrunk) = reflect(axes, &lowest, -0.5, &points[i]) else { return Ok(()) };
                        points[i] = shrunk;
                        values[i] = self.eval(&shrunk)?;
                    }
                }
            }
        }
    }
}

fn l1(v: &[f64; 3]) -> f64 {
    v[0].abs() + v[1].abs() + v[2].abs()
}

/// Equal up to rounding.
fn coincide(a: f64, b: f64) -> bool {
    (a - b).abs() <= 1e-13 * (a.abs() + b.abs())
}

/// `center + scale * (center - point)` along `axes`. `None` when that is `center` or `point`
/// again, so the simplex has collapsed.
fn reflect(axes: &[usize], center: &[f64; 3], scale: f64, point: &[f64; 3]) -> Option<[f64; 3]> {
    let mut out = *point;
    let (mut is_center, mut is_point) = (true, true);
    for &axis in axes {
        out[axis] = center[axis] + scale * (center[axis] - point[axis]);
        is_center &= coincide(out[axis], center[axis]);
        is_point &= coincide(out[axis], point[axis]);
    }
    if is_center || is_point { None } else { Some(out) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hash::Fnv;
    use crate::rng::Rng;

    /// A fit of the kind vision does: position and speed of a kick of known direction, from
    /// noisy samples. Only exactly rounded operations, so the result is the same everywhere.
    struct Kick {
        /// Time, x, y.
        samples: Vec<[f64; 3]>,
        start: [f64; 3],
    }

    fn model([x, y, speed]: &[f64; 3], t: f64) -> [f64; 2] {
        // Slides at 3000 mm/s² until a third of the speed is lost, then rolls at 260 mm/s².
        let slide = t.min(speed / 9000.0);
        let roll = (t - slide).min(speed / 390.0);
        let travel = speed * slide - 1500.0 * slide * slide + speed * roll / 1.5 - 130.0 * roll * roll;
        [x + 0.6 * travel, y - 0.8 * travel]
    }

    impl Kick {
        fn random(rng: &mut Rng, count: usize) -> Self {
            let mut between = |lo: f64, hi: f64| lo + (hi - lo) * rng.f64();
            let truth = [between(-4000.0, 4000.0), between(-3000.0, 3000.0), between(500.0, 6500.0)];
            let samples = (0..count)
                .map(|i| {
                    let t = i as f64 * 0.0125;
                    let [x, y] = model(&truth, t);
                    [t, x + between(-4.0, 4.0), y + between(-4.0, 4.0)]
                })
                .collect();
            let start = [
                truth[0] + between(-60.0, 60.0),
                truth[1] + between(-60.0, 60.0),
                truth[2] * between(0.8, 1.2),
            ];
            Self { samples, start }
        }

        /// The mean distance between model and samples.
        fn cost(&self, x: &[f64; 3]) -> f64 {
            let distance = |[t, sx, sy]: &[f64; 3]| {
                let [mx, my] = model(x, *t);
                ((mx - sx) * (mx - sx) + (my - sy) * (my - sy)).sqrt()
            };
            self.samples.iter().map(distance).sum::<f64>() / self.samples.len() as f64
        }
    }

    /// One hash over the answers to 1000 fits, down to the last bit.
    fn fingerprint(step: f64, max_evals: u32) -> (u64, u64) {
        let mut rng = Rng::new(2026);
        let (mut hash, mut total_evals) = (Fnv::new(), 0);
        for case in 0..1000 {
            let kick = Kick::random(&mut rng, 3 + case % 47);
            let best = minimize(kick.start, step, 1e-3, max_evals, |x| kick.cost(x));
            for number in [best.x[0], best.x[1], best.x[2], best.value] {
                hash.write(&number.to_bits().to_le_bytes());
            }
            hash.write(&best.evals.to_le_bytes());
            total_evals += best.evals as u64;
        }
        (hash.finish(), total_evals)
    }

    #[test]
    fn matches_nlopt_bit_for_bit() {
        // The same 1000 fits through NLopt 2.9.1 itself (LN_SBPLX, no bounds), with the caps
        // and steps vision uses and one where every fit converges.
        for (step, max_evals, hash, total_evals) in [
            (10.0, 20, 0xcfb8_e5ff_bd56_59d3, 20_000),
            (100.0, 50, 0xdf90_348a_7814_a450, 50_000),
            (100.0, 200, 0xc56d_17cb_79d7_4f07, 185_570),
            (100.0, 5000, 0x2906_2416_d81c_1122, 258_101),
        ] {
            assert_eq!(fingerprint(step, max_evals), (hash, total_evals), "step {step}, cap {max_evals}");
        }
    }

    #[test]
    fn finds_the_minimum_of_a_bowl() {
        let bowl = |x: &[f64; 3]| {
            let d = [x[0] - 300.0, x[1] + 200.0, x[2] - 5000.0];
            d[0] * d[0] + 3.0 * d[1] * d[1] + 0.5 * d[2] * d[2] + d[0] * d[1] + 7.0
        };
        let best = minimize([0.0; 3], 100.0, 1e-6, 10_000, bowl);
        assert_eq!(best.stop, Stop::Converged);
        for (got, want) in best.x.iter().zip([300.0, -200.0, 5000.0]) {
            assert!((got - want).abs() < 0.01, "{best:?}");
        }
        assert_eq!(best.value, bowl(&best.x));
    }

    #[test]
    fn always_ends_and_never_exceeds_the_cap() {
        for max_evals in [0, 1, 2, 3, 7, 20] {
            let mut calls = 0;
            let best = minimize([1.0, 2.0, 3.0], 10.0, 1e-3, max_evals, |x| {
                calls += 1;
                x[0].abs()
            });
            assert_eq!((best.evals, calls), (max_evals.max(1), max_evals.max(1)));
            assert_eq!(best.stop, Stop::MaxEvals);
            assert_eq!(best.value, best.x[0].abs());
        }
        // Functions and starts that give the search nothing to work with.
        let step_is_lost = minimize([1.0, 1.0, 1e17], 1.0, 1e-3, 5000, |_| 1.0);
        assert_eq!(step_is_lost.stop, Stop::Converged);
        let at_origin = minimize([0.0; 3], 1.0, 1e-3, 5000, |x| x[0].abs() + x[1].abs() + x[2].abs());
        assert_eq!(at_origin.x, [0.0; 3]);
        let undefined = minimize([1.0; 3], 1.0, 1e-3, 5000, |_| f64::NAN);
        assert_eq!(undefined.x, [1.0; 3]);
        assert!(undefined.value.is_nan());
    }
}
