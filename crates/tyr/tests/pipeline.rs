//! The pipeline under the headless driver.
#![allow(clippy::unwrap_used)]

mod common;

use base::ids::{MAX_ROBOTS, TeamColor};
use base::msg::shell::{HaltCause, Operator};
use base::msg::{Facing, Feedback, GameState, Manual, ManualOrder, RobotCommand};
use base::schema::to_bytes;
use base::time::Duration;
use base::{Angle, Vec2};
use common::{BLUE, YELLOW, at, detections, id, play};
use jobs::Jobs;
use proto::Message as _;
use proto::referee::{Command, Stage};
use record::buffer::Buffer;
use record::item::{Body, Shape, decode};
use tyr::guard;
use tyr::headless::{Headless, referee_packet, vision_packet};
use tyr::modules::Modules;
use tyr::modules::standin::{PANIC_CAMERA, PANIC_COUNTER};
use tyr::pipeline::{
    MAX_FRAMES, MAX_REFEREE, Perception, Team, TeamInput, TeamOutput, World, perception_packet,
    perception_step, team_step,
};
use tyr::shell_cfg::Cfg;
use tyr::streams::Source;

fn headless() -> Headless {
    Headless::new(&Cfg::default(), 1, Jobs::inline(), None, Modules::StandIn)
}

/// Robots of both teams, a ball and a running game at `ms`, with `positive` defending +x.
fn show(h: &mut Headless, ms: i64, positive: TeamColor) {
    let packet = vision_packet(0, 1, at(ms), &[Vec2::new(5.0, 6.0)], &detections(0));
    h.feed(Source::Vision, at(ms), &packet.encode_to_vec());
    let mut packet = referee_packet(Command::ForceStart, Stage::NormalFirstHalf, 1, at(ms), at(ms));
    packet.blue_team_on_positive_half = Some(positive == BLUE);
    h.feed(Source::Referee, at(ms), &packet.encode_to_vec());
}

fn go_to(team: TeamColor, ms: i64, robot: usize, target: Vec2) -> Operator {
    let mut operator = Operator::playing(team);
    operator.manual = Manual { team, time: at(ms), ..Manual::default() };
    let facing = Facing::Angle { angle: Angle::from_rad(0.5) };
    operator.manual.orders.insert(id(robot), ManualOrder::GoTo { target, facing });
    operator
}

#[test]
fn the_same_game_gives_the_same_outputs() {
    let run = |jobs| {
        let mut h = Headless::new(&Cfg::default(), 1, jobs, None, Modules::StandIn);
        play(&mut h, Modules::StandIn);
        h.hash()
    };
    let hash = run(Jobs::inline());
    assert_eq!(run(Jobs::inline()), hash);
    assert_eq!(run(Jobs::new(2, "worker", Some(|_| guard::guard_worker()))), hash, "with two workers");

    // The hash sees a difference.
    let mut h = headless();
    show(&mut h, 0, YELLOW);
    let nothing = h.hash();
    h.perceive(at(0)).unwrap();
    assert_ne!(h.hash(), nothing);
    assert_ne!(h.hash(), hash);
}

