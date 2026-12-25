//! Writes the reports as JSON. Nothing here reads it.

use std::collections::BTreeMap;
use std::fmt::{self, Write as _};

/// Keys come out sorted, so two reports compare line by line whatever order the code fills them in.
pub(crate) type Object = BTreeMap<String, Json>;

/// `{}` writes it on one line, `{:#}` indented by two spaces.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Json {
    Null,
    Bool(bool),
    Int(i64),
    UInt(u64),
    /// JSON has no NaN and no infinity: they are written as `null`.
    Num(f64),
    Str(String),
    Arr(Vec<Json>),
    Obj(Object),
}

impl fmt::Display for Json {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let depth = f.alternate().then_some(0);
        self.write(f, depth)
    }
}

impl Json {
    /// `depth` is the indentation level, `None` for everything on one line.
    fn write(&self, f: &mut fmt::Formatter<'_>, depth: Option<usize>) -> fmt::Result {
        let inner = depth.map(|depth| depth + 1);
        match self {
            Self::Null => f.write_str("null"),
            Self::Bool(value) => write!(f, "{value}"),
            Self::Int(value) => write!(f, "{value}"),
            Self::UInt(value) => write!(f, "{value}"),
            Self::Num(value) => write_number(f, *value),
            Self::Str(text) => write_string(f, text),
            Self::Arr(items) if items.is_empty() => f.write_str("[]"),
            Self::Arr(items) => {
                f.write_char('[')?;
                for (i, item) in items.iter().enumerate() {
                    separate(f, i, inner)?;
                    item.write(f, inner)?;
                }
                new_line(f, depth)?;
                f.write_char(']')
            }
            Self::Obj(fields) if fields.is_empty() => f.write_str("{}"),
            Self::Obj(fields) => {
                f.write_char('{')?;
                for (i, (key, value)) in fields.iter().enumerate() {
                    separate(f, i, inner)?;
                    write_string(f, key)?;
                    f.write_str(if inner.is_some() { ": " } else { ":" })?;
                    value.write(f, inner)?;
                }
                new_line(f, depth)?;
                f.write_char('}')
            }
        }
    }
}

fn separate(f: &mut fmt::Formatter<'_>, index: usize, depth: Option<usize>) -> fmt::Result {
    if index > 0 {
        f.write_char(',')?;
    }
    new_line(f, depth)
}

fn new_line(f: &mut fmt::Formatter<'_>, depth: Option<usize>) -> fmt::Result {
    match depth {
        Some(depth) => write!(f, "\n{:width$}", "", width = 2 * depth),
        None => Ok(()),
    }
}

/// The shortest text that reads back as the same number. A whole number keeps its `.0`.
fn write_number(f: &mut fmt::Formatter<'_>, value: f64) -> fmt::Result {
    if !value.is_finite() {
        f.write_str("null")
    } else if (1e-5..1e-4).contains(&value.abs()) {
        // `{:?}` changes to an exponent here, which is hard to read for a value rounded to 1e-6.
        write!(f, "{value}")
    } else {
        write!(f, "{value:?}")
    }
}

fn write_string(f: &mut fmt::Formatter<'_>, text: &str) -> fmt::Result {
    f.write_char('"')?;
    for c in text.chars() {
        match c {
            '"' => f.write_str("\\\"")?,
            '\\' => f.write_str("\\\\")?,
            '\n' => f.write_str("\\n")?,
            '\r' => f.write_str("\\r")?,
            '\t' => f.write_str("\\t")?,
            '\u{8}' => f.write_str("\\b")?,
            '\u{c}' => f.write_str("\\f")?,
            '\0'..='\u{1f}' => write!(f, "\\u{:04x}", u32::from(c))?,
            _ => f.write_char(c)?,
        }
    }
    f.write_char('"')
}

/// An [`Object`] from `"key": value` pairs, where a value is anything `Json::from` takes.
macro_rules! object {
    ($($key:literal : $value:expr),* $(,)?) => {
        $crate::json::Object::from([$(($key.to_string(), $crate::json::Json::from($value))),*])
    };
}
pub(crate) use object;

/// `From<$type> for Json`: an object with these fields. Leaving one out does not compile.
macro_rules! json_fields {
    ($type:ident { $($field:ident),* $(,)? }) => {
        impl From<$type> for $crate::json::Json {
            fn from(value: $type) -> Self {
                let $type { $($field),* } = value;
                Self::Obj($crate::json::Object::from([
                    $((stringify!($field).to_string(), Self::from($field))),*
                ]))
            }
        }
    };
}
pub(crate) use json_fields;

impl From<bool> for Json {
    fn from(value: bool) -> Self {
        Self::Bool(value)
    }
}

impl From<i32> for Json {
    fn from(value: i32) -> Self {
        Self::Int(value.into())
    }
}

impl From<u32> for Json {
    fn from(value: u32) -> Self {
        Self::UInt(value.into())
    }
}

impl From<u64> for Json {
    fn from(value: u64) -> Self {
        Self::UInt(value)
    }
}

impl From<usize> for Json {
    fn from(value: usize) -> Self {
        Self::UInt(value as u64)
    }
}

impl From<f64> for Json {
    fn from(value: f64) -> Self {
        Self::Num(value)
    }
}

impl From<&str> for Json {
    fn from(value: &str) -> Self {
        Self::Str(value.to_string())
    }
}

