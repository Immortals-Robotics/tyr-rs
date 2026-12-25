//! The simulator in the stack's process against the simulator behind the network: a robot
//! gets the same command either way, the world moves the same way, and the stack gets the same
//! camera frames and robot feedback.

#![allow(clippy::unwrap_used)]

use base::msg::{Commands, Dribbler, Feedback, Kick, RobotCommand};
use base::rng::Rng;
use base::{Angle, Duration, RobotId, TeamColor, Timestamp, Vec2};
use io::convert::LinkCfg;
use sim::adapter::{self, Input, Link, Output, Sim};
use sim::field::Division;
use sim::params::{Realism, SimConfig};
use sim::{MoveCommand, World};
use sim_net::datagrams::{self, Datagrams};

/// What the driver does: the link's configuration, as the simulated robots need it.
fn link(cfg: &LinkCfg) -> Link {
    Link {
        max_speed: cfg.max_speed,
        max_angular_speed: cfg.max_angular_speed,
        max_dribbler_speed: cfg.max_dribbler_speed,
        max_kick_speed: cfg.max_kick_speed,
        chip_angle: cfg.chip_angle,
        turn_gain: cfg.sim.turn_gain,
        dribbler_radius: cfg.sim.dribbler_radius,
    }
}

#[test]
fn the_defaults_are_the_links() {
    assert_eq!(link(&LinkCfg::default()), Link::default());
}

/// A number that is now and then one a command must survive: zero, negative, huge, not a number.
fn number(rng: &mut Rng, scale: f32) -> f32 {
    match rng.below(40) {
        0 => 0.0,
        1 => f32::NAN,
        2 => f32::INFINITY,
        3 => f32::MAX,
        4 => -scale,
        _ => rng.range(-0.2, 1.5) * scale,
    }
}

fn a_command(rng: &mut Rng) -> RobotCommand {
    let angle = |rng: &mut Rng| Angle::from_rad(rng.range(-4.0, 4.0));
    RobotCommand {
        halt: rng.below(10) == 0,
        velocity: Vec2::new(number(rng, 5000.0), number(rng, 5000.0)),
        angle: angle(rng),
        target_angle: angle(rng),
        kick: match rng.below(3) {
            0 => Kick::None,
            1 => Kick::Flat { speed: number(rng, 6000.0) },
            _ => Kick::Chip { distance: number(rng, 4000.0) },
        },
        dribbler: (rng.below(2) == 0)
            .then(|| Dribbler { speed: number(rng, 9000.0), force: number(rng, 15.0) }),
        ..RobotCommand::HALT
    }
}

#[test]
fn a_robot_gets_the_same_command_in_process_and_over_the_network() {
    testkit::for_seeds(300, |seed| {
        let mut rng = Rng::new(seed);
        let mut cfg = LinkCfg::default();
        if seed % 3 == 1 {
            cfg.max_speed = rng.range(0.0, 8000.0);
            cfg.max_angular_speed = rng.range(0.0, 30.0);
            cfg.max_dribbler_speed = rng.range(0.0, 10000.0);
            cfg.max_kick_speed = rng.range(0.0, 8000.0);
            cfg.chip_angle = Angle::from_deg(rng.range(10.0, 80.0));
            cfg.sim.turn_gain = rng.range(0.0, 20.0);
            cfg.sim.dribbler_radius = rng.range(1.0, 30.0);
        }
        let mut commands = Commands { team: TeamColor::Blue, ..Commands::default() };
        for id in RobotId::all() {
            if rng.below(8) != 0 {
                commands.robots.insert(id, a_command(&mut rng));
            }
        }

        let mut packet = proto::sim::RobotControl::default();
        io::convert::sim_control(&commands, u16::MAX, &cfg, &mut packet);
        assert_eq!(packet.robot_commands.len(), 16);
        for (id, wire) in RobotId::all().zip(&packet.robot_commands) {
            let over_the_network = sim_net::convert::robot_command_from_proto(wire);
            let in_process = adapter::robot_command(&commands, id, &link(&cfg));
            assert_eq!(in_process, over_the_network, "robot {id}: {:?}", commands.robots.get(id));
            assert!(in_process.is_finite());
            assert!(matches!(in_process.movement, Some(MoveCommand::LocalVelocity { .. })));
        }
    });
}

const START: Timestamp = Timestamp::from_nanos(1_700_000_000_000_000_000);

