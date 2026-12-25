//! Numeric parity with TyrSharp: the trajectories, the obstacle map and the planner give what
//! the C# code gave for the same inputs and the same random numbers.
//!
//! The files in `data/` hold inputs and outputs of TyrSharp's own code. `data/README.md` says
//! how they are laid out and how to make them again.
//!
//! The data was made on x86-64 Linux, where both sides take their sine and cosine from the
//! same C library. There the trajectories and the yes-or-no answers of the map are the same
//! to the last bit, and times along a path and the points of a plan are within the small
//! tolerances below. On another platform a sine can differ in the last bit, which moves a
//! result that hangs on a tie, so there the tests allow more.

use base::Duration;
use base::geom::{Circle, Rect};
use base::rng::Rng;
use base::{Record, Vec2};
use nav::map::{Kind, Map, Mask, Shape, TraceCfg};
use nav::planner::{Memory, NearestFreeCfg, PlannerCfg, Query, plan};
use nav::traj::{Chained, Path, Profile, bang_bang};

/// The field of the reference data: Division A with 700 mm to the walls on all sides, less
/// the radius of a robot.
const AREA: Rect = Rect { min: Vec2::new(-6610.0, -5110.0), max: Vec2::new(6610.0, 5110.0) };
const ROBOT_RADIUS: f32 = 90.0;

/// Whether this is the platform the data was made on.
const EXACT: bool = cfg!(all(target_os = "linux", target_arch = "x86_64"));

/// How far a point of a plan may be from TyrSharp's, in mm. On the reference platform about
/// half of the plans have a point that is a few last bits off, 0.002 mm at most.
const POINT_TOLERANCE: f32 = if EXACT { 0.01 } else { 1.0 };

/// How far the time of a collision along a path may be from TyrSharp's, in seconds. On the
/// reference platform one of the 4800 is not the same number: it is 0.00003 s later.
const TIME_TOLERANCE: f32 = if EXACT { 1e-4 } else { 1e-3 };

/// TyrSharp's config when the data was made, whatever our defaults become.
fn trace_cfg() -> TraceCfg {
    TraceCfg { max_segment: 125.0, min_step: Duration::from_millis(10), max_step: Duration::from_millis(100) }
}

fn planner_cfg() -> PlannerCfg {
    PlannerCfg {
        lookahead: Duration::from_secs(3),
        rings: 3,
        points_per_ring: 16,
        min_radius: 50.0,
        ring_step: 1000.0,
        chain_step: Duration::from_millis(200),
        escape_margin: 100.0,
        nearest_free: NearestFreeCfg { accept_distance: 50.0, ring_spacing: 120.0, random_samples: 1000 },
    }
}

/// The values of one line.
struct Line<'a> {
    tokens: core::str::SplitAsciiWhitespace<'a>,
}

impl<'a> Line<'a> {
    fn new(line: &'a str) -> Self {
        Self { tokens: line.split_ascii_whitespace() }
    }

    fn word(&mut self) -> &'a str {
        self.tokens.next().expect("a line has all its columns")
    }

    fn f32(&mut self) -> f32 {
        self.word().parse().expect("a number")
    }

    fn vec(&mut self) -> Vec2 {
        Vec2::new(self.f32(), self.f32())
    }

    fn flag(&mut self) -> bool {
        self.word() == "1"
    }

    /// A point that may be missing, which is written `- -`.
    fn point(&mut self) -> Option<Vec2> {
        let (x, y) = (self.word(), self.word());
        (x != "-").then(|| Vec2::new(x.parse().expect("a number"), y.parse().expect("a number")))
    }

    fn mask(&mut self) -> Mask {
        if self.word() == "P" { Mask::Physical } else { Mask::All }
    }

    /// A time that is `inf` when there is none.
    fn time(&mut self) -> Option<f32> {
        let flag = self.flag();
        let time = self.f32();
        flag.then_some(time)
    }
}

fn records(file: &str) -> impl Iterator<Item = &str> {
    file.lines().filter(|line| !line.starts_with('#') && !line.is_empty())
}

fn add_obstacle(map: &mut Map, line: &str) {
    let mut line = Line::new(line);
    let shape = match line.word() {
        "c" => Shape::Circle(Circle::new(line.vec(), line.f32())),
        _ => Shape::Rect(Rect { min: line.vec(), max: line.vec() }),
    };
    let kind = if line.word() == "P" { Kind::Physical } else { Kind::Virtual };
    map.add(shape, kind);
}

fn close(a: Vec2, b: Vec2) -> bool {
    a.distance(b) <= POINT_TOLERANCE
}