#[test]
fn perception_makes_a_world_of_packets() {
    let mut h = headless();
    let world = *h.perceive(at(0)).unwrap();
    assert_eq!((world.frame.id, world.packet_arrival), (1, None), "also without any packet");
    assert_eq!(world.frame.referee.game, GameState::Unknown);

    show(&mut h, 10, BLUE);
    let world = *h.perceive(at(12)).unwrap();
    assert_eq!((world.frame.id, world.frame.time), (2, at(10)));
    assert_eq!((world.packet_arrival, world.published), (Some(at(10)), Some(at(12))));
    assert_eq!(world.frame_arrival, Some(at(10)));
    assert_eq!(world.frame.ball.unwrap().position.truncate(), Vec2::new(5.0, 6.0));
    assert_eq!(world.frame.referee.game, GameState::Running);
    assert_eq!(world.frame.referee.positive_half, BLUE);
    for (team, robot, position, _) in detections(0) {
        assert_eq!(world.frame.team(team).get(robot).unwrap().position, position);
    }

    // What the stand-ins make of the step, on which replay depends to notice a wrong one.
    let moved: Vec<_> =
        detections(0).into_iter().map(|(team, id, at, angle)| (team, id, at + Vec2::X, angle)).collect();
    h.feed(Source::Vision, at(16), &vision_packet(0, 2, at(16), &[], &moved).encode_to_vec());
    let robot = *h.perceive(at(16)).unwrap().frame.team(BLUE).get(id(1)).unwrap();
    assert!(robot.velocity.distance(Vec2::new(250.0, 0.0)) < 0.1, "1 mm in 4 ms: {}", robot.velocity);

    // Garbage reaches nobody. To the referee module it is silence, and that is a halt.
    for ms in (0..1200).step_by(100) {
        h.feed(Source::Referee, at(20 + ms), &[1, 2, 3]);
        h.feed(Source::Vision, at(20 + ms), &[]);
        h.perceive(at(20 + ms)).unwrap();
    }
    assert_eq!(h.world.frame.referee.game, GameState::Lost);
    assert_eq!(h.world.packet_arrival, Some(at(16)));
    assert_eq!(h.world.frame_arrival, Some(at(16)));
    assert_eq!(h.perception.counts.undecodable, [12, 12]);

    // A packet without detections is no camera frame, and neither is the game controller's.
    let packet = proto::vision::WrapperPacket { geometry: Some(geometry(9000)), ..Default::default() };
    h.feed(Source::Vision, at(1200), &packet.encode_to_vec());
    let world = *h.perceive(at(1200)).unwrap();
    assert_eq!((world.packet_arrival, world.frame_arrival), (Some(at(1200)), Some(at(16))));
}

/// Prevents: one bad half of a packet costs the good one.
#[test]
fn detections_survive_an_unusable_geometry() {
    let mut h = headless();
    let mut packet = vision_packet(0, 1, at(0), &[Vec2::ONE], &[]);
    packet.geometry = Some(geometry(-1));
    h.feed(Source::Vision, at(0), &packet.encode_to_vec());
    let world = h.perceive(at(0)).unwrap().frame;
    assert!(world.ball.is_some());
    assert_eq!(world.field.length, 12_000.0, "the default");
    assert_eq!(h.perception.counts.undecodable, [1, 0]);

    packet.geometry = Some(geometry(9000));
    h.feed(Source::Vision, at(5), &packet.encode_to_vec());
    let world = h.perceive(at(5)).unwrap().frame;
    assert_eq!((world.field.length, world.field.penalty_area_depth), (9000.0, 1000.0), "division B");
}

#[test]
fn a_batch_that_is_full_loses_its_oldest() {
    let mut p = Perception::new(None, Modules::StandIn);
    let more = 3;
    for i in 0..MAX_FRAMES + more {
        let packet = vision_packet(0, i as u32, at(i as i64), &[Vec2::splat(i as f32)], &[]);
        perception_packet(&mut p, Source::Vision, at(i as i64), &packet.encode_to_vec(), None);
    }
    for i in 0..MAX_REFEREE + more {
        let command = if i < MAX_REFEREE { Command::Halt } else { Command::ForceStart };
        let packet = referee_packet(command, Stage::NormalFirstHalf, 1, at(0), at(0));
        perception_packet(&mut p, Source::Referee, at(i as i64), &packet.encode_to_vec(), None);
    }
    assert_eq!(p.counts.overflow, [more as u64; 2]);
    let mut world = World::default();
    let cfg = Cfg::default();
    perception_step(&mut p, at(99), at(99), &cfg, 1, &mut world).unwrap();
    let last = (MAX_FRAMES + more - 1) as f32;
    assert_eq!(world.frame.ball.unwrap().position.x, last);
    assert_eq!(world.frame.referee.game, GameState::Running);
}

