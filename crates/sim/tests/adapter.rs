//! The stack's side of the simulator: units, times and what a step hands out.

#![allow(clippy::unwrap_used)]

use base::msg::{Commands, Dribbler, Kick, RobotCommand};
use base::{Angle, Duration, RobotId, TeamColor, Timestamp, Vec2};
use sim::adapter::{self, Event, Input, Link, Output, Sim};
use sim::field::Division;
use sim::params::{Realism, SimConfig};
use sim::{MoveCommand, World};
use testkit::assert_close;

const START: Timestamp = Timestamp::from_nanos(1_700_000_000_000_000_000);
const BLUE_3: (TeamColor, RobotId) = (TeamColor::Blue, RobotId::from_index(3));

fn config(seed: u64) -> SimConfig {
    SimConfig { seed, realism: Realism::none(), initial_robots_per_team: 0, ..SimConfig::default() }
}

/// A division B field with no noise and nothing on it but the ball at the centre.
fn empty(seed: u64) -> Sim {
    Sim::new(World::new(config(seed), Division::B), START)
}

fn ms(ms: i64) -> Duration {
    Duration::from_millis(ms)
}

fn commands(team: TeamColor, robots: &[(RobotId, RobotCommand)]) -> Commands {
    let mut commands = Commands { team, ..Commands::default() };
    for &(id, command) in robots {
        commands.robots.insert(id, command);
    }
    commands
}

fn drive(velocity: Vec2, angle: Angle) -> RobotCommand {
    RobotCommand { halt: false, velocity, angle, target_angle: angle, ..RobotCommand::HALT }
}

/// Steps in ticks of 10 ms, with `command` for blue 3 in each. Returns everything the steps
/// gave, with the frames and events of all of them.
fn run(sim: &mut Sim, ticks: i64, command: impl Fn(&Sim) -> RobotCommand) -> Output {
    let mut all = Output::default();
    let mut out = Output::default();
    let first = sim.time();
    for tick in 1..=ticks {
        let commands = [commands(BLUE_3.0, &[(BLUE_3.1, command(sim))])];
        let input = Input { until: first + ms(10 * tick), commands: &commands };
        adapter::step(sim, &input, &Link::default(), &mut out);
        all.frames.extend_from_slice(&out.frames);
        all.events.extend_from_slice(&out.events);
        all.geometry = out.geometry.or(all.geometry);
    }
    all.time = out.time;
    all.feedback = out.feedback;
    all
}

#[test]
fn a_step_stops_at_the_last_whole_substep() {
    let mut sim = empty(1);
    let mut out = Output::default();
    assert_eq!(sim.substep(), ms(1));
    let step = |sim: &mut Sim, out: &mut Output, until| {
        adapter::step(sim, &Input { until, commands: &[] }, &Link::default(), out);
    };

    step(&mut sim, &mut out, START + Duration::from_micros(10_900));
    assert_eq!(out.time, START + ms(10));
    assert_eq!(sim.time(), out.time);
    assert_eq!(sim.world.frame(), 10);

    // The rest of the way to 20 ms: the 0.9 ms that were left over are not lost.
    step(&mut sim, &mut out, START + ms(20));
    assert_eq!(out.time, START + ms(20));

    // A time that is not ahead changes nothing.
    step(&mut sim, &mut out, START);
    assert_eq!(out.time, START + ms(20));
    assert_eq!(sim.world.frame(), 20);
}

