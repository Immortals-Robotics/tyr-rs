//! What is wrong with a play on a given field.

use core::fmt;

use base::field::FieldGeometry;
use base::{FixedVec, Vec2};

use crate::{MAX_RUN, MAX_RUNNERS, Play, Runner};

/// At a free kick robots keep this far from the opponents' penalty area, edge to line. The rules
/// say 200 mm.
const KEEP_OUT: f32 = 220.0;

/// The most robots of a team.
const TEAM: usize = 11;

/// A point of a play: which runner's, and how many come before it on its way.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Point {
    pub runner: u8,
    pub index: u8,
}

/// A reason not to use a play.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Fault {
    /// The corners of the area are the wrong way round, or it has no size.
    #[default]
    NoArea,
    /// No ball that is on the field can be in the area.
    AreaOutside,
    /// It needs more robots than a team has.
    TooManyRobots,
    TargetOutside,
    Outside(Point),
    /// In one of the penalty areas, or at the start too close to theirs.
    InPenaltyArea(Point),
    /// Two runners line up, or end up, on the same spot.
    Collide(u8, u8),
}

/// One for the play as a whole and up to one for each point.
pub type Faults = FixedVec<Fault, { 4 + MAX_RUNNERS * (MAX_RUN + 2) }>;

/// Everything that is wrong with `play` on `field`.
pub fn faults(play: &Play, field: &FieldGeometry) -> Faults {
    let mut out = Faults::new();
    // It has room for all there can be.
    let mut add = |fault: Fault| _ = out.push(fault);

    let area = play.area.rect();
    let lines = field.playing_area(0.0);
    if area.min.x >= area.max.x || area.min.y >= area.max.y {
        add(Fault::NoArea);
    } else if area.min.x > lines.max.x
        || area.max.x < lines.min.x
        || area.min.y > lines.max.y
        || area.max.y < 0.0
    {
        add(Fault::AreaOutside);
    }
    if play.robots() > TEAM {
        add(Fault::TooManyRobots);
    }
    // A goal is a target too.
    let goal = field.opp_goal();
    let in_goal =
        |p: Vec2| p.x <= goal.x + field.goal_depth && p.x >= goal.x && p.y.abs() < field.goal_width / 2.0;
    if !lines.contains(play.ball.target) && !in_goal(play.ball.target) {
        add(Fault::TargetOutside);
    }

    let radius = field.robot_radius;
    let own_area = field.own_penalty_area(radius, 0.0);
    for (r, runner) in play.runners.iter().enumerate() {
        for (i, at) in runner.points().enumerate() {
            let point = Point { runner: r as u8, index: i as u8 };
            // Until the kick they have to stand clear of the area. A run may end right at it.
            let margin = if i == 0 { radius + KEEP_OUT } else { radius };
            if !lines.contains(at) {
                add(Fault::Outside(point));
            } else if own_area.contains(at) || field.opp_penalty_area(margin, 0.0).contains(at) {
                add(Fault::InPenaltyArea(point));
            }
        }
        let close = |a: Vec2, b: Vec2| a.distance(b) < 2.0 * radius;
        let same = |other: &Runner| close(runner.start, other.start) || close(runner.end(), other.end());
        // The first one only: that is enough to say where to look.
        if let Some(other) = play.runners.iter().skip(r + 1).position(same) {
            add(Fault::Collide(r as u8, (r + 1 + other) as u8));
        }
    }
    out
}

/// The nearest place to `at` for a point of a run, or for where a runner lines up, that is no
/// [`Fault`] by itself.
pub fn allowed(field: &FieldGeometry, at: Vec2, is_start: bool) -> Vec2 {
    /// A place right at the edge still counts as inside.
    const PAST: f32 = 1.0;
    let radius = field.robot_radius;
    let margin = if is_start { radius + KEEP_OUT } else { radius };
    let at = field.playing_area(0.0).nearest_inside(at);
    // Closed far behind the goal line, so that nothing moves out that way.
    let areas = [
        field.own_penalty_area(radius + PAST, field.length),
        field.opp_penalty_area(margin + PAST, field.length),
    ];
    areas.iter().fold(at, |at, area| if area.contains(at) { area.nearest_outside(at) } else { at })
}

/// The letter that people see for a runner.
pub fn letter(runner: u8) -> char {
    char::from(b'A' + runner.min(25))
}

