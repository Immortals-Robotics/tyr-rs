//! Scripted free kicks: what a play is, when it can be used, and what is wrong with it.
//!
//! A play is drawn for a team that attacks +x with the ball on the +y side of the field. On the
//! other side it is played mirrored. The AI runs plays (`soccer::script`) and the GUI edits them;
//! this crate is what both need to know, so that neither has to link the other.
//!
//! What happens in a play:
//!
//! 1. **Line up.** The kicker gets behind the ball, every runner goes to its start.
//! 2. **Run.** The runners set off, each so early that all of them arrive together with the ball.
//! 3. **Kick.** The kicker sends the ball to its target when that comes out.
//! 4. **Play on.** Each runner does what its [`After`] says until open play takes over.

#![forbid(unsafe_code)]
#![forbid(clippy::disallowed_macros, clippy::disallowed_methods, clippy::disallowed_types)]

mod check;
mod pass;
mod timing;

pub use check::{Fault, Faults, Point, allowed, faults, letter};
pub use pass::{MAX_BALL_SPEED, Pass, pass};
pub use timing::{Pace, Timing, run_time, timing};

use base::field::FieldGeometry;
use base::geom::Rect;
use base::rng::Rng;
use base::{Duration, FixedStr, FixedVec, Record, Vec2};
use config::Config;

/// The most plays in a playbook.
pub const MAX_PLAYS: usize = 32;
/// The most runners of a play: a full team less the keeper and the kicker.
pub const MAX_RUNNERS: usize = 9;
/// The most points a runner's run goes through after its start.
pub const MAX_RUN: usize = 4;

/// The playbook, as `soccer.plays` in the configuration.
#[derive(Config, Clone, Copy, PartialEq, Debug)]
pub struct Playbook {
    /// Take our free kicks with a play from the list when one fits. Without one the ball is
    /// chipped towards the best zone when the time is nearly up
    #[config(default = true)]
    pub enabled: bool,
    /// The plays. They are drawn for a team that attacks +x, with the ball on the +y side of the
    /// field, and are played mirrored on the other side. The GUI has an editor for them, the pane
    /// "Plays"
    #[config(default = FixedVec::new())]
    pub list: FixedVec<Play, MAX_PLAYS>,
}

#[derive(Config, Record, Clone, Copy, PartialEq, Debug)]
#[repr(C)]
pub struct Play {
    /// What it is called
    #[config(default = "new play".into())]
    pub name: FixedStr<32>,
    /// How often it is chosen, against the weights of the other plays that fit. Zero never
    #[config(default = 10.0, range = 0.0..=100.0, step = 1.0)]
    pub weight: f32,
    /// Where the ball has to be for the play to fit
    pub area: Area,
    /// How many robots stay back beside the goalkeeper
    #[config(default = 2, range = 0..=2)]
    pub defenders: u8,
    /// The kick
    pub ball: Ball,
    /// The robots that move for the kick. The kicker is not one of them
    #[config(default = FixedVec::new())]
    pub runners: FixedVec<Runner, MAX_RUNNERS>,
}

/// A part of the field, given by two opposite corners.
#[derive(Config, Record, Clone, Copy, PartialEq, Debug)]
#[repr(C)]
pub struct Area {
    /// The corner nearest to our goal and to the middle of the field
    #[config(default = Vec2::ZERO, unit = "mm")]
    pub min: Vec2,
    /// The corner nearest to their goal and to the touch line
    #[config(default = Vec2::new(6000.0, 4500.0), unit = "mm")]
    pub max: Vec2,
}

#[derive(Config, Record, Clone, Copy, PartialEq, Debug)]
#[repr(C)]
pub struct Ball {
    /// Where the ball is sent
    #[config(default = Vec2::new(3000.0, 0.0), unit = "mm")]
    pub target: Vec2,
    /// Along the ground or through the air
    #[config(default = Lift::Chip)]
    pub lift: Lift,
    /// For a flat kick, how fast the ball still is at the target
    #[config(default = 3000.0, unit = "mm/s", range = 0.0..=6500.0, step = 100.0)]
    pub speed: f32,
    /// For a chip, how much of the way to the target the ball flies before it first bounces
    #[config(default = 0.7, range = 0.1..=1.0, step = 0.05)]
    pub flight: f32,
}

#[derive(Config, Record, Clone, Copy, PartialEq, Eq, Debug, Default)]
#[repr(u8)]
pub enum Lift {
    Flat,
    #[default]
    Chip,
}