#[test]
fn positions_and_speeds_are_millimetres() {
    let mut sim = empty(2);
    sim.place_robot(BLUE_3.0, BLUE_3.1, Vec2::new(-1500.0, 800.0), Angle::QUARTER_TURN);
    sim.place_ball(Vec2::new(250.0, -400.0), Vec2::new(-2000.0, 0.0));

    let robot = sim.world.robots().values().next().unwrap();
    assert_eq!((robot.pos.x, robot.pos.y), (-1.5, 0.8));
    assert_close!(robot.orientation, std::f64::consts::FRAC_PI_2, 1e-6);
    let ball = sim.world.ball().state;
    assert_eq!((ball.pos.x, ball.pos.y, ball.vel.x), (0.25, -0.4, -2.0));

    let truth = sim.truth();
    assert_eq!(truth.time, START);
    let state = truth.robots[TeamColor::Blue.index()].get(BLUE_3.1).unwrap();
    assert_eq!(state.position, Vec2::new(-1500.0, 800.0));
    assert_eq!(state.angle, Angle::QUARTER_TURN);
    assert!(truth.robots[TeamColor::Yellow.index()].is_empty());
    assert_eq!(truth.ball.position, base::Vec3::new(250.0, -400.0, 0.0));
    assert_eq!(truth.ball.velocity, base::Vec3::new(-2000.0, 0.0, 0.0));

    sim.remove_robot(BLUE_3.0, BLUE_3.1);
    assert!(sim.truth().robots[TeamColor::Blue.index()].is_empty());
}

#[test]
fn a_robot_drives_where_the_command_points() {
    let mut sim = empty(3);
    // Facing +y and told to move along +x of the field: it has to drive to its right.
    sim.place_robot(BLUE_3.0, BLUE_3.1, Vec2::new(-2000.0, 1500.0), Angle::QUARTER_TURN);
    let out = run(&mut sim, 100, |_| drive(Vec2::new(1000.0, 0.0), Angle::QUARTER_TURN));

    let truth = sim.truth();
    let robot = truth.robots[TeamColor::Blue.index()].get(BLUE_3.1).unwrap();
    assert_close!(robot.velocity.x, 1000.0, 20.0);
    assert_close!(robot.velocity.y, 0.0, 20.0);
    assert_close!(robot.angle.rad(), Angle::QUARTER_TURN.rad(), 0.02);
    assert!(robot.position.x > -1400.0, "{:?}", robot.position);
    assert_close!(robot.position.y, 1500.0, 20.0);

    // The cameras saw it on the way, in the same units. Without noise the newest detection is
    // where the robot was when the image was taken: a vision delay behind.
    let seen =
        out.frames.iter().rev().find_map(|frame| frame.robots[TeamColor::Blue.index()].first().copied());
    let seen = seen.expect("a camera sees the robot");
    assert_eq!(seen.id, BLUE_3.1);
    assert_close!(seen.position.y, 1500.0, 20.0);
    let behind = robot.position.x - seen.position.x;
    assert!((20.0..80.0).contains(&behind), "{behind} mm behind at 1 m/s");
    assert_close!(seen.angle.unwrap().rad(), Angle::QUARTER_TURN.rad(), 0.02);
    assert!(seen.confidence > 0.0 && seen.confidence <= 1.0);
}

#[test]
fn frames_carry_the_time_they_would_arrive() {
    let mut sim = empty(4);
    sim.place_robot(BLUE_3.0, BLUE_3.1, Vec2::new(500.0, 500.0), Angle::ZERO);
    let delay = Duration::from_secs_f64(sim.world.config().realism.vision_delay);
    let processing = Duration::from_secs_f64(sim.world.config().realism.vision_processing_time);

    let out = run(&mut sim, 50, |_| RobotCommand::HALT);
    assert!(out.frames.len() > 20, "{} frames in half a second", out.frames.len());
    for pair in out.frames.windows(2) {
        assert!(pair[0].arrival <= pair[1].arrival, "frames are in the order they arrive");
    }
    for frame in &out.frames {
        assert!(frame.arrival > START && frame.arrival <= out.time);
        // The camera's clock is the simulation's own: zero at the start.
        let sent = START + Duration::from_nanos(frame.sent.as_nanos());
        assert_eq!(sent, frame.arrival, "a packet arrives as it is sent");
        assert_eq!(frame.sent - frame.captured, processing);
        assert!(frame.arrival - START >= delay);
        assert_eq!(frame.dropped, Default::default());
    }
    // Every camera numbers its own frames without a gap.
    let cameras = sim.geometry().cameras.len() as u32;
    assert!(cameras >= 2);
    for camera in 0..cameras {
        let numbers: Vec<u32> = out.frames.iter().filter(|f| f.camera == camera).map(|f| f.number).collect();
        assert!(numbers.len() > 5, "camera {camera}");
        assert!(numbers.windows(2).all(|pair| pair[1] == pair[0] + 1), "camera {camera}: {numbers:?}");
    }
}

