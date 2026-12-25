//! Whole packets through decoding and conversion: what they allocate, and that no bytes from
//! the network can cause a panic or a message that breaks what `base::msg::raw` promises.

#![allow(clippy::unwrap_used)]

use core::f32::consts::PI;

use base::field::{Division, FieldGeometry};
use base::msg::raw::{CameraFrame, Geometry, Referee, SourceTime};
use base::msg::{Commands, Dribbler, Feedback, Kick, RobotCommand, RobotFeedback};
use base::rng::Rng;
use base::{Angle, Duration, RobotId, Timestamp, Vec2, Vec3};
use io::convert::{self, LinkCfg, UdpCfg};
use io::robots::Peer;
use proto::robot::{nrf, udp};
use proto::vision::{
    BallModelStraightTwoPhase, DetectionBall, DetectionFrame, DetectionRobot, GeometryCameraCalibration,
    GeometryData, GeometryFieldSize, GeometryModels, WrapperPacket,
};
use proto::{Message, referee as gc, sim};
use testkit::{CountingAlloc, assert_no_alloc, count_allocs};

#[global_allocator]
static ALLOC: CountingAlloc = CountingAlloc;

const ARRIVAL: Timestamp = Timestamp::from_nanos(1_750_000_000_000_000_000);

/// A camera that sees 11 robots of each team and 3 balls.
fn detection() -> WrapperPacket {
    let robot = |id: u32| DetectionRobot {
        confidence: 0.95,
        robot_id: Some(id),
        x: id as f32 * 400.0 - 3000.0,
        y: 1234.5,
        orientation: Some(0.25 * id as f32),
        pixel_x: 640.0,
        pixel_y: 480.0,
        height: Some(140.0),
    };
    let ball = DetectionBall { confidence: 0.9, area: Some(60), x: 100.0, y: -50.0, ..Default::default() };
    WrapperPacket {
        detection: Some(DetectionFrame {
            frame_number: 1000,
            t_capture: 1_750_000_000.125,
            t_sent: 1_750_000_000.130,
            t_capture_camera: None,
            camera_id: 1,
            balls: vec![ball; 3],
            robots_yellow: (0..11).map(robot).collect(),
            robots_blue: (0..11).map(robot).collect(),
        }),
        ..Default::default()
    }
}

fn geometry() -> WrapperPacket {
    let field = GeometryFieldSize {
        field_length: 12000,
        field_width: 9000,
        goal_width: 1800,
        goal_depth: 180,
        boundary_width: 300,
        penalty_area_depth: Some(1800),
        ball_radius: Some(21.5),
        ..Default::default()
    };
    // No derived position, so the quaternion is used.
    let camera = GeometryCameraCalibration { camera_id: 1, q0: 1.0, tz: 4000.0, ..Default::default() };
    let straight = BallModelStraightTwoPhase { acc_slide: -3.0, acc_roll: -0.26, k_switch: 0.64 };
    let models =
        GeometryModels { straight_two_phase: Some(straight), chip_fixed_loss: Some(Default::default()) };
    WrapperPacket {
        geometry: Some(GeometryData { field, calib: vec![camera; 4], models: Some(models) }),
        ..Default::default()
    }
}

fn referee() -> gc::Referee {
    gc::Referee {
        packet_timestamp: 1_750_000_000_000_000,
        command_timestamp: 1_750_000_000_000_000,
        designated_position: Some(gc::Point { x: 100.0, y: 200.0 }),
        current_action_time_remaining: Some(5_000_000),
        next_command: Some(gc::Command::DirectFreeBlue.into()),
        ..Default::default()
    }
}

fn feedback() -> sim::RobotControlResponse {
    let robot = |id| sim::RobotFeedback { id, dribbler_ball_contact: Some(true), custom: None };
    sim::RobotControlResponse { errors: vec![], feedback: (0..11).map(robot).collect() }
}

fn commands() -> Commands {
    let mut commands = Commands::default();
    for id in RobotId::all().take(11) {
        let flat = id.index() % 2 == 0;
        let command = RobotCommand {
            halt: false,
            discharge: false,
            velocity: Vec2::new(1000.0, -500.0),
            angle: Angle::from_deg(30.0),
            target_angle: Angle::from_deg(60.0),
            kick: if flat { Kick::Flat { speed: 6000.0 } } else { Kick::Chip { distance: 2500.0 } },
            dribbler: Some(Dribbler { speed: 2000.0, force: 2.0 }),
        };
        commands.robots.insert(id, command);
    }
    commands
}

