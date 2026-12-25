//! The schema and the changes of a config as text, and what is read back from it.

// Clippy allows it inside `#[test]` functions only, not in their helpers.
#![allow(clippy::unwrap_used)]

use std::net::{Ipv4Addr, SocketAddrV4};

use base::rng::Rng;
use base::{Angle, Duration, FixedStr, FixedVec, RobotArray, Vec2};
use config::{
    Change, Config, Entry, Kind, Restart, Source, TextError, changes_toml, parse_changes, parse_schema,
    schema, schema_toml,
};
use toml_edit::DocumentMut;

#[derive(Config, Clone, Copy)]
enum Side {
    Left,
    Right,
}

#[derive(Config, Clone, Copy)]
struct Item {
    /// Has a "quote"
    #[config(default = 1.5, unit = "mm", range = 0.0..=2.0, step = 0.5)]
    x: f32,
}

#[derive(Config, Clone)]
struct Everything {
    /// A flag
    #[config(default = true)]
    bool: bool,
    /// A plain number
    #[config(default = 3, user, restart = "module")]
    int: i32,
    /// Text
    #[config(default = "it's \"quoted\" \\\nand\ttwo lines".into(), restart = "process")]
    text: FixedStr<64>,
    /// How long
    #[config(default = Duration::from_millis(300), range = Duration::ZERO..=Duration::from_secs(2))]
    duration: Duration,
    /// Where to
    #[config(default = Angle::from_deg(45.0), unit = "°", range = -90.0..=90.0, step = 5.0)]
    angle: Angle,
    /// Whom to
    #[config(default = SocketAddrV4::new(Ipv4Addr::LOCALHOST, 10300))]
    address: SocketAddrV4,
    /// One of two
    #[config(default = Side::Left)]
    side: Side,
    /// An array
    #[config(default = [Vec2::X; 2])]
    array: [Vec2; 2],
    /// A list of structs
    #[config(default = FixedVec::new())]
    list: FixedVec<Item, 4>,
    /// For some robots
    #[config(default = RobotArray::new())]
    per_robot: RobotArray<bool>,
    /// Perhaps
    #[config(default = None)]
    optional: Option<Duration>,
    /// A group
    item: Item,
}

fn round_trip(entries: Vec<Entry>) {
    let text = schema_toml(&entries);
    let back = parse_schema(&text).unwrap();
    assert_eq!(back, entries, "{text}");
    assert_eq!(schema_toml(&back), text);
}

fn an_entry(kind: Kind) -> Entry {
    let mut entry = schema::<Item>().remove(0);
    entry.kind = kind;
    entry
}

fn a_change(path: &str, old: &str, new: &str, source: Source) -> Change {
    Change { path: path.into(), old: old.into(), new: new.into(), source, restart: Restart::Live }
}

