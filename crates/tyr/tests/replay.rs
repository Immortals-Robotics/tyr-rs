//! A recording run again gives what was recorded, and a bad one gives a report.
#![allow(clippy::unwrap_used)]

mod common;

use std::collections::BTreeSet;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command as Process;

use base::hash::Fnv;
use base::ids::{Module, TeamColor};
use base::msg::shell::{Arbitrated, HaltCause, Operator};
use base::msg::{Commands, Facing, Feedback, GameState, ManualOrder, WorldFrame};
use base::rng::Rng;
use base::time::{Duration, Timestamp};
use base::{Record, Vec2};
use common::{
    Dir, LENGTH, SIZE, START, STEPS, TICKS, YELLOW, at, detections, record_scenario, record_scenario_of,
    recording,
};
use flate2::Compression;
use flate2::write::GzEncoder;
use jobs::Jobs;
use proto::Message as _;
use proto::referee::{Command, Stage};
use record::item::decode;
use record::reader::{Body, Entry, Message, Reader, State, StreamId};
use record::recorder::{self, Producer, Room};
use record::store::{ConfigPart, Kind, SegmentSize, TickRecord, Writer};
use tyr::headless::{referee_packet, vision_packet};
use tyr::modules::standin::{self, PANIC_CAMERA, PANIC_COUNTER};
use tyr::modules::{Modules, Roles};
use tyr::pipeline::{
    Perception, PerceptionMemory, Team, TeamInput, TeamMemory, TeamOutput, World, perception_packet,
    perception_record, perception_step, team_record, team_step,
};
use tyr::replay::{Error, Options, Place, Report, run};
use tyr::session;
use tyr::shell_cfg::{Cfg, Teams};
use tyr::streams::{HEADLESS_ROOM, PERCEPTION_ROOM, Source};

/// A replay with the stand-in modules, which is what most of these tests are about.
fn stand_ins() -> Options {
    Options {
        cfg: None,
        teams: None,
        from: None,
        to: None,
        record: None,
        created: START,
        modules: Modules::StandIn,
    }
}

fn replay(path: &Path, options: &Options) -> Report {
    run(path, options, Jobs::inline()).unwrap()
}

/// World, commands and arbitrated commands. Vision and the referee panic once each; the AI of yellow panics
/// once, and that of blue is off for 300 ms.
const OUTPUTS: u64 = (STEPS - 2) + (TICKS - 1) + (TICKS - 30) + 2 * TICKS;

#[test]
fn a_recorded_game_comes_out_the_same() {
    let root = Dir::new("replay-same");
    let (dir, hash, stats) = record_scenario(&root.0);
    assert!(fs::read_dir(&dir).unwrap().count() > 3, "it should take several segments: {stats:?}");

    let report = replay(&dir, &stand_ins());
    assert_eq!((report.first_mismatch, report.first_missing), (None, None));
    assert_eq!((report.perception_ticks, report.team_ticks), (STEPS, [TICKS; 2]));
    assert_eq!((report.compared, report.mismatches), (OUTPUTS, 0));
    assert_eq!(report.hash, hash);
    assert_eq!(report.panics, 3);
    assert_eq!(report.packets.undecodable, [10; 2]);
    assert_eq!((report.state, report.damage.as_deref()), (Some(State::Closed), None));
    assert_eq!(report.config_problems, Vec::<String>::new());
    assert!(report.passed());

    let workers = Jobs::new(2, "worker", Some(|_| guard::guard_worker()));
    assert_eq!(run(&dir, &stand_ins(), workers).unwrap().hash, hash);
    let one = replay(&dir, &Options { teams: Some(Teams::Blue), ..stand_ins() });
    assert_eq!((one.team_ticks, one.passed()), ([0, TICKS], true));
}

/// The scenario would be worth little if it never got to the interesting parts.
#[test]
fn the_recorded_game_has_everything_in_it() {
    let root = Dir::new("replay-content");
    let (dir, ..) = record_scenario(&root.0);
    let reader = Reader::open(&dir).unwrap();
    let messages = |id: StreamId| reader.stream(id).iter().map(|&number| reader.get(number).unwrap());

    let ty = reader.type_of::<WorldFrame>().unwrap().number;
    let mut games = vec![];
    let mut halves = BTreeSet::new();
    for entry in messages(StreamId::message(Module::Vision as u8, None, ty)) {
        let Body::Message(message) = entry.body else { panic!() };
        let world = message.read::<WorldFrame>().unwrap();
        assert_eq!(world.id, entry.key);
        halves.insert(world.referee.positive_half as u8);
        if games.last() != Some(&world.referee.game) {
            games.push(world.referee.game);
        }
    }
    use GameState::{Halt, Lost, Running, Stop, Unknown};
    // The referee forgets nothing in a panic, its own or that of vision, or there would be an `Unknown` at the end.
    assert_eq!(games, [Unknown, Stop, Running, Halt, Running, Lost, Running]);
    assert_eq!(halves.len(), 2);

    let ty = reader.type_of::<Arbitrated>().unwrap().number;
    let mut causes = BTreeSet::new();
    let (mut moved, mut off) = (0, 0);
    for entry in messages(StreamId::message(Module::Shell as u8, Some(YELLOW), ty)) {
        let Body::Message(message) = entry.body else { panic!() };
        let out = message.read::<Arbitrated>().unwrap();
        causes.insert(format!("{:?}", out.overruled[1]));
        let moves = !out.commands.robots.get(common::id(1)).unwrap().halt;
        moved += u64::from(moves);
        off += u64::from(moves && out.overruled[0] == Some(HaltCause::Off));
    }
    let expected =
        ["InvalidOrder", "ManualTimeout", "Referee", "Stopped"].map(|cause| format!("Some({cause})"));
    assert_eq!(causes, expected.into_iter().chain(["None".to_owned()]).collect());
    assert!(moved > 100, "{moved}");
    assert_eq!(off, 20, "a person drives while the team is switched off");

    // Every tick can be shown: its debug items and what describes them are there.
    for (module, team, count) in [
        (Module::Vision, None, STEPS),
        (Module::Referee, None, STEPS),
        (Module::Soccer, Some(YELLOW), TICKS),
        (Module::Soccer, Some(TeamColor::Blue), TICKS),
    ] {
        let mut versions = BTreeSet::new();
        let mut index = 0;
        for entry in messages(StreamId::tick(module as u8, team)) {
            let Body::Tick(tick) = entry.body else { panic!() };
            assert_eq!(tick.record.index, index);
            assert!(!tick.debug_lost && !tick.debug_cut);
            let panics = match (module, team) {
                (Module::Vision, _) => index == 1140,
                (Module::Referee, _) => index == 1120,
                (_, team) => team == Some(YELLOW) && index == 610,
            };
            assert_eq!(tick.record.panicked, panics, "{module} {index}");
            for item in decode(tick.debug) {
                let site = reader.sites().get(item.site);
                assert!(site.is_some_and(|site| site.file.contains("tyr/src/")), "{module} {index}");
            }
            // The rest of the ticks has something to say.
            let silent = team == Some(TeamColor::Blue) && (450..480).contains(&index);
            assert_eq!(tick.debug.is_empty(), silent, "{module} {index}");
            versions.insert(tick.record.config_version);
            index += 1;
        }
        assert_eq!((index, versions.len()), (count, 3));
    }
}

