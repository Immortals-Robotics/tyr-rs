//! What can be taken hold of in a play, and what becomes of the play when it is moved.
//!
//! Everything here is in the frame that plays are drawn in: they attack +x, and the ball is on the
//! +y side.

use base::Vec2;
use base::field::FieldGeometry;
use base::geom::Segment;
use playbook::{Area, MAX_RUNNERS, Play, Playbook, Point, Runner, allowed};

/// What is dragged stops at multiples of this, mm.
const GRID: f32 = 10.0;
/// The area is never made smaller than this, or there would be nothing left to take hold of, mm.
const MIN_AREA: f32 = 200.0;

/// Something on the field that can be dragged.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Part {
    /// Where the free kick is, to look at the play from there. It is not part of the play.
    Ball,
    Target,
    Point(Point),
    /// The middle of the leg that ends at this point. Moving it bends the leg with a new point.
    Leg(Point),
    /// A side or a corner of the area: for each axis the lower side (-1), the upper one (1) or
    /// neither (0).
    Area {
        x: i8,
        y: i8,
    },
}

const SIDES: [(i8, i8); 8] = [(-1, -1), (1, -1), (-1, 1), (1, 1), (-1, 0), (1, 0), (0, -1), (0, 1)];

pub fn has_room(runner: &Runner) -> bool {
    runner.run.len() < playbook::MAX_RUN
}

/// Every point of the play.
pub fn points(play: &Play) -> impl Iterator<Item = (Point, Vec2)> + '_ {
    play.runners.iter().enumerate().flat_map(|(r, runner)| {
        runner.points().enumerate().map(move |(i, at)| (Point { runner: r as u8, index: i as u8 }, at))
    })
}

/// The legs that can be bent, with their middles: those of `runner`.
pub fn legs(play: &Play, runner: u8) -> impl Iterator<Item = (Point, Vec2)> + '_ {
    let found = play.runners.get(usize::from(runner)).filter(|runner| has_room(runner));
    found.into_iter().flat_map(move |found| {
        let middles = found.points().zip(found.points().skip(1)).enumerate();
        middles.map(move |(i, (a, b))| (Point { runner, index: i as u8 + 1 }, (a + b) * 0.5))
    })
}

/// The part within `reach` of a point and where that part is. What is on top is found first: the
/// points of the runner that is `selected`, then whatever is nearest, then the sides of the area.
pub fn part_at(
    play: &Play,
    ball: Vec2,
    selected: Option<Point>,
    at: Vec2,
    reach: f32,
) -> Option<(Part, Vec2)> {
    let runner = selected.map(|point| point.runner);
    let points = || points(play).map(|(point, place)| (Part::Point(point), place));
    let own = |(part, _): &(Part, Vec2)| matches!(part, Part::Point(point) if Some(point.runner) == runner);
    nearest(points().filter(own), at, reach)
        .or_else(|| nearest([(Part::Ball, ball), (Part::Target, play.ball.target)].into_iter(), at, reach))
        .or_else(|| nearest(points(), at, reach))
        .or_else(|| {
            let legs = runner.into_iter().flat_map(|runner| legs(play, runner));
            nearest(legs.map(|(point, place)| (Part::Leg(point), place)), at, reach)
        })
        .or_else(|| side_at(play.area, at, reach))
}

fn nearest(parts: impl Iterator<Item = (Part, Vec2)>, at: Vec2, reach: f32) -> Option<(Part, Vec2)> {
    let near = parts.filter(|(_, place)| place.distance(at) <= reach);
    near.min_by(|a, b| a.1.distance(at).total_cmp(&b.1.distance(at)))
}

/// Where a side or a corner of the area is.
pub fn side(area: Area, x: i8, y: i8) -> Vec2 {
    let area = area.rect();
    area.center() + area.size() * 0.5 * Vec2::new(f32::from(x), f32::from(y))
}

/// A side can be taken anywhere along it. The corners come first: near one, its sides are as near.
fn side_at(area: Area, at: Vec2, reach: f32) -> Option<(Part, Vec2)> {
    let found = SIDES.into_iter().find(|&(x, y)| {
        let along = area.rect().size() * 0.5 * Vec2::new(f32::from(x == 0), f32::from(y == 0));
        let middle = side(area, x, y);
        Segment::new(middle - along, middle + along).distance(at) <= reach
    });
    found.map(|(x, y)| (Part::Area { x, y }, side(area, x, y)))
}

fn round(at: Vec2) -> Vec2 {
    // Adding zero turns -0 into 0.
    (at / GRID).round() * GRID + Vec2::ZERO
}

/// The nearest place for the target of a kick: on the field or in their goal.
fn target(field: &FieldGeometry, at: Vec2) -> Vec2 {
    let mut lines = field.playing_area(0.0);
    if at.y.abs() < field.goal_width / 2.0 {
        lines.max.x += field.goal_depth;
    }
    lines.nearest_inside(at)
}

