//! A free kick with a play, in the simulator with the real modules.
#![allow(clippy::unwrap_used)]

mod common;

use std::path::Path;

use base::Vec2;
use common::{Dir, START};
use jobs::Jobs;
use playbook::Play;
use record::reader::Reader;
use tyr::shell_cfg::Cfg;
use tyr::tryout::{Options, run};

/// The first play of the project that is switched on.
fn options() -> Options {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/config.toml");
    let (cfg, _) = config::from_text::<Cfg>(&std::fs::read_to_string(path).unwrap());
    let play: Play = *cfg.soccer.plays.list.iter().find(|play| play.weight > 0.0).unwrap();
    Options { cfg, play, ball: None, opponents: 0, seed: 1, record: None }
}

#[test]
fn a_play_is_played_and_can_be_looked_at() {
    let root = Dir::new("tryout");
    let options = options();
    let report = run(&options, Jobs::inline()).unwrap();
    let kicked = report.kicked.expect("somebody takes the free kick");
    assert!(kicked.as_secs_f32() < 5.0, "in time: {report}");
    let arrival = report.arrival.as_ref().unwrap();
    assert_eq!(arrival.runners.len(), options.play.runners.len());
    assert!(arrival.runners.iter().all(Option::is_some), "a full team has everybody: {report}");

    // Recording it changes nothing.
    let recorded = Options { record: Some((root.0.clone(), START)), ..options };
    let mut again = run(&recorded, Jobs::inline()).unwrap();
    let session = again.session.take().unwrap();
    assert_eq!(again, report);
    let reader = Reader::open(&session).unwrap();
    assert!(reader.streams().count() > 0);
}

#[test]
fn the_ball_is_moved_to_where_the_rules_put_it() {
    let mut options = options();
    options.ball = Some(Vec2::new(3000.0, 4490.0));
    options.opponents = 3;
    let report = run(&options, Jobs::inline()).unwrap();
    assert!(report.ball.distance(Vec2::new(3000.0, 4300.0)) < 5.0, "{report}");
}