impl From<String> for Json {
    fn from(value: String) -> Self {
        Self::Str(value)
    }
}

impl<T: Into<Json>> From<Option<T>> for Json {
    fn from(value: Option<T>) -> Self {
        value.map_or(Self::Null, T::into)
    }
}

impl<T: Into<Json>> From<Vec<T>> for Json {
    fn from(items: Vec<T>) -> Self {
        Self::Arr(items.into_iter().map(T::into).collect())
    }
}

impl<T: Into<Json>, const N: usize> From<[T; N]> for Json {
    fn from(items: [T; N]) -> Self {
        Self::Arr(items.into_iter().map(T::into).collect())
    }
}

impl<T: Into<Json>> From<BTreeMap<String, T>> for Json {
    fn from(fields: BTreeMap<String, T>) -> Self {
        Self::Obj(fields.into_iter().map(|(key, value)| (key, value.into())).collect())
    }
}

/// A tuple is an array.
macro_rules! from_tuple {
    ($($name:ident)+) => {
        impl<$($name: Into<Json>),+> From<($($name,)+)> for Json {
            #[allow(non_snake_case)] // The type's name doubles as the variable's.
            fn from(($($name,)+): ($($name,)+)) -> Self {
                Self::Arr(vec![$($name.into()),+])
            }
        }
    };
}
from_tuple!(A B);
from_tuple!(A B C);
from_tuple!(A B C D);
from_tuple!(A B C D E);
from_tuple!(A B C D E F);

#[cfg(test)]
mod tests {
    use super::*;

    fn compact(value: impl Into<Json>) -> String {
        value.into().to_string()
    }

    #[test]
    fn strings_are_escaped() {
        assert_eq!(compact("plain"), r#""plain""#);
        assert_eq!(compact(""), r#""""#);
        assert_eq!(compact(r#"say "hi" \o/"#), r#""say \"hi\" \\o/""#);
        assert_eq!(compact("\n\r\t\u{8}\u{c}"), r#""\n\r\t\b\f""#);
        assert_eq!(compact("\0\u{1}\u{b}\u{1f} \u{7f}"), "\"\\u0000\\u0001\\u000b\\u001f \u{7f}\"");
        assert_eq!(compact("Zürich ± σ 日本 🤖"), "\"Zürich ± σ 日本 🤖\"");
        assert_eq!(compact(object! { "a\"b\n": 1 }), r#"{"a\"b\n":1}"#);
    }

    #[test]
    fn integers_at_their_limits() {
        assert_eq!(Json::Int(i64::MIN).to_string(), "-9223372036854775808");
        assert_eq!(Json::Int(i64::MAX).to_string(), "9223372036854775807");
        assert_eq!(compact(u64::MAX), "18446744073709551615");
        assert_eq!(compact(0u64), "0");
        assert_eq!(compact(-3i32), "-3");
    }

    #[test]
    fn floats_read_back_to_the_same_bits() {
        for (value, text) in [
            (0.0, "0.0"),
            (-0.0, "-0.0"),
            (0.1, "0.1"),
            (1.0, "1.0"),
            (-250.0, "-250.0"),
            (1e-7, "1e-7"),
            (0.000012, "0.000012"),
            (-0.00001, "-0.00001"),
            (0.0001, "0.0001"),
            (1e300, "1e300"),
            (1e16, "1e16"),
            (123456789.125, "123456789.125"),
        ] {
            assert_eq!(compact(value), text);
        }
        // Steps of the golden ratio spread over all bit patterns.
        let spread = (0..20_000u64).map(|i| f64::from_bits(i.wrapping_mul(0x9e37_79b9_7f4a_7c15)));
        let special = [f64::MIN, f64::MAX, f64::MIN_POSITIVE, 5e-324, f64::EPSILON, 1.0 / 3.0, 9.99e-5];
        for value in special.into_iter().chain(spread).filter(|value| value.is_finite()) {
            let text = compact(value);
            let back: f64 = text.parse().expect("a number");
            assert_eq!(back.to_bits(), value.to_bits(), "{text}");
        }
    }

    #[test]
    fn what_is_no_number_is_null() {
        assert_eq!(compact([f64::NAN, f64::INFINITY, f64::NEG_INFINITY]), "[null,null,null]");
        assert_eq!(compact(None::<f64>), "null");
        assert_eq!(compact(Some(2.5)), "2.5");
    }

    #[test]
    fn nesting_compact_and_pretty() {
        let json = Json::from(object! {
            "b": object! { "yes": true, "none": Vec::<f64>::new(), "empty": Object::new() },
            "a": [(1u32, 0.5), (2, f64::NAN)],
        });
        assert_eq!(json.to_string(), r#"{"a":[[1,0.5],[2,null]],"b":{"empty":{},"none":[],"yes":true}}"#);
        let pretty = r#"{
  "a": [
    [
      1,
      0.5
    ],
    [
      2,
      null
    ]
  ],
  "b": {
    "empty": {},
    "none": [],
    "yes": true
  }
}"#;
        assert_eq!(format!("{json:#}"), pretty);
    }

    #[test]
    fn a_struct_is_an_object_of_its_fields() {
        struct Row {
            name: String,
            pair: (f64, usize),
        }
        json_fields!(Row { name, pair });
        assert_eq!(compact(Row { name: "x".into(), pair: (1.5, 2) }), r#"{"name":"x","pair":[1.5,2]}"#);
    }
}