/// The play once a part of it is at `to`, or as near as the rules allow, and what the part is called
/// in it. The ball is not in the play.
pub fn moved(play: &Play, part: Part, to: Vec2, field: &FieldGeometry) -> Play {
    let mut play = *play;
    let to = round(to);
    match part {
        Part::Ball => {}
        Part::Target => play.ball.target = target(field, to),
        Part::Point(point) => {
            if let Some(place) = place_mut(&mut play, point) {
                *place = allowed(field, to, point.index == 0);
            }
        }
        Part::Leg(point) => {
            insert(&mut play, point, to, field);
        }
        Part::Area { x, y } => {
            let lines = field.playing_area(0.0);
            // Both sides of the field count, so the area is only drawn for one.
            let lowest = Vec2::new(lines.min.x, 0.0);
            let area = &mut play.area;
            for (axis, side) in [x, y].into_iter().enumerate() {
                match side {
                    -1 => area.min[axis] = to[axis].min(area.max[axis] - MIN_AREA).max(lowest[axis]),
                    1 => area.max[axis] = to[axis].max(area.min[axis] + MIN_AREA).min(lines.max[axis]),
                    _ => {}
                }
            }
        }
    }
    play
}

pub fn place(play: &Play, point: Point) -> Option<Vec2> {
    let runner = play.runners.get(usize::from(point.runner))?;
    runner.points().nth(point.index.into())
}

pub fn place_mut(play: &mut Play, point: Point) -> Option<&mut Vec2> {
    let runner = play.runners.get_mut(usize::from(point.runner))?;
    match point.index {
        0 => Some(&mut runner.start),
        index => runner.run.get_mut(usize::from(index) - 1),
    }
}

/// Puts a new point into a run, in front of the one that `point` names now. False when the run is full.
pub fn insert(play: &mut Play, point: Point, at: Vec2, field: &FieldGeometry) -> bool {
    let Some(runner) = play.runners.get_mut(usize::from(point.runner)) else { return false };
    let index = usize::from(point.index).saturating_sub(1).min(runner.run.len());
    runner.run.insert(index, allowed(field, round(at), false))
}

/// Adds a point to the end of a run and returns it.
pub fn append(play: &mut Play, runner: u8, at: Vec2, field: &FieldGeometry) -> Option<Point> {
    let index = play.runners.get(usize::from(runner))?.run.len() as u8 + 1;
    let point = Point { runner, index };
    insert(play, point, at, field).then_some(point)
}

/// Takes a point away, and with its start the whole runner. Returns what to select then.
pub fn remove(play: &mut Play, point: Point) -> Option<Point> {
    let runner = usize::from(point.runner);
    let found = play.runners.get_mut(runner)?;
    match usize::from(point.index).checked_sub(1) {
        None => {
            play.runners.remove(runner);
            None
        }
        Some(index) => {
            if index < found.run.len() {
                found.run.remove(index);
            }
            Some(Point { index: index as u8, ..point })
        }
    }
}

/// Adds a runner and returns its start.
pub fn add_runner(play: &mut Play, at: Vec2, field: &FieldGeometry) -> Option<Point> {
    let runner = play.runners.len() as u8;
    let start = allowed(field, round(at), true);
    play.runners.push(Runner { start, ..Runner::default() }).then_some(Point { runner, index: 0 })
}

/// A place for a new runner that nobody lines up at yet.
pub fn free_start(play: &Play, field: &FieldGeometry) -> Vec2 {
    let taken = |at: Vec2| play.runners.iter().any(|r| r.start.distance(at) < 3.0 * field.robot_radius);
    let places = (0..=MAX_RUNNERS).map(|i| Vec2::new(1000.0, 1500.0 - 500.0 * i as f32));
    places.into_iter().find(|at| !taken(*at)).unwrap_or(Vec2::ZERO)
}

