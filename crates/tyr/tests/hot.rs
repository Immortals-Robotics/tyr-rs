//! Changing the AI in the middle of a game. The libraries are the examples of this package.

// clippy.toml allows it inside `#[test]` functions, but not in the helpers beside them.
#![allow(clippy::unwrap_used)]

mod common;
#[path = "common/example.rs"]
mod example;

use std::fs;
use std::path::Path;

use base::field::Division;
use base::ids::Module;
use base::time::Duration;
use common::{BLUE, Dir, START, YELLOW, id, logs};
use example::example;
use jobs::Jobs;
use tyr::modules::Modules;
use tyr::pipeline::Reloaded;
use tyr::reload::{Code, Error, Watcher, load};
use tyr::replay::{self, Options};
use tyr::simdrive::{self, RefereeOrder, Run, Scenario, hash, line_up, panics, step};

fn code(name: &str) -> Code {
    load(&example(name)).unwrap()
}

fn a_game() -> Scenario {
    Scenario {
        robots: line_up(Division::B, 6),
        division: Division::B,
        referee: vec![(Duration::from_millis(100), RefereeOrder::ForceStart)],
        duration: Duration::from_secs(4),
        ..Scenario::seeded(5)
    }
}

fn begin() -> Run {
    guard::install_hook();
    simdrive::start(&a_game(), Jobs::new(2, "worker", Some(|_| guard::guard_worker())))
}

fn steps(run: &mut Run, count: usize) {
    for _ in 0..count {
        assert!(step(run));
    }
}

fn finish(mut run: Run) -> u64 {
    while step(&mut run) {}
    assert_eq!(panics(&run), 0);
    hash(&run)
}

/// Prevents: anything of the AI's state or of the world is lost or damaged on the way.
#[test]
fn the_same_ai_from_a_library_plays_on_as_if_nothing_had_happened() {
    let expected = finish(begin());

    let mut run = begin();
    steps(&mut run, 150);
    assert_eq!(run.headless.play_with(code("hot_same")), [Some(Reloaded::StateKept); 2]);
    steps(&mut run, 50);
    let again = code("hot_same");
    assert_eq!(run.headless.play_with(again), [Some(Reloaded::StateKept); 2]);
    assert_eq!(run.headless.play_with(again), [None; 2], "it has that already");
    assert_eq!(finish(run), expected);

    let scenario = Scenario { modules: Modules::Loaded(again), ..a_game() };
    assert_eq!(finish(simdrive::start(&scenario, Jobs::inline())), expected, "from the start");
}

#[test]
fn the_new_ai_plays_from_the_next_tick_on() {
    let mut run = begin();
    steps(&mut run, 150);
    run.headless.play_with(code("hot_other"));
    steps(&mut run, 1);
    for team in [YELLOW, BLUE] {
        let commands = &run.commands[team.index()].robots;
        // Yellow defends +x, so its AI sees the field turned.
        let speed = if team == YELLOW { -100.0 } else { 100.0 };
        for i in 0..6 {
            let command = commands.get(id(i)).unwrap();
            assert!((command.velocity.x - speed).abs() < 1e-3, "{team} {i}: {command:?}");
        }
    }
    assert_eq!(panics(&run), 0);
}

/// Prevents: new code reads the memory of a state that has another type.
#[test]
fn an_ai_with_another_state_starts_afresh() {
    let speed = |run: &Run| run.commands[BLUE.index()].robots.iter().next().unwrap().1.velocity.x;
    let mut run = begin();
    steps(&mut run, 150);
    let new = code("hot_new_state");
    assert_eq!(run.headless.play_with(new), [Some(Reloaded::Afresh); 2]);
    steps(&mut run, 3);
    assert_eq!(speed(&run), 3.0, "its first ticks");
    assert_eq!(run.headless.play_with(code("hot_new_state")), [Some(Reloaded::StateKept); 2]);
    steps(&mut run, 2);
    assert_eq!(speed(&run), 5.0, "it goes on counting");
    assert_eq!(run.headless.play_with(code("hot_same")), [Some(Reloaded::Afresh); 2]);
    finish(run);
}

/// Prevents: a panic in a library ends the process, or nobody can say where it was.
#[test]
fn a_panic_in_a_library_is_one_like_any_other() {
    let root = Dir::new("hot-panics");
    let jobs = Jobs::new(2, "worker", Some(|_| guard::guard_worker()));
    guard::install_hook();
    let scenario = Scenario { modules: Modules::Loaded(code("hot_panics")), ..a_game() };
    let (mut run, recorder, dir) =
        simdrive::start_recorded(&scenario, jobs, &root.0, START, common::SIZE).unwrap();
    steps(&mut run, 3);
    let before = panics(&run);
    assert!(before > 0);
    assert_eq!(run.headless.play_with(code("hot_same")), [Some(Reloaded::StateKept); 2]);
    steps(&mut run, 3);
    assert_eq!(panics(&run), before, "the next one mends it");
    assert!(run.roles.iter().all(Option::is_some));
    drop(run);
    recorder.stop().1.unwrap();

    let logs = logs(&dir);
    let panic =
        logs.iter().find(|line| line.contains("no plan for robot 2")).unwrap_or_else(|| panic!("{logs:?}"));
    assert!(panic.contains("hot_panics.rs:"), "{panic}");
}