#[test]
fn trajectories_match_tyrsharp() {
    let (mut count, mut worst_pos, mut worst_vel, mut worst_time) = (0, 0.0_f32, 0.0_f32, 0.0_f32);
    for record in records(include_str!("data/traj.txt")) {
        let mut line = Line::new(record);
        let _kind = line.word();
        let (start, velocity, target) = (line.vec(), line.vec(), line.vec());
        let profile = Profile { speed: line.f32(), accel: line.f32() };
        let durations = line.vec();

        let trajectory = bang_bang(start, velocity, target, profile);
        let ours = Vec2::new(trajectory.x.duration(), trajectory.y.duration());
        worst_time = worst_time.max((ours - durations).abs().max_element());
        let end = durations.max_element();
        for quarter in 1..=4 {
            let t = quarter as f32 * 0.25 * end;
            let (pos, vel) = (line.vec(), line.vec());
            worst_pos = worst_pos.max(trajectory.pos(t).distance(pos));
            worst_vel = worst_vel.max(trajectory.vel(t).distance(vel));
        }
        count += 1;
    }
    println!("{count} trajectories: worst {worst_time} s, {worst_pos} mm, {worst_vel} mm/s");
    assert_eq!(count, 1000);
    if EXACT {
        assert_eq!((worst_time, worst_pos, worst_vel), (0.0, 0.0, 0.0));
    }
    assert!(worst_time < 1e-3 && worst_pos < 0.1 && worst_vel < 1.0);
}

/// TyrSharp stops checking a path when the first of its axes arrives; these checks agree all
/// the same, because nothing in this data is hit in the little that is left.
#[test]
fn the_map_matches_tyrsharp() {
    let mut map = Map::new(AREA, 0.0, &trace_cfg());
    let (mut maps, mut points, mut segments, mut paths) = (0, [0; 2], [0; 2], [0; 2]);
    let mut records = records(include_str!("data/map.txt"));
    while let Some(record) = records.next() {
        let mut line = Line::new(record);
        match line.word() {
            "M" => {
                map = Map::new(AREA, line.f32(), &trace_cfg());
                let count: usize = line.word().parse().expect("a count");
                for _ in 0..count {
                    add_obstacle(&mut map, records.next().expect("an obstacle"));
                }
                maps += 1;
            }
            "I" => {
                let (point, extra, mask) = (line.vec(), line.f32(), line.mask());
                points[0] += 1;
                points[1] += u32::from(map.blocked(point, extra, mask) != line.flag());
            }
            "S" => {
                let (from, to, mask) = (line.vec(), line.vec(), line.mask());
                segments[0] += 1;
                segments[1] += u32::from(map.hits_segment(from, to, mask) != line.flag());
            }
            kind => {
                let (start, velocity, via) = (line.vec(), line.vec(), line.vec());
                let chain = (kind == "C").then(|| (line.f32(), line.vec()));
                let profile = Profile { speed: line.f32(), accel: line.f32() };
                let (lookahead, mask) = (line.f32(), line.mask());
                let _their_end = line.f32();
                let (collision, free) = (line.time(), line.time());

                let first = bang_bang(start, velocity, via, profile);
                let ours = match chain {
                    None => (
                        map.first_collision(&first, lookahead, mask),
                        map.reach_free(&first, lookahead, mask),
                    ),
                    Some((cut, target)) => {
                        let second = bang_bang(first.pos(cut), first.vel(cut), target, profile);
                        let path = Chained { first, second, cut };
                        (map.first_collision(&path, lookahead, mask), map.reach_free(&path, lookahead, mask))
                    }
                };
                let same = |a: Option<f32>, b: Option<f32>| match (a, b) {
                    (Some(a), Some(b)) => (a - b).abs() < TIME_TOLERANCE,
                    (None, None) => true,
                    _ => false,
                };
                paths[0] += 2;
                paths[1] += u32::from(!same(ours.0, collision)) + u32::from(!same(ours.1, free));
            }
        }
    }
    println!("{maps} maps: [checked, wrong] {points:?} points, {segments:?} segments, {paths:?} paths");
    assert_eq!((maps, points[0], segments[0], paths[0]), (80, 3200, 3200, 4800));
    // No sine in these: the same everywhere.
    assert_eq!((points[1], segments[1]), (0, 0));
    let allowed = if EXACT { 0 } else { 5 };
    assert!(paths[1] <= allowed, "{} path checks differ", paths[1]);
}