/// For a person who edits the play.
impl fmt::Display for Fault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let place = |f: &mut fmt::Formatter<'_>, point: &Point| match point.index {
            0 => write!(f, "The start of runner {}", letter(point.runner)),
            i => write!(f, "Point {i} of runner {}", letter(point.runner)),
        };
        match self {
            Self::NoArea => write!(f, "The area for the ball is empty"),
            Self::AreaOutside => write!(f, "The area for the ball is outside the field"),
            Self::TooManyRobots => write!(f, "It needs more than {TEAM} robots"),
            Self::TargetOutside => write!(f, "The target of the kick is outside the field"),
            Self::Outside(point) => {
                place(f, point)?;
                write!(f, " is outside the field")
            }
            Self::InPenaltyArea(point) => {
                place(f, point)?;
                write!(f, " is in a penalty area or too close to it")
            }
            Self::Collide(a, b) => {
                write!(f, "Runners {} and {} stand on the same spot", letter(*a), letter(*b))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Area;

    const FIELD: FieldGeometry = FieldGeometry::DIVISION_A;

    fn with(points: &[&[[f32; 2]]]) -> Play {
        let mut play = Play::default();
        for points in points {
            let mut points = points.iter().map(|p| Vec2::from_array(*p));
            let start = points.next().unwrap();
            assert!(play.runners.push(Runner { start, run: points.collect(), ..Runner::default() }));
        }
        play
    }

    #[test]
    fn a_play_within_the_rules_has_no_faults() {
        let play = with(&[&[[0.0, 0.0], [4000.0, 0.0]], &[[3800.0, 500.0]], &[[5000.0, 2500.0]]]);
        assert_eq!(faults(&play, &FIELD).as_slice(), []);
    }

    #[test]
    fn each_fault_is_found() {
        let first = |play: &Play| {
            let faults = faults(play, &FIELD);
            assert_eq!(faults.len(), 1, "{faults:?}");
            faults[0]
        };
        let at = |runner, index| Point { runner, index };
        // Theirs starts at x = 4200 and ours ends at -4200.
        assert_eq!(first(&with(&[&[[0.0, 0.0], [4150.0, 0.0]]])), Fault::InPenaltyArea(at(0, 1)));
        assert_eq!(first(&with(&[&[[4000.0, 0.0]]])), Fault::InPenaltyArea(at(0, 0)));
        assert_eq!(first(&with(&[&[[-4300.0, 0.0]]])), Fault::InPenaltyArea(at(0, 0)));
        assert_eq!(first(&with(&[&[[0.0, 0.0]], &[[0.0, 4600.0]]])), Fault::Outside(at(1, 0)));
        assert_eq!(first(&with(&[&[[0.0, 0.0]], &[[900.0, 0.0], [100.0, 0.0]]])), Fault::Collide(0, 1));

        let mut play = Play::default();
        play.ball.target = Vec2::new(6100.0, 0.0);
        assert!(faults(&play, &FIELD).is_empty(), "in the goal");
        play.ball.target = Vec2::new(6100.0, 1500.0);
        assert_eq!(first(&play), Fault::TargetOutside);

        let mut play = Play { area: Area { min: Vec2::ZERO, max: Vec2::ZERO }, ..Play::default() };
        assert_eq!(first(&play), Fault::NoArea);
        play.area = Area { min: Vec2::new(5000.0, 0.0), max: Vec2::new(6000.0, 4500.0) };
        assert!(faults(&play, &FIELD).is_empty());
        assert_eq!(faults(&play, &FieldGeometry::DIVISION_B)[0], Fault::AreaOutside);
    }

    #[test]
    fn what_is_allowed_is_no_fault() {
        testkit::for_seeds(20, |seed| {
            let mut rng = base::rng::Rng::new(seed);
            for _ in 0..200 {
                let at = Vec2::new(rng.range(-8000.0, 8000.0), rng.range(-6000.0, 6000.0));
                let (start, end) = (allowed(&FIELD, at, true), allowed(&FIELD, at, false));
                let play = with(&[&[start.to_array(), end.to_array()]]);
                let faults = faults(&play, &FIELD);
                assert!(faults.is_empty(), "seed {seed}: {at} gives {start} and {end}: {faults:?}");
            }
        });
        let fine = Vec2::new(1000.0, -500.0);
        assert_eq!(allowed(&FIELD, fine, true), fine);
    }

    #[test]
    fn there_is_room_for_every_fault() {
        let outside = Vec2::splat(1e6);
        let runner =
            Runner { start: outside, run: [outside; MAX_RUN].into_iter().collect(), ..Runner::default() };
        let mut play = Play {
            area: Area { min: Vec2::ZERO, max: Vec2::ZERO },
            runners: [runner; MAX_RUNNERS].into_iter().collect(),
            ..Play::default()
        };
        play.ball.target = outside;
        // All but the last runner collide with the next one.
        let expected = 3 + MAX_RUNNERS * (MAX_RUN + 1) + MAX_RUNNERS - 1;
        assert_eq!(faults(&play, &FIELD).len(), expected);
    }
}