/// Prevents: a panic of new code that makes its state ends the process.
#[test]
fn a_panic_before_the_first_tick_is_one_too() {
    let mut run = begin();
    steps(&mut run, 50);
    assert_eq!(run.headless.play_with(code("hot_panics_at_start")), [Some(Reloaded::Afresh); 2]);
    steps(&mut run, 2);
    assert_eq!(panics(&run), 4);
    run.headless.play_with(code("hot_same"));
    steps(&mut run, 10);
    assert_eq!(panics(&run), 4);
}

#[test]
fn a_library_for_another_stack_is_refused() {
    let error = load(&example("hot_interface")).unwrap_err();
    assert!(matches!(error, Error::Interface("the configuration of the AI")), "{error}");
}

/// Prevents: a file that is still being written is loaded, a broken one is tried for ever, or the
/// library that was there before the start is taken for a new one.
#[test]
fn a_library_is_loaded_when_it_is_complete() {
    let dir = Dir::new("hot-watcher");
    let library = dir.0.join("ai.dll");
    let mut watcher = Watcher::new(&library);
    assert!(watcher.poll().is_none(), "there is none");
    let good = fs::read(example("hot_same")).unwrap();
    fs::write(&library, &good[..good.len() / 2]).unwrap();
    assert!(watcher.poll().is_none(), "it is new");
    fs::write(&library, &good).unwrap();
    assert!(watcher.poll().is_none(), "it still grows");
    let first = (0..3).find_map(|_| watcher.poll()).unwrap().unwrap();
    assert!(watcher.poll().is_none(), "it has this one");
    assert!(Watcher::new(&library).poll().is_none(), "it was there before");

    fs::remove_file(&library).unwrap();
    assert!((0..3).all(|_| watcher.poll().is_none()));
    fs::write(&library, "not a library at all").unwrap();
    let error = (0..10).find_map(|_| watcher.poll()).unwrap().unwrap_err();
    assert!(matches!(error, Error::Load(_)), "{error}");
    assert!((0..10).all(|_| watcher.poll().is_none()), "once is enough");

    fs::write(&library, &good).unwrap();
    let second = (0..3).find_map(|_| watcher.poll()).unwrap().unwrap();
    assert!(first != second, "each is a copy of its own");
}

/// A change of the AI can be tried on a recording.
#[test]
fn a_recording_replays_with_a_loaded_ai() {
    let root = Dir::new("hot-replay");
    let scenario = Scenario { duration: Duration::from_secs(7), ..a_game() };
    let (mut run, recorder, dir) =
        simdrive::start_recorded(&scenario, Jobs::inline(), &root.0, START, common::SIZE).unwrap();
    while step(&mut run) {}
    drop(run);
    recorder.stop().1.unwrap();

    let replay = |dir: &Path, name, from: Option<i64>, record: bool| {
        let options = Options {
            cfg: None,
            teams: None,
            from: from.map(Duration::from_millis),
            to: None,
            record: record.then(|| root.0.join("again")),
            created: START,
            modules: Modules::Loaded(code(name)),
        };
        replay::run(dir, &options, Jobs::inline()).unwrap()
    };
    let same = replay(&dir, "hot_same", None, false);
    assert!(same.passed(), "{same}");
    let other = replay(&dir, "hot_other", None, false);
    assert!(other.mismatches > 0 && other.panics == 0, "{other}");

    // From the middle: with the state that the linked AI had.
    let same = replay(&dir, "hot_same", Some(3000), false);
    assert!(same.passed() && same.began.is_some_and(|began| began > Duration::ZERO), "{same}");
    assert_eq!(same.afresh, []);
    let other = replay(&dir, "hot_other", Some(3000), false);
    assert!(other.mismatches > 0 && other.panics == 0 && other.afresh.is_empty(), "{other}");
    // An AI with another state starts afresh, and has its own in what it records.
    let new = replay(&dir, "hot_new_state", Some(2500), true);
    assert_eq!(new.afresh, [YELLOW, BLUE].map(|team| (Module::Soccer, Some(team))));
    assert_eq!(new.panics, 0);
    let new = new.recorded.unwrap().0;
    let again = replay(&new, "hot_new_state", Some(3000), false);
    assert!(again.passed() && again.afresh.is_empty(), "{again}");
    assert_eq!(replay(&new, "hot_same", Some(3000), false).afresh.len(), 2);
}
