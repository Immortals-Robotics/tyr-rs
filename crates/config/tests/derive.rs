//! What `#[derive(Config)]` generates, for every value type.

// Clippy allows it inside `#[test]` functions only, not in their helpers.
#![allow(clippy::unwrap_used)]

use std::net::{Ipv4Addr, SocketAddrV4};

use base::{Angle, Duration, FixedStr, FixedVec, RobotArray, RobotId, TeamColor, Vec2};
use config::{Config, Kind, ProblemKind, Restart, Source, from_text, schema, to_text};

#[derive(Config, Clone, Copy, PartialEq, Debug)]
enum Priority {
    Normal,
    Highest,
}

#[derive(Config, Clone, Copy, PartialEq, Debug)]
struct Status {
    /// Whether the robot has a dribbler
    #[config(default = true)]
    dribbler: bool,
    /// Distance from the centre to the dribbler
    #[config(default = 75.0, unit = "mm", range = 0.0..=90.0)]
    reach: f32,
}

#[derive(Config, Clone, PartialEq, Debug)]
struct Profile {
    /// Top speed
    #[config(default = 3000.0, unit = "mm/s")]
    speed: f32,
    /// Top acceleration
    #[config(default = 3500.0, unit = "mm/s²")]
    accel: f32,
}

#[derive(Config, Clone, PartialEq, Debug)]
struct All {
    /// A flag
    #[config(default = true)]
    flag: bool,
    /// A signed integer,
    /// described on two lines
    #[config(default = -3, range = -5..=5, step = 1)]
    int: i32,
    /// A byte
    #[config(default = 15, restart = "process")]
    byte: u8,
    /// A single
    #[config(default = 1.2, unit = "mm", range = 0.0..=2.5, step = 0.1)]
    single: f32,
    /// A double
    #[config(default = 1e-7, restart = "module")]
    double: f64,
    /// A duration
    #[config(default = Duration::from_millis(300), range = Duration::ZERO..=Duration::from_secs(1), user)]
    span: Duration,
    /// An angle
    #[config(default = Angle::from_deg(45.0), range = 0.0..=90.0)]
    angle: Angle,
    /// A point
    #[config(default = Vec2::new(1.5, -2.0), range = -10.0..=10.0)]
    point: Vec2,
    /// A name
    #[config(default = "abc".into())]
    name: FixedStr<8>,
    /// A long text
    #[config(default = String::from("say \"hi\""))]
    text: String,
    /// An address
    #[config(default = SocketAddrV4::new(Ipv4Addr::new(224, 5, 23, 2), 10006))]
    address: SocketAddrV4,
    /// A team
    #[config(default = TeamColor::Blue)]
    team: TeamColor,
    /// An enum
    #[config(default = Priority::Highest)]
    priority: Priority,
    /// Nothing, unless set
    #[config(default = None, range = 0.0..=1.0)]
    maybe: Option<f32>,
    /// A fixed array
    #[config(default = [1, 2, 3], range = 0..=9)]
    array: [u16; 3],
    /// A list with a comma in its default
    #[config(default = FixedVec::<Vec2, 4>::from_iter([Vec2::X, Vec2::Y]))]
    list: FixedVec<Vec2, 4>,
    /// Per robot
    #[config(default = RobotArray::new(), range = 0.5..=1.5)]
    robots: RobotArray<f32>,
    /// Structs in an array
    #[config(default = [Status { reach: 80.0, ..Status::default() }; 2])]
    statuses: [Status; 2],
    /// A keyword as a name
    #[config(default = 1)]
    r#type: i32,
    /// A group with its own defaults
    #[config(default = Profile { speed: 450.0, accel: 1620.0 })]
    slow: Profile,
    normal: Profile,
}

/// The value after loading `text`, which must have no problem.
fn load(text: &str) -> All {
    let (value, problems) = from_text::<All>(text);
    assert!(problems.is_empty(), "{text}: {problems:?}");
    value
}