/// The AI always attacks +x, and nobody outside of it can tell.
#[test]
fn commands_and_draws_are_in_the_world_frame_for_either_side() {
    let target = Vec2::new(-1500.0, 2500.0);
    let mut outputs = vec![];
    for positive in TeamColor::BOTH {
        let mut h = headless();
        show(&mut h, 0, positive);
        h.perceive(at(0)).unwrap();
        let operator = go_to(YELLOW, 0, 3, target);
        let out = h.tick_team(YELLOW, at(0), &operator, &Feedback::default());
        assert!(out.panic.is_none());
        let sent = *out.arbitrated.commands.robots.get(id(3)).unwrap();
        assert_eq!(out.commands.unwrap().robots.get(id(3)), Some(&sent));
        let from = h.world.frame.team(YELLOW).get(id(3)).unwrap();
        let way = target - from.position;
        assert!(!sent.halt);
        assert!(sent.velocity.distance(way.normalize() * 1000.0) < 0.1, "{positive}: {}", sent.velocity);
        assert!(sent.target_angle.distance(Angle::from_rad(0.5)) < 1e-6);
        assert!(sent.angle.distance(from.angle) < 1e-6);
        outputs.push(sent);

        // The same, looking at the draws.
        let mut team = Team::new(YELLOW, None, Modules::StandIn);
        let mut out = TeamOutput::default();
        let input = TeamInput {
            start: at(0),
            now: at(0),
            world: Some(&h.world),
            operator: &operator,
            feedback: &Feedback::default(),
            cfg: &Cfg::default(),
            config_version: 1,
        };
        team_step(&mut team, &input, &mut Jobs::inline(), &mut out);
        let arrows: Vec<_> = decode(team.debug.as_bytes())
            .filter_map(|item| match item.body {
                Body::Draw { shape: Shape::Arrow { from, to }, .. } => Some((from, to)),
                _ => None,
            })
            .collect();
        assert_eq!(arrows, [(from.position, target)], "{positive}");
    }
    assert!(outputs[0].velocity.distance(outputs[1].velocity) < 1e-3);
}

#[test]
fn the_ai_can_be_switched_off() {
    let mut h = headless();
    let feedback = Feedback::default();
    let mut operator = go_to(BLUE, 0, 2, Vec2::ZERO);
    let bench = RobotCommand { halt: false, velocity: Vec2::X, ..RobotCommand::HALT };
    operator.manual.orders.insert(id(9), ManualOrder::Bench { command: bench });
    let halts = |out: &TeamOutput| {
        let of = |i| (out.arbitrated.commands.robots.get(id(i)).unwrap().halt, out.arbitrated.overruled[i]);
        [of(2), of(9)]
    };

    // Before there is a world nothing moves but the bench, and the AI does not run.
    let out = h.tick_team(BLUE, at(0), &operator, &feedback);
    assert!(out.commands.is_none() && out.panic.is_none());
    assert_eq!(halts(out), [(true, Some(HaltCause::StaleWorld)), (false, None)]);

    show(&mut h, 0, YELLOW);
    h.perceive(at(0)).unwrap();
    let out = h.tick_team(BLUE, at(10), &operator, &feedback);
    assert_eq!(halts(out), [(false, None); 2]);
    assert_eq!(out.commands.unwrap().robots.len(), 6, "robots that nobody sees get no command");

    // It does not go on with its last commands until they are too old.
    operator.run = false;
    let bench_only = |operator: &Operator| {
        let mut operator = *operator;
        operator.manual.orders.remove(id(2));
        operator
    };
    let out = h.tick_team(BLUE, at(20), &bench_only(&operator), &feedback);
    assert!(out.commands.is_none(), "the bench needs no AI");
    assert_eq!(halts(out), [(true, Some(HaltCause::Off)), (false, None)]);

    operator.run = true;
    assert_eq!(halts(h.tick_team(BLUE, at(30), &operator, &feedback)), [(false, None); 2]);
}

