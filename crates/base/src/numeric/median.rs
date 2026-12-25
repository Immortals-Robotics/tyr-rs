//! Medians, which ignore outliers where a mean would follow them.

use glam::Vec2;

use crate::angle::Angle;
use crate::containers::Ring;

/// The middle value, or the mean of the two middle ones. Reorders `values`.
/// `None` when there are none.
pub fn median(values: &mut [f32]) -> Option<f32> {
    let middle = values.len() / 2;
    let odd = !values.len().is_multiple_of(2);
    if values.is_empty() {
        return None;
    }
    let (lower, upper, _) = values.select_nth_unstable_by(middle, f32::total_cmp);
    if odd {
        return Some(*upper);
    }
    let below = lower.iter().copied().max_by(f32::total_cmp)?;
    Some((below + *upper) * 0.5)
}

/// The median direction. The samples are ordered by the turn from their mean direction, so
/// neither the ±180° seam nor an outlier decides where the circle is cut.
pub fn median_angle<const N: usize>(samples: &Ring<Angle, N>) -> Option<Angle> {
    let sum: Vec2 = samples.iter().map(|angle| angle.to_vec()).sum();
    let mean = Angle::from_vec(sum);
    let mut turns = [0.0; N];
    for (turn, sample) in turns.iter_mut().zip(samples.iter()) {
        *turn = (*sample - mean).rad();
    }
    Some(mean + Angle::from_rad(median(&mut turns[..samples.len()])?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rng::Rng;

    fn degrees(samples: &[f32]) -> Option<f32> {
        let mut ring: Ring<Angle, 10> = Ring::new();
        for deg in samples {
            ring.push(Angle::from_deg(*deg));
        }
        median_angle(&ring).map(Angle::deg)
    }

    #[test]
    fn median_agrees_with_sorting() {
        assert_eq!(median(&mut []), None);
        assert_eq!(median(&mut [4.0]), Some(4.0));
        assert_eq!(median(&mut [4.0, 1.0]), Some(2.5));
        let seed = 9;
        let mut rng = Rng::new(seed);
        for case in 0..500 {
            // Few distinct values, so ties are common.
            let mut values: Vec<f32> = (0..1 + case % 12).map(|_| rng.below(6) as f32 - 3.0).collect();
            let mut sorted = values.clone();
            sorted.sort_by(f32::total_cmp);
            let (a, b) = (sorted[(sorted.len() - 1) / 2], sorted[sorted.len() / 2]);
            assert_eq!(median(&mut values), Some((a + b) / 2.0), "seed {seed} case {case}: {sorted:?}");
        }
    }

    #[test]
    fn median_is_symmetric() {
        // TyrSharp takes the upper of the two middle values, so mirrored samples do not give
        // the mirrored median: it answers 3 and then -2.
        assert_eq!(median(&mut [1.0, 2.0, 3.0, 9.0]), Some(2.5));
        assert_eq!(median(&mut [-1.0, -2.0, -3.0, -9.0]), Some(-2.5));
    }

    #[test]
    fn angles_across_the_seam() {
        assert_eq!(degrees(&[]), None);
        let near = |got: Option<f32>, want: f32| {
            let got = got.unwrap();
            assert!(Angle::from_deg(got).distance(Angle::from_deg(want)) < 1e-4, "{got} instead of {want}");
        };
        near(degrees(&[30.0]), 30.0);
        near(degrees(&[178.0, -179.0, 179.0]), 179.0);
        near(degrees(&[-178.0, 178.0]), 180.0);
        // Only the last ten count.
        near(degrees(&[90.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0]), 1.0);
    }

    #[test]
    fn one_opposite_outlier_changes_nothing() {
        // TyrSharp cuts the circle opposite the newest sample. Here that cut goes through the
        // cluster, half of it moves to the far end, and the outlier becomes the median.
        let samples = [-2.0, 1.0, -1.0, 2.0, -1.5, 1.5, 180.0];
        for shift in 0..samples.len() {
            let mut rotated = samples;
            rotated.rotate_left(shift);
            let got = degrees(&rotated).unwrap();
            assert!(got.abs() < 1.6, "{got} from {rotated:?}");
        }
    }
}