/// A robot that plays, as it reports itself.
fn robot_status() -> Vec<u8> {
    let status = udp::Status {
        robot: 7,
        session: 0x1122_3344,
        seq: 5,
        command_seq: 70,
        ball: true,
        kicker: udp::KickerState::Charged,
        battery: 24.5,
        kicker_voltage: 180.0,
        dribbler_force: 1.5,
        temperature: 41.5,
        acceleration: [0.5, 0.25, 9.81],
        motor_target: [100.0; 5],
        motor_actual: [99.0; 5],
        ..Default::default()
    };
    let mut out = vec![0; udp::Status::LEN];
    status.encode(&mut out);
    out
}

fn robot_command() -> Vec<u8> {
    let mut command = convert::robot_command(&commands(), RobotId::from_index(2), &LinkCfg::default());
    Peer::default().stamp(&mut command, 0x1122_3344, 70, ARRIVAL);
    let mut out = vec![0; udp::Command::LEN];
    command.encode(&mut out);
    out
}

#[test]
fn converting_a_packet_does_not_allocate() {
    let (vision, field) = (detection().detection.unwrap(), geometry().geometry.unwrap());
    let (referee, feedback) = (referee(), feedback());
    let mut known = Feedback::default();
    let frame = assert_no_alloc(|| convert::camera_frame(&vision, ARRIVAL)).unwrap();
    assert_eq!(frame.robots[1].len(), 11);
    let geometry = assert_no_alloc(|| convert::geometry(&field, Division::A)).unwrap();
    assert_eq!(geometry.cameras.len(), 4);
    assert_no_alloc(|| convert::referee(&referee, ARRIVAL)).unwrap();
    assert_no_alloc(|| convert::sim_feedback(&feedback, ARRIVAL, &mut known));
    assert_no_alloc(|| convert::expire(&mut known, ARRIVAL, Duration::ZERO));
    let bytes = robot_status();
    let mut peer = Peer::default();
    assert_no_alloc(|| {
        let status = udp::Status::decode(&bytes).unwrap();
        assert!(peer.on_status(&status, status.session, ARRIVAL));
        convert::robot_status(&status, ARRIVAL, &UdpCfg::default()).unwrap();
    });
}

/// prost puts every repeated field in a vector that grows from 4. The numbers are upper limits,
/// so that a better prost does not fail the test.
#[test]
fn decoding_a_packet_allocates_little() {
    let count = |bytes: Vec<u8>| count_allocs(|| drop(proto::vision::decode(&bytes).unwrap())).allocs;
    // The balls once; each team at 4, 8 and 16 robots.
    let detection = count(detection().encode_to_vec());
    assert!(detection <= 7, "{detection}");
    let geometry = count(geometry().encode_to_vec());
    assert!(geometry <= 1, "{geometry}");
    // No team name, card or game event in it, which are what would allocate.
    let bytes = referee().encode_to_vec();
    let referee = count_allocs(|| drop(proto::referee::decode(&bytes).unwrap())).allocs;
    assert_eq!(referee, 0);
}

#[test]
fn sending_does_not_allocate() {
    let (commands, cfg) = (commands(), LinkCfg::default());
    let mut control = sim::RobotControl::default();
    let mut bytes = Vec::with_capacity(2048);
    let mut peers = [Peer::default(); 16];
    let mut seq = 0;
    let mut tick = || {
        seq += 1;
        convert::sim_control(&commands, commands.robots.mask(), &cfg, &mut control);
        bytes.clear();
        control.encode(&mut bytes).unwrap();

        let mut datagram = [0; nrf::MAX_DATAGRAM];
        convert::nrf_datagram(&commands, &cfg, &mut datagram);
        for id in RobotId::all() {
            let mut command = convert::robot_command(&commands, id, &cfg);
            peers[id.index()].stamp(&mut command, 77, seq, ARRIVAL);
            let mut out = [0; udp::Command::LEN];
            command.encode(&mut out);
            assert_eq!(udp::Command::decode(&out), Ok(command));
        }
    };
    tick();
    assert_no_alloc(tick);
}

fn near(p: Vec2) -> bool {
    p.is_finite() && p.abs().max_element() <= 50_000.0
}

fn check_time(time: SourceTime) {
    assert!((0..9_000_000_000_000_000_000).contains(&time.as_nanos()), "{time:?}");
    // There is room to move it, so nothing saturates.
    assert_eq!(time.on_stack_clock(time.offset_to(ARRIVAL)), ARRIVAL);
}