#[test]
fn the_same_seed_and_inputs_give_the_same_outputs() {
    let run_once = |seed, chunk_ms: i64| {
        let config = SimConfig { seed, realism: Realism::realistic(), ..SimConfig::default() };
        let mut sim = Sim::new(World::new(config, Division::A), START);
        let mut frames = Vec::new();
        let mut out = Output::default();
        for tick in 1..=30 {
            // Commands every 10 ms, whatever the size of the steps in between.
            let commands = [commands(
                TeamColor::Yellow,
                &[(RobotId::from_index(1), drive(Vec2::new(800.0, 300.0), Angle::ZERO))],
            )];
            let from = START + ms(10 * (tick - 1));
            for chunk in 1..=10 / chunk_ms {
                let commands = if chunk == 1 { &commands[..] } else { &[] };
                adapter::step(
                    &mut sim,
                    &Input { until: from + ms(chunk * chunk_ms), commands },
                    &Link::default(),
                    &mut out,
                );
                frames.extend_from_slice(&out.frames);
            }
        }
        (frames, sim.truth(), sim.world.state_hash())
    };
    let (frames, truth, hash) = run_once(7, 10);
    assert!(!frames.is_empty());
    assert_eq!(run_once(7, 10), (frames.clone(), truth, hash));
    // The size of the steps does not matter, only when the commands go in.
    assert_eq!(run_once(7, 1), (frames.clone(), truth, hash));
    assert_eq!(run_once(7, 5), (frames.clone(), truth, hash));
    assert_ne!(run_once(8, 10).0, frames);
}

#[test]
fn robots_answer_the_commands_of_their_team() {
    let mut sim = empty(5);
    sim.place_robot(BLUE_3.0, BLUE_3.1, Vec2::new(-1000.0, 0.0), Angle::ZERO);
    sim.place_robot(TeamColor::Yellow, RobotId::from_index(0), Vec2::new(1000.0, 0.0), Angle::HALF_TURN);
    let mut out = Output::default();

    adapter::step(&mut sim, &Input { until: START + ms(10), commands: &[] }, &Link::default(), &mut out);
    assert_eq!(out.feedback.map(|f| f.team), TeamColor::BOTH);
    assert!(out.feedback.iter().all(|f| f.robots.is_empty()), "nobody was asked");

    let blue = [commands(TeamColor::Blue, &[])];
    adapter::step(&mut sim, &Input { until: START + ms(20), commands: &blue }, &Link::default(), &mut out);
    let feedback = &out.feedback[TeamColor::Blue.index()];
    assert_eq!(feedback.robots.ids().collect::<Vec<_>>(), [BLUE_3.1]);
    let report = feedback.robots.get(BLUE_3.1).unwrap();
    assert_eq!(report.time, START + ms(10), "the reply comes when the command goes out");
    assert!(!report.ball_contact);
    assert!(out.feedback[TeamColor::Yellow.index()].robots.is_empty());

    // The report stays as it is until the next command. The link expires it by its time.
    adapter::step(&mut sim, &Input { until: START + ms(30), commands: &[] }, &Link::default(), &mut out);
    assert_eq!(out.feedback[TeamColor::Blue.index()].robots.get(BLUE_3.1).unwrap().time, START + ms(10));
}

