//! The league packets the stack receives: decoding, and rejection of bad ones.

#![allow(clippy::unwrap_used)]

use prost::Message;
use proto::common::{RobotId, Team, Vector2};
use proto::referee::{Command, Event, GameEvent, Point, Referee, Stage, TeamInfo, game_event};
use proto::sim::{RobotControlResponse, RobotFeedback, SimulationSyncResponse, SimulatorError};
use proto::vision::{
    DetectionBall, DetectionFrame, DetectionRobot, FieldCircularArc, FieldLineSegment, FieldShapeType,
    GeometryData, GeometryFieldSize, Source, Vector2f, WrapperPacket,
};
use proto::{Error, referee, sim, vision};

fn detection() -> WrapperPacket {
    let robot = DetectionRobot {
        confidence: 0.9,
        robot_id: Some(3),
        x: -1200.5,
        y: 300.0,
        orientation: Some(-1.5),
        height: Some(140.0),
        ..Default::default()
    };
    WrapperPacket {
        detection: Some(DetectionFrame {
            frame_number: 42,
            t_capture: 1_750_000_000.125,
            t_sent: 1_750_000_000.130,
            t_capture_camera: Some(12.5),
            camera_id: 2,
            balls: vec![DetectionBall { confidence: 1.0, x: 10.0, y: -20.0, ..Default::default() }],
            robots_yellow: vec![robot, DetectionRobot { robot_id: Some(5), ..robot }],
            robots_blue: vec![robot],
        }),
        geometry: None,
        source: Some(Source::VisionProcessor.into()),
    }
}

fn geometry() -> WrapperPacket {
    let line = FieldLineSegment {
        name: "HalfwayLine".into(),
        p1: Vector2f { x: 0.0, y: -4500.0 },
        p2: Vector2f { x: 0.0, y: 4500.0 },
        thickness: 10.0,
        r#type: Some(FieldShapeType::HalfwayLine.into()),
    };
    let arc = FieldCircularArc { name: "CenterCircle".into(), radius: 500.0, ..Default::default() };
    let field = GeometryFieldSize {
        field_length: 12000,
        field_width: 9000,
        goal_width: 1800,
        goal_depth: 180,
        boundary_width: 300,
        boundary_width_goal_line: Some(400),
        field_lines: vec![line],
        field_arcs: vec![arc],
        ball_radius: Some(21.5),
        goal_substitution_area_width: Some(500),
        ..Default::default()
    };
    WrapperPacket { geometry: Some(GeometryData { field, ..Default::default() }), ..Default::default() }
}

fn referee_message() -> Referee {
    let team = |name: &str| TeamInfo {
        name: name.into(),
        yellow_card_times: vec![1_000_000, 90_000_000],
        max_allowed_bots: Some(11),
        ..Default::default()
    };
    let event = game_event::AimlessKick {
        by_team: Team::Blue.into(),
        by_bot: Some(4),
        location: Some(Vector2 { x: 1.5, y: 0.5 }),
        kick_location: None,
    };
    Referee {
        packet_timestamp: 1_750_000_000_000_000,
        stage: Stage::NormalSecondHalf.into(),
        stage_time_left: Some(-2_500_000),
        command: Command::BallPlacementBlue.into(),
        command_counter: 17,
        yellow: team("Immortals"),
        blue: team("Other"),
        designated_position: Some(Point { x: 100.0, y: -200.0 }),
        next_command: Some(Command::DirectFreeBlue.into()),
        current_action_time_remaining: Some(-1),
        game_events: vec![GameEvent { event: Some(Event::AimlessKick(event)), ..Default::default() }],
        ..Default::default()
    }
}

fn feedback() -> RobotControlResponse {
    RobotControlResponse {
        errors: vec![SimulatorError { code: Some("X".into()), message: None }],
        feedback: vec![RobotFeedback { id: 6, dribbler_ball_contact: Some(true), custom: None }],
    }
}

#[test]
fn packets_round_trip() {
    for packet in [detection(), geometry()] {
        assert_eq!(vision::decode(&packet.encode_to_vec()), Ok(packet));
    }
    let packet = referee_message();
    assert_eq!(referee::decode(&packet.encode_to_vec()), Ok(packet));
    let packet = feedback();
    assert_eq!(sim::decode_feedback(&packet.encode_to_vec()), Ok(packet));
}