fn a_match(seed: u64, realism: Realism) -> Sim {
    let config = SimConfig { seed, realism, ..SimConfig::default() };
    Sim::new(World::new(config, Division::A), START)
}

/// Both teams drive in circles and dribble.
fn commands(team: TeamColor, tick: i64) -> Commands {
    let mut commands = Commands { team, ..Commands::default() };
    for id in RobotId::all().take(11) {
        let phase = Angle::from_rad(tick as f32 * 0.02 + id.index() as f32);
        let command = RobotCommand {
            halt: false,
            velocity: phase.to_vec() * 1200.0,
            target_angle: phase,
            dribbler: Some(Dribbler { speed: 4000.0, force: 5.0 }),
            ..RobotCommand::HALT
        };
        commands.robots.insert(id, command);
    }
    commands
}

#[test]
fn the_packets_decode_to_the_frames_of_the_adapter() {
    for (seed, realism) in [(1, Realism::none()), (2, Realism::realistic())] {
        let (mut direct, mut wired) = (a_match(seed, realism.clone()), a_match(seed, realism));
        let (mut frames, mut out) = (Output::default(), Output::default());
        let mut packets = Datagrams::default();
        let (mut seen, mut geometries) = (0, 0);
        for tick in 1..=150 {
            let commands = TeamColor::BOTH.map(|team| commands(team, tick));
            let input = Input { until: START + Duration::from_millis(10 * tick), commands: &commands };
            adapter::step(&mut direct, &input, &Link::default(), &mut frames);
            datagrams::step(&mut wired, &input, &Link::default(), &mut out, &mut packets);

            assert!(out.frames.is_empty() && out.geometry.is_none());
            assert_eq!(
                (out.time, &out.feedback, &out.events),
                (frames.time, &frames.feedback, &frames.events)
            );
            assert_eq!(packets.len(), frames.frames.len());
            assert_eq!(packets.is_empty(), frames.frames.is_empty());
            let mut geometry = None;
            for ((arrival, bytes), frame) in packets.iter().zip(&frames.frames) {
                let packet = proto::vision::decode(bytes).unwrap();
                let detection = packet.detection.as_ref().expect("every packet has one camera's frame");
                assert_eq!(io::convert::camera_frame(detection, arrival).unwrap(), *frame);
                if let Some(data) = &packet.geometry {
                    geometry = Some(io::convert::geometry(data, base::field::Division::A).unwrap());
                }
                seen += 1;
            }
            assert_eq!(geometry, frames.geometry);
            geometries += usize::from(geometry.is_some());
        }
        assert_eq!(direct.world.state_hash(), wired.world.state_hash());
        assert!(seen > 150, "{seen} packets in 1.5 s");
        assert!(geometries >= 1, "the geometry goes out about once a second");
    }
}

/// As [`commands`], from a stack that knows where its robots face, and with kicks, halted
/// robots and robots left out, each in turn.
fn busy_commands(team: TeamColor, tick: i64, truth: &adapter::Truth) -> Commands {
    let mut commands = commands(team, tick);
    for id in RobotId::all().take(11) {
        let turn = tick + id.index() as i64;
        if turn % 7 == 0 {
            commands.robots.remove(id);
            continue;
        }
        let command = commands.robots.get_mut(id).expect("all eleven are in");
        command.angle = truth.robots[team.index()].get(id).expect("on the field").angle;
        command.halt = turn % 13 == 0;
        command.kick = match tick % 5 {
            0 => Kick::Flat { speed: 3000.0 },
            1 => Kick::Chip { distance: 2000.0 },
            _ => Kick::None,
        };
    }
    commands
}