#[test]
fn a_robot_reports_the_ball_and_kicks_it() {
    let mut sim = empty(6);
    sim.place_robot(BLUE_3.0, BLUE_3.1, Vec2::ZERO, Angle::ZERO);
    let dribbler = Some(Dribbler { speed: 7000.0, force: 5.0 });
    // In front of the dribbler, rolling slowly towards it.
    sim.place_ball(Vec2::new(150.0, 0.0), Vec2::new(-300.0, 0.0));

    let out = run(&mut sim, 60, |_| RobotCommand { halt: false, dribbler, ..RobotCommand::HALT });
    let report = out.feedback[TeamColor::Blue.index()].robots.get(BLUE_3.1).unwrap();
    assert!(report.ball_contact, "the ball is at the dribbler: {:?}", sim.truth().ball);
    let touch = Event::Touch { team: BLUE_3.0, robot: BLUE_3.1 };
    assert_eq!(out.events, [touch], "once, however long it lies there");

    let kick = Kick::Flat { speed: 4000.0 };
    let out = run(&mut sim, 20, |_| RobotCommand { halt: false, kick, ..RobotCommand::HALT });
    // The ball was there all the time, so the kick is no new touch.
    let [Event::Kick { team, robot, speed, angle }] = out.events[..] else {
        panic!("one kick: {:?}", out.events)
    };
    assert_eq!((team, robot), BLUE_3);
    assert_close!(speed, 4000.0, 100.0);
    assert_eq!(angle, Angle::ZERO);
    let ball = sim.truth().ball;
    assert!(ball.velocity.x > 3000.0 && ball.position.x > 300.0, "{ball:?}");
}

#[test]
fn a_ball_in_the_goal_is_an_event() {
    let mut sim = empty(7);
    sim.place_ball(Vec2::new(4000.0, 100.0), Vec2::new(3000.0, 0.0));
    let out = run(&mut sim, 100, |_| RobotCommand::HALT);
    // Yellow starts on +x.
    assert!(out.events.contains(&Event::Goal { conceding: TeamColor::Yellow }), "{:?}", out.events);
}

#[test]
fn the_geometry_is_the_field_in_millimetres() {
    let mut sim = empty(8);
    let geometry = sim.geometry();
    let field = geometry.field;
    assert_eq!((field.length, field.width), (9000.0, 6000.0));
    assert_eq!((field.goal_width, field.goal_depth), (1000.0, 180.0));
    assert_eq!((field.penalty_area_depth, field.penalty_area_width), (1000.0, 2000.0));
    assert_eq!((field.boundary_width, field.boundary_width_goal_line), (300.0, 300.0));
    assert_eq!((field.center_circle_radius, field.line_thickness), (500.0, 10.0));

    assert_eq!(geometry.cameras.len(), sim.world.vision().cameras().len());
    assert!(geometry.cameras.len() >= 2);
    assert_eq!(geometry.cameras_dropped, 0);
    for camera in &geometry.cameras {
        assert!(camera.position.z > 2000.0 && camera.position.z < 10_000.0, "{camera:?}");
        assert!(camera.position.x.abs() < 4500.0 && camera.position.y.abs() < 3000.0, "{camera:?}");
    }
    assert_close!(geometry.ball.radius.unwrap(), 21.5, 1.0);
    let straight = geometry.ball.straight.unwrap();
    assert!(straight.slide_deceleration > straight.roll_deceleration && straight.roll_deceleration > 0.0);
    assert!(straight.k_switch > 0.0 && straight.k_switch < 1.0);
    let chip = geometry.ball.chip.unwrap();
    assert!(chip.damping_z > 0.0 && chip.damping_z < 1.0);

    // The cameras send the same thing by themselves, within a couple of seconds.
    let out = run(&mut sim, 200, |_| RobotCommand::HALT);
    assert_eq!(out.geometry, Some(geometry));

    // And a field of the stack makes the same field of the simulator again.
    let back = adapter::field_to_sim(&field, sim.world.field());
    assert_eq!(adapter::field_to_stack(&back), field);
    assert_close!(back.length, sim.world.field().length, 1e-9);
}