/// The plans that come out otherwise than in TyrSharp, and the waypoint we give for each.
#[rustfmt::skip]
const DIFFERING: [(u64, f32, f32); 30] = [
    (30, -4745.5815, 732.60455),
    (100, -1533.8875, -5453.659),
    (103, -4033.5942, 1935.178),
    (144, -317.10443, 2206.1978),
    (151, 3038.1326, -3917.125),
    (208, 2571.918, 1331.0553),
    (221, -3912.9446, 619.3674),
    (227, 6079.079, 258.0006),
    (235, -2835.0361, 6331.2803),
    (276, -2877.8726, 429.15485),
    (277, 156.47668, 2364.4443),
    (299, 4427.372, 1292.8651),
    (310, -4565.185, -1535.6067),
    (338, -4397.764, 419.92554),
    (360, 5100.698, 5133.8057),
    (366, 4246.461, -1070.4012),
    (408, -1654.162, 4113.5234),
    (423, -3417.2847, 3439.1362),
    (436, -5697.321, 2345.4622),
    (444, 13.214523, 503.5337),
    (466, 7329.003, 4978.9854),
    (467, 4190.0723, -4594.558),
    (533, -2859.1477, 1265.8553),
    (588, -5128.834, -143.47086),
    (637, -7002.1685, 887.95056),
    (641, 4339.5894, 390.16492),
    (659, -1854.8397, -2844.748),
    (753, 2896.5203, 232.5791),
    (765, -319.2351, 67.684814),
    (775, 4551.378, 1300.8258),
];

/// TyrSharp takes a trajectory to end when the first of its two axes arrives, and we when the
/// last one does (docs/divergences/nav.md). That changes what a detour costs, so some plans
/// come out otherwise: 30 of these 800. With TyrSharp's end put back in `Traj2::duration`,
/// every one of them is the same, to the last random number drawn.
#[test]
fn plans_match_tyrsharp() {
    let cfg = planner_cfg();
    let (mut count, mut wrong_direct, mut wrong_draws) = (0, 0, 0);
    let mut differing = Vec::new();
    let mut records = records(include_str!("data/plan.txt"));
    while let Some(record) = records.next() {
        let mut line = Line::new(record);
        assert_eq!(line.word(), "Q");
        let index: u64 = line.word().parse().expect("an index");
        let mut map = Map::new(AREA, line.f32(), &trace_cfg());
        let query = Query {
            start: line.vec(),
            velocity: line.vec(),
            target: line.vec(),
            profile: Profile { speed: line.f32(), accel: line.f32() },
            robot_radius: ROBOT_RADIUS,
        };
        let mut memory =
            Memory { waypoint: line.point(), nearest_free: line.point(), rng: Rng::stream(1000, index) };
        let obstacles: usize = line.word().parse().expect("a count");
        for _ in 0..obstacles {
            add_obstacle(&mut map, records.next().expect("an obstacle"));
        }

        let mut line = Line::new(records.next().expect("the result"));
        assert_eq!(line.word(), "R");
        let (waypoint, remembered, nearest_free) = (line.vec(), line.point(), line.point());
        let mut state = [0_u8; Rng::SIZE];
        for word in state.as_chunks_mut::<8>().0 {
            word.copy_from_slice(&line.word().parse::<u64>().expect("a state word").to_le_bytes());
        }

        let ours = plan(&map, &mut memory, &query, &cfg);
        let mut our_state = [0_u8; Rng::SIZE];
        memory.rng.write(&mut our_state);
        let same_point = |a: Option<Vec2>, b: Option<Vec2>| match (a, b) {
            (Some(a), Some(b)) => close(a, b),
            (None, None) => true,
            _ => false,
        };
        let same = close(ours.waypoint, waypoint)
            && same_point(memory.waypoint, remembered)
            && same_point(memory.nearest_free, nearest_free);
        count += 1;
        wrong_draws += u32::from(our_state != state);
        // A plan that needs no detour does not depend on how long a trajectory lasts.
        wrong_direct += u32::from(!same && line.word() == "direct");
        if !same {
            differing.push((index, ours.waypoint));
        }
    }
    let indices: Vec<u64> = differing.iter().map(|(index, _)| *index).collect();
    println!(
        "{count} plans: {wrong_direct} direct ones differ, {wrong_draws} drew otherwise, differing: {indices:?}"
    );
    assert_eq!(count, 800);
    if EXACT {
        assert_eq!((wrong_direct, wrong_draws), (0, 0));
        assert_eq!(indices, DIFFERING.map(|(index, ..)| index));
        // What we plan instead is not checked against anything but itself: this notices a
        // change, and whoever makes one decides whether it is meant.
        for ((index, ours), (_, x, y)) in differing.iter().zip(DIFFERING) {
            assert!(close(*ours, Vec2::new(x, y)), "plan {index}: {ours}");
        }
    }
    assert!(differing.len() <= 40 && wrong_direct <= 2 && wrong_draws <= 2);
}