#[test]
fn the_results_can_be_recorded_and_replayed_again() {
    let root = Dir::new("replay-again");
    let (dir, hash, first) = record_scenario(&root.0);
    let created = at(3_600_000);
    let options = Options { record: Some(root.0.join("new")), created, ..stand_ins() };
    let report = replay(&dir, &options);
    assert!(report.passed());
    let (copy, stats) = report.recorded.unwrap();
    assert_eq!(copy, root.0.join("new/2025-01-01_01-00-00"), "named by the wall clock");
    assert_eq!((stats.records_dropped, stats.records_too_large, stats.debug_dropped), (0, 0, 0));
    // The descriptions of call sites can be spread over more or fewer records.
    assert!(stats.records_written.abs_diff(first.records_written) < 10);

    let [old, new] = [&dir, &copy].map(|dir| Reader::open(dir).unwrap());
    assert_eq!(new.time_range(), old.time_range(), "in the time of the recording");
    let sites = |reader: &Reader| reader.sites().iter().map(|(id, _)| id).collect::<BTreeSet<_>>();
    assert_eq!(sites(&new), sites(&old), "although this thread has described them before");
    let keys = |reader: &Reader| -> Vec<u64> {
        let values = reader.stream(StreamId::config(ConfigPart::Values));
        values.iter().map(|&number| reader.get(number).unwrap().key).collect()
    };
    assert_eq!((keys(&old), keys(&new)), (vec![1, 2, 3], vec![1, 2, 3]));

    let again = replay(&copy, &stand_ins());
    assert!(again.passed());
    assert_eq!((again.hash, again.compared), (hash, OUTPUTS));
}

#[test]
fn another_configuration_gives_other_results() {
    let root = Dir::new("replay-config");
    let (dir, hash, _) = record_scenario(&root.0);
    // The recording changed `manual_timeout` in the middle, so this also shows that replay
    // follows such a change.
    let report = replay(&dir, &Options { cfg: Some(Cfg::default()), ..stand_ins() });
    assert_eq!((report.compared, report.missing), (OUTPUTS, 0));
    assert!(report.mismatches > 100 && report.mismatches < OUTPUTS / 2, "{}", report.mismatches);
    let first = report.first_mismatch.unwrap();
    // The person holds a robot of yellow, and the timeout got shorter 3.2 s after the start.
    assert_eq!((first.what, first.module, first.team), ("Arbitrated", Module::Soccer, Some(YELLOW)));
    assert_eq!((first.tick, first.time), (320, Some(at(3200))));
    assert_ne!(report.hash, hash);
    assert!(!report.passed());
}