fn movement(command: sim::RobotCommand) -> (f64, f64, f64) {
    match command.movement {
        Some(MoveCommand::LocalVelocity { forward, left, angular }) => (forward, left, angular),
        other => panic!("{other:?}"),
    }
}

#[test]
fn commands_become_what_the_firmware_takes() {
    let link = Link::default();
    let id = RobotId::from_index(2);
    let one = |command| adapter::robot_command(&commands(TeamColor::Blue, &[(id, command)]), id, &link);
    let halted = one(RobotCommand::HALT);
    assert_eq!(movement(halted), (0.0, 0.0, 0.0));
    assert_eq!((halted.kick_speed, halted.dribbler_rpm), (None, None));

    // No command at all, and numbers that are not numbers.
    assert_eq!(adapter::robot_command(&commands(TeamColor::Blue, &[]), id, &link), halted);
    assert_eq!(one(drive(Vec2::new(f32::NAN, 0.0), Angle::ZERO)), halted);
    assert_eq!(
        one(RobotCommand { kick: Kick::Flat { speed: f32::INFINITY }, ..drive(Vec2::X, Angle::ZERO) }),
        halted
    );

    // Field +x for a robot that faces +y is to its right. Half a radian of heading error.
    let turning = RobotCommand {
        target_angle: Angle::from_rad(std::f32::consts::FRAC_PI_2 + 0.5),
        ..drive(Vec2::new(1500.0, 0.0), Angle::QUARTER_TURN)
    };
    let (forward, left, angular) = movement(one(turning));
    assert_close!(forward, 0.0, 1e-6);
    assert_close!(left, -1.5, 1e-6);
    assert_close!(angular, 0.5 * f64::from(link.turn_gain), 1e-5);

    // Limits.
    let about = RobotCommand { target_angle: Angle::HALF_TURN, ..drive(Vec2::new(9000.0, 0.0), Angle::ZERO) };
    let slow = Link { max_angular_speed: 10.0, ..link };
    let (forward, _, angular) =
        movement(adapter::robot_command(&commands(TeamColor::Blue, &[(id, about)]), id, &slow));
    assert_close!(forward, 6.0, 1e-6);
    assert_close!(angular.abs(), 10.0, 1e-6);

    let flat = one(RobotCommand { kick: Kick::Flat { speed: 5000.0 }, ..drive(Vec2::ZERO, Angle::ZERO) });
    assert_eq!((flat.kick_speed, flat.kick_angle_deg), (Some(5.0), 0.0));
    let hard = one(RobotCommand { kick: Kick::Flat { speed: 9000.0 }, ..drive(Vec2::ZERO, Angle::ZERO) });
    assert_eq!(hard.kick_speed, Some(6.5));

    // A chip of 2 m at 45° leaves at sqrt(g d).
    let chip = one(RobotCommand { kick: Kick::Chip { distance: 2000.0 }, ..drive(Vec2::ZERO, Angle::ZERO) });
    assert_close!(chip.kick_speed.unwrap(), (9.81f64 * 2.0).sqrt(), 1e-5);
    assert_close!(chip.kick_angle_deg, 45.0, 1e-4);
    let none = one(RobotCommand { kick: Kick::Chip { distance: 0.0 }, ..drive(Vec2::ZERO, Angle::ZERO) });
    assert_eq!((none.kick_speed, none.kick_angle_deg), (None, 0.0));

    // The surface of a bar of 7 mm radius at 7 m/s.
    let dribbling = one(RobotCommand {
        dribbler: Some(Dribbler { speed: 7000.0, force: 3.0 }),
        ..drive(Vec2::ZERO, Angle::ZERO)
    });
    assert_close!(dribbling.dribbler_rpm.unwrap(), 7000.0 / (std::f64::consts::TAU * 7.0) * 60.0, 0.01);
    let backwards = one(RobotCommand {
        dribbler: Some(Dribbler { speed: -7000.0, force: 3.0 }),
        ..drive(Vec2::ZERO, Angle::ZERO)
    });
    assert_eq!(backwards.dribbler_rpm, None, "the simulated dribbler only pulls");
}