/// A lab: a person sends one robot somewhere, and the team does not play.
#[test]
fn an_order_is_carried_out_while_the_ai_is_off() {
    let mut h = headless();
    show(&mut h, 0, YELLOW);
    h.perceive(at(0)).unwrap();
    let mut operator = go_to(BLUE, 0, 2, Vec2::ZERO);
    let feedback = Feedback::default();
    let playing =
        *h.tick_team(BLUE, at(0), &operator, &feedback).arbitrated.commands.robots.get(id(2)).unwrap();
    operator.run = false;
    for ms in [10, 20] {
        let out = h.tick_team(BLUE, at(ms), &operator, &feedback);
        assert_eq!(out.commands.unwrap().robots.len(), 1, "nothing for the robots that nobody holds");
        for (robot, command) in out.arbitrated.commands.robots.iter() {
            let (expected, cause) = if robot == id(2) {
                // The dribbler tells the number of the tick.
                (RobotCommand { dribbler: command.dribbler, ..playing }, None)
            } else {
                (RobotCommand::HALT_DISCHARGE, Some(HaltCause::Off))
            };
            assert_eq!(*command, expected, "{robot}");
            assert_eq!(out.arbitrated.overruled[robot.index()], cause, "{robot}");
        }
    }
    assert!(!playing.halt);

    // Orders for the other team do not start it, and when it plays it does not carry them out.
    operator.manual.team = YELLOW;
    let out = h.tick_team(BLUE, at(30), &operator, &feedback);
    assert!(out.commands.is_none());
    assert_eq!(out.arbitrated.overruled, [Some(HaltCause::Off); MAX_ROBOTS]);
    operator.run = true;
    let out = h.tick_team(BLUE, at(40), &operator, &feedback);
    assert_eq!(out.commands.unwrap().robots.len(), 6);
    assert!(out.arbitrated.commands.robots.iter().all(|(_, command)| command.halt));
}

#[test]
fn a_panic_in_the_ai_halts_the_team_and_the_next_tick_works() {
    guard::install_hook();
    let mut h = headless();
    let feedback = Feedback::default();
    show(&mut h, 0, BLUE);
    h.perceive(at(0)).unwrap();
    // Robot 0 has a good order all along; that of robot 1 makes the AI panic.
    let mut good = go_to(BLUE, 0, 1, Vec2::ZERO);
    let mut bad = go_to(BLUE, 0, 1, Vec2::INFINITY);
    for operator in [&mut good, &mut bad] {
        let order = ManualOrder::GoTo { target: Vec2::ONE, facing: Facing::Point { point: Vec2::ZERO } };
        operator.manual.orders.insert(id(0), order);
    }

    let timeout = h.cfg().shell.safety.commands_timeout;
    assert_eq!(timeout, Duration::from_millis(100));
    let out = h.tick_team(BLUE, at(0), &good, &feedback);
    let last = *out.arbitrated.commands.robots.get(id(0)).unwrap();
    assert!(!last.halt);
    // For a moment robots go on with the last good tick. Then all of them halt.
    for (ms, cause) in [(50, None), (100, None), (110, Some(HaltCause::StaleCommands))] {
        // Keeps the world and the person fresh.
        show(&mut h, ms, BLUE);
        h.perceive(at(ms)).unwrap();
        bad.manual.time = at(ms);
        let out = h.tick_team(BLUE, at(ms), &bad, &feedback);
        let panic = out.panic.as_ref().unwrap();
        assert!(panic.message.contains("robot 1 was sent to"), "{panic}");
        assert!(panic.location.contains("standin.rs"), "{panic}");
        assert!(out.commands.is_none());
        assert_eq!(out.arbitrated.overruled[1], Some(HaltCause::InvalidOrder));
        assert_eq!(out.arbitrated.overruled[0], cause, "{ms}");
        let sent = *out.arbitrated.commands.robots.get(id(0)).unwrap();
        assert_eq!(sent, if cause.is_none() { last } else { RobotCommand::HALT });
        assert_eq!(out.arbitrated.commands.time <= at(0), cause.is_none(), "the link counts their age");
    }

    good.manual.time = at(120);
    let out = h.tick_team(BLUE, at(120), &good, &feedback);
    assert!(out.panic.is_none());
    assert_eq!(out.arbitrated.overruled[..2], [None, None]);
}