#[test]
fn the_schema_is_plain_toml() {
    let text = schema_toml(&schema::<Everything>());
    assert_eq!(text.lines().count(), 12 + 2, "a line for each value\n{text}");
    let doc: DocumentMut = text.parse().unwrap();
    let entry = |path: &str| {
        let values = doc["values"].as_array().unwrap().iter();
        let found = values.map(|value| value.as_inline_table().unwrap());
        found.into_iter().find(|entry| entry["path"].as_str() == Some(path)).unwrap()
    };
    let kind = |path: &str| entry(path)["type"].clone().decorated("", "").to_string();

    let x = entry("item.x");
    assert_eq!(x["doc"].as_str(), Some("Has a \"quote\""));
    assert_eq!((x["min"].as_float(), x["max"].as_float()), (Some(0.0), Some(2.0)));
    assert_eq!((x["step"].as_float(), x["default"].as_float()), (Some(0.5), Some(1.5)));
    assert_eq!((x["unit"].as_str(), x["type"].as_str()), (Some("mm"), Some("float")));
    assert_eq!((x["user"].as_bool(), x["restart"].as_str()), (Some(false), Some("live")));
    let int = entry("int");
    assert_eq!((int["user"].as_bool(), int["restart"].as_str()), (Some(true), Some("module")));
    assert!(!int.contains_key("unit") && !int.contains_key("min") && !int.contains_key("step"));
    assert_eq!(entry("text")["default"].as_str(), Some("it's \"quoted\" \\\nand\ttwo lines"));
    assert!(!int.contains_key("groups"), "it is in none");
    let groups = x["groups"].as_array().unwrap();
    assert_eq!(groups.iter().map(|group| group.as_str().unwrap()).collect::<Vec<_>>(), ["A group"]);
    assert_eq!(kind("int"), "{ int = [-2147483648, 2147483647] }");
    assert_eq!(kind("text"), "{ text = 64 }");
    assert_eq!(kind("array"), r#"{ array = { len = 2, item = "vec2" } }"#);
    assert!(
        kind("list").starts_with(r#"{ list = { max = 4, item = { struct = [{ path = "x""#),
        "{}",
        kind("list")
    );
    assert_eq!(kind("per_robot"), r#"{ per_robot = "bool" }"#);
    assert_eq!(kind("optional"), r#"{ optional = "duration" }"#);
}

#[test]
fn the_text_has_the_documented_form() {
    let entry = r#"{ path = "x", doc = 'Has a "quote"', type = "float", unit = "mm", min = 0.0, max = 2.0, step = 0.5, default = 1.5, user = false, restart = "live" }"#;
    let text = schema_toml(&schema::<Item>());
    assert_eq!(text, format!("values = [\n  {entry},\n]\n"));
    let text = changes_toml(&[a_change("a.b", "100", "[1.0, 2.0]", Source::User)]);
    assert_eq!(
        text,
        "changes = [\n  { path = \"a.b\", old = 100, new = [1.0, 2.0], source = \"user\", restart = \"live\" },\n]\n"
    );
}

#[test]
fn a_schema_round_trips() {
    let entries = schema::<Everything>();
    let restarts = [Restart::Live, Restart::Module, Restart::Process];
    assert!(restarts.iter().all(|restart| entries.iter().any(|entry| entry.restart == *restart)));
    assert_eq!(entries.last().unwrap().groups, ["A group"]);
    round_trip(entries);
    round_trip(vec![]);
}

#[test]
fn every_kind_round_trips() {
    let boxed = |kind| Box::new(kind);
    let kinds = [
        Kind::Bool,
        Kind::Int { min: 0, max: 255 },
        Kind::Int { min: i64::MIN, max: i64::MAX },
        Kind::Int { min: 0, max: i64::MAX },
        Kind::Float,
        Kind::Duration,
        Kind::Angle,
        Kind::Vec2,
        Kind::Address,
        Kind::Text { max: None },
        Kind::Text { max: Some(0) },
        Kind::Enum(vec![]),
        Kind::Enum(vec!["A".into(), "B \"C\"".into()]),
        Kind::Array { len: 3, item: boxed(Kind::Int { min: -1, max: 1 }) },
        Kind::List { max: 8, item: boxed(Kind::Optional(boxed(Kind::Enum(vec!["A".into()])))) },
        Kind::PerRobot(boxed(Kind::Struct(schema::<Everything>()))),
        Kind::Optional(boxed(Kind::Text { max: Some(16) })),
        Kind::Struct(vec![]),
    ];
    round_trip(kinds.into_iter().map(an_entry).collect());
}

/// The derive makes one line of a doc comment, but an entry can hold any text.
#[test]
fn any_text_round_trips() {
    for text in ["", "a\nb", "a\r\nb", "'''", "\"\"\"\n'''", "\\", "\u{1}\u{7f}", "mm/s² ]}", "# no comment"]
    {
        let entry = an_entry(Kind::Enum(vec![text.into()]));
        let groups = vec![text.into(), String::new()];
        round_trip(vec![Entry { path: text.into(), doc: text.into(), unit: text.into(), groups, ..entry }]);
    }
}

#[test]
fn changes_round_trip() {
    let sources = [Source::Default, Source::Project, Source::User, Source::Edit];
    let values = ["600.0", "\"1s\"", r#""a\n\"b\" 'c'""#, "[[1.0, 2.0], [3.0, 4.0]]", "{ 3 = true }", "-0.0"];
    let mut changes = vec![];
    for source in sources {
        for pair in values.windows(2) {
            for restart in [Restart::Live, Restart::Module, Restart::Process] {
                changes.push(Change { restart, ..a_change("a.b", pair[0], pair[1], source) });
            }
        }
    }
    assert_eq!(parse_changes(&changes_toml(&changes)), Ok(changes));
    assert_eq!(parse_changes(&changes_toml(&[])), Ok(vec![]));
}

#[test]
fn the_error_names_the_item_and_the_key() {
    let good = schema_toml(&schema::<Everything>());
    let bad_item = |from: &str, to: &str| {
        assert!(good.contains(from), "{from}");
        parse_schema(&good.replacen(from, to, 1)).unwrap_err()
    };
    let item = |index, key| TextError::Item { list: "values", index, key };
    for (from, to, expected) in [
        ("path = \"bool\"", "path = 1", item(0, "path")),
        ("doc = \"A flag\", ", "", item(0, "doc")),
        ("type = \"bool\"", "type = \"boo\"", item(0, "type")),
        ("type = \"bool\"", "type = []", item(0, "type")),
        ("type = \"bool\"", "type = {}", item(0, "type")),
        ("int = [-2147483648, ", "int = [", item(1, "type")),
        ("int = [-2147483648, ", "int = [0.5, ", item(1, "type")),
        ("int = [-2147483648, ", "int = [0, 0, ", item(1, "type")),
        ("groups = [\"A group\"]", "groups = [1]", item(11, "groups")),
        ("groups = [\"A group\"]", "groups = \"A group\"", item(11, "groups")),
        ("text = 64", "text = -1", item(2, "type")),
        ("text = 64", "text = 64, list = 1", item(2, "type")),
        ("len = 2, ", "", item(7, "type")),
        ("enum = [\"Left\"", "enum = [1", item(6, "type")),
        ("struct = [{", "struct = [1, {", item(8, "type")),
        ("struct = [{ path = \"x\", ", "struct = [{ ", item(8, "path")),
        ("unit = \"°\"", "unit = 1", item(4, "unit")),
        ("min = -90.0, ", "", item(4, "min")),
        ("max = 90.0, ", "", item(4, "max")),
        ("default = true, ", "", item(0, "default")),
        ("user = false", "user = 0", item(0, "user")),
        ("restart = \"module\"", "restart = \"reboot\"", item(1, "restart")),
    ] {
        assert_eq!(bad_item(from, to), expected, "{from} to {to}");
    }
    assert_eq!(parse_schema("values = [1]"), Err(item(0, "path")));
    assert_eq!(item(4, "min").to_string(), "`values[4]`: `min` is missing or not valid");

    for text in ["", "values = 1", "[values]", "changes = []"] {
        assert_eq!(parse_schema(text), Err(TextError::NoList("values")), "{text}");
    }
    assert_eq!(TextError::NoList("values").to_string(), "there is no array `values`");

    let error = parse_schema("values = [\n  {},\n  { path = },\n]\n").unwrap_err();
    assert!(matches!(error, TextError::Syntax { line: 3, .. }), "{error:?}");
    assert!(error.to_string().starts_with("line 3: "), "{error}");

    let change =
        |fields: &str| parse_changes(&format!("changes = [{{ path = \"a\"{fields} }}]")).unwrap_err();
    for (fields, key) in [
        ("", "old"),
        (", old = 1", "new"),
        (", old = 1, new = 2", "source"),
        (", old = 1, new = 2, source = \"User\"", "source"),
        (", old = 1, new = 2, source = \"user\"", "restart"),
    ] {
        assert_eq!(change(fields), TextError::Item { list: "changes", index: 0, key });
    }
}

#[test]
fn unknown_keys_are_ignored() {
    let text = schema_toml(&schema::<Everything>());
    let more = format!("version = 2\n{}", text.replace("{ path", "{ later = [1], path"));
    assert_eq!(parse_schema(&more), parse_schema(&text));
}

#[test]
fn damaged_text_never_panics() {
    let good = schema_toml(&schema::<Everything>());
    let end = good.trim_end().len();
    for cut in (0..end).filter(|&cut| good.is_char_boundary(cut)) {
        assert!(parse_schema(&good[..cut]).is_err(), "cut at {cut}");
    }
    for depth in [10, 1000, 100_000] {
        let (open, close) = ("{ optional = ".repeat(depth), " }".repeat(depth));
        let deep = good.replacen("type = \"bool\"", &format!("type = {open}\"bool\"{close}"), 1);
        assert_eq!(parse_schema(&deep).is_ok(), depth == 10, "{depth}");
    }
    let changes = changes_toml(&[a_change("a", "1", "{ 3 = [1.0, 2.0] }", Source::Edit)]);
    testkit::for_seeds(1000, |seed| {
        let mut rng = Rng::new(seed);
        for good in [&good, &changes] {
            let mut bytes = good.clone().into_bytes();
            for _ in 0..rng.below(8) + 1 {
                let (at, from) = (rng.below(bytes.len() as u32), rng.below(bytes.len() as u32));
                bytes[at as usize] = bytes[from as usize];
            }
            let text = String::from_utf8_lossy(&bytes);
            _ = (parse_schema(&text), parse_changes(&text));
        }
    });
}