#[test]
fn a_robot_without_a_command_is_halted_and_a_team_without_one_carries_on() {
    let mut sim = empty(9);
    let other = RobotId::from_index(5);
    sim.place_robot(BLUE_3.0, BLUE_3.1, Vec2::new(-2000.0, 1000.0), Angle::ZERO);
    sim.place_robot(TeamColor::Blue, other, Vec2::new(-2000.0, -1000.0), Angle::ZERO);
    let mut out = Output::default();
    let forward = drive(Vec2::new(1000.0, 0.0), Angle::ZERO);
    let speed = |sim: &Sim, id| sim.truth().robots[TeamColor::Blue.index()].get(id).unwrap().velocity.x;

    // Both drive.
    let both = [commands(TeamColor::Blue, &[(BLUE_3.1, forward), (other, forward)])];
    for tick in 1..=50 {
        adapter::step(
            &mut sim,
            &Input { until: START + ms(10 * tick), commands: &both },
            &Link::default(),
            &mut out,
        );
    }
    assert!(speed(&sim, BLUE_3.1) > 900.0 && speed(&sim, other) > 900.0);

    // One is left out of the next commands: it brakes, the other goes on.
    let one = [commands(TeamColor::Blue, &[(BLUE_3.1, forward)])];
    for tick in 51..=100 {
        adapter::step(
            &mut sim,
            &Input { until: START + ms(10 * tick), commands: &one },
            &Link::default(),
            &mut out,
        );
    }
    assert!(speed(&sim, BLUE_3.1) > 900.0);
    assert_close!(speed(&sim, other), 0.0, 20.0);

    // Within the command timeout a team that hears nothing carries on.
    let timeout = Duration::from_secs_f64(sim.world.config().command_timeout);
    assert!(timeout > ms(50));
    adapter::step(&mut sim, &Input { until: START + ms(1050), commands: &[] }, &Link::default(), &mut out);
    assert!(speed(&sim, BLUE_3.1) > 900.0);
    // After it the robots stop by themselves.
    adapter::step(&mut sim, &Input { until: START + ms(2000), commands: &[] }, &Link::default(), &mut out);
    assert_close!(speed(&sim, BLUE_3.1), 0.0, 20.0);
}

#[test]
fn lost_packets_change_nothing() {
    let lossy = |command_loss, response_loss| {
        let realism = Realism {
            robot_command_loss: command_loss,
            robot_response_loss: response_loss,
            ..Realism::none()
        };
        let config = SimConfig { realism, ..config(10) };
        let mut sim = Sim::new(World::new(config, Division::B), START);
        sim.place_robot(BLUE_3.0, BLUE_3.1, Vec2::new(-1000.0, 0.0), Angle::ZERO);
        let out = run(&mut sim, 50, |_| drive(Vec2::new(1000.0, 0.0), Angle::ZERO));
        let moved = sim.truth().robots[TeamColor::Blue.index()].get(BLUE_3.1).unwrap().position.x > -900.0;
        (moved, !out.feedback[TeamColor::Blue.index()].robots.is_empty())
    };
    assert_eq!(lossy(0.0, 0.0), (true, true));
    assert_eq!(lossy(1.0, 0.0), (false, false), "no command, so no reply either");
    assert_eq!(lossy(0.0, 1.0), (true, false));
}

