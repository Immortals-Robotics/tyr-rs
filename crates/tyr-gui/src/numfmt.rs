//! How the viewer writes measured numbers.

/// Few digits, enough to compare: `1234.6`, `12.346`, `0.0123`, `1.20e-7`. Zeros at the end
/// say nothing and are left out, so whole numbers look whole.
pub fn number(value: f64) -> String {
    let size = value.abs();
    if value == 0.0 {
        // Also for a negative zero, whose sign says nothing here.
        return "0".into();
    }
    let digits = match size {
        // Below this, four decimals would leave less than two digits of the value.
        1e-3..1.0 => 4,
        1.0..100.0 => 3,
        100.0..1e9 => 1,
        _ if size.is_finite() => return format!("{value:.2e}"),
        _ => return value.to_string(),
    };
    let text = format!("{value:.digits$}");
    text.trim_end_matches('0').trim_end_matches('.').to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_are_short() {
        for (value, text) in [
            (0.0, "0"),
            (-0.0, "0"),
            (3.0, "3"),
            (1234.56, "1234.6"),
            (-100.0, "-100"),
            (12.3456, "12.346"),
            (1.5, "1.5"),
            (0.01234, "0.0123"),
            (0.00034, "3.40e-4"),
            (0.00000012, "1.20e-7"),
            (12_345_678.0, "12345678"),
            (3e12, "3.00e12"),
            (f64::NAN, "NaN"),
            (f64::NEG_INFINITY, "-inf"),
        ] {
            assert_eq!(number(value), text);
        }
    }
}
