//! Values as text for a person to read.

use config::{Entry, Kind, Restart};
use toml_edit::{Array, Value};

use crate::cfg::Toml;

/// `1 value`, `3 values`.
pub(super) fn count(n: usize, what: &str) -> String {
    if n == 1 { format!("1 {what}") } else { format!("{n} {what}s") }
}

/// What has to restart before a change takes effect.
pub(super) fn restart_name(restart: Restart) -> &'static str {
    match restart {
        Restart::Live => "nothing",
        Restart::Module => "module",
        Restart::Process => "stack",
    }
}

/// A value of `entry` for a person: with its unit, and without the quotes and brackets that
/// only TOML needs.
pub(super) fn display(entry: &Entry, value: &Toml) -> String {
    format(&entry.kind, &entry.unit, &value.value)
}

/// An end of the range or the step of an entry, which are single numbers also where the value
/// is a list of them.
pub(super) fn scalar(entry: &Entry, raw: &str) -> String {
    fn innermost(kind: &Kind) -> &Kind {
        match kind {
            Kind::Array { item, .. } | Kind::List { item, .. } => innermost(item),
            Kind::PerRobot(item) | Kind::Optional(item) => innermost(item),
            Kind::Vec2 => &Kind::Float,
            other => other,
        }
    }
    raw.parse::<Value>()
        .map_or_else(|_| raw.to_string(), |value| format(innermost(&entry.kind), &entry.unit, &value))
}

pub(super) fn format(kind: &Kind, unit: &str, value: &Value) -> String {
    let raw = || value.clone().decorated("", "").to_string();
    let with_unit = |text: String, unit: &str| {
        if unit.is_empty() { text } else { format!("{text} {unit}") }
    };
    let list = |item: &Kind, items: &Array| {
        if items.is_empty() {
            return "empty".to_string();
        }
        let items: Vec<_> = items.iter().map(|value| format(item, "", value)).collect();
        with_unit(items.join(", "), unit)
    };
    match (kind, value) {
        // Any optional without a value, before its own kind is looked at.
        (Kind::Optional(_), Value::String(text)) if text.value() == "none" => "none".into(),
        (Kind::Optional(item), _) => format(item, unit, value),
        (Kind::Int { .. } | Kind::Float, Value::Integer(_) | Value::Float(_)) => {
            with_unit(plain_number(value), unit)
        }
        (Kind::Angle, Value::Integer(_) | Value::Float(_)) => {
            with_unit(plain_number(value), if unit.is_empty() { "deg" } else { unit })
        }
        (Kind::Vec2, Value::Array(xy)) => {
            let xy: Vec<_> = xy.iter().map(plain_number).collect();
            with_unit(format!("({})", xy.join(", ")), unit)
        }
        (Kind::Duration | Kind::Address | Kind::Enum(_), Value::String(text)) => text.value().clone(),
        (Kind::Array { item, .. } | Kind::List { item, .. }, Value::Array(items)) => list(item, items),
        (Kind::PerRobot(_), Value::InlineTable(robots)) if robots.is_empty() => "no robot".into(),
        (Kind::PerRobot(item), Value::InlineTable(robots)) => {
            let robots: Vec<_> = robots
                .iter()
                .map(|(id, value)| format!("robot {id}: {}", format(item, unit, value)))
                .collect();
            robots.join(", ")
        }
        (Kind::Struct(entries), Value::InlineTable(_)) => {
            let fields = entries.iter().filter_map(|entry| {
                let start = value.as_inline_table()?.get(entry.path.split('.').next()?)?;
                let inner = entry.path.split('.').skip(1);
                let value =
                    inner.into_iter().try_fold(start, |value, step| value.as_inline_table()?.get(step))?;
                Some(format!("{} {}", entry.path, format(&entry.kind, &entry.unit, value)))
            });
            format!("({})", fields.collect::<Vec<_>>().join(", "))
        }
        // Bools, texts, which keep their quotes so that a space can be seen, and a value
        // that is not of its kind.
        _ => raw(),
    }
}

/// `600` for `600.0`.
fn plain_number(value: &Value) -> String {
    match value {
        Value::Float(number) => number.value().to_string(),
        other => other.clone().decorated("", "").to_string(),
    }
}

pub(super) fn kind_in_words(kind: &Kind) -> String {
    match kind {
        Kind::Bool => "true or false".into(),
        Kind::Int { .. } => "whole number".into(),
        Kind::Float => "number".into(),
        Kind::Duration => "duration".into(),
        Kind::Angle => "angle in degrees".into(),
        Kind::Vec2 => "point (x, y)".into(),
        Kind::Address => "address and port".into(),
        Kind::Text { max: None } => "text".into(),
        Kind::Text { max: Some(max) } => format!("text of at most {max} bytes"),
        Kind::Enum(names) => format!("one of {}", names.join(", ")),
        Kind::Array { len, item } => format!("{len} times: {}", kind_in_words(item)),
        Kind::List { max, item } => format!("up to {max} times: {}", kind_in_words(item)),
        Kind::PerRobot(item) => format!("for each robot, or none: {}", kind_in_words(item)),
        Kind::Optional(item) => format!("none, or {}", kind_in_words(item)),
        Kind::Struct(entries) => {
            let fields: Vec<_> = entries
                .iter()
                .map(|entry| format!("{} ({})", entry.path, kind_in_words(&entry.kind)))
                .collect();
            fields.join(", ")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_are_written_for_a_person() {
        let show = |kind: Kind, unit: &str, raw: &str| format(&kind, unit, &raw.parse().unwrap());
        let boxed = |kind: Kind| Box::new(kind);
        assert_eq!(show(Kind::Float, "mm", "600.0"), "600 mm");
        assert_eq!(show(Kind::Angle, "", "22.5"), "22.5 deg");
        assert_eq!(show(Kind::Angle, "deg", "25.0"), "25 deg");
        assert_eq!(show(Kind::Duration, "", "\"300ms\""), "300ms");
        assert_eq!(show(Kind::Text { max: None }, "", "\" a\""), "\" a\"");
        assert_eq!(show(Kind::Vec2, "mm", "[-200.0, 0.5]"), "(-200, 0.5) mm");
        let points = Kind::List { max: 8, item: boxed(Kind::Vec2) };
        assert_eq!(show(points.clone(), "mm", "[[-200.0, 0.0], [1.0, 2.0]]"), "(-200, 0), (1, 2) mm");
        assert_eq!(show(points, "mm", "[]"), "empty");
        let optional = Kind::Optional(boxed(Kind::Float));
        assert_eq!(show(optional.clone(), "mm/s", "\"none\""), "none");
        assert_eq!(show(optional, "mm/s", "8000.0"), "8000 mm/s");
        let robots = Kind::PerRobot(boxed(Kind::Float));
        assert_eq!(show(robots.clone(), "", "{ 3 = 1.05, 11 = 0.98 }"), "robot 3: 1.05, robot 11: 0.98");
        assert_eq!(show(robots, "", "{}"), "no robot");
        assert_eq!(show(Kind::Float, "mm", "\"not a number\""), "\"not a number\"", "shown as it is");
        let field = |path: &str| Entry {
            path: path.into(),
            doc: String::new(),
            groups: vec![],
            kind: Kind::Float,
            unit: "mm".into(),
            range: None,
            step: None,
            default: "0.0".into(),
            user: false,
            restart: Restart::Live,
        };
        let nested = Kind::Struct(vec![field("x"), field("in.y")]);
        assert_eq!(show(nested, "", "{ x = 1.0, in = { y = 2.0 } }"), "(x 1 mm, in.y 2 mm)");
    }
}
