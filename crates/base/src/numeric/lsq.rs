//! Linear least squares.

/// Finds the `x` that minimises `|A x - y|²`, taking the rows of `A` one at a time.
///
/// Each row is rotated into an upper triangular `R` (Givens QR), so nothing is stored per
/// row. It works on `A` itself; the normal equations would square the condition number,
/// which costs half the digits.
#[derive(Clone, Copy, Debug)]
pub struct LeastSquares<const N: usize> {
    r: [[f64; N]; N],
    /// The right-hand side under the same rotations.
    b: [f64; N],
}

impl<const N: usize> LeastSquares<N> {
    pub const fn new() -> Self {
        Self { r: [[0.0; N]; N], b: [0.0; N] }
    }

    /// Adds the equation `row · x = y`.
    pub fn add(&mut self, mut row: [f64; N], mut y: f64) {
        for i in 0..N {
            if row[i] == 0.0 {
                continue;
            }
            // Not `hypot`, whose last bit depends on the platform.
            let length = (self.r[i][i] * self.r[i][i] + row[i] * row[i]).sqrt();
            let (cos, sin) = (self.r[i][i] / length, row[i] / length);
            for j in i..N {
                let (p, q) = (self.r[i][j], row[j]);
                self.r[i][j] = cos * p + sin * q;
                row[j] = cos * q - sin * p;
            }
            let p = self.b[i];
            self.b[i] = cos * p + sin * y;
            y = cos * y - sin * p;
        }
    }

    /// The solution, or `None` when the rows do not determine every unknown: too few of
    /// them, or a column that is a combination of the others.
    pub fn solve(&self) -> Option<[f64; N]> {
        let mut x = self.b;
        for i in (0..N).rev() {
            // Rotations keep the length of a column of `A`, so this is that length. What is
            // left of the column on the diagonal is the part the earlier ones do not explain.
            let column = (0..=i).map(|k| self.r[k][i] * self.r[k][i]).sum::<f64>().sqrt();
            if self.r[i][i].abs() <= 1e-12 * column {
                return None;
            }
            for j in i + 1..N {
                x[i] -= self.r[i][j] * x[j];
            }
            x[i] /= self.r[i][i];
        }
        x.iter().all(|v| v.is_finite()).then_some(x)
    }
}

impl<const N: usize> Default for LeastSquares<N> {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rng::Rng;

    fn fit<const N: usize>(rows: &[([f64; N], f64)]) -> Option<[f64; N]> {
        let mut lsq = LeastSquares::new();
        for (row, y) in rows {
            lsq.add(*row, *y);
        }
        lsq.solve()
    }

    fn dot<const N: usize>(a: &[f64; N], b: &[f64; N]) -> f64 {
        (0..N).map(|i| a[i] * b[i]).sum()
    }

    /// At the minimum the residual is orthogonal to every column of `A`, and nowhere else.
    fn check_random_fits<const N: usize>(seed: u64) {
        let mut rng = Rng::new(seed);
        for case in 0..500 {
            let truth: [f64; N] = core::array::from_fn(|_| rng.f64() * 2000.0 - 1000.0);
            let rows: Vec<([f64; N], f64)> = (0..N + case % 40)
                .map(|_| {
                    // Columns of very different size, as in the chip fit.
                    let row = core::array::from_fn(|j| (rng.f64() - 0.5) * 10f64.powi(j as i32));
                    (row, dot(&row, &truth) + rng.f64() - 0.5)
                })
                .collect();
            let x = fit(&rows).unwrap();
            for column in 0..N {
                let (mut sum, mut scale) = (0.0, 0.0);
                for (row, y) in &rows {
                    let term = row[column] * (dot(row, &x) - y);
                    sum += term;
                    scale += (row[column] * y).abs();
                }
                assert!(sum.abs() <= 1e-10 * scale, "seed {seed} case {case} column {column}: {sum:e}");
            }
        }
    }

    #[test]
    fn residual_is_orthogonal_to_the_columns() {
        check_random_fits::<2>(1);
        check_random_fits::<3>(2);
        check_random_fits::<5>(3);
    }

    #[test]
    fn solves_exact_systems() {
        // y = 3 + 2t, unevenly sampled.
        let line = fit(&[([1.0, 0.0], 3.0), ([1.0, 1.0], 5.0), ([1.0, 4.0], 11.0)]).unwrap();
        assert!((line[0] - 3.0).abs() < 1e-13 && (line[1] - 2.0).abs() < 1e-13);
        // As many rows as unknowns, with zeros that make rotations degenerate.
        let x = fit(&[([0.0, 0.0, 2.0], 8.0), ([0.0, 5.0, 0.0], 5.0), ([1.0, 1.0, 1.0], 6.0)]).unwrap();
        for (got, want) in x.iter().zip([1.0, 1.0, 4.0]) {
            assert!((got - want).abs() < 1e-13, "{x:?}");
        }
    }

    #[test]
    fn refuses_what_the_rows_do_not_determine() {
        assert_eq!(fit::<2>(&[]), None);
        assert_eq!(fit(&[([1.0, 2.0], 3.0)]), None);
        assert_eq!(fit(&[([1.0, 0.0], 3.0); 5]), None);
        // Every sample at the same time: position and speed cannot be told apart.
        let t = 0.1;
        let rows: Vec<_> = (0..20).map(|i| ([1.0, t], 100.0 + (i as f64) * 0.1)).collect();
        assert_eq!(fit(&rows), None);
        assert_eq!(fit(&[([1.0, f64::NAN], 1.0), ([1.0, 2.0], 1.0), ([0.0, 1.0], 1.0)]), None);
    }
}
