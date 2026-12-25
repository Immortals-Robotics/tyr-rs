/// Asserts that two floats, both `f32` or both `f64`, differ by at most `tol`. NaN is close
/// to nothing, and an infinity only to itself. The tolerance is absolute, so choose it for the
/// size of the values: neighbouring `f32`s near 1e7 are 1 apart. Takes an optional message
/// like `assert!`.
///
/// ```
/// testkit::assert_close!(0.1_f32 + 0.2, 0.3, 1e-6);
/// testkit::assert_close!(2.0_f64.sqrt(), 1.414, 1e-3, "robot {}", 3);
/// ```
#[macro_export]
macro_rules! assert_close {
    ($a:expr, $b:expr, $tol:expr $(,)?) => {
        $crate::assert_close!($a, $b, $tol, "")
    };
    ($a:expr, $b:expr, $tol:expr, $($message:tt)+) => {{
        // The array gives all three one type, so literals take the type of the other side.
        let [a, b, tol] = [$a, $b, $tol];
        let max_diff = f64::from(tol);
        assert!(
            max_diff.is_finite() && max_diff >= 0.0,
            "the tolerance {} must be finite and not negative: {tol:?}",
            stringify!($tol),
        );
        let diff = (f64::from(a) - f64::from(b)).abs();
        // The equality covers infinities, whose difference is NaN.
        if !(a == b || diff <= max_diff) {
            panic!(
                "{} is not close to {}: {}\n  left: {a:?}\n right: {b:?}\n  diff: {diff:e}\n   tol: {tol:e}",
                stringify!($a),
                stringify!($b),
                format_args!($($message)+),
            );
        }
    }};
}

/// [`assert_close!`] for each pair of elements of two slices, arrays or vectors, which must
/// have the same length.
///
/// ```
/// testkit::assert_slice_close!([1.0_f32, 2.0], [1.0, 2.0001], 1e-3);
/// ```
#[macro_export]
macro_rules! assert_slice_close {
    ($a:expr, $b:expr, $tol:expr $(,)?) => {{
        let (a, b, tol) = (&$a[..], &$b[..], $tol);
        assert_eq!(a.len(), b.len(), "{} and {} differ in length", stringify!($a), stringify!($b));
        for (i, (&a, &b)) in a.iter().zip(b).enumerate() {
            $crate::assert_close!(a, b, tol, "{}[{i}] and {}[{i}]", stringify!($a), stringify!($b));
        }
    }};
}

#[cfg(test)]
mod tests {
    use std::panic::catch_unwind;

    fn message(f: fn()) -> String {
        *catch_unwind(f).expect_err("should panic").downcast::<String>().expect("a formatted message")
    }

    #[test]
    fn close_values_pass() {
        assert_close!(1.0_f32, 1.0, 0.0);
        assert_close!(1.0_f32, 1.5, 0.5);
        assert_close!(1.5, 1.0_f64, 0.5);
        assert_close!(-0.0_f32, 0.0, 0.0);
        assert_close!(f32::INFINITY, f32::INFINITY, 0.0);
        // Literals must take the type of the other operand, or this differs by 1.5e-9.
        assert_close!(0.1_f32, 0.1, 0.0);
        // The difference does not fit in an f32.
        assert_slice_close!([f32::MAX], [f32::MAX], 0.0);
        assert_slice_close!(Vec::<f32>::new(), [], 0.0);
        assert_slice_close!(vec![1.0_f64, 2.0], &[1.1, 1.9], 0.11);
    }

    #[test]
    fn far_values_and_nan_fail() {
        let failing: [fn(); 13] = [
            || assert_close!(1.0_f32, 1.6, 0.5),
            || assert_close!(1.6_f64, 1.0, 0.5),
            || assert_close!(f32::NAN, f32::NAN, 1.0),
            || assert_close!(f32::NAN, 0.0, f32::MAX),
            || assert_close!(1.0_f32, 2.0, f32::NAN),
            || assert_close!(f64::INFINITY, f64::NEG_INFINITY, 1.0),
            || assert_close!(f32::MAX, f32::MIN, f32::MAX),
            || assert_slice_close!([1.0_f32], [1.0, 2.0], 1.0),
            // A tolerance that makes the comparison meaningless.
            || assert_close!(f64::INFINITY, f64::NEG_INFINITY, f64::INFINITY),
            || assert_close!(f32::INFINITY, 1.0, f32::INFINITY),
            || assert_close!(1.0_f32, 2.0, f32::INFINITY),
            || assert_close!(1.0_f32, 1.0, f32::NAN),
            || assert_close!(1.0_f32, 1.0, -1.0),
        ];
        for (i, f) in failing.into_iter().enumerate() {
            assert!(catch_unwind(f).is_err(), "case {i} passed");
        }
    }

    #[test]
    fn the_message_has_values_difference_and_tolerance() {
        let text = message(|| {
            let speed = 1.5_f32;
            assert_close!(speed, 1.0, 0.25, "robot {}", 7);
        });
        let expected =
            "speed is not close to 1.0: robot 7\n  left: 1.5\n right: 1.0\n  diff: 5e-1\n   tol: 2.5e-1";
        assert_eq!(text, expected);

        let text = message(|| {
            let v = [1.0_f64, 2.0, 3.0];
            assert_slice_close!(v, [1.0, 2.0, 4.0], 0.5);
        });
        assert!(text.contains("v[2]"), "{text}");
    }
}