/// The whole way round, against the path a live match takes: the packet `io` makes of the
/// commands, what the simulator's endpoint does with it, the world's own step, and what `io`
/// makes of the reply. With packets lost on both legs, so the random numbers are drawn in the
/// same order too.
#[test]
fn the_world_moves_as_it_does_behind_the_network() {
    let lossy = Realism { robot_command_loss: 0.3, robot_response_loss: 0.3, ..Realism::realistic() };
    for (seed, realism) in [(1, Realism::none()), (2, Realism::realistic()), (3, lossy)] {
        let (mut direct, mut behind) = (a_match(seed, realism.clone()), a_match(seed, realism));
        let mut out = Output::default();
        let cfg = LinkCfg::default();
        let mut feedback = TeamColor::BOTH.map(|team| Feedback { team, ..Feedback::default() });
        let (mut lost, mut frames_direct, mut frames_behind) = (0, 0, 0);
        let (mut kicks, mut contacts) = (0, 0);
        // Where a ball sits when a robot has it, in mm from the robot's centre.
        let seat = (direct.world.config().blue_specs.shoot_radius * 1000.0) as f32;
        for tick in 1..=400 {
            // Now and then the ball lands in front of a robot's dribbler, moving with it, so
            // that dribblers and kickers have something to do.
            if tick % 20 == 2 {
                let robot = RobotId::from_index((tick / 20 % 11) as usize);
                let robot = *direct.truth().robots[TeamColor::Blue.index()].get(robot).expect("on the field");
                let position = robot.position + robot.angle.to_vec() * seat;
                direct.place_ball(position, robot.velocity);
                behind.place_ball(position, robot.velocity);
            }
            let truth = direct.truth();
            let commands = TeamColor::BOTH.map(|team| busy_commands(team, tick, &truth));
            let input = Input { until: START + Duration::from_millis(10 * tick), commands: &commands };
            adapter::step(&mut direct, &input, &link(&cfg), &mut out);
            frames_direct += out.frames.len();
            kicks += out.events.iter().filter(|event| matches!(event, adapter::Event::Kick { .. })).count();
            contacts +=
                out.feedback.iter().flat_map(|f| f.robots.iter()).filter(|(_, r)| r.ball_contact).count();

            for commands in &commands {
                let team = adapter::team_to_sim(commands.team);
                let behind = &mut behind.world;
                let on_field = behind.robots().values().filter(|robot| robot.id.team == team);
                let mask = on_field.fold(0u16, |mask, robot| mask | 1 << robot.id.number);
                let mut packet = proto::sim::RobotControl::default();
                io::convert::sim_control(commands, mask, &cfg, &mut packet);
                let arrival = START + Duration::from_nanos(behind.time().as_nanos() as i64);
                match sim_net::robot_control::apply_robot_control(behind, team, &packet).response {
                    Some(response) => {
                        assert!(response.errors.is_empty(), "{:?}", response.errors);
                        // A reply names every robot on the field, so it replaces the last one.
                        let feedback = &mut feedback[commands.team.index()];
                        feedback.robots.clear();
                        assert_eq!(io::convert::sim_feedback(&response, arrival, feedback), 0);
                    }
                    None => lost += 1,
                }
            }
            for _ in 0..10 {
                behind.world.step();
                frames_behind += behind.world.drain_vision().len();
            }
            assert_eq!(direct.world.state_hash(), behind.world.state_hash(), "seed {seed}, tick {tick}");
            assert_eq!(out.feedback, feedback, "seed {seed}, tick {tick}");
        }
        assert_eq!(frames_direct, frames_behind);
        assert!(kicks >= 10 && contacts > 0, "seed {seed}: {kicks} kicks, {contacts} reports of the ball");
        // Of 800: none without realism, and with the heavy loss every second one or so
        // (a lost command has no reply either).
        match seed {
            1 => assert_eq!(lost, 0),
            3 => assert!(lost > 300, "{lost} packets lost"),
            _ => {}
        }
    }
}

/// A field that is no whole number of millimetres, and a ball whose model `io` would refuse:
/// the stack gets the same geometry from the adapter as from the packet.
#[test]
fn an_odd_geometry_is_the_same_in_process_and_in_a_packet() {
    let mut config = SimConfig { seed: 4, realism: Realism::none(), ..SimConfig::default() };
    config.ball.chip_damping_z = 1.5;
    let like = *World::new(config.clone(), Division::A).field();
    let field = sim::field::FieldGeometry {
        length: 12.0004,
        width: 8.9996,
        goal_width: 1.80049,
        penalty_area_depth: 1.7995,
        center_circle_radius: 0.50051,
        ..like
    };
    let sim = Sim::new(World::with_field(config, Division::A, field), START);

    let data = sim.world.vision().geometry(sim.world.field(), &sim.world.config().ball);
    let packet = sim_net::convert::geometry_to_proto(&data);
    let bytes = prost::Message::encode_to_vec(&packet);
    let decoded = <proto::vision::GeometryData as prost::Message>::decode(&bytes[..]).unwrap();
    let over_the_network = io::convert::geometry(&decoded, base::field::Division::A).unwrap();

    let in_process = sim.geometry();
    assert_eq!(in_process, over_the_network);
    assert_eq!((in_process.field.length, in_process.field.width), (12000.0, 9000.0));
    assert!(in_process.ball.chip.is_none() && in_process.ball.straight.is_some());
}