#[derive(Config, Record, Clone, Copy, PartialEq, Debug)]
#[repr(C)]
pub struct Runner {
    /// Where it lines up
    #[config(default = Vec2::new(2000.0, 0.0), unit = "mm")]
    pub start: Vec2,
    /// The points it then runs through. Without any it stays at its start
    #[config(default = FixedVec::new(), unit = "mm")]
    pub run: FixedVec<Vec2, MAX_RUN>,
    /// How long before the ball it arrives
    #[config(default = Duration::ZERO, range = Duration::ZERO..=Duration::from_secs(3))]
    pub early: Duration,
    /// The play can do without it: it is left out when there are too few robots, and the kick
    /// does not wait for it
    #[config(default = false)]
    pub optional: bool,
    /// What it does once the ball is kicked and it has arrived
    #[config(default = After::Receive)]
    pub after: After,
}

#[derive(Config, Record, Clone, Copy, PartialEq, Eq, Debug, Default)]
#[repr(u8)]
pub enum After {
    /// Waits for the ball. The one that ends up nearest to the kick's target steps into its way.
    #[default]
    Receive,
    /// Stays where it is for a while, in the opponents' way.
    Stay,
    /// Goes back to the AI when the ball is due.
    Free,
}

impl Runner {
    /// The start and then the run.
    pub fn points(&self) -> impl DoubleEndedIterator<Item = Vec2> + Clone + '_ {
        core::iter::once(self.start).chain(self.run.iter().copied())
    }

    /// Where the run ends.
    pub fn end(&self) -> Vec2 {
        self.run.last().copied().unwrap_or(self.start)
    }

    /// The point of the run it goes to after `passed` others. The start is number 0.
    pub fn point(&self, passed: usize) -> Vec2 {
        passed.checked_sub(1).map_or(self.start, |i| self.run.get(i).copied().unwrap_or(self.end()))
    }
}

impl Area {
    pub fn rect(&self) -> Rect {
        Rect { min: self.min, max: self.max }
    }
}

impl Play {
    /// How many robots it takes: the goalkeeper, the defenders, the kicker and the runners that are
    /// not optional.
    pub fn robots(&self) -> usize {
        let runners = self.runners.iter().filter(|runner| !runner.optional).count();
        2 + usize::from(self.defenders) + runners
    }

    /// The play for the ball on the other side of the field.
    pub fn mirrored(&self) -> Self {
        let mirror = |point: Vec2| Vec2::new(point.x, -point.y);
        let mut play = *self;
        play.area = Area {
            min: Vec2::new(self.area.min.x, -self.area.max.y),
            max: Vec2::new(self.area.max.x, -self.area.min.y),
        };
        play.ball.target = mirror(self.ball.target);
        for runner in play.runners.iter_mut() {
            runner.start = mirror(runner.start);
            runner.run.iter_mut().for_each(|point| *point = mirror(*point));
        }
        play
    }

    /// The play as it is played for a ball at `ball`.
    pub fn facing(&self, ball: Vec2) -> Self {
        if ball.y < 0.0 { self.mirrored() } else { *self }
    }

    /// The runner that the kick is for: the one that waits for the ball and ends up nearest to the
    /// target. Its number in the list.
    pub fn receiver(&self) -> Option<usize> {
        let receivers = self.runners.iter().enumerate().filter(|(_, r)| r.after == After::Receive);
        let distances = receivers.map(|(slot, runner)| (slot, runner.end().distance(self.ball.target)));
        distances.min_by(|a, b| a.1.total_cmp(&b.1)).map(|(slot, _)| slot)
    }

    /// Whether the ball is where the play wants it. Both sides of the field count.
    pub fn covers(&self, ball: Vec2) -> bool {
        self.area.rect().contains(Vec2::new(ball.x, ball.y.abs()))
    }

    /// A free kick that the play is for: near the middle of the part of its area that is on the
    /// field, or as near to `wish` as the rules and the area allow.
    pub fn spot(&self, field: &FieldGeometry, wish: Option<Vec2>) -> Vec2 {
        let lines = field.playing_area(0.0);
        let area = self.area.rect();
        let low = area.min.max(Vec2::new(lines.min.x, 0.0));
        let high = area.max.min(lines.max).max(low);
        let wish = wish.map(|wish| Vec2::new(wish.x, wish.y.abs()));
        let wish = wish.map_or((low + high) * 0.5, |wish| wish.clamp(low, high));
        free_kick_spot(field, wish)
    }
}