#[test]
fn defaults() {
    let all = All::default();
    assert_eq!((all.int, all.single, all.priority), (-3, 1.2, Priority::Highest));
    assert_eq!((all.slow.speed, all.normal.speed), (450.0, 3000.0));
    assert_eq!(all.statuses[1], Status { dribbler: true, reach: 80.0 });
}

#[test]
fn every_type_reads_back_what_it_writes() {
    let mut all = All::default();
    assert_eq!(load(&to_text(&all)), all);

    all = load(
        r#"
        flag = false
        int = 5
        byte = 255
        single = 2          # an integer is fine for a float
        double = 600.0
        span = "0.05s"
        angle = 12.3
        point = [3, 4.5]
        name = "12345678"
        text = ""
        address = "127.0.0.1:1"
        team = "Yellow"
        priority = "Normal"
        maybe = 0.25
        array = [9, 0, 1]
        list = []
        robots = { 3 = 1.05, 11 = 0.98 }
        type = 7
        statuses = [{ dribbler = false }, {}]
        slow.speed = 500
        [normal]
        accel = 4000.5
        "#,
    );
    assert_eq!((all.flag, all.int, all.byte, all.single, all.double), (false, 5, 255, 2.0, 600.0));
    assert_eq!((all.span, all.angle), (Duration::from_millis(50), Angle::from_deg(12.3)));
    assert_eq!((all.point, all.name.as_str(), all.text.as_str()), (Vec2::new(3.0, 4.5), "12345678", ""));
    assert_eq!((all.team, all.priority, all.maybe), (TeamColor::Yellow, Priority::Normal, Some(0.25)));
    assert_eq!((all.array, all.list.len(), all.r#type), ([9, 0, 1], 0, 7));
    assert_eq!(all.robots.get(RobotId::from_index(11)), Some(&0.98));
    assert_eq!(all.robots.len(), 2);
    // A field that is left out of a struct in an array keeps its default there.
    assert_eq!(all.statuses[0], Status { dribbler: false, reach: 80.0 });
    assert_eq!((all.slow.speed, all.slow.accel), (500.0, 1620.0));
    assert_eq!((all.normal.speed, all.normal.accel), (3000.0, 4000.5));
    assert_eq!(load(&to_text(&all)), all);

    assert_eq!(load("maybe = \"none\"").maybe, None);
    let tables = load("[[statuses]]\nreach = 10\n[[statuses]]\nreach = 20\n");
    assert_eq!(tables.statuses.map(|s| s.reach), [10.0, 20.0]);
    assert_eq!(load("[robots]\n0 = 1.5\n").robots.len(), 1);
}

#[test]
fn numbers_are_written_as_short_as_they_read() {
    let line = |text: &str| to_text(&load(text));
    for (text, written) in [
        ("single = 0.1", "single = 0.1\n"),
        ("single = 1e-7", "single = 0.0000001\n"),
        ("double = 1e-7", "double = 0.0000001\n"),
        ("double = 0.1", "double = 0.1\n"),
        ("double = 600", "double = 600.0\n"),
        ("angle = 45", "angle = 45.0\n"),
        ("angle = 0.1", "angle = 0.1\n"),
    ] {
        assert!(line(text).contains(written), "{text} became {}", line(text));
    }
    // Every tenth of a degree keeps the digits it was typed with.
    for tenths in -1799..1800 {
        let deg = tenths as f32 / 10.0;
        let written = Angle::from_deg(deg).to_toml().as_float().unwrap();
        assert_eq!(written, deg.to_string().parse::<f64>().unwrap());
    }
}

#[test]
fn every_angle_and_number_reads_back_exactly() {
    #[derive(Config, Clone)]
    struct Free {
        /// Any angle
        #[config(default = Angle::ZERO)]
        angle: Angle,
    }
    let check = |angle: Angle| {
        let text = to_text(&Free { angle });
        let (back, problems) = from_text::<Free>(&text);
        assert!(problems.is_empty(), "{text}: {problems:?}");
        assert_eq!(back.angle.rad().to_bits(), angle.rad().to_bits(), "{text} for {:?}", angle.rad());
    };
    check(Angle::from_deg(107.83139));
    for rad in [0.0, -0.0, 0.3, 1e-20, f32::MIN_POSITIVE, 1e-45, 3.1415925, -3.1415925] {
        check(Angle::from_rad(rad));
    }
    check(Angle::HALF_TURN);
    let mut state = 0x99_u64;
    for _ in 0..200_000 {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        check(Angle::from_deg(((state % 36_000_000) as f64 / 1e5 - 180.0) as f32));
        check(Angle::from_rad((state % 6_283_185) as f32 / 1e6 - 3.1415925));
        let number = f32::from_bits(state as u32);
        if number.is_finite() {
            let written = number.to_toml().as_float().unwrap() as f32;
            assert_eq!(written.to_bits(), number.to_bits(), "{number}");
        }
    }
}

#[test]
fn bad_values_are_rejected_whole_and_reported() {
    use ProblemKind::{OutOfRange, WrongType};
    for (text, kind, path, message) in [
        ("flag = 1", WrongType, "flag", "expected true or false, found 1"),
        ("int = 1.5", WrongType, "int", "expected a whole number"),
        ("byte = 256", WrongType, "byte", "from 0 to 255, found 256"),
        ("byte = -1", WrongType, "byte", "found -1"),
        ("single = \"1\"", WrongType, "single", "a finite number, found \"1\""),
        ("single = nan", WrongType, "single", "a finite number"),
        ("single = 1e300", WrongType, "single", "a finite number"),
        ("double = inf", WrongType, "double", "a finite number"),
        ("span = 0.3", WrongType, "span", "a duration such as"),
        ("angle = \"x\"", WrongType, "angle", "degrees"),
        ("point = [1]", WrongType, "point", "expected 2 items, found 1"),
        ("point = [1, true]", WrongType, "point[1]", "found true"),
        ("name = \"123456789\"", WrongType, "name", "at most 8 bytes"),
        ("address = \"localhost:1\"", WrongType, "address", "an address such as"),
        ("priority = \"highest\"", WrongType, "priority", "one of \"Normal\", \"Highest\""),
        ("array = [1, 2]", WrongType, "array", "expected 3 items"),
        ("list = [[1,1],[1,1],[1,1],[1,1],[1,1]]", WrongType, "list", "at most 4 items, found 5"),
        ("robots = { 16 = 1.0 }", WrongType, "robots.16", "not a robot id"),
        ("robots = [1.0]", WrongType, "robots", "a table from robot id"),
        ("normal = 3", WrongType, "normal", "expected a table, found 3"),
        ("int = 6", OutOfRange, "int", "6 is not within -5 to 5"),
        ("single = 2.6", OutOfRange, "single", "2.6 is not within 0.0 to 2.5"),
        ("span = \"2s\"", OutOfRange, "span", "\"2s\" is not within \"0s\" to \"1s\""),
        ("angle = -1", OutOfRange, "angle", "is not within 0.0 to 90.0"),
        ("point = [0, 11]", OutOfRange, "point", "is not within"),
        ("maybe = 2", OutOfRange, "maybe", "is not within"),
        ("array = [1, 2, 10]", OutOfRange, "array", "is not within"),
        ("robots = { 1 = 1.0, 2 = 9.0 }", OutOfRange, "robots", "is not within"),
        ("statuses = [{ reach = 1 }, { reach = 91 }]", OutOfRange, "statuses[1].reach", "is not within"),
    ] {
        let (value, problems) = from_text::<All>(text);
        assert_eq!(problems.len(), 1, "{text}: {problems:?}");
        assert_eq!((problems[0].kind, problems[0].path.as_str()), (kind, path), "{text}");
        assert!(problems[0].message.contains(message), "{text}: {}", problems[0].message);
        assert_eq!(value, All::default(), "{text}");
    }
    // The bounds themselves are allowed, also where the conversion to radians rounds.
    for text in ["single = 2.5", "angle = 0", "angle = 90", "robots = { 0 = 0.5 }"] {
        load(text);
    }
}

#[test]
fn a_range_of_angles_is_an_arc() {
    #[derive(Config, Clone)]
    struct Arc {
        /// Points left, give or take
        #[config(default = Angle::HALF_TURN, range = 90.0..=270.0)]
        left: Angle,
    }
    for (deg, ok) in [(90, true), (180, true), (-180, true), (270, true), (-100, true), (0, false)] {
        let (_, problems) = from_text::<Arc>(&format!("left = {deg}"));
        assert_eq!(problems.is_empty(), ok, "{deg}: {problems:?}");
    }
}

#[test]
fn problems_have_a_position() {
    let text = "int = 1\n[normal]\nspeed = 1\n  \"é\" = 2\naccel = \"é\"\n[extra]\nx = 1\n";
    let (value, problems) = from_text::<All>(text);
    assert_eq!((value.int, value.normal.speed, value.normal.accel), (1, 1.0, 3500.0));
    let found: Vec<_> = problems.iter().map(|p| (p.kind, p.path.as_str(), p.line, p.column)).collect();
    assert_eq!(
        found,
        [
            (ProblemKind::UnknownKey, "extra", 6, 2),
            (ProblemKind::UnknownKey, "normal.é", 4, 3),
            (ProblemKind::WrongType, "normal.accel", 5, 9),
        ]
    );
    let (value, problems) = from_text::<All>("int = 1\nbyte = = 2\n");
    assert_eq!(value, All::default());
    assert_eq!((problems[0].kind, problems[0].line, problems[0].column), (ProblemKind::Syntax, 2, 8));
}

#[test]
fn schema_lists_every_value_in_order() {
    let schema = schema::<All>();
    let paths: Vec<_> = schema.iter().map(|entry| entry.path.as_str()).collect();
    assert_eq!(paths.len(), 23);
    assert_eq!(paths[18..], ["type", "slow.speed", "slow.accel", "normal.speed", "normal.accel"]);
    let entry = |path: &str| schema.iter().find(|entry| entry.path == path).unwrap();

    let int = entry("int");
    assert_eq!(int.doc, "A signed integer, described on two lines");
    assert_eq!(int.kind, Kind::Int { min: i32::MIN as i64, max: i32::MAX as i64 });
    assert_eq!((int.range.clone(), int.step.as_deref()), (Some(("-5".into(), "5".into())), Some("1")));
    let single = entry("single");
    assert_eq!((single.unit.as_str(), single.default.as_str()), ("mm", "1.2"));
    assert_eq!(single.step.as_deref(), Some("0.1"));
    assert_eq!((entry("span").user, entry("single").user), (true, false));
    assert_eq!(entry("span").range, Some(("\"0s\"".into(), "\"1s\"".into())));
    let restarts = ["int", "double", "byte"].map(|path| entry(path).restart);
    assert_eq!(restarts, [Restart::Live, Restart::Module, Restart::Process]);
    assert_eq!(entry("priority").kind, Kind::Enum(vec!["Normal".into(), "Highest".into()]));
    assert_eq!(entry("maybe").kind, Kind::Optional(Box::new(Kind::Float)));
    assert_eq!(
        (entry("slow.speed").default.as_str(), entry("normal.speed").default.as_str()),
        ("450.0", "3000.0")
    );
    let groups = ["int", "slow.speed", "normal.speed"].map(|path| entry(path).groups.join("/"));
    assert_eq!(groups, ["", "A group with its own defaults", ""]);
    assert_eq!((entry("int").groups.len(), entry("normal.speed").groups.len()), (0, 1));
    let Kind::Array { len: 2, item } = &entry("statuses").kind else { panic!() };
    let Kind::Struct(fields) = &**item else { panic!() };
    assert_eq!((fields[1].path.as_str(), fields[1].unit.as_str()), ("reach", "mm"));
}

#[test]
fn a_problem_prints_with_its_place() {
    let (_, problems) = from_text::<All>("\n  int = 9");
    assert_eq!(problems[0].source, Source::Project);
    assert_eq!(problems[0].to_string(), "project file, line 2 column 9, `int`: 9 is not within -5 to 5");
}