/// The field numbers and types TyrSharp reads, spelled out as bytes.
#[test]
fn known_bytes() {
    let robot = [
        0x0d, 0, 0, 0x80, 0x3f, // confidence 1
        0x10, 7, // robot_id
        0x1d, 0, 0, 0x7a, 0x44, // x 1000
        0x25, 0, 0, 0, 0xbf, // y -0.5
        0x35, 0, 0, 0, 0, 0x3d, 0, 0, 0, 0, // pixels
    ];
    let mut frame =
        vec![0x08, 1, 0x11, 0, 0, 0, 0, 0, 0, 0xf0, 0x3f, 0x19, 0, 0, 0, 0, 0, 0, 0, 0x40, 0x20, 3];
    frame.extend([0x41, 0, 0, 0, 0, 0, 0, 0x08, 0x40]);
    frame.extend([0x32, robot.len() as u8]);
    frame.extend(robot);
    let mut packet = vec![0x0a, frame.len() as u8];
    packet.extend(frame);
    packet.extend([0x18, 4]);

    let packet = vision::decode(&packet).unwrap();
    assert_eq!(packet.source(), Source::Grsim);
    let frame = packet.detection.unwrap();
    assert_eq!((frame.frame_number, frame.camera_id), (1, 3));
    assert_eq!((frame.t_capture, frame.t_sent, frame.t_capture_camera), (1.0, 2.0, Some(3.0)));
    let [robot] = frame.robots_yellow[..] else { panic!() };
    assert_eq!((robot.robot_id, robot.x, robot.y, robot.orientation), (Some(7), 1000.0, -0.5, None));
}

/// `stage_time_left` is a `sint64`: -2 s is the zigzag varint 3999999, which TyrSharp reads as is.
#[test]
fn stage_time_left_is_zigzag() {
    let mut packet = referee_message();
    packet.stage_time_left = None;
    let mut bytes = packet.encode_to_vec();
    bytes.extend([0x18, 0xff, 0x91, 0xf4, 0x01]);
    assert_eq!(referee::decode(&bytes).unwrap().stage_time_left, Some(-2_000_000));
}

#[test]
fn an_empty_packet_is_rejected() {
    assert_eq!(vision::decode(&[]), Err(Error::Empty));
    assert_eq!(referee::decode(&[]), Err(Error::Empty));
    // What prost alone makes of it.
    assert_eq!(Referee::decode(&[][..]).unwrap().command(), Command::Halt);
}

#[test]
fn a_simulator_reply_with_nothing_to_say_is_empty() {
    let reply = RobotControlResponse::default();
    assert_eq!(reply.encode_to_vec(), []);
    assert_eq!(sim::decode_feedback(&[]), Ok(reply));
}

/// The top-level fields of a message as (number, first byte, end).
fn top_level_fields(bytes: &[u8]) -> Vec<(u32, usize, usize)> {
    let mut rest = bytes;
    let mut fields = Vec::new();
    while !rest.is_empty() {
        let start = bytes.len() - rest.len();
        let (number, wire_type) = prost::encoding::decode_key(&mut rest).unwrap();
        prost::encoding::skip_field(wire_type, number, &mut rest, Default::default()).unwrap();
        fields.push((number, start, bytes.len() - rest.len()));
    }
    fields
}

#[test]
fn a_referee_packet_without_a_required_field_is_rejected() {
    let bytes = referee_message().encode_to_vec();
    for (number, start, end) in top_level_fields(&bytes) {
        let without = [&bytes[..start], &bytes[end..]].concat();
        let result = referee::decode(&without);
        if [1, 2, 4, 5, 6, 7, 8].contains(&number) {
            assert_eq!(result, Err(Error::Missing { message: "referee.Referee", field: number }));
        } else {
            assert!(result.is_ok(), "field {number} is optional");
        }
    }
}

#[test]
fn a_missing_field_in_a_nested_message_is_rejected() {
    // A detection frame whose only ball has just a confidence.
    let frame = DetectionFrame::default().encode_to_vec();
    let frame = [&frame[..], &[0x2a, 5, 0x0d, 0, 0, 0x80, 0x3f]].concat();
    let packet = [&[0x0a, frame.len() as u8], &frame[..]].concat();
    let missing = Error::Missing { message: "vision.DetectionBall", field: 3 };
    assert_eq!(vision::decode(&packet), Err(missing));
    // Feedback without a robot id would be feedback for robot 0.
    let missing = Error::Missing { message: "sim.RobotFeedback", field: 1 };
    assert_eq!(sim::decode_feedback(&[0x12, 2, 0x10, 1]), Err(missing));
}