fn check_frame(frame: &CameraFrame) {
    let fraction = |v: f32| (0.0..=1.0).contains(&v);
    assert!(frame.balls.iter().all(|b| near(b.position) && fraction(b.confidence)), "{frame:?}");
    for robot in frame.robots.iter().flatten() {
        assert!(near(robot.position) && fraction(robot.confidence), "{robot:?}");
        assert!(robot.angle.is_none_or(|a| (-PI..PI).contains(&a.rad())), "{robot:?}");
    }
    check_time(frame.captured);
    check_time(frame.sent);
}

fn check_referee(referee: &Referee) {
    assert!(referee.designated_position.is_none_or(near), "{referee:?}");
    check_time(referee.sent);
    check_time(referee.command_time);
    let day = Duration::from_secs(86_400);
    assert!(referee.action_time_left.is_none_or(|left| left.abs() <= day), "{referee:?}");
}

fn check_geometry(geometry: &Geometry) {
    // No `..`, so that a new field is not forgotten.
    let FieldGeometry {
        length,
        width,
        goal_width,
        goal_depth,
        penalty_area_depth,
        penalty_area_width,
        boundary_width,
        boundary_width_goal_line,
        center_circle_radius,
        line_thickness,
        robot_radius,
    } = geometry.field;
    let mut positive = vec![length, width, goal_width, penalty_area_depth, penalty_area_width];
    positive.extend([center_circle_radius, line_thickness, robot_radius]);
    positive.extend(geometry.ball.radius);
    assert!(positive.iter().all(|&v| v > 0.0 && v <= 50_000.0), "{geometry:?}");
    let others = [goal_depth, boundary_width, boundary_width_goal_line];
    assert!(others.iter().all(|v| (0.0..=50_000.0).contains(v)), "{geometry:?}");
    for camera in &geometry.cameras {
        let p = camera.position;
        assert!(near(p.truncate()) && p.z > 0.0 && p.z <= 50_000.0, "{camera:?}");
    }
    if let Some(m) = geometry.ball.straight {
        let decelerations = [m.slide_deceleration, m.roll_deceleration];
        assert!(decelerations.iter().all(|v| v.is_finite() && *v > 0.0), "{m:?}");
        assert!(m.k_switch > 0.0 && m.k_switch < 1.0, "{m:?}");
    }
    if let Some(m) = geometry.ball.chip {
        let kept = [m.damping_xy_first_hop, m.damping_xy_other_hops, m.damping_z];
        assert!(kept.iter().all(|v| (0.0..=1.0).contains(v)), "{m:?}");
    }
}

fn check_robot_command(command: &udp::Command, bytes: &[u8]) {
    let numbers = [
        command.vx,
        command.vy,
        command.current_angle,
        command.target_angle,
        command.kick_speed,
        command.dribbler_speed,
        command.dribbler_force,
    ];
    assert!(command.robot < 16 && numbers.iter().all(|v| v.is_finite()), "{command:?}");
    let mut firmware = udp::Firmware::new(command.robot);
    assert!(firmware.on_datagram(0, bytes));
    assert_eq!(firmware.command(0).is_none(), command.halt);
    let kick = firmware.kick(0);
    assert!(kick.is_none_or(|kick| !command.halt && kick.speed > 0.0), "{command:?}");
}

fn check_robot(robot: &RobotFeedback) {
    let imu = robot.imu.unwrap();
    assert!([imu.acceleration, imu.angular_velocity].into_iter().all(Vec3::is_finite), "{robot:?}");
    let scalars = [robot.battery, robot.temperature, robot.dribbler_force, robot.kicker.map(|k| k.voltage)];
    assert!(scalars.iter().all(|v| v.unwrap().is_finite()), "{robot:?}");
    assert_eq!(robot.motors.len(), udp::MOTORS);
    assert!(robot.motors.iter().all(|m| m.target.is_finite() && m.actual.is_finite()), "{robot:?}");
}

/// Runs bytes through every way in. Returns how many of them accepted the bytes.
fn receive(bytes: &[u8]) -> u32 {
    let mut accepted = 0;
    if let Ok(packet) = proto::vision::decode(bytes) {
        if let Some(Ok(frame)) = packet.detection.map(|d| convert::camera_frame(&d, ARRIVAL)) {
            check_frame(&frame);
            accepted += 1;
        }
        if let Some(Ok(geometry)) = packet.geometry.map(|g| convert::geometry(&g, Division::B)) {
            check_geometry(&geometry);
            accepted += 1;
        }
    }
    if let Ok(packet) = proto::referee::decode(bytes)
        && let Ok(referee) = convert::referee(&packet, ARRIVAL)
    {
        check_referee(&referee);
        accepted += 1;
    }
    if let Ok(packet) = proto::sim::decode_feedback(bytes) {
        convert::sim_feedback(&packet, ARRIVAL, &mut Feedback::default());
        accepted += 1;
    }
    if let Ok(beacon) = udp::Beacon::decode(bytes) {
        assert!(beacon.robot < 16, "{beacon:?}");
        accepted += 1;
    }
    if let Ok(command) = udp::Command::decode(bytes) {
        check_robot_command(&command, bytes);
        accepted += 1;
    }
    if let Ok(status) = udp::Status::decode(bytes)
        && let Ok(robot) = convert::robot_status(&status, ARRIVAL, &UdpCfg::default())
    {
        assert!(status.robot < 16, "{status:?}");
        check_robot(&robot);
        accepted += 1;
    }
    accepted
}