/// Copies a session record by record, leaving out some, and does not close it.
fn copy_some(from: &Path, to: &Path, keep: impl Fn(&Entry<'_>) -> bool) {
    copy_edited(from, to, keep, |_| {});
}

/// False when the message is something else.
fn copy_as<T: Record>(
    writer: &mut Writer,
    (source, team, key, time): (u8, Option<TeamColor>, u64, Timestamp),
    message: &Message<'_>,
) -> bool {
    message.read::<T>().map(|value| writer.message(source, team, key, time, &value).unwrap()).is_ok()
}

/// The same, with a chance to change the ticks.
fn copy_edited(from: &Path, to: &Path, keep: impl Fn(&Entry<'_>) -> bool, edit: impl Fn(&mut TickRecord)) {
    let reader = Reader::open(from).unwrap();
    let mut writer = Writer::create(to, START, START, "tyr test", SIZE).unwrap();
    for number in 1..reader.records() {
        let entry = reader.get(number).unwrap();
        if !keep(&entry) {
            continue;
        }
        let Entry { time, key, source, team, .. } = entry;
        match entry.body {
            Body::Session(_) | Body::Type(_) => {}
            Body::Config(part, bytes) => writer.config(part, key, time, bytes).unwrap(),
            Body::Input(bytes) => writer.input(source, key, time, bytes).unwrap(),
            Body::Tick(mut tick) => {
                edit(&mut tick.record);
                writer.tick(&tick.record, tick.debug).unwrap();
            }
            Body::Sites(_) => {}
            Body::Message(message) => {
                let to = (source, team, key, time);
                let known = copy_as::<WorldFrame>(&mut writer, to, &message)
                    || copy_as::<Commands>(&mut writer, to, &message)
                    || copy_as::<Roles>(&mut writer, to, &message)
                    || copy_as::<Arbitrated>(&mut writer, to, &message)
                    || copy_as::<Operator>(&mut writer, to, &message)
                    || copy_as::<Feedback>(&mut writer, to, &message)
                    || copy_as::<standin::Vision>(&mut writer, to, &message)
                    || copy_as::<standin::Referee>(&mut writer, to, &message)
                    || copy_as::<standin::Ai>(&mut writer, to, &message)
                    || copy_as::<vision::State>(&mut writer, to, &message)
                    || copy_as::<referee::State>(&mut writer, to, &message)
                    || copy_as::<soccer::State>(&mut writer, to, &message)
                    || copy_as::<PerceptionMemory>(&mut writer, to, &message)
                    || copy_as::<TeamMemory>(&mut writer, to, &message);
                assert!(known, "{}", message.ty.schema.name);
            }
        }
    }
    drop(writer);
    // A program that another test starts at this moment holds a copy of the writer's lock until it
    // has begun, and the session counts as live for that long.
    let copy = Reader::open(to).unwrap();
    let start = std::time::Instant::now();
    while copy.state() == State::Live {
        assert!(start.elapsed().as_secs() < 10, "the lock of the copy is never free");
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
}

fn is_message(entry: &Entry<'_>, name: &str) -> bool {
    matches!(&entry.body, Body::Message(m) if m.ty.schema.name == name)
}

/// A main use of replay: a panic of the original does not come again after its cause was fixed.
/// Here the recording is edited instead, since the code is the same.
#[test]
fn a_panic_on_one_side_only_is_no_gap() {
    let root = Dir::new("replay-panics");
    let (dir, ..) = record_scenario(&root.0);
    let replay_edited =
        |name: &str, lost: &dyn Fn(&Entry<'_>) -> bool, edit: &dyn Fn(&mut TickRecord)| -> Report {
            let copy = root.0.join(name);
            copy_edited(&dir, &copy, |entry| !lost(entry), edit);
            let report = replay(&copy, &stand_ins());
            assert!(!report.passed(), "{name}");
            assert_eq!((report.missing, report.mismatches), (0, 0), "{name}: {report}");
            report
        };
    let is = |tick: &TickRecord, module: Module, index| tick.module == module as u8 && tick.index == index;
    let place = |module, team, tick, ms| Some(Place { what: "tick", module, team, tick, time: Some(at(ms)) });

    let yellow = Some(YELLOW);
    let report = replay_edited(
        "ai-gone",
        &|entry| is_message(entry, "Commands") && entry.team == yellow && entry.key == 130,
        &|tick| tick.panicked |= is(tick, Module::Soccer, 130) && tick.team == yellow,
    );
    assert_eq!((report.panics_gone, report.panics_new, report.compared), (1, 0, OUTPUTS - 1));
    assert_eq!(report.first_panic_gone, place(Module::Soccer, yellow, 130, 1300));
    let text =
        "1 ticks panicked in the original and not in the replay, the first is the tick of soccer yellow";
    assert!(report.to_string().contains(text), "{report}");

    let report = replay_edited("ai-new", &|_| false, &|tick| {
        tick.panicked &= !is(tick, Module::Soccer, 610);
    });
    assert_eq!((report.panics_gone, report.panics_new, report.compared), (0, 1, OUTPUTS));
    assert_eq!(report.first_panic_new, place(Module::Soccer, yellow, 610, 6100));
    assert!(
        report.to_string().contains("1 ticks panicked in the replay and not in the original"),
        "{report}"
    );

    // No team ever sees the world of an odd step, because the next one is there by then.
    let of_perception = |tick: &TickRecord, index| tick.team.is_none() && tick.index == index;
    let report = replay_edited(
        "vision-gone",
        &|entry| is_message(entry, "WorldFrame") && entry.time == at(705),
        &|tick| {
            if of_perception(tick, 141) {
                tick.world = None;
                tick.panicked = is(tick, Module::Vision, 141);
            }
        },
    );
    assert_eq!((report.panics_gone, report.panics_new, report.compared), (1, 0, OUTPUTS - 1));
    assert_eq!(report.first_panic_gone, place(Module::Vision, None, 141, 705));

    for (module, index, ms) in [(Module::Vision, 1140, 5700), (Module::Referee, 1120, 5600)] {
        let report = replay_edited(&format!("{module}-new"), &|_| false, &|tick| {
            tick.panicked &= !is(tick, module, index);
        });
        assert_eq!((report.panics_gone, report.panics_new, report.compared), (0, 1, OUTPUTS));
        assert_eq!(report.first_panic_new, place(module, None, index, ms));
    }
}

#[test]
fn a_session_with_gaps_replays_the_rest() {
    let root = Dir::new("replay-gaps");
    let (dir, hash, _) = record_scenario(&root.0);
    let gap = |name: &str, lost: &dyn Fn(&Entry<'_>) -> bool| {
        let copy = root.0.join(name);
        copy_some(&dir, &copy, |entry| !lost(entry));
        let report = replay(&copy, &stand_ins());
        assert_eq!(report.state, Some(State::Crashed), "it was not closed");
        assert_eq!(report.passed(), name == "none", "{name}");
        report
    };
    let report = gap("none", &|_| false);
    assert_eq!((report.hash, report.compared), (hash, OUTPUTS));

    // The packets of steps 140 and 141. The robots stay for these where they were, and after
    // that everything is as it was, because the stand-ins have no memory of it.
    let report = gap("inputs", &|entry| {
        matches!(entry.body, Body::Input(_)) && (at(700)..=at(705)).contains(&entry.time)
    });
    let first = report.first_missing.unwrap();
    assert_eq!((report.missing, first.what, first.tick), (3, "input", 140));
    assert_eq!(first.time, Some(at(700)));
    assert_eq!(
        (report.first_mismatch.unwrap().what, report.first_mismatch.unwrap().tick),
        ("WorldFrame", 140)
    );
    assert_eq!((report.compared, report.perception_ticks), (OUTPUTS, STEPS));
    assert!(report.mismatches < 10, "{}", report.mismatches);

    // A step of perception. The teams of that moment go on with the recorded world.
    let report = gap("step", &|entry| {
        matches!(entry.body, Body::Tick(_)) && entry.source == Module::Vision as u8 && entry.key == 210
    });
    let first = report.first_missing.unwrap();
    assert_eq!((report.missing, first.what, first.tick), (3, "tick", 210));
    assert_eq!(first.time, None, "nobody knows");
    assert!(report.to_string().contains("the first is the tick of vision tick 210\n"), "{report}");
    assert_eq!((report.perception_ticks, report.team_ticks), (STEPS - 1, [TICKS; 2]));
    // The robots seem faster in the next step, since replay does not know where they were in between.
    assert_eq!((report.compared, report.mismatches), (OUTPUTS - 1, 1));
    assert_eq!(
        (report.first_mismatch.unwrap().what, report.first_mismatch.unwrap().tick),
        ("WorldFrame", 211)
    );

    // Half a step of perception: the referee's, which has no output of its own.
    let report = gap("referee", &|entry| {
        matches!(entry.body, Body::Tick(_)) && entry.source == Module::Referee as u8 && entry.key == 210
    });
    let first = report.first_missing.unwrap();
    assert_eq!((report.missing, first.what, first.module, first.tick), (1, "tick", Module::Referee, 210));
    assert_eq!((report.compared, report.mismatches), (OUTPUTS, 0));

    // A tick of a team. The next one takes its number and its step from its own record.
    let report = gap("tick", &|entry| {
        matches!(entry.body, Body::Tick(_)) && entry.team == Some(YELLOW) && entry.key == 130
    });
    assert_eq!((report.missing, report.mismatches, report.compared), (1, 0, OUTPUTS - 2));
    assert_eq!(report.team_ticks, [TICKS - 1, TICKS]);

    // Outputs, orders and feedback. Yellow has a new order in every tick from 1.2 s on.
    let report = gap("world", &|entry| is_message(entry, "WorldFrame") && entry.key == 300);
    assert_eq!((report.missing, report.mismatches, report.compared), (1, 0, OUTPUTS - 1));
    let report = gap("operator", &|entry| {
        is_message(entry, "Operator") && entry.team == Some(YELLOW) && entry.time == at(1300)
    });
    assert_eq!((report.missing, report.first_missing.unwrap().what), (1, "Operator"));
    assert_eq!(report.compared, OUTPUTS);
    let report = gap("feedback", &|entry| is_message(entry, "Feedback") && entry.time == at(1300));
    assert_eq!(
        (report.missing, report.first_missing.unwrap().what),
        (10, "Feedback"),
        "used by 5 ticks each"
    );
    // A robot of each team had the ball then and not before.
    assert_eq!(report.mismatches, 2 * 10);

    let report = gap("arbitrated", &|entry| {
        is_message(entry, "Arbitrated") && entry.team == Some(YELLOW) && entry.key == 130
    });
    let first = report.first_missing.unwrap();
    assert_eq!((report.missing, first.what, first.team, first.tick), (1, "Arbitrated", Some(YELLOW), 130));
    assert_eq!((report.compared, report.mismatches), (OUTPUTS - 1, 0));

    // The second configuration. The first is used instead.
    let report = gap("config", &|entry| matches!(entry.body, Body::Config(..)) && entry.key == 2);
    assert_eq!((report.missing, report.first_missing.unwrap().what), (1, "config"));
    assert!(report.mismatches > 100);

    // No configuration at all, and no ticks at all.
    let report = gap("configs", &|entry| matches!(entry.body, Body::Config(..)));
    assert_eq!((report.missing, report.compared), (3, OUTPUTS));
    let report = gap("ticks", &|entry| matches!(entry.body, Body::Tick(_)));
    assert_eq!((report.compared, report.perception_ticks), (0, 0));
    assert!(report.to_string().ends_with("nothing to compare with"), "{report}");
}

/// Prevents: the AI sees another age of its world in replay than it did live. The arrival differs from
/// that of the newest packet and from the time of the step here, so that no other time will do.
#[test]
fn the_ai_is_told_when_its_world_arrived() {
    const TICKS: i64 = 30;
    /// A step that had no frame.
    const LOST: u64 = 20;
    let root = Dir::new("replay-arrival");
    let (mut h, recorder, dir) = recording(&root.0, Jobs::inline(), Modules::StandIn);
    for i in 0..TICKS {
        let now = at(10 * i);
        if i % 3 == 0 {
            let packet = vision_packet(0, i as u32, now - Duration::from_millis(4), &[], &detections(0));
            h.feed(Source::Vision, now - Duration::from_millis(4), &packet.encode_to_vec());
        }
        let packet = referee_packet(Command::ForceStart, Stage::NormalFirstHalf, 1, START, now);
        h.feed(Source::Referee, now - Duration::from_millis(1), &packet.encode_to_vec());
        let arrival = at(30 * (i / 3) - 4);
        assert_eq!(h.perceive(now).unwrap().frame_arrival, Some(arrival));
        for team in TeamColor::BOTH {
            let feedback = Feedback { team, ..Feedback::default() };
            let out = h.tick_team(team, now, &Operator::playing(team), &feedback);
            let force = out.commands.unwrap().robots.get(common::id(0)).unwrap().dribbler.unwrap().force;
            let expected = 0.1 * (now - arrival).as_secs_f32() + 0.5 * (i % 2) as f32;
            assert!((force - expected).abs() < 1e-6, "{force} {expected}");
        }
    }
    recorder.stop().1.unwrap();
    let report = replay(&dir, &stand_ins());
    assert!(report.passed(), "{report}");
    assert_eq!(report.hash, h.hash());

    // Without the step that made it, the teams get the recorded world.
    let copy = root.0.join("copy");
    copy_some(&dir, &copy, |entry| {
        !(matches!(entry.body, Body::Tick(_)) && entry.source == Module::Vision as u8 && entry.key == LOST)
    });
    let report = replay(&copy, &stand_ins());
    assert_eq!((report.missing, report.mismatches), (3, 0), "the tick and a world for each team: {report}");
    assert_eq!(report.team_ticks, [TICKS as u64; 2]);

    // Without the packet, the step makes another world, which came 30 ms earlier in the replay. The
    // teams know when the recorded one came.
    let copy = root.0.join("no-packet");
    copy_some(&dir, &copy, |entry| {
        !(matches!(entry.body, Body::Input(_))
            && entry.source == Source::Vision as u8
            && entry.time == at(176))
    });
    let report = replay(&copy, &stand_ins());
    assert_eq!((report.missing, report.mismatches), (1, 3), "the worlds up to the next packet: {report}");
    assert_eq!(report.first_mismatch.unwrap().what, "WorldFrame");
}

/// In the live stack perception and the teams run at the same time. A team can start before
/// perception does and still get its world, use one that is no longer the newest, and be a
/// version of the configuration behind.
#[test]
fn ticks_that_overlapped_come_out_the_same() {
    let root = Dir::new("replay-overlap");
    let old = Cfg::default();
    let mut new = old;
    new.shell.safety.world_timeout = Duration::from_millis(50);
    let rooms = [HEADLESS_ROOM; 3];
    let started = session::begin(&root.0, &old, 1, START, START, rooms, SIZE).unwrap();
    let [mut for_perception, mut for_yellow, mut for_blue] = started.producers;
    let mut perception = Perception::new(Some(&for_perception), Modules::StandIn);
    let mut yellow = Team::new(YELLOW, Some(&for_yellow), Modules::StandIn);
    let mut blue = Team::new(TeamColor::Blue, Some(&for_blue), Modules::StandIn);
    let mut jobs = Jobs::inline();
    let mut out = TeamOutput::default();
    let mut world = World::default();
    for i in 0..100 {
        let (start, before) = (10 * i, world);
        if i == 50 {
            session::record_config(&mut for_perception, 2, at(start), &new, &[]);
        }
        let packet = vision_packet(0, i as u32, at(start), &[Vec2::splat(i as f32)], &detections(start));
        let bytes = packet.encode_to_vec();
        perception_packet(&mut perception, Source::Vision, at(start), &bytes, Some(&mut for_perception));
        let result = perception_step(&mut perception, at(start + 3), at(start + 3), &old, 1, &mut world);
        assert!(result.is_ok());
        world.published = Some(at(start + 4));
        perception_record(&mut perception, at(start + 5), Some(&mut for_perception));

        let newest = if i < 50 { (&old, 1) } else { (&new, 2) };
        for (team, rec, begin, world, (cfg, config_version)) in [
            (&mut yellow, &mut for_yellow, start + 2, &world, newest),
            (&mut blue, &mut for_blue, start + 6, &before, (&old, 1)),
        ] {
            // Makes the commands depend on the world.
            let mut operator = Operator::playing(team.color);
            operator.manual.time = at(begin);
            let facing = Facing::Point { point: Vec2::ZERO };
            operator.manual.orders.insert(common::id(1), ManualOrder::GoTo { target: Vec2::ZERO, facing });
            let input = TeamInput {
                start: at(begin),
                now: at(begin + 1),
                world: world.seen(),
                operator: &operator,
                feedback: &Feedback::default(),
                cfg,
                config_version,
            };
            rec.wait_for_room();
            team_step(team, &input, &mut jobs, &mut out);
            // Every third one did not get out.
            let sent = (i % 3 != 0).then_some(at(begin + 2));
            team_record(team, &input, &out, at(begin + 3), sent, Some(rec));
        }
        for_perception.wait_for_room();
    }
    started.recorder.stop().1.unwrap();
    let report = replay(&started.dir, &stand_ins());
    assert!(report.passed(), "{report}");
    // Blue had no world in its first tick, and so no commands.
    assert_eq!(report.compared, 5 * 100 - 1);

    // A copy has the same ticks, also when each began and ended, and that nothing was sent.
    let copy = replay(&started.dir, &Options { record: Some(root.0.join("copy")), ..stand_ins() });
    let [old, new] = [&started.dir, &copy.recorded.unwrap().0].map(|dir| Reader::open(dir).unwrap());
    for (module, team) in [
        (Module::Vision, None),
        (Module::Referee, None),
        (Module::Soccer, Some(YELLOW)),
        (Module::Soccer, Some(TeamColor::Blue)),
    ] {
        let [old, new] = [&old, &new].map(|reader| -> Vec<TickRecord> {
            let ticks = reader.stream(StreamId::tick(module as u8, team)).iter();
            let record = |&number| match reader.get(number).unwrap().body {
                Body::Tick(tick) => tick.record,
                _ => panic!(),
            };
            ticks.map(record).collect()
        });
        assert_eq!(old.len(), 100);
        assert_eq!(new, old, "{module} {team:?}");
    }
}

/// Prevents: replay blames the recorder for gaps, because a team's thread that stalled between the
/// start of its tick and taking the world made perception run far ahead of the other team.
#[test]
fn a_team_that_stalled_does_not_hold_up_the_other() {
    for stall in [60, 70, 100] {
        let root = Dir::new(&format!("replay-stall-{stall}"));
        let cfg = Cfg::default();
        let started = session::begin(&root.0, &cfg, 1, START, START, [HEADLESS_ROOM; 3], SIZE).unwrap();
        let [mut for_perception, mut for_yellow, mut for_blue] = started.producers;
        let mut perception = Perception::new(Some(&for_perception), Modules::StandIn);
        let mut yellow = Team::new(YELLOW, Some(&for_yellow), Modules::StandIn);
        let mut blue = Team::new(TeamColor::Blue, Some(&for_blue), Modules::StandIn);
        let mut world = World::default();
        let time = |step: i64| START + Duration::from_micros(1400 * step);
        let tick = |team: &mut Team, rec: &mut Producer, start, now, world: &World| {
            let mut operator = Operator::playing(team.color);
            operator.manual.time = now;
            let facing = Facing::Point { point: Vec2::ZERO };
            operator.manual.orders.insert(common::id(1), ManualOrder::GoTo { target: Vec2::ZERO, facing });
            let input = TeamInput {
                start,
                now,
                world: world.seen(),
                operator: &operator,
                feedback: &Feedback::default(),
                cfg: &cfg,
                config_version: 1,
            };
            let mut out = TeamOutput::default();
            rec.wait_for_room();
            team_step(team, &input, &mut Jobs::inline(), &mut out);
            team_record(team, &input, &out, now, None, Some(rec));
        };
        for step in 0..200 {
            let now = time(step);
            let ball = [Vec2::splat(step as f32)];
            let packet = vision_packet(0, step as u32, now, &ball, &detections(step)).encode_to_vec();
            for_perception.wait_for_room();
            perception_packet(&mut perception, Source::Vision, now, &packet, Some(&mut for_perception));
            perception_step(&mut perception, now, now, &cfg, 1, &mut world).unwrap();
            perception_record(&mut perception, now, Some(&mut for_perception));
            // Yellow began right after step 20 and got no further until now.
            if step == 20 + stall {
                tick(&mut yellow, &mut for_yellow, time(20), now, &world);
            }
            if step % 7 == 0 {
                tick(&mut blue, &mut for_blue, now, now, &world);
            }
        }
        let (stats, result) = started.recorder.stop();
        result.unwrap();
        assert_eq!(stats.records_dropped, 0);
        let report = replay(&started.dir, &stand_ins());
        assert!(report.passed(), "{stall} steps: {report}");
        assert_eq!((report.perception_ticks, report.team_ticks), (200, [1, 29]));
    }
}

/// Prevents: a second recording by the same threads refers to call sites, orders and feedback that
/// only the first one has.
#[test]
fn a_new_recording_has_everything_again() {
    let root = Dir::new("replay-second");
    let cfg = Cfg::default();
    let mut perception = Perception::new(None, Modules::StandIn);
    let mut team = Team::new(YELLOW, None, Modules::StandIn);
    let mut world = World::default();
    let mut out = TeamOutput::default();
    let mut jobs = Jobs::inline();
    let operator = Operator::playing(YELLOW);
    for number in 0..3 {
        // The first one stays empty, as if the recording was switched on later.
        let started = session::begin(&root.0, &cfg, 1, START, START, [HEADLESS_ROOM; 2], SIZE).unwrap();
        let [mut for_perception, mut for_team] = started.producers;
        for i in 0..5 {
            let now = at(100 * number + 10 * i);
            let recording = number > 0;
            let packet = vision_packet(0, 1, now, &[Vec2::ONE], &detections(0)).encode_to_vec();
            let rec = recording.then_some(&mut for_perception);
            perception_packet(&mut perception, Source::Vision, now, &packet, rec);
            perception_step(&mut perception, now, now, &cfg, 1, &mut world).unwrap();
            perception_record(&mut perception, now, recording.then_some(&mut for_perception));
            let input = TeamInput {
                start: now,
                now,
                world: world.seen(),
                operator: &operator,
                feedback: &Feedback::default(),
                cfg: &cfg,
                config_version: 1,
            };
            team_step(&mut team, &input, &mut jobs, &mut out);
            team_record(&mut team, &input, &out, now, None, recording.then_some(&mut for_team));
        }
        started.recorder.stop().1.unwrap();
        if number == 0 {
            continue;
        }
        let reader = Reader::open(&started.dir).unwrap();
        for (module, color) in
            [(Module::Vision, None), (Module::Referee, None), (Module::Soccer, Some(YELLOW))]
        {
            let ticks = reader.stream(StreamId::tick(module as u8, color));
            assert_eq!(ticks.len(), 5);
            for &tick in ticks {
                let Body::Tick(tick) = reader.get(tick).unwrap().body else { panic!() };
                assert!(decode(tick.debug).count() > 0);
                assert!(decode(tick.debug).all(|item| reader.sites().get(item.site).is_some()), "{module}");
                if module == Module::Soccer {
                    let ty = reader.type_of::<Operator>().expect("the orders are there").number;
                    let id = StreamId::message(Module::Shell as u8, color, ty);
                    assert!(reader.with_key(id, tick.record.manual.start).is_some());
                    let ty = reader.type_of::<Feedback>().expect("the feedback is there").number;
                    let id = StreamId::message(Module::Shell as u8, color, ty);
                    assert!(reader.with_key(id, tick.record.feedback.start).is_some());
                }
            }
        }
    }
}

fn copy_files(from: &Path, to: &Path) -> Vec<PathBuf> {
    let _ = fs::remove_dir_all(to);
    fs::create_dir_all(to).unwrap();
    let mut segments = vec![];
    for file in fs::read_dir(from).unwrap() {
        let file = file.unwrap();
        let copy = to.join(file.file_name());
        fs::copy(file.path(), &copy).unwrap();
        if copy.extension().is_some_and(|extension| extension == "pack") {
            segments.push(copy);
        }
    }
    segments.sort();
    segments
}

#[test]
fn a_damaged_session_never_panics() {
    let root = Dir::new("replay-damaged");
    let (dir, ..) = record_scenario(&root.0);
    let copy = root.0.join("copy");

    let segments = copy_files(&dir, &copy);
    fs::remove_file(&segments[2]).unwrap();
    let report = replay(&copy, &stand_ins());
    assert_eq!(report.state, Some(State::Damaged));
    assert!(report.damage.is_some() && !report.passed());
    assert!(report.perception_ticks > 100 && report.perception_ticks < STEPS);
    assert_eq!(report.mismatches, 0, "what is there is the same");

    let segments = copy_files(&dir, &copy);
    fs::write(&segments[0], b"").unwrap();
    assert!(matches!(run(&copy, &stand_ins(), Jobs::inline()), Err(Error::Session(_))));

    testkit::for_seeds(40, |seed| {
        let mut rng = Rng::new(seed);
        let segments = copy_files(&dir, &copy);
        let segment = &segments[rng.below(segments.len() as u32) as usize];
        let mut bytes = fs::read(segment).unwrap();
        // The header, the rows and the blocks are what everything hangs on.
        let rows = u32::from_le_bytes(bytes[28..32].try_into().unwrap());
        let table = (64 + 32 * rows + 1024).min(bytes.len() as u32);
        match seed % 4 {
            0 => bytes.truncate(rng.below(bytes.len() as u32) as usize),
            kind => {
                for _ in 0..20 {
                    let range = if kind == 1 { bytes.len() as u32 } else { table };
                    bytes[rng.below(range) as usize] = rng.next_u64() as u8;
                }
            }
        }
        fs::write(segment, &bytes).unwrap();
        if let Ok(report) = run(&copy, &stand_ins(), Jobs::inline()) {
            assert!(report.perception_ticks <= STEPS);
            assert!(!report.to_string().is_empty());
        }
    });
}

/// Appends one message in the league's format.
fn message(log: &mut Vec<u8>, time: Timestamp, kind: i32, payload: &[u8]) {
    log.extend(time.as_nanos().to_be_bytes());
    log.extend(kind.to_be_bytes());
    log.extend((payload.len() as i32).to_be_bytes());
    log.extend(payload);
}

/// A second of a match, two hours of nothing, and another second.
fn league_log() -> Vec<u8> {
    let mut log = [&b"SSL_LOG_FILE"[..], &1_i32.to_be_bytes()].concat();
    message(&mut log, at(-5000), 5, b"from a tracker");
    for start in [0, 7_200_000] {
        for ms in (0..1000).step_by(10) {
            let now = at(start + ms);
            let ball = [Vec2::splat(ms as f32)];
            message(&mut log, now, 4, &vision_packet(0, 1, now, &ball, &detections(ms)).encode_to_vec());
            if ms % 50 == 0 {
                let packet = referee_packet(Command::ForceStart, Stage::NormalFirstHalf, 1, now, now);
                // From another logger, whose clock is behind.
                message(&mut log, now - Duration::from_millis(20), 3, &packet.encode_to_vec());
            }
        }
        message(&mut log, at(start + 1000), 4, b"garbage");
        message(&mut log, at(start + 1000), 2, b"the protocol of 2010");
    }
    log
}

const LOG_STEPS: u64 = 2 * (100 + 20 + 1);

#[test]
fn a_league_log_becomes_a_session() {
    let root = Dir::new("replay-log");
    let path = root.0.join("match.log.gz");
    let mut gzip = GzEncoder::new(fs::File::create(&path).unwrap(), Compression::fast());
    gzip.write_all(&league_log()).unwrap();
    gzip.finish().unwrap();

    let options = Options { teams: Some(Teams::Both), record: Some(root.0.join("sessions")), ..stand_ins() };
    let report = replay(&path, &options);
    assert_eq!((report.damage, report.state), (None, None));
    assert_eq!((report.perception_ticks, report.skipped), (LOG_STEPS, 3));
    assert_eq!(report.packets.undecodable, [2, 0]);
    // 100 Hz from 10 ms on: one second, one more until the silence is noticed, and the last one.
    assert_eq!(report.team_ticks, [300; 2]);
    assert_eq!((report.compared, report.panics), (0, 0));

    let (dir, stats) = report.recorded.unwrap();
    assert_eq!((stats.records_dropped, stats.records_too_large, stats.debug_dropped), (0, 0, 0));
    let session = replay(&dir, &stand_ins());
    assert!(session.passed(), "{session}");
    assert_eq!((session.hash, session.team_ticks), (report.hash, [300; 2]));
    assert_eq!(session.perception_ticks, LOG_STEPS);

    let reader = Reader::open(&dir).unwrap();
    assert_eq!(reader.time_range().0, at(0), "the first packet that counts");
    let world = reader.type_of::<WorldFrame>().unwrap().number;
    let worlds = reader.stream(StreamId::message(Module::Vision as u8, None, world));
    let Body::Message(last) = reader.get(*worlds.last().unwrap()).unwrap().body else { panic!() };
    let last = last.read::<WorldFrame>().unwrap();
    assert_eq!((last.time, last.referee.game), (at(7_200_990), GameState::Running));
    assert_eq!(reader.stream(StreamId::input(Source::Referee as u8)).len(), 40);

    // Nobody plays unless asked to.
    assert_eq!(replay(&path, &stand_ins()).team_ticks, [0; 2]);
}

#[test]
fn a_cut_league_log_replays_up_to_the_cut() {
    let root = Dir::new("replay-cut");
    let path = root.0.join("cut.log");
    let log = league_log();
    fs::write(&path, &log[..log.len() / 2]).unwrap();
    let report = replay(&path, &stand_ins());
    assert!(report.damage.unwrap().contains("ends inside a message"));
    assert!((LOG_STEPS / 2 - 5..=LOG_STEPS / 2 + 5).contains(&report.perception_ticks));

    fs::write(&path, &log[..16]).unwrap();
    assert_eq!(replay(&path, &stand_ins()).perception_ticks, 0);
    fs::write(&path, b"something else").unwrap();
    assert!(matches!(run(&path, &stand_ins(), Jobs::inline()), Err(Error::Log(_))));
}

#[test]
fn the_command_reports_and_checks() {
    let root = Dir::new("replay-command");
    // The command runs the real modules, so it gets a recording of theirs.
    let (dir, hash, _) = record_scenario_of(&root.0, Modules::Real);
    let config = root.0.join("my.toml");
    fs::write(&config, "shell.safety.manual_timeout = '70ms'").unwrap();
    let tyr = |recording: &Path, options: &[&str]| {
        // With the stack that a main thread has on Windows.
        #[cfg(unix)]
        let mut process = {
            let mut shell = Process::new("sh");
            shell.args(["-c", "ulimit -s 1024 && exec \"$0\" \"$@\"", env!("CARGO_BIN_EXE_tyr")]);
            shell
        };
        #[cfg(not(unix))]
        let mut process = Process::new(env!("CARGO_BIN_EXE_tyr"));
        let output = process.arg("replay").arg(recording).args(options).output().unwrap();
        (output.status.code(), String::from_utf8(output.stderr).unwrap())
    };
    let (code, text) = tyr(&dir, &["--check"]);
    assert_eq!(code, Some(0), "{text}");
    // The three that a panic cost the stand-ins are there, and roles with every set of commands.
    let outputs = OUTPUTS + 3 + 2 * TICKS - 30;
    assert!(text.contains(&format!("all {outputs} outputs are the same")), "{text}");
    assert!(text.contains(&format!("{hash:016x}")), "{text}");

    let record = root.0.join("part");
    let part = ["--from", "4.500000001", "--to", "5", "--check", "--record", record.to_str().unwrap()];
    let (code, text) = tyr(&dir, &part);
    assert_eq!(code, Some(0), "{text}");
    assert!(text.contains("began with a snapshot at 4.000 s") && text.contains("recorded to "), "{text}");
    assert_eq!(fs::read_dir(&record).unwrap().count(), 1);

    let (code, text) = tyr(&dir, &["--config", config.to_str().unwrap()]);
    assert_eq!(code, Some(0), "differences are expected with another configuration: {text}");
    assert!(text.contains("outputs differ, the first is the Arbitrated of soccer yellow tick 1"), "{text}");

    // The file of the machine goes on top of it, and need not be there.
    let hash = |text: &str| {
        let (_, rest) = text.split_once("output hash ").unwrap();
        rest.lines().next().unwrap().to_string()
    };
    let with_70ms = hash(&text);
    let user = root.0.join("me.toml");
    let both = ["--config", config.to_str().unwrap(), "--user", user.to_str().unwrap()];
    let (code, text) = tyr(&dir, &both);
    assert_eq!((code, hash(&text)), (Some(0), with_70ms.clone()), "{text}");
    fs::write(&config, "shell.safety.manual_timeout = '150ms'").unwrap();
    assert_ne!(hash(&tyr(&dir, &both).1), with_70ms);
    fs::write(&user, "shell.safety.manual_timeout = '70ms'").unwrap();
    assert_eq!(hash(&tyr(&dir, &both).1), with_70ms);
    // As for a stack that starts.
    fs::write(&user, "shell.safety. = ").unwrap();
    let (code, text) = tyr(&dir, &both);
    assert!(code == Some(1) && text.contains("cannot be used"), "{text}");
    fs::remove_file(&user).unwrap();
    fs::remove_file(&config).unwrap();
    assert_eq!(tyr(&dir, &both).0, Some(1));

    // Roles that are not there are missed, and in ticks that are not there nobody misses them.
    let options = Options { modules: Modules::Real, ..stand_ins() };
    let copy = root.0.join("roles");
    copy_some(&dir, &copy, |entry| !(is_message(entry, "Roles") && entry.key == 130));
    let report = replay(&copy, &options);
    let first = report.first_missing.unwrap();
    assert_eq!((report.missing, first.what, first.tick), (2, "Roles", 130));
    assert_eq!((report.compared, report.mismatches), (outputs - 2, 0));

    let gaps = root.0.join("gaps");
    copy_some(&dir, &gaps, |entry| !matches!(entry.body, Body::Input(_)));
    let (code, text) = tyr(&gaps, &["--check"]);
    assert_eq!(code, Some(1), "{text}");
    assert!(text.contains("the check failed"), "{text}");
    assert_eq!(tyr(&gaps, &[]).0, Some(0));
    assert_eq!(tyr(&root.0.join("missing"), &[]).0, Some(1));
}

fn secs(ms: i64) -> Option<Duration> {
    Some(Duration::from_millis(ms))
}

/// The parts of the snapshots after `after`, each with a hash of its content.
fn snapshots(session: &Path, after: Timestamp) -> Vec<(u64, String, Option<usize>, u64)> {
    let reader = Reader::open(session).unwrap();
    let mut all = vec![];
    for entry in (0..reader.records()).filter_map(|number| reader.get(number).ok()) {
        if let Body::Message(message) = &entry.body
            && STATES.iter().any(|name| is_message(&entry, name))
            && entry.time > after
        {
            let mut hash = Fnv::new();
            hash.write(message.bytes);
            let name = message.ty.schema.name.to_string();
            all.push((entry.key, name, entry.team.map(TeamColor::index), hash.finish()));
        }
    }
    // Perception and the teams may take turns in another way.
    all.sort();
    all
}

const STATES: [&str; 5] = ["Vision", "Referee", "Ai", "PerceptionMemory", "TeamMemory"];

/// Prevents: something that a module or the shell remembers is not in a snapshot, or a replay from the
/// middle gives the first ticks another world, configuration, order or number than they had.
#[test]
fn a_replay_can_start_at_any_moment() {
    let root = Dir::new("replay-from");
    let (dir, ..) = record_scenario(&root.0);
    // Two teams switched off, a stop, a change of sides, a changed configuration and all three panics are
    // after one of them.
    for (ms, began) in [(2000, 2000), (3999, 2000), (4000, 4000), (4700, 4000), (5650, 4000), (6400, 6000)] {
        let options = Options { from: secs(ms), record: Some(root.0.join("again")), ..stand_ins() };
        let report = replay(&dir, &options);
        assert!(report.passed(), "{ms}: {report}");
        assert_eq!((report.began, &report.afresh[..]), (secs(began), &[][..]), "{ms}");
        // The tick of the snapshot was before it.
        let left = LENGTH - began - 5;
        assert_eq!(report.perception_ticks, (left / 5) as u64, "{ms}");
        assert_eq!(report.team_ticks, [(left / 10) as u64; 2], "{ms}");

        // What comes out can be replayed itself, whole and from later on.
        let (again, stats) = report.recorded.unwrap();
        assert_eq!((stats.records_dropped, stats.records_too_large), (0, 0));
        assert_eq!(Reader::open(&again).unwrap().time_range().0, at(began), "{ms}");
        let second = replay(&again, &stand_ins());
        assert!(second.passed(), "{ms}: {second}");
        assert_eq!((second.compared, second.hash), (report.compared, report.hash), "{ms}");
        assert_eq!(second.began, None);
        let copy = Reader::open(&again).unwrap();
        for id in copy.streams().filter(|id| id.kind != Kind::Type) {
            let times: Vec<_> =
                copy.stream(id).iter().map(|&number| copy.get(number).unwrap().time).collect();
            assert!(times.is_sorted(), "{ms}: {id:?}");
        }
        let from_its_start = replay(&again, &Options { from: secs(0), ..stand_ins() });
        assert_eq!((from_its_start.hash, from_its_start.began), (report.hash, secs(0)), "{ms}");
        let later = replay(&again, &Options { from: secs(2100), ..stand_ins() });
        assert!(later.passed(), "{ms}: {later}");
        assert_eq!(later.began, secs(if began < 6000 { 2000 } else { 0 }), "{ms}");
        // They remember the same later on, and not only say the same.
        assert_eq!(snapshots(&again, at(began)), snapshots(&dir, at(began)), "{ms}");
    }
    assert_eq!(snapshots(&dir, START).len(), 3 * (3 + 2 * 2));
}

/// Prevents: the part after the last tick that was asked for is run or missed, or perception starts at a
/// snapshot that has a newer world than the first tick of a team.
#[test]
fn a_replay_can_end_at_any_moment() {
    let root = Dir::new("replay-to");
    let (dir, ..) = record_scenario(&root.0);
    let part = |from, to, teams| {
        let record = Some(root.0.join("part"));
        replay(&dir, &Options { from, to, teams, record, ..stand_ins() })
    };
    let report = part(secs(4200), secs(4300), None);
    assert!(report.passed(), "{report}");
    assert_eq!((report.perception_ticks, report.team_ticks), (300 / 5, [300 / 10; 2]));
    let recorded = Reader::open(&report.recorded.unwrap().0).unwrap();
    assert_eq!((recorded.state(), recorded.time_range()), (State::Closed, (at(4000), at(4300))));

    let report = part(None, secs(100), Some(Teams::Blue));
    assert!(report.passed(), "{report}");
    assert_eq!((report.began, report.perception_ticks, report.team_ticks), (None, 21, [0, 11]));
    // Nothing is left between the two.
    let report = part(secs(5000), secs(3000), None);
    assert_eq!((report.compared, report.missing), (0, 0));
    let report = part(secs(60_000), None, None);
    assert_eq!((report.began, report.passed()), (secs(6000), true));
}

/// Prevents: an older recording, or one that lost its snapshots, cannot be replayed any more.
#[test]
fn without_a_snapshot_it_starts_at_the_beginning() {
    let root = Dir::new("replay-no-snapshots");
    let (dir, hash, _) = record_scenario(&root.0);
    let from = |ms, name: &str, lost: &dyn Fn(&Entry<'_>) -> bool| {
        let copy = root.0.join(name);
        copy_some(&dir, &copy, |entry| !lost(entry));
        replay(&copy, &Options { from: secs(ms), ..stand_ins() })
    };
    let report = from(4500, "none", &|entry| STATES.iter().any(|name| is_message(entry, name)));
    assert!(report.passed(), "{report}");
    assert_eq!((report.began, report.hash), (secs(0), hash));
    let report = from(1999, "early", &|_| false);
    assert_eq!((report.began, report.hash), (secs(0), hash));

    // Perception starts earlier than the teams, and gives them their worlds.
    let report = from(4500, "one", &|entry| is_message(entry, "PerceptionMemory") && entry.time == at(4000));
    assert!(report.passed(), "{report}");
    assert_eq!((report.began, report.team_ticks), (secs(2000), [249; 2]));
    assert!(report.perception_ticks > 800);
    // And so when the world of the snapshot is lost.
    let report = from(4500, "world", &|entry| is_message(entry, "WorldFrame") && entry.time == at(4000));
    assert_eq!((report.began, report.missing, report.mismatches), (secs(2000), 1, 0));
    // The state of a team is lost: it starts afresh, and the others do not.
    let report = from(4500, "state", &|entry| is_message(entry, "Ai") && entry.team == Some(YELLOW));
    assert_eq!(report.afresh, [(Module::Soccer, Some(YELLOW))]);
    assert!(report.to_string().contains("soccer yellow started afresh"), "{report}");
    assert_eq!((report.missing, report.passed()), (0, false));
}

/// Prevents: what waits for a module after its panic is not in the snapshot of just that step: the field
/// for vision, the game for the referee, the last commands for the arbiter.
#[test]
fn a_snapshot_can_come_right_after_a_panic() {
    let root = Dir::new("replay-panic-snapshot");
    let (mut h, recorder, dir) = recording(&root.0, Jobs::inline(), Modules::StandIn);
    guard::install_hook();
    let mut panics = vec![];
    for ms in (0..9000).step_by(10) {
        let now = at(ms);
        let mut frame = vision_packet(0, ms as u32 / 10, now, &[], &detections(ms));
        if ms == 0 {
            let field = proto::vision::GeometryFieldSize {
                field_length: 9000,
                field_width: 6000,
                goal_width: 1000,
                goal_depth: 180,
                boundary_width: 300,
                ..Default::default()
            };
            frame.geometry = Some(proto::vision::GeometryData { field, ..Default::default() });
        }
        if ms == 2000 {
            frame.detection.as_mut().unwrap().camera_id = PANIC_CAMERA;
        }
        h.feed(Source::Vision, now, &frame.encode_to_vec());
        // The game controller says it once, so whoever forgets it does not hear it again.
        if ms % 900 == 0 || ms == 4000 {
            let counter = if ms == 4000 { PANIC_COUNTER } else { 1 };
            let packet = referee_packet(Command::ForceStart, Stage::NormalFirstHalf, counter, at(0), now);
            h.feed(Source::Referee, now, &packet.encode_to_vec());
        }
        if h.perceive(now).is_err() {
            panics.push(ms);
        }
        assert_eq!(h.world.frame.field.boundary_width, 300.0, "not the default, and said only once");
        let mut operator = Operator::playing(YELLOW);
        operator.manual.time = now;
        // In the second one the arbiter has to go by the commands from before the first.
        let target = if ms == 6000 || ms == 6010 { Vec2::INFINITY } else { Vec2::ONE };
        let facing = Facing::Point { point: Vec2::ZERO };
        operator.manual.orders.insert(common::id(1), ManualOrder::GoTo { target, facing });
        let feedback = Feedback { team: YELLOW, ..Feedback::default() };
        if h.tick_team(YELLOW, now, &operator, &feedback).panic.is_some() {
            panics.push(ms);
        }
    }
    recorder.stop().1.unwrap();
    assert_eq!(panics, [2000, 4000, 6000, 6010], "at each snapshot");
    for ms in [2000, 4000, 6000] {
        let record = Some(root.0.join("again"));
        let report = replay(&dir, &Options { from: secs(ms), record, ..stand_ins() });
        assert!(report.passed(), "{ms}: {report}");
        assert_eq!((report.began, report.afresh.len()), (secs(ms), 0), "{ms}");
        assert_eq!(snapshots(&report.recorded.unwrap().0, at(ms)), snapshots(&dir, at(ms)), "{ms}");
    }
}

/// Yellow stops ticking after five seconds, as it does live when nobody plays it, and perception begins
/// after the teams, so that its snapshots are never at the same time as theirs.
fn record_quiet_team(root: &Path) -> PathBuf {
    let (mut h, recorder, dir) = recording(root, Jobs::inline(), Modules::StandIn);
    for ms in (0..9000).step_by(5) {
        let now = at(ms);
        if ms >= 15 {
            let frame = vision_packet(0, ms as u32 / 5, now, &[], &detections(ms));
            h.feed(Source::Vision, now, &frame.encode_to_vec());
            h.perceive(now).unwrap();
        }
        for team in TeamColor::BOTH {
            if ms % 10 == 0 && (team == TeamColor::Blue || ms < 5000) {
                h.tick_team(team, now, &Operator::playing(team), &Feedback { team, ..Feedback::default() });
            }
        }
    }
    recorder.stop().1.unwrap();
    dir
}

/// Prevents: a replay goes back to the last ticks of a team that has not played for a while, or a team
/// that starts before perception misses its first worlds, also in what the replay records.
#[test]
fn a_team_can_start_before_perception() {
    let root = Dir::new("replay-quiet");
    let dir = record_quiet_team(&root.0);
    // The world of the tick after the snapshot of a team is older than the snapshot of perception.
    for (from, to, perceived) in
        [(4016, None, 996), (8500, None, 196), (8500, secs(8600), 117), (4000, secs(4003), 397)]
    {
        let options = Options { from: secs(from), to, record: Some(root.0.join("part")), ..stand_ins() };
        let report = replay(&dir, &options);
        assert!(report.passed(), "{from}: {report}");
        assert_eq!(report.perception_ticks, perceived, "{from}: {report}");
        // Its last snapshot is from 4 s, and it plays on from there to 5 s.
        assert_eq!(report.team_ticks[0], if from == 4000 { 0 } else { 99 }, "{from}");
        let (part, _) = report.recorded.unwrap();
        let again = replay(&part, &stand_ins());
        assert!(again.passed(), "{from}: {again}");
        assert_eq!((again.hash, again.compared), (report.hash, report.compared), "{from}");
    }
    // Nothing is left of perception but its snapshot.
    let options =
        Options { from: secs(4016), to: secs(4018), record: Some(root.0.join("part")), ..stand_ins() };
    let report = replay(&dir, &options);
    assert_eq!((report.perception_ticks, report.passed()), (0, true), "{report}");
    let again = replay(&report.recorded.unwrap().0, &stand_ins());
    assert!(again.passed(), "{again}");
}

/// Prevents: a snapshot that found no room is given up, or a part of one counts as a whole.
#[test]
fn a_snapshot_that_finds_no_room_is_tried_again() {
    use std::sync::atomic::{AtomicBool, Ordering};
    static GO: AtomicBool = AtomicBool::new(false);
    fn stall() {
        while !GO.load(Ordering::Acquire) {
            std::thread::yield_now();
        }
    }
    let root = Dir::new("replay-snapshot-room");
    let dir = root.0.join("a");
    let writer = Writer::create(&dir, START, START, "tyr test", SegmentSize::default()).unwrap();
    // For one snapshot of each and the first part of the next.
    let room = |states| Room { records: 8000, states, ..PERCEPTION_ROOM };
    let (recorder, [mut for_perception, mut for_team]) =
        recorder::start(writer, [room(4), room(3)], stall).unwrap();
    let mut perception = Perception::new(Some(&for_perception), Modules::StandIn);
    let mut team = Team::new(YELLOW, Some(&for_team), Modules::StandIn);
    let (mut world, mut out) = (World::default(), TeamOutput::default());
    let (cfg, operator) = (Cfg::default(), Operator::playing(YELLOW));
    let feedback = Feedback { team: YELLOW, ..Feedback::default() };
    for tick in 0..=450 {
        let now = at(10 * tick);
        if tick == 420 {
            GO.store(true, Ordering::Release);
            for_perception.wait_for_room();
            for_team.wait_for_room();
            // The last slot is free when a whole ring was waited for.
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
        perception_step(&mut perception, now, now, &cfg, 1, &mut world).unwrap();
        perception_record(&mut perception, now, Some(&mut for_perception));
        let input = TeamInput {
            start: now,
            now,
            world: world.seen(),
            operator: &operator,
            feedback: &feedback,
            cfg: &cfg,
            config_version: 1,
        };
        team_step(&mut team, &input, &mut Jobs::inline(), &mut out);
        team_record(&mut team, &input, &out, now, Some(now), Some(&mut for_team));
    }
    let (stats, result) = recorder.stop();
    result.unwrap();
    assert_eq!((stats.records_dropped, stats.records_too_large), (0, 0));
    let parts = snapshots(&dir, START);
    let keys =
        |name: &str| -> Vec<u64> { parts.iter().filter(|part| part.1 == name).map(|part| part.0).collect() };
    for part in ["PerceptionMemory", "TeamMemory"] {
        assert_eq!(keys(part), [200, 420], "{part}: the second was due at 400");
    }
    for first in ["Vision", "Ai"] {
        assert_eq!(keys(first), [200, 400, 420], "{first}");
    }
}

/// Prevents: a session whose first tick is damaged is taken for one that began in the middle, and what
/// is before its first snapshot is left out without a word.
#[test]
fn a_damaged_first_tick_is_no_start_in_the_middle() {
    let root = Dir::new("replay-first-tick");
    let (packed, ..) = record_scenario(&root.0);
    // A plain one, to find the bytes in the file.
    let dir = root.0.join("plain");
    copy_some(&packed, &dir, |_| true);
    let reader = Reader::open(&dir).unwrap();
    let first = reader.stream(StreamId::tick(Module::Vision as u8, None))[0];
    let Body::Tick(tick) = reader.get(first).unwrap().body else { panic!() };
    // As a tick record begins, see `record::store`.
    let TickRecord { end, time, dt, .. } = tick.record;
    let begin = [end.as_nanos(), time.as_nanos(), dt.as_nanos()].map(i64::to_le_bytes).concat();
    drop(reader);
    let segment = dir.join("000000.seg");
    let mut bytes = fs::read(&segment).unwrap();
    let at = bytes.windows(begin.len()).position(|part| part == begin).unwrap();
    // No option begins with a 7.
    bytes[at + begin.len()] = 7;
    fs::write(&segment, bytes).unwrap();
    let report = replay(&dir, &stand_ins());
    assert_eq!((report.perception_ticks, report.passed()), (STEPS - 1, false), "{report}");
    assert!(report.missing > 0);
}

#[test]
fn a_league_log_has_no_middle() {
    let root = Dir::new("replay-log-from");
    let log = root.0.join("a.log");
    fs::write(&log, b"").unwrap();
    let options = Options { from: secs(1), ..stand_ins() };
    assert!(matches!(run(&log, &options, Jobs::inline()), Err(Error::NoSnapshots)));
}