#[test]
fn unknown_enum_values() {
    let decode = |change: fn(&mut Referee)| {
        let mut packet = referee_message();
        change(&mut packet);
        referee::decode(&packet.encode_to_vec())
    };
    assert_eq!(decode(|p| p.command = 18), Err(Error::Value("Referee.command")));
    assert_eq!(decode(|p| p.command = -1), Err(Error::Value("Referee.command")));
    // The packet still carries a good command: an unknown stage stays as it was sent, and an unknown
    // optional value only drops itself.
    let halt = decode(|p| (p.command, p.stage) = (Command::Halt.into(), 99)).unwrap();
    assert_eq!((halt.command(), halt.stage), (Command::Halt, 99));
    assert_eq!(decode(|p| p.next_command = Some(18)).unwrap().next_command, None);
    assert_eq!(decode(|p| p.match_type = Some(99)).unwrap().match_type, None);
    assert_eq!(decode(|p| p.blue.hull_color = Some(99)).unwrap().blue.hull_color, None);

    let mut packet = geometry();
    packet.source = Some(99);
    packet.geometry.as_mut().unwrap().field.field_lines[0].r#type = Some(99);
    let packet = vision::decode(&packet.encode_to_vec()).unwrap();
    assert_eq!(packet.source, None);
    assert_eq!(packet.geometry.unwrap().field.field_lines[0].r#type, None);
}

/// Cutting a packet on a field boundary leaves valid protobuf, so only the required fields tell.
/// A packet whose last fields are optional or repeated cannot be told from a shorter one.
#[test]
fn truncated_packets_are_rejected() {
    let bytes = referee_message().encode_to_vec();
    let last_required = top_level_fields(&bytes).iter().find(|f| f.0 == 8).unwrap().2;
    for len in 0..last_required {
        assert!(referee::decode(&bytes[..len]).is_err(), "{len} bytes");
    }
    // One length-delimited field holds everything.
    for packet in [WrapperPacket { source: None, ..detection() }, geometry()] {
        let bytes = packet.encode_to_vec();
        for len in 0..bytes.len() {
            assert!(vision::decode(&bytes[..len]).is_err(), "{len} bytes");
        }
    }
}

/// grSim sends these to the robot control socket now and then.
#[test]
fn a_sync_response_is_not_feedback() {
    let with_detection = SimulationSyncResponse {
        detection: vec![detection().detection.unwrap()],
        robot_control_response: None,
    };
    assert!(sim::decode_feedback(&with_detection.encode_to_vec()).is_err());
    let with_feedback =
        SimulationSyncResponse { detection: vec![], robot_control_response: Some(feedback()) };
    assert!(sim::decode_feedback(&with_feedback.encode_to_vec()).is_err());
}

#[test]
fn sim_and_vision_share_their_types() {
    let config = sim::SimulatorConfig { geometry: geometry().geometry, ..Default::default() };
    let id = RobotId { id: Some(1), team: Some(Team::Yellow.into()) };
    let teleport = sim::TeleportRobot { id, ..Default::default() };
    let control = sim::SimulatorControl { teleport_robot: vec![teleport], ..Default::default() };
    let command = sim::SimulatorCommand { control: Some(control), config: Some(config) };
    assert_eq!(sim::SimulatorCommand::decode(&command.encode_to_vec()[..]), Ok(command));
}

#[test]
fn random_and_damaged_bytes_never_panic() {
    let seed = 0x1234_5678_9abc_def1u64;
    let mut state = seed;
    let mut random = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state as usize
    };
    let good = [
        detection().encode_to_vec(),
        geometry().encode_to_vec(),
        referee_message().encode_to_vec(),
        feedback().encode_to_vec(),
    ];
    for _ in 0..50_000 {
        let mut bytes = good[random() % 4].clone();
        for _ in 0..1 + random() % 4 {
            let at = random() % bytes.len();
            bytes[at] = random() as u8;
        }
        let _ = vision::decode(&bytes);
        let _ = referee::decode(&bytes);
        let _ = sim::decode_feedback(&bytes);
    }
}