#[test]
fn random_bytes_never_panic() {
    testkit::for_seeds(20_000, |seed| {
        let mut rng = Rng::new(seed);
        let bytes: Vec<u8> = (0..rng.below(120)).map(|_| rng.next_u64() as u8).collect();
        receive(&bytes);
    });
}

/// Random bytes hardly ever begin with a header, so this puts one in front of them.
#[test]
fn random_robot_datagrams_never_panic() {
    let mut accepted = [0; 3];
    testkit::for_seeds(20_000, |seed| {
        let mut rng = Rng::new(seed);
        let which = seed as usize % 3;
        let mut bytes: Vec<u8> = (0..5 + rng.below(140)).map(|_| rng.next_u64() as u8).collect();
        bytes[..4].copy_from_slice(&[b'I', b'M', 1, 1 + which as u8]);
        bytes[4] = rng.below(18) as u8;
        // The state of the kicker in a status, of which only 0 to 3 exist.
        if let Some(byte) = bytes.get_mut(7) {
            *byte = rng.below(5) as u8;
        }
        accepted[which] += receive(&bytes);
    });
    if std::env::var_os("TESTKIT_SEED").is_none() {
        assert!(accepted.iter().all(|&n| n > 200), "{accepted:?}");
    }
}

#[test]
fn damaged_packets_never_panic() {
    let packets = [
        detection().encode_to_vec(),
        geometry().encode_to_vec(),
        referee().encode_to_vec(),
        feedback().encode_to_vec(),
        robot_status(),
        robot_command(),
    ];
    // How many of each kind got through, to show that the damage reaches the converters.
    let mut accepted = [0; 6];
    testkit::for_seeds(30_000, |seed| {
        let mut rng = Rng::new(seed);
        let which = seed as usize % packets.len();
        let mut bytes = packets[which].clone();
        for _ in 0..1 + rng.below(4) {
            let at = rng.below(bytes.len() as u32) as usize;
            // 0x7f and 0xff in the right place make infinities and NaN.
            bytes[at] = [rng.next_u64() as u8, 0x7f, 0xff, 0x80][rng.below(4) as usize];
        }
        if rng.below(8) == 0 {
            bytes.truncate(rng.below(bytes.len() as u32) as usize);
        }
        accepted[which] += receive(&bytes);
    });
    if std::env::var_os("TESTKIT_SEED").is_none() {
        assert!(accepted.iter().all(|&n| n > 200), "{accepted:?}");
    }
}

/// Damage to single bytes hardly ever makes a time too large, so this puts numbers of every
/// size in.
#[test]
fn referee_times_of_any_size() {
    let mut accepted = 0;
    testkit::for_seeds(20_000, |seed| {
        let mut rng = Rng::new(seed);
        let mut any = || rng.next_u64() >> rng.below(64);
        let packet = gc::Referee {
            packet_timestamp: any(),
            command_timestamp: any(),
            current_action_time_remaining: Some(any() as i64),
            ..referee()
        };
        accepted += receive(&packet.encode_to_vec());
    });
    if std::env::var_os("TESTKIT_SEED").is_none() {
        assert!(accepted > 200, "{accepted}");
    }
}

/// `cargo test -p io --release --test packets -- --ignored --nocapture`
#[test]
#[ignore = "a benchmark"]
fn bench_vision_packet() {
    let bytes = detection().encode_to_vec();
    let allocs = count_allocs(|| drop(proto::vision::decode(&bytes).unwrap())).allocs;
    println!("{} byte packet, {allocs} allocations, {} byte frame", bytes.len(), size_of::<CameraFrame>());
    testkit::bench("decode", || proto::vision::decode(&bytes).unwrap());
    let packet = proto::vision::decode(&bytes).unwrap().detection.unwrap();
    testkit::bench("convert", || convert::camera_frame(&packet, ARRIVAL).unwrap());
}
