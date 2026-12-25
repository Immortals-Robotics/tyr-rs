//! Fitting a line to a ball's path.

use glam::{DVec2, Vec2};

/// Below this total squared distance from the mean, in mm², the points are one point.
const MIN_SPREAD: f64 = 1e-3;

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct LineFit {
    /// The mean of the points, which lies on the line.
    pub center: Vec2,
    /// Unit vector along the line, pointing from the first point towards the last.
    pub direction: Vec2,
}

/// The line with the smallest sum of squared distances to `points` (orthogonal regression).
///
/// Fitting `y = m x + b` instead would measure errors along y only: it treats x as exact,
/// flattens steep lines and has no answer for a vertical one.
///
/// `None` when the points do not have a direction: fewer than two, all in one place, spread
/// evenly around, or ending where they began. Noise has a direction too: the positions of a
/// ball that stands still give an arbitrary one, so check first that it has travelled.
pub fn fit_line(points: impl Iterator<Item = Vec2> + Clone) -> Option<LineFit> {
    let first = points.clone().next()?.as_dvec2();
    let (mut sum, mut last, mut count) = (DVec2::ZERO, first, 0.0);
    for point in points.clone() {
        last = point.as_dvec2();
        sum += last;
        count += 1.0;
    }
    let mean = sum / count;

    let (mut xx, mut xy, mut yy) = (0.0, 0.0, 0.0);
    for point in points {
        let d = point.as_dvec2() - mean;
        xx += d.x * d.x;
        xy += d.x * d.y;
        yy += d.y * d.y;
    }
    let spread = xx + yy;

    // The direction is the eigenvector of [xx xy; xy yy] for its larger eigenvalue,
    // spread / 2 + radius. Twice `radius` is the gap between the two eigenvalues.
    let half_difference = 0.5 * (xx - yy);
    let radius = (half_difference * half_difference + xy * xy).sqrt();
    // Written so that NaN is refused too.
    let has_direction = spread > MIN_SPREAD && radius > 1e-9 * spread;
    if !has_direction {
        return None;
    }
    // Of the two ways to write that eigenvector, the one that does not cancel.
    let direction = if half_difference >= 0.0 {
        DVec2::new(half_difference + radius, xy)
    } else {
        DVec2::new(xy, radius - half_difference)
    };

    let along = direction.dot(last - first);
    if along == 0.0 {
        return None;
    }
    let direction = (direction * along.signum()).normalize();
    Some(LineFit { center: mean.as_vec2(), direction: direction.as_vec2() })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Angle;
    use crate::rng::Rng;

    fn fit(points: &[Vec2]) -> Option<LineFit> {
        fit_line(points.iter().copied())
    }

    /// Samples every 20 mm along `direction`, each up to `noise` mm off on both axes.
    fn path(rng: &mut Rng, start: Vec2, direction: Angle, noise: f32) -> Vec<Vec2> {
        (0..30)
            .map(|i| {
                start
                    + direction.to_vec() * (i as f32 * 20.0)
                    + rng.in_rect(Vec2::splat(-noise), Vec2::splat(noise))
            })
            .collect()
    }

    #[test]
    fn finds_every_direction() {
        let seed = 21;
        let mut rng = Rng::new(seed);
        for deg in -180..180 {
            let direction = Angle::from_deg(deg as f32);
            let start = Vec2::new(4000.0, -2500.0);
            let exact = fit(&path(&mut rng, start, direction, 0.0)).unwrap();
            assert!(Angle::from_vec(exact.direction).distance(direction) < 1e-5, "{deg}: {exact:?}");
            assert!(exact.center.distance(start + direction.to_vec() * 290.0) < 0.01);

            let noisy = fit(&path(&mut rng, start, direction, 5.0)).unwrap();
            let error = Angle::from_vec(noisy.direction).distance(direction).to_degrees();
            assert!(error < 1.2, "seed {seed}, {deg}°: off by {error}°");
        }
    }

    /// TyrSharp's `BallHelpers.GetKickDirectionByRegressionLine`.
    fn direction_from_y_on_x(points: &[Vec2]) -> Vec2 {
        let mean = points.iter().copied().sum::<Vec2>() / points.len() as f32;
        let xx: f32 = points.iter().map(|p| (p.x - mean.x).powi(2)).sum();
        let xy: f32 = points.iter().map(|p| (p.x - mean.x) * (p.y - mean.y)).sum();
        let dx = points[points.len() - 1].x - points[0].x;
        Vec2::new(dx, xy / xx * dx).normalize()
    }

    #[test]
    fn a_kick_along_y_is_as_good_as_one_along_x() {
        let seed = 5;
        let mut rng = Rng::new(seed);
        let up = Angle::QUARTER_TURN;
        let (mut worst, mut worst_y_on_x) = (0.0f32, 0.0f32);
        for _ in 0..200 {
            let points = path(&mut rng, Vec2::new(1000.0, 0.0), up, 2.0);
            let error = |direction| Angle::from_vec(direction).distance(up).to_degrees();
            worst = worst.max(error(fit(&points).unwrap().direction));
            worst_y_on_x = worst_y_on_x.max(error(direction_from_y_on_x(&points)));
        }
        assert!(worst < 0.5, "seed {seed}: off by {worst}°");
        assert!(worst_y_on_x > 90.0, "the C# fit was expected to fail, but was off by {worst_y_on_x}°");
    }

    #[test]
    fn refuses_points_without_a_direction() {
        let p = Vec2::new(100.0, 200.0);
        assert_eq!(fit(&[]), None);
        assert_eq!(fit(&[p]), None);
        assert_eq!(fit(&[p; 10]), None);
        // TyrSharp answers +x for a square.
        assert_eq!(fit(&[p, p + Vec2::X * 9.0, p + Vec2::splat(9.0), p + Vec2::Y * 9.0]), None);
        assert_eq!(fit(&[p, p + Vec2::X * 9.0, p]), None);
        assert_eq!(fit(&[p, Vec2::NAN]), None);
        let two = fit(&[p, p - Vec2::Y]).unwrap();
        assert_eq!((two.center, two.direction), (p - Vec2::Y * 0.5, -Vec2::Y));
    }
}