/// `name`, or with a number behind it when another play has that name.
pub fn free_name(book: &Playbook, name: &str) -> String {
    let taken = |name: &str| book.list.iter().any(|play| play.name.as_str() == name);
    if !name.is_empty() && !taken(name) {
        return name.to_string();
    }
    // A name that was copied before has a number already.
    let base = name.trim_end_matches(|c: char| c.is_ascii_digit()).trim_end();
    let base = if base.is_empty() { "play" } else { base };
    // What is longer than a name can be would be cut, and with it the number.
    let base: String = base.chars().take(24).collect();
    let numbered = (2..).map(|number| format!("{base} {number}"));
    numbered.into_iter().find(|name| !taken(name)).expect("there are fewer plays than numbers")
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIELD: FieldGeometry = FieldGeometry::DIVISION_A;
    const BALL: Vec2 = Vec2::new(4000.0, 3000.0);

    fn play() -> Play {
        let runner = |start: [f32; 2], run: &[[f32; 2]]| Runner {
            start: start.into(),
            run: run.iter().map(|at| Vec2::from_array(*at)).collect(),
            ..Runner::default()
        };
        let runners = [
            runner([0.0, 0.0], &[[1000.0, 0.0], [2000.0, 1000.0]]),
            runner([0.0, -1000.0], &[[1000.0, -1000.0]]),
        ];
        Play { runners: runners.into_iter().collect(), ..Play::default() }
    }

    fn point(runner: u8, index: u8) -> Point {
        Point { runner, index }
    }

    #[test]
    fn the_selected_runner_is_on_top() {
        let mut play = play();
        play.runners[1].run[0] = Vec2::new(1030.0, 0.0);
        let at =
            |selected, x: f32| part_at(&play, BALL, selected, Vec2::new(x, 0.0), 50.0).map(|(part, _)| part);
        assert_eq!(at(None, 1000.0), Some(Part::Point(point(0, 1))));
        assert_eq!(at(Some(point(1, 0)), 1000.0), Some(Part::Point(point(1, 1))));
        // Legs bend only for the one that is selected.
        assert_eq!(at(None, 500.0), Some(Part::Area { x: 0, y: -1 }));
        assert_eq!(at(Some(point(0, 0)), 500.0), Some(Part::Leg(point(0, 1))));
    }

    #[test]
    fn bending_a_leg_adds_a_point_in_it() {
        let bent = moved(&play(), Part::Leg(point(0, 2)), Vec2::new(1504.0, 1203.0), &FIELD);
        let run = [[1000.0, 0.0], [1500.0, 1200.0], [2000.0, 1000.0]].map(Vec2::from_array);
        assert_eq!(bent.runners[0].run.as_slice(), run);
        assert_eq!(bent.runners[1], play().runners[1]);
    }

    #[test]
    fn nothing_can_be_put_where_the_rules_forbid_it() {
        testkit::for_seeds(10, |seed| {
            let mut rng = base::rng::Rng::new(seed);
            let parts = [Part::Target, Part::Point(point(0, 0)), Part::Point(point(1, 1))];
            for i in 0..300 {
                let to = Vec2::new(rng.range(-9000.0, 9000.0), rng.range(-7000.0, 7000.0));
                let side = SIDES[i % SIDES.len()];
                let area = Part::Area { x: side.0, y: side.1 };
                for part in parts.into_iter().chain([area]) {
                    let moved = moved(&play(), part, to, &FIELD);
                    let faults = playbook::faults(&moved, &FIELD);
                    let faults: Vec<_> =
                        faults.iter().filter(|f| !matches!(f, playbook::Fault::Collide(..))).collect();
                    assert!(faults.is_empty(), "seed {seed}, {part:?} to {to}: {faults:?}");
                }
            }
        });
    }

    #[test]
    fn points_go_one_by_one_and_the_start_takes_the_runner() {
        let mut play = play();
        assert_eq!(remove(&mut play, point(0, 1)), Some(point(0, 0)));
        assert_eq!(play.runners[0].run.as_slice(), [Vec2::new(2000.0, 1000.0)]);
        assert_eq!(remove(&mut play, point(0, 0)), None);
        assert_eq!((play.runners.len(), play.runners[0].start.y), (1, -1000.0));
        // What is not there any more is no reason to panic.
        assert_eq!(remove(&mut play, point(5, 0)), None);
        assert_eq!(place(&play, point(0, 3)), None);
    }

    #[test]
    fn a_run_and_a_play_can_be_full() {
        let mut play = play();
        let at = Vec2::new(1000.0, 2000.0);
        assert_eq!(append(&mut play, 1, at, &FIELD), Some(point(1, 2)));
        while append(&mut play, 1, at, &FIELD).is_some() {}
        assert_eq!(play.runners[1].run.len(), playbook::MAX_RUN);
        assert_eq!(legs(&play, 1).count(), 0);
        for _ in 0..20 {
            let start = free_start(&play, &FIELD);
            add_runner(&mut play, start, &FIELD);
        }
        assert_eq!(play.runners.len(), MAX_RUNNERS);
        assert!(playbook::faults(&play, &FIELD).iter().all(|fault| *fault == playbook::Fault::TooManyRobots));
    }

    #[test]
    fn no_two_plays_get_one_name() {
        let mut book = Playbook::default();
        for name in ["far post", "far post", "far post 2", ""] {
            let name = free_name(&book, name);
            assert!(book.list.push(Play { name: name.as_str().into(), ..Play::default() }));
        }
        let names: Vec<_> = book.list.iter().map(|play| play.name.to_string()).collect();
        assert_eq!(names, ["far post", "far post 2", "far post 3", "play 2"]);
    }
}