#[test]
fn a_world_with_a_substep_of_no_length_stands_still() {
    for substep in [0.0, 1e-10, -0.001, f64::NAN] {
        let config = SimConfig { substep, ..config(11) };
        let mut sim = Sim::new(World::new(config, Division::B), START);
        sim.place_robot(BLUE_3.0, BLUE_3.1, Vec2::new(-1000.0, 0.0), Angle::ZERO);
        let out = run(&mut sim, 3, |_| drive(Vec2::new(1000.0, 0.0), Angle::ZERO));
        assert_eq!((out.time, sim.world.frame()), (START, 0), "substep {substep}");
    }
}

#[test]
fn the_truth_turns_left_and_rises_as_the_stack_counts() {
    let mut sim = empty(12);
    sim.place_robot(BLUE_3.0, BLUE_3.1, Vec2::new(-1000.0, 0.0), Angle::ZERO);
    let left = Angle::from_deg(90.0);
    run(&mut sim, 20, |_| RobotCommand { halt: false, target_angle: left, ..RobotCommand::HALT });
    let robot = *sim.truth().robots[TeamColor::Blue.index()].get(BLUE_3.1).unwrap();
    assert!(robot.angular_velocity > 1.0 && robot.angle.rad() > 0.1, "{robot:?}");
    assert_eq!(robot.last_seen, sim.time());

    // A ball in the air, on its way up.
    let radius = sim.world.config().ball.radius;
    let ball = sim::types::TeleportBall {
        position: Some(sim::types::Vec3::new(1.0, 0.0, 0.5 + radius)),
        velocity: Some(sim::types::Vec3::new(0.0, 0.0, 2.0)),
        ..Default::default()
    };
    sim.world.teleport_ball(ball).unwrap();
    let before = sim.truth().ball;
    assert_close!(before.position.z, 500.0, 0.01);
    assert_close!(before.velocity.z, 2000.0, 0.01);
    run(&mut sim, 5, |_| RobotCommand::HALT);
    let after = sim.truth().ball;
    assert!(after.position.z > 550.0 && after.velocity.z > 0.0, "{after:?}");
}

#[test]
fn a_placed_ball_rolls() {
    let mut sim = empty(13);
    let straight = sim.geometry().ball.straight.unwrap();
    sim.place_ball(Vec2::new(-2000.0, 1000.0), Vec2::new(2000.0, 0.0));
    run(&mut sim, 10, |_| RobotCommand::HALT);
    let lost = 2000.0 - sim.truth().ball.velocity.x;
    // A ball that was only pushed would slide first, and lose speed several times as fast.
    assert_close!(lost, straight.roll_deceleration * 0.1, straight.roll_deceleration * 0.03);
    assert!(lost < 0.5 * straight.slide_deceleration * 0.1, "lost {lost} mm/s in 0.1 s");
}

#[test]
fn a_robot_the_stack_has_no_id_for_is_left_out_and_counted() {
    let mut sim = empty(14);
    sim.place_robot(BLUE_3.0, BLUE_3.1, Vec2::new(-1000.0, 0.0), Angle::ZERO);
    let stranger = sim::types::TeleportRobot {
        id: sim::types::RobotId::new(sim::types::Team::Blue, 16),
        position: Some(sim::types::Vec2::new(1.0, 1.0)),
        orientation: Some(0.0),
        velocity: None,
        angular_velocity: None,
        present: Some(true),
        by_force: false,
    };
    sim.world.teleport_robot(stranger).unwrap();

    let out = run(&mut sim, 30, |_| RobotCommand::HALT);
    // Each camera sees its part of the field, so not every frame has both robots.
    let (mut counted, mut seen) = (0, 0);
    for frame in &out.frames {
        counted += frame.dropped.invalid;
        for robot in &frame.robots[TeamColor::Blue.index()] {
            assert_eq!(robot.id, BLUE_3.1);
            seen += 1;
        }
    }
    assert!(counted > 5 && seen > 5, "{counted} frames with the stranger, {seen} with blue 3");
    assert_eq!(sim.truth().robots[TeamColor::Blue.index()].ids().collect::<Vec<_>>(), [BLUE_3.1]);
    assert_eq!(out.feedback[TeamColor::Blue.index()].robots.ids().collect::<Vec<_>>(), [BLUE_3.1]);
}

