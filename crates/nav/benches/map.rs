//! `cargo bench -p nav --bench map`: the questions the planner asks the obstacle map, on a
//! division A field with a busy set of obstacles.

use std::hint::black_box;

use base::Vec2;
use base::geom::{Circle, Rect};
use base::rng::Rng;
use nav::map::{Kind, Map, Mask, Shape, TraceCfg};
use nav::traj::{Path, Profile, Traj2, bang_bang};

const PROFILE: Profile = Profile { speed: 3300.0, accel: 4000.0 };
const ROBOTS: usize = 30;
const LOOKAHEAD: f32 = 3.0;

fn rect(x: (f32, f32), y: (f32, f32)) -> Shape {
    Shape::Rect(Rect { min: Vec2::new(x.0, y.0), max: Vec2::new(x.1, y.1) })
}

/// The walls of both goals and both penalty areas: what is there in every game.
fn field() -> Map {
    let area = Rect { min: Vec2::new(-6610.0, -5110.0), max: Vec2::new(6610.0, 5110.0) };
    let mut map = Map::new(area, 90.0, &TraceCfg::default());
    for side in [-1.0, 1.0] {
        let x = |a: f32, b: f32| if side < 0.0 { (-b, -a) } else { (a, b) };
        map.add(rect(x(6000.0, 6200.0), (900.0, 920.0)), Kind::Physical);
        map.add(rect(x(6000.0, 6200.0), (-920.0, -900.0)), Kind::Physical);
        map.add(rect(x(6180.0, 6200.0), (-920.0, 920.0)), Kind::Physical);
        map.add(rect(x(4200.0, 6300.0), (-1800.0, 1800.0)), Kind::Virtual);
    }
    map
}

/// Adds robots at random places that `keep` accepts.
fn add_robots(map: &mut Map, rng: &mut Rng, keep: impl Fn(Circle) -> bool) {
    let mut left = ROBOTS;
    while left > 0 {
        let center = rng.in_rect(Vec2::new(-6000.0, -4500.0), Vec2::new(6000.0, 4500.0));
        let robot = Circle::new(center, rng.range(90.0, 240.0));
        if keep(robot) {
            map.add(Shape::Circle(robot), Kind::Physical);
            left -= 1;
        }
    }
}

/// The least distance from `path` to `p`.
fn distance(path: &Traj2, p: Vec2) -> f32 {
    let end = path.duration();
    (0..=300).map(|step| path.pos(end * step as f32 / 300.0).distance(p)).fold(f32::INFINITY, f32::min)
}

fn main() {
    let mut rng = Rng::new(1);
    // Turns as it goes, so that its box is much larger than the path.
    let path =
        bang_bang(Vec2::new(-3500.0, -3500.0), Vec2::new(2500.0, -800.0), Vec2::new(3500.0, 3500.0), PROFILE);
    let first = |name: &str, map: &Map, path: &Traj2| {
        testkit::bench(name, || black_box(map).first_collision(black_box(path), LOOKAHEAD, Mask::All));
    };

    // Along the side line, with every robot elsewhere.
    let open_path = bang_bang(Vec2::new(-4000.0, 4200.0), Vec2::ZERO, Vec2::new(4000.0, 3900.0), PROFILE);
    let mut open = field();
    add_robots(&mut open, &mut rng, |robot| robot.center.y + robot.radius < 3700.0);
    assert_eq!(open.first_collision(&open_path, LOOKAHEAD, Mask::All), None);
    first("first_collision, open", &open, &open_path);

    let mut graze = field();
    add_robots(&mut graze, &mut rng, |robot| distance(&path, robot.center) > robot.radius + 110.0);
    assert_eq!(graze.first_collision(&path, LOOKAHEAD, Mask::All), None);
    first("first_collision, past robots", &graze, &path);

    let mut late = graze;
    late.add(Shape::Circle(Circle::new(path.pos(2.1), 90.0)), Kind::Physical);
    let hit = late.first_collision(&path, LOOKAHEAD, Mask::All);
    assert!(hit.is_some_and(|t| (1.9..2.1).contains(&t)), "{hit:?}");
    first("first_collision, hits after 2 s", &late, &path);

    // A stopped game, with the robot next to the ball.
    let mut inside = graze;
    inside.add(Shape::Circle(Circle::new(path.pos(0.0), 1200.0)), Kind::Virtual);
    assert!(inside.reach_free(&path, LOOKAHEAD, Mask::All).is_some_and(|t| t > 0.3));
    testkit::bench("reach_free, from inside", || {
        black_box(&inside).reach_free(black_box(&path), LOOKAHEAD, Mask::All)
    });

    // Enough of them that the branch predictor cannot learn the answers.
    let points: Vec<Vec2> =
        (0..1024).map(|_| rng.in_rect(Vec2::new(-6500.0, -5000.0), Vec2::new(6500.0, 5000.0))).collect();
    testkit::bench("blocked, 1024 points", || {
        points.iter().filter(|p| black_box(&graze).blocked(**p, 0.0, Mask::All)).count()
    });
    testkit::bench("blocked, 1024 points, extra", || {
        points.iter().filter(|p| black_box(&graze).blocked(**p, 100.0, Mask::All)).count()
    });
    let steps: Vec<(Vec2, Vec2)> = points.iter().map(|p| (*p, rng.in_circle(*p, 125.0))).collect();
    testkit::bench("hits_segment, 1024 short", || {
        steps.iter().filter(|(a, b)| black_box(&graze).hits_segment(*a, *b, Mask::All)).count()
    });
    testkit::bench("hits_segment, 1023 long", || {
        points.windows(2).filter(|ends| black_box(&graze).hits_segment(ends[0], ends[1], Mask::All)).count()
    });
}