/// Where the rules put the ball of a free kick for something that happened at `at`: at least 200 mm
/// from the lines of the field and 1 m from both penalty areas.
pub fn free_kick_spot(field: &FieldGeometry, at: Vec2) -> Vec2 {
    const TO_LINES: f32 = 200.0;
    const TO_AREAS: f32 = 1000.0;
    let spot = field.playing_area(-TO_LINES).nearest_inside(at);
    // Closed far behind the goal line, so that nothing moves out that way.
    let areas =
        [field.own_penalty_area(TO_AREAS, field.length), field.opp_penalty_area(TO_AREAS, field.length)];
    areas.iter().fold(spot, |spot, area| if area.contains(spot) { area.nearest_outside(spot) } else { spot })
}

/// Picks one of the plays that fit, by their weights: the index in the list. A play with a
/// [`Fault`] on this field never fits. `robots` counts the goalkeeper.
pub fn choose(
    book: &Playbook,
    field: &FieldGeometry,
    ball: Vec2,
    robots: usize,
    rng: &mut Rng,
) -> Option<usize> {
    let fits = |play: &Play| {
        play.weight > 0.0 && play.robots() <= robots && play.covers(ball) && faults(play, field).is_empty()
    };
    if !book.enabled {
        return None;
    }
    let mut fitting: FixedVec<(u8, f32), MAX_PLAYS> = FixedVec::new();
    let mut total = 0.0;
    for (index, play) in book.list.iter().enumerate() {
        if fits(play) {
            total += play.weight;
            let _ = fitting.push((index as u8, total));
        }
    }
    // Drawn only when there is a choice, so that a playbook with one play changes no random number.
    let at = if fitting.len() > 1 { rng.range(0.0, total) } else { 0.0 };
    let chosen = fitting.iter().find(|(_, up_to)| at < *up_to).or(fitting.last());
    chosen.map(|(index, _)| usize::from(*index))
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIELD: FieldGeometry = FieldGeometry::DIVISION_A;

    fn play(name: &str, weight: f32) -> Play {
        Play { name: name.into(), weight, ..Play::default() }
    }

    fn book(plays: &[Play]) -> Playbook {
        let mut list = FixedVec::new();
        assert_eq!(list.extend_from_slice(plays), plays.len());
        Playbook { enabled: true, list }
    }

    #[test]
    fn a_play_reads_and_writes_as_tables() {
        let text = r#"
            [[list]]
            name = "far post"
            area = { min = [0.0, 0.0], max = [6000.0, 4500.0] }
            ball = { target = [3500.0, -1000.0], lift = "Flat" }

            [[list.runners]]
            start = [1000.0, -500.0]
            run = [[2000.0, -700.0], [3500.0, -1000.0]]
            early = "200ms"

            [[list.runners]]
            optional = true
            after = "Stay"
        "#;
        let (book, problems) = config::from_text::<Playbook>(text);
        assert!(problems.is_empty(), "{problems:?}");
        assert!(book.enabled);
        let play = &book.list[0];
        assert_eq!((play.name.as_str(), play.ball.lift, play.weight), ("far post", Lift::Flat, 10.0));
        assert_eq!(play.runners[0].end(), Vec2::new(3500.0, -1000.0));
        assert_eq!(play.runners[0].early, Duration::from_millis(200));
        assert_eq!(play.runners[1].after, After::Stay);
        assert_eq!(play.robots(), 5, "keeper, two defenders, kicker and one runner");
        let (again, problems) = config::from_text::<Playbook>(&config::to_text(&book));
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(again, book);
    }

    #[test]
    fn a_run_is_walked_point_by_point() {
        let mut runner = Runner { start: Vec2::X, ..Runner::default() };
        assert_eq!((runner.point(0), runner.point(1), runner.end()), (Vec2::X, Vec2::X, Vec2::X));
        runner.run = [Vec2::Y, Vec2::ONE].into_iter().collect();
        assert_eq!([0, 1, 2, 3].map(|i| runner.point(i)), [Vec2::X, Vec2::Y, Vec2::ONE, Vec2::ONE]);
        assert!(runner.points().eq([Vec2::X, Vec2::Y, Vec2::ONE]));
    }

    #[test]
    fn mirroring_twice_changes_nothing() {
        let mut original = play("a", 1.0);
        original.area = Area { min: Vec2::new(100.0, 200.0), max: Vec2::new(3000.0, 4000.0) };
        original.ball.target = Vec2::new(3000.0, 700.0);
        let runner = Runner {
            start: Vec2::new(500.0, -300.0),
            run: [Vec2::new(900.0, 400.0)].into_iter().collect(),
            ..Runner::default()
        };
        assert!(original.runners.push(runner));
        let mirrored = original.mirrored();
        assert_eq!(mirrored.mirrored(), original);
        assert_eq!(mirrored.runners[0].run[0], Vec2::new(900.0, -400.0));
        assert!(mirrored.area.rect().contains(Vec2::new(200.0, -300.0)));
        assert_eq!(original.facing(Vec2::new(0.0, -1.0)), mirrored);
        assert_eq!(original.facing(Vec2::new(0.0, 1.0)), original);
    }

    #[test]
    fn the_ball_is_for_the_receiver_nearest_to_its_target() {
        let mut play = play("a", 1.0);
        assert_eq!(play.receiver(), None);
        for (x, after) in [(1000.0, After::Receive), (2500.0, After::Receive), (3000.0, After::Stay)] {
            let run = [Vec2::new(x, 0.0)].into_iter().collect();
            assert!(play.runners.push(Runner { run, after, ..Runner::default() }));
        }
        assert_eq!(play.receiver(), Some(1));
    }

    #[test]
    fn both_sides_of_the_field_count() {
        let mut play = play("a", 1.0);
        play.area = Area { min: Vec2::new(1000.0, 2000.0), max: Vec2::new(3000.0, 4500.0) };
        assert!(play.covers(Vec2::new(2000.0, 3000.0)));
        assert!(play.covers(Vec2::new(2000.0, -3000.0)));
        assert!(!play.covers(Vec2::new(2000.0, 0.0)));
        assert!(!play.covers(Vec2::new(-2000.0, 3000.0)));
    }

    #[test]
    fn a_free_kick_is_never_too_close_to_an_area() {
        for (at, spot) in [
            ([1000.0, 2000.0], [1000.0, 2000.0]),
            ([6200.0, 4400.0], [5800.0, 4300.0]),
            ([5900.0, 100.0], [3200.0, 100.0]),
            ([5900.0, 1700.0], [5800.0, 2800.0]),
            ([-5900.0, -1700.0], [-5800.0, -2800.0]),
        ] {
            let moved = free_kick_spot(&FIELD, at.into());
            assert!(moved.distance(spot.into()) < 0.1, "{at:?} to {moved}, not {spot:?}");
        }
    }

    #[test]
    fn the_weights_decide_how_often() {
        let book = book(&[play("a", 10.0), play("never", 0.0), play("b", 30.0)]);
        let seed = 5;
        let mut rng = Rng::new(seed);
        let mut counts = [0; 3];
        for _ in 0..4000 {
            counts[choose(&book, &FIELD, Vec2::new(100.0, 100.0), 11, &mut rng).unwrap()] += 1;
        }
        assert_eq!(counts[1], 0);
        assert!((900..1100).contains(&counts[0]), "seed {seed}: {counts:?}");
    }

    #[test]
    fn only_a_play_that_fits_is_chosen() {
        let mut needs_two = play("a", 10.0);
        for y in [0.0, 1000.0] {
            let runner = Runner { start: Vec2::new(1000.0, y), ..Runner::default() };
            assert!(needs_two.runners.push(runner));
        }
        let ball = Vec2::new(2000.0, -1000.0);
        let chosen = |book: &Playbook, ball, robots| choose(book, &FIELD, ball, robots, &mut Rng::new(1));
        let mut book = book(&[needs_two]);
        assert_eq!(chosen(&book, ball, 6), Some(0));
        assert_eq!(chosen(&book, ball, 5), None, "too few robots");
        assert_eq!(chosen(&book, Vec2::new(-10.0, 0.0), 6), None, "the ball is elsewhere");
        book.list[0].runners[0].optional = true;
        assert_eq!(chosen(&book, ball, 5), Some(0), "it can do without that one");
        book.enabled = false;
        assert_eq!(chosen(&book, ball, 6), None);
        book.enabled = true;
        book.list[0].runners[1].start = FIELD.opp_goal();
        assert_eq!(chosen(&book, ball, 6), None, "against the rules");
    }
}
