//! Medians, which ignore outliers where a mean would follow them.

use glam::Vec2;

use crate::angle::Angle;
use crate::containers::Ring;

/// The middle value, or the upper of the two middle ones: always one of `values`, never a
/// value between them that nobody measured. Reorders `values`. `None` when there are none.
pub fn median(values: &mut [f32]) -> Option<f32> {
    if values.is_empty() {
        return None;
    }
    let (_, middle, _) = values.select_nth_unstable_by(values.len() / 2, f32::total_cmp);
    Some(*middle)
}

/// The median direction. The samples are ordered by the turn from their mean direction, so
/// neither the ±180° seam nor an outlier decides where the circle is cut. Of two middle ones
/// it is the counter-clockwise one.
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
        assert_eq!(median(&mut [4.0, 1.0]), Some(4.0), "the upper of two");
        let seed = 9;
        let mut rng = Rng::new(seed);
        for case in 0..500 {
            // Few distinct values, so ties are common.
            let mut values: Vec<f32> = (0..1 + case % 12).map(|_| rng.below(6) as f32 - 3.0).collect();
            let mut sorted = values.clone();
            sorted.sort_by(f32::total_cmp);
            assert_eq!(
                median(&mut values),
                Some(sorted[sorted.len() / 2]),
                "seed {seed} case {case}: {sorted:?}"
            );
        }
    }

    #[test]
    fn flickering_between_two_gaps_never_gives_the_blocker_between_them() {
        let mut samples = [-30.0, 30.0].repeat(5);
        for _ in 0..2 {
            let got = degrees(&samples).unwrap();
            assert!((got - 30.0).abs() < 1e-4, "{got}");
            samples.reverse();
        }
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
        near(degrees(&[-178.0, 178.0]), -178.0);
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