#[test]
fn a_robot_that_left_the_field_stops_answering() {
    let mut sim = empty(15);
    let blue_4 = RobotId::from_index(4);
    sim.place_robot(BLUE_3.0, BLUE_3.1, Vec2::new(-1000.0, 0.0), Angle::ZERO);
    sim.place_robot(TeamColor::Blue, blue_4, Vec2::new(-1000.0, 1000.0), Angle::ZERO);
    let answered = |out: &Output| out.feedback[TeamColor::Blue.index()].robots.ids().collect::<Vec<_>>();

    let out = run(&mut sim, 2, |_| RobotCommand::HALT);
    assert_eq!(answered(&out), [BLUE_3.1, blue_4]);

    sim.remove_robot(TeamColor::Blue, blue_4);
    let mut quiet = Output::default();
    let until = sim.time() + ms(10);
    adapter::step(&mut sim, &Input { until, commands: &[] }, &Link::default(), &mut quiet);
    assert_eq!(answered(&quiet), [BLUE_3.1, blue_4], "nobody asked, so the last answers stand");

    let out = run(&mut sim, 1, |_| RobotCommand::HALT);
    assert_eq!(answered(&out), [BLUE_3.1]);
}

#[test]
fn robots_that_run_into_each_other_are_an_event() {
    let mut sim = empty(16);
    let yellow_5 = (TeamColor::Yellow, RobotId::from_index(5));
    sim.place_robot(BLUE_3.0, BLUE_3.1, Vec2::new(-1000.0, 1000.0), Angle::ZERO);
    sim.place_robot(yellow_5.0, yellow_5.1, Vec2::new(-600.0, 1000.0), Angle::HALF_TURN);
    let out = run(&mut sim, 80, |_| drive(Vec2::new(1500.0, 0.0), Angle::ZERO));
    let collisions: Vec<_> = out
        .events
        .iter()
        .filter_map(|event| match *event {
            Event::Collision { a, b } => Some([a, b]),
            _ => None,
        })
        .collect();
    assert!(!collisions.is_empty(), "{:?}", out.events);
    for mut pair in collisions {
        pair.sort_by_key(|&(team, _)| team.index());
        let mut expected = [BLUE_3, yellow_5];
        expected.sort_by_key(|&(team, _)| team.index());
        assert_eq!(pair, expected);
    }
}

#[test]
fn a_field_is_whole_millimetres_as_in_a_packet() {
    let like = *World::new(config(17), Division::B).field();
    let field = sim::field::FieldGeometry { length: 9.0004, width: 5.9996, goal_width: 1.00049, ..like };
    let sim = Sim::new(World::with_field(config(17), Division::B, field), START);
    let field = sim.geometry().field;
    assert_eq!((field.length, field.width, field.goal_width), (9000.0, 6000.0, 1000.0));
}

#[test]
fn a_ball_model_with_absurd_numbers_is_no_model() {
    let mut config = config(18);
    config.ball.chip_damping_z = 1.5;
    config.ball.acc_slide = 2.0;
    let sim = Sim::new(World::new(config, Division::B), START);
    let ball = sim.geometry().ball;
    assert_eq!((ball.straight, ball.chip), (None, None));
    assert!(ball.radius.is_some());

    // A ball that rolls from the start has no slide to switch from.
    let mut rolling = self::config(18);
    rolling.ball.inertia_distribution = 0.0;
    let sim = Sim::new(World::new(rolling, Division::B), START);
    let ball = sim.geometry().ball;
    assert!(ball.straight.is_none() && ball.chip.is_some());
}