/// What the AI logs shows whether its state is fresh: the stand-in counts its ticks.
#[test]
fn the_ai_starts_afresh_after_a_panic_a_switch_and_a_change_of_sides() {
    guard::install_hook();
    let mut h = headless();
    show(&mut h, 0, YELLOW);
    h.perceive(at(0)).unwrap();
    let mut team = Team::new(BLUE, None, Modules::StandIn);
    let mut world = h.world;
    let mut tick = |world: &World, operator: &Operator| {
        let input = TeamInput {
            start: at(0),
            now: at(0),
            world: Some(world),
            operator,
            feedback: &Feedback::default(),
            cfg: &Cfg::default(),
            config_version: 1,
        };
        team_step(&mut team, &input, &mut Jobs::inline(), &mut TeamOutput::default());
        logged(&team.debug)
    };
    let playing = Operator::playing(BLUE);
    assert_eq!(tick(&world, &playing), "tick 1 with 6 robots");
    assert_eq!(tick(&world, &playing), "tick 2 with 6 robots");
    let text = tick(&world, &go_to(BLUE, 0, 1, Vec2::INFINITY));
    assert!(text.starts_with("the tick panicked: robot 1 was sent to"), "{text}");
    assert_eq!(tick(&world, &playing), "tick 1 with 6 robots");
    assert_eq!(tick(&world, &playing), "tick 2 with 6 robots");
    assert_eq!(tick(&world, &Operator { run: false, ..playing }), "");
    assert_eq!(tick(&world, &playing), "tick 1 with 6 robots");
    // The switch does it also while a person's order keeps the AI running, and so does a pause.
    let held = go_to(BLUE, 0, 1, Vec2::ZERO);
    let off = Operator { run: false, ..held };
    assert_eq!(tick(&world, &held), "tick 2 with 6 robots");
    assert_eq!(tick(&world, &off), "tick 1 with 1 robots");
    assert_eq!(tick(&world, &off), "tick 2 with 1 robots");
    assert_eq!(tick(&world, &held), "tick 1 with 6 robots");
    assert_eq!(tick(&world, &off), "tick 1 with 1 robots");
    assert_eq!(tick(&world, &Operator { run: false, ..playing }), "");
    assert_eq!(tick(&world, &off), "tick 1 with 1 robots");
    assert_eq!(tick(&world, &playing), "tick 1 with 6 robots");
    world.frame.referee.positive_half = BLUE;
    assert_eq!(tick(&world, &playing), "tick 1 with 6 robots");
    assert_eq!(tick(&world, &playing), "tick 2 with 6 robots");
}

#[test]
fn a_panic_in_vision_keeps_the_last_world_and_the_referee() {
    guard::install_hook();
    let mut h = headless();
    show(&mut h, 0, BLUE);
    let packet = proto::vision::WrapperPacket { geometry: Some(geometry(9000)), ..Default::default() };
    h.feed(Source::Vision, at(0), &packet.encode_to_vec());
    assert_eq!(h.perceive(at(0)).unwrap().frame.field.length, 9000.0);
    // The referee speaks in a step of its own, so that only its state can remember it afterwards.
    h.feed(Source::Referee, at(5), &referee(Command::Halt, 2, 5));
    let before = *h.perceive(at(5)).unwrap();
    assert_eq!((before.frame.referee.game, before.frame.referee.since), (GameState::Halt, at(5)));

    let mut packet = vision_packet(PANIC_CAMERA, 1, at(10), &[Vec2::ONE], &[]);
    // It may be this that the module cannot stand, so it must not get it again.
    packet.geometry = Some(geometry(12_000));
    h.feed(Source::Vision, at(10), &packet.encode_to_vec());
    let panic = h.perceive(at(10)).err().unwrap();
    assert!(panic.message.contains("asked vision to panic"), "{panic}");
    assert_eq!(to_bytes(&h.world.frame), to_bytes(&before.frame));
    assert_eq!(logged(&h.perception.debug.vision).matches("the tick panicked").count(), 1);
    assert_eq!(logged(&h.perception.debug.referee), "0 packets, Halt, ball true");

    // Vision has fresh state then, but knows the field. The referee went on without a break.
    let after = *h.perceive(at(20)).unwrap();
    assert_eq!(after.frame.id, before.frame.id + 1);
    assert_eq!(after.frame.field, before.frame.field);
    assert_eq!((after.frame.referee.game, after.frame.referee.since), (GameState::Halt, at(5)));
    assert_eq!(after.frame_arrival, before.frame_arrival, "the frame of the panic was not seen");
    assert_eq!(logged(&h.perception.debug.referee), "0 packets, Halt, ball false");
    assert_eq!(after.frame.time, before.frame.time, "time does not go back");
    assert!(after.frame.ball.is_none());
    assert_eq!(h.perceive(at(1005)).unwrap().frame.referee.game, GameState::Halt);
    assert_eq!(h.perceive(at(1006)).unwrap().frame.referee.game, GameState::Lost, "heard at 5");
}

#[test]
fn a_panic_in_the_referee_keeps_vision() {
    guard::install_hook();
    let mut h = headless();
    show(&mut h, 0, BLUE);
    let before = *h.perceive(at(0)).unwrap();

    let ball = vision_packet(0, 2, at(10), &[Vec2::splat(7.0)], &[]);
    h.feed(Source::Vision, at(10), &ball.encode_to_vec());
    h.feed(Source::Referee, at(10), &referee(Command::Halt, PANIC_COUNTER, 10));
    let panic = h.perceive(at(10)).err().unwrap();
    assert!(panic.message.contains("asked the referee to panic"), "{panic}");
    assert_eq!(to_bytes(&h.world.frame), to_bytes(&before.frame));
    assert_eq!(logged(&h.perception.debug.vision), "1 frames");
    assert!(logged(&h.perception.debug.referee).starts_with("the tick panicked: a test asked the referee"));

    // What vision saw in that step is there. The referee has fresh state and knows the last packet
    // that it got through, but not the one that it did not.
    let after = h.perceive(at(20)).unwrap().frame;
    assert_eq!((after.ball.unwrap().position.x, after.time), (7.0, at(10)));
    assert_eq!(after.team(BLUE).len(), 6);
    assert_eq!((after.referee.game, after.referee.positive_half), (GameState::Running, BLUE));

    // Both at once: each says what happened to it.
    show(&mut h, 30, BLUE);
    let packet = vision_packet(PANIC_CAMERA, 1, at(30), &[], &[]);
    h.feed(Source::Vision, at(30), &packet.encode_to_vec());
    h.feed(Source::Referee, at(30), &referee(Command::Halt, PANIC_COUNTER, 30));
    assert!(h.perceive(at(30)).err().unwrap().message.contains("vision"));
    assert!(logged(&h.perception.debug.vision).contains("asked vision"));
    assert!(logged(&h.perception.debug.referee).contains("asked the referee"));
    assert_eq!(h.perceive(at(40)).unwrap().frame.referee.game, GameState::Running);
}

fn referee(command: Command, counter: u32, ms: i64) -> Vec<u8> {
    let mut packet = referee_packet(command, Stage::NormalFirstHalf, counter, at(ms), at(ms));
    packet.blue_team_on_positive_half = Some(true);
    packet.encode_to_vec()
}

/// The log lines of a tick.
fn logged(buffer: &Buffer) -> String {
    let lines = decode(buffer.as_bytes()).filter_map(|item| match item.body {
        Body::Log { text, .. } => Some(text.to_owned()),
        _ => None,
    });
    lines.collect::<Vec<_>>().join("\n")
}

fn geometry(field_length: i32) -> proto::vision::GeometryData {
    let field = proto::vision::GeometryFieldSize {
        field_length,
        field_width: 6000,
        goal_width: 1000,
        goal_depth: 180,
        boundary_width: 300,
        ..Default::default()
    };
    proto::vision::GeometryData { field, ..Default::default() }
}
