use core::f32::consts::TAU;

use base::field::{Division, FieldGeometry};
use base::msg::raw::{
    BallDetection, BallHints, CameraCalibration, CameraFrame, ChipModel, Geometry, RobotDetection,
    SourceTime, StraightModel,
};
use base::{Angle, DVec3, RobotId, Timestamp};
use proto::Error;
use proto::vision::{
    DetectionBall, DetectionFrame, DetectionRobot, GeometryCameraCalibration, GeometryData, GeometryModels,
};

use super::{MAX_COORDINATE, position, source_time};

/// Converts the detections of one camera. `arrival` is when the packet was received.
///
/// Fails when a time is not usable, since nothing in the frame means anything without it.
pub fn camera_frame(packet: &DetectionFrame, arrival: Timestamp) -> Result<CameraFrame, Error> {
    let mut frame = CameraFrame {
        camera: packet.camera_id,
        number: packet.frame_number,
        captured: seconds(packet.t_capture).ok_or(Error::Value("DetectionFrame.t_capture"))?,
        sent: seconds(packet.t_sent).ok_or(Error::Value("DetectionFrame.t_sent"))?,
        arrival,
        ..CameraFrame::default()
    };
    for packet in &packet.balls {
        match ball(packet) {
            Some(ball) => frame.dropped.overflow += u32::from(!frame.balls.push(ball)),
            None => frame.dropped.invalid += 1,
        }
    }
    // In the order of `TeamColor::index`.
    for (robots, packets) in frame.robots.iter_mut().zip([&packet.robots_yellow, &packet.robots_blue]) {
        for packet in packets {
            let Some(id) = packet.robot_id else {
                frame.dropped.unidentified += 1;
                continue;
            };
            match robot(id, packet) {
                Some(robot) => frame.dropped.overflow += u32::from(!robots.push(robot)),
                None => frame.dropped.invalid += 1,
            }
        }
    }
    Ok(frame)
}

/// Seconds since 1970, or since the start of a simulation.
fn seconds(s: f64) -> Option<SourceTime> {
    // The conversion saturates, but turns NaN into zero.
    if s.is_nan() { None } else { source_time(Timestamp::from_secs_f64(s).as_nanos()) }
}

fn ball(packet: &DetectionBall) -> Option<BallDetection> {
    let position = position(packet.x, packet.y)?;
    Some(BallDetection { position, confidence: confidence(packet.confidence)? })
}

fn confidence(value: f32) -> Option<f32> {
    (0.0..=1.0).contains(&value).then_some(value)
}

fn robot(id: u32, packet: &DetectionRobot) -> Option<RobotDetection> {
    // Vision sends what `atan2` returns. `Angle` would wrap anything, and turn NaN into zero,
    // which would look like a robot facing +x.
    if !packet.orientation.is_none_or(|rad| rad.abs() <= 2.0 * TAU) {
        return None;
    }
    Some(RobotDetection {
        id: RobotId::new(id)?,
        position: position(packet.x, packet.y)?,
        angle: packet.orientation.map(Angle::from_rad),
        confidence: confidence(packet.confidence)?,
    })
}

/// Converts the setup of the field. `division` fills in the dimensions that the packet leaves
/// out.
pub fn geometry(packet: &GeometryData, division: Division) -> Result<Geometry, Error> {
    // Exact: the limit is far below 2^24.
    let length = |mm: i32, min: i32| (min..=MAX_COORDINATE as i32).contains(&mm).then_some(mm as f32);
    let required = |mm, min, name| length(mm, min).ok_or(Error::Value(name));
    let wire = &packet.field;
    let mut field = FieldGeometry::from_required(
        required(wire.field_length, 1, "GeometryFieldSize.field_length")?,
        required(wire.field_width, 1, "GeometryFieldSize.field_width")?,
        required(wire.goal_width, 1, "GeometryFieldSize.goal_width")?,
        required(wire.goal_depth, 0, "GeometryFieldSize.goal_depth")?,
        required(wire.boundary_width, 0, "GeometryFieldSize.boundary_width")?,
        division,
    );
    let optional = |out: &mut f32, mm: Option<i32>, min| {
        if let Some(mm) = mm.and_then(|mm| length(mm, min)) {
            *out = mm;
        }
    };
    optional(&mut field.boundary_width_goal_line, wire.boundary_width_goal_line, 0);
    optional(&mut field.penalty_area_depth, wire.penalty_area_depth, 1);
    optional(&mut field.penalty_area_width, wire.penalty_area_width, 1);
    optional(&mut field.center_circle_radius, wire.center_circle_radius, 1);
    optional(&mut field.line_thickness, wire.line_thickness, 1);
    let radius = |mm: Option<f32>| mm.filter(|&mm| mm > 0.0 && mm < 1000.0);
    if let Some(robot_radius) = radius(wire.max_robot_radius) {
        field.robot_radius = robot_radius;
    }

    let mut geometry = Geometry { field, ..Geometry::default() };
    for packet in &packet.calib {
        let added = calibration(packet).is_some_and(|camera| geometry.cameras.push(camera));
        geometry.cameras_dropped += u32::from(!added);
    }
    geometry.ball = packet.models.as_ref().map(ball_hints).unwrap_or_default();
    geometry.ball.radius = radius(wire.ball_radius);
    Ok(geometry)
}

fn calibration(packet: &GeometryCameraCalibration) -> Option<CameraCalibration> {
    let derived =
        (packet.derived_camera_world_tx, packet.derived_camera_world_ty, packet.derived_camera_world_tz);
    let world = match derived {
        (Some(x), Some(y), Some(z)) => DVec3::new(x.into(), y.into(), z.into()),
        _ => camera_position(packet)?,
    }
    .as_vec3();
    let valid = position(world.x, world.y).is_some() && world.z > 0.0 && world.z <= MAX_COORDINATE;
    valid.then_some(CameraCalibration { camera: packet.camera_id, position: world })
}

/// Where the camera is, from the transform that every calibration has: a point of the world is
/// at `q * point + t` for the camera, so the camera itself, which is at zero there, is at
/// `q⁻¹ * -t` in the world. ssl-vision sends the quaternion as x, y, z, w.
fn camera_position(packet: &GeometryCameraCalibration) -> Option<DVec3> {
    let [x, y, z, w] = [packet.q0, packet.q1, packet.q2, packet.q3].map(f64::from);
    let norm = (x * x + y * y + z * z + w * w).sqrt();
    // Written so that NaN fails.
    let unit = (norm - 1.0).abs() < 0.1;
    if !unit {
        return None;
    }
    // Rotates by the inverse, whose axis is the opposite one.
    let (axis, w) = (DVec3::new(-x, -y, -z) / norm, w / norm);
    let v = -DVec3::new(packet.tx.into(), packet.ty.into(), packet.tz.into());
    let turn = 2.0 * axis.cross(v);
    Some(v + w * turn + axis.cross(turn))
}

fn ball_hints(models: &GeometryModels) -> BallHints {
    // m/s² with a minus sign to mm/s² without one. Zero, a wrong sign or NaN is no model.
    let deceleration = |acceleration: f64| {
        let mm = (acceleration * -1000.0) as f32;
        (mm > 0.0 && mm < 1e6).then_some(mm)
    };
    let straight = models.straight_two_phase.as_ref().and_then(|m| {
        Some(StraightModel {
            slide_deceleration: deceleration(m.acc_slide)?,
            roll_deceleration: deceleration(m.acc_roll)?,
            k_switch: Some(m.k_switch as f32).filter(|&k| k > 0.0 && k < 1.0)?,
        })
    });
    let kept = |fraction: f64| (0.0..=1.0).contains(&fraction).then_some(fraction as f32);
    let chip = models.chip_fixed_loss.as_ref().and_then(|m| {
        Some(ChipModel {
            damping_xy_first_hop: kept(m.damping_xy_first_hop)?,
            damping_xy_other_hops: kept(m.damping_xy_other_hops)?,
            damping_z: kept(m.damping_z)?,
        })
    });
    BallHints { radius: None, straight, chip }
}

#[cfg(test)]
mod tests {
    use base::msg::raw::{Dropped, MAX_BALL_DETECTIONS, MAX_CAMERAS, MAX_ROBOT_DETECTIONS};
    use base::{Duration, TeamColor, Vec2, Vec3};
    use proto::vision::{BallModelChipFixedLoss, BallModelStraightTwoPhase, GeometryFieldSize};
    use testkit::assert_close;

    use super::*;

    const ARRIVAL: Timestamp = Timestamp::from_nanos(77);

    fn a_ball() -> DetectionBall {
        DetectionBall { confidence: 0.75, x: 1200.5, y: -340.0, z: Some(12.0), ..Default::default() }
    }

    fn a_robot(id: u32) -> DetectionRobot {
        DetectionRobot {
            confidence: 0.9,
            robot_id: Some(id),
            x: -4500.0,
            y: 2000.0,
            orientation: Some(1.5),
            ..Default::default()
        }
    }

    fn a_frame() -> DetectionFrame {
        DetectionFrame {
            frame_number: 42,
            t_capture: 1_750_000_000.125,
            t_sent: 1_750_000_000.130,
            t_capture_camera: Some(12.5),
            camera_id: 3,
            balls: vec![a_ball()],
            robots_yellow: vec![a_robot(7)],
            robots_blue: vec![a_robot(0), DetectionRobot { orientation: None, ..a_robot(15) }],
        }
    }

    #[test]
    fn a_detection_frame() {
        let frame = camera_frame(&a_frame(), ARRIVAL).unwrap();
        assert_eq!((frame.camera, frame.number, frame.arrival), (3, 42, ARRIVAL));
        assert_eq!(frame.captured.as_nanos(), 1_750_000_000_125_000_000);
        // A double holds a Unix time to 0.24 µs.
        assert!((frame.sent - frame.captured - Duration::from_millis(5)).abs() < Duration::from_micros(1));
        let ball = BallDetection { position: Vec2::new(1200.5, -340.0), confidence: 0.75 };
        assert_eq!(frame.balls.as_slice(), [ball]);
        let robot = |id, angle| RobotDetection {
            id: RobotId::from_index(id),
            position: Vec2::new(-4500.0, 2000.0),
            angle,
            confidence: 0.9,
        };
        let angle = Some(Angle::from_rad(1.5));
        assert_eq!(frame.robots[TeamColor::Yellow.index()].as_slice(), [robot(7, angle)]);
        assert_eq!(frame.robots[TeamColor::Blue.index()].as_slice(), [robot(0, angle), robot(15, None)]);
        assert_eq!(frame.dropped, Dropped::default());
    }

    #[test]
    fn bad_detections_are_left_out_and_counted() {
        let mut packet = a_frame();
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            packet.balls.push(DetectionBall { x: bad, ..a_ball() });
            packet.balls.push(DetectionBall { y: bad, ..a_ball() });
            packet.balls.push(DetectionBall { confidence: bad, ..a_ball() });
            packet.robots_yellow.push(DetectionRobot { x: bad, ..a_robot(1) });
            packet.robots_yellow.push(DetectionRobot { y: bad, ..a_robot(1) });
            packet.robots_blue.push(DetectionRobot { orientation: Some(bad), ..a_robot(1) });
            packet.robots_blue.push(DetectionRobot { confidence: bad, ..a_robot(1) });
        }
        packet.balls.push(DetectionBall { x: 1e9, ..a_ball() });
        for bad in [-3.0, -0.01, 1.01, 1e30] {
            packet.balls.push(DetectionBall { confidence: bad, ..a_ball() });
            packet.robots_blue.push(DetectionRobot { confidence: bad, ..a_robot(1) });
        }
        for bad in [12.6, -12.6, 1e30, -1e30] {
            packet.robots_yellow.push(DetectionRobot { orientation: Some(bad), ..a_robot(1) });
        }
        packet.robots_blue.push(a_robot(16));
        packet.robots_blue.push(a_robot(u32::MAX));
        packet.robots_blue.push(DetectionRobot { robot_id: None, ..a_robot(0) });
        let frame = camera_frame(&packet, ARRIVAL).unwrap();
        assert_eq!(frame.dropped, Dropped { invalid: 36, unidentified: 1, overflow: 0 });
        let good = camera_frame(&a_frame(), ARRIVAL).unwrap();
        assert_eq!((frame.balls, frame.robots), (good.balls, good.robots));
    }

    #[test]
    fn detections_at_the_limits_are_kept() {
        for confidence in [0.0, 1.0] {
            let packet = DetectionFrame {
                balls: vec![DetectionBall { confidence, ..a_ball() }],
                // Two turns less a bit, which is just below zero.
                robots_yellow: vec![DetectionRobot { confidence, orientation: Some(12.5), ..a_robot(1) }],
                ..a_frame()
            };
            let frame = camera_frame(&packet, ARRIVAL).unwrap();
            assert_eq!(frame.dropped, Dropped::default());
            assert_eq!((frame.balls[0].confidence, frame.robots[0][0].confidence), (confidence, confidence));
            // 12.5 - 4π
            assert_close!(frame.robots[0][0].angle.unwrap().rad(), -0.066_37, 1e-5);
        }
    }

    #[test]
    fn too_many_detections_are_counted() {
        let packet = DetectionFrame {
            balls: vec![a_ball(); MAX_BALL_DETECTIONS + 5],
            robots_blue: vec![a_robot(2); MAX_ROBOT_DETECTIONS + 2],
            ..a_frame()
        };
        let frame = camera_frame(&packet, ARRIVAL).unwrap();
        assert!(frame.balls.is_full() && frame.robots[1].is_full());
        assert_eq!(frame.dropped, Dropped { overflow: 7, ..Default::default() });
    }

    #[test]
    fn a_frame_without_a_usable_time_is_an_error() {
        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, -1.0, 9e9, 1e10, f64::MAX] {
            assert!(camera_frame(&DetectionFrame { t_capture: bad, ..a_frame() }, ARRIVAL).is_err());
            assert!(camera_frame(&DetectionFrame { t_sent: bad, ..a_frame() }, ARRIVAL).is_err());
        }
        // A simulation that starts at zero.
        assert!(camera_frame(&DetectionFrame { t_capture: 0.0, ..a_frame() }, ARRIVAL).is_ok());
    }

    fn a_field() -> GeometryFieldSize {
        GeometryFieldSize {
            field_length: 9040,
            field_width: 6050,
            goal_width: 1010,
            goal_depth: 185,
            boundary_width: 250,
            ..Default::default()
        }
    }

    fn converted(field: GeometryFieldSize) -> Result<Geometry, Error> {
        geometry(&GeometryData { field, ..Default::default() }, Division::B)
    }

    #[test]
    fn field_dimensions() {
        let field = converted(a_field()).unwrap().field;
        let expected = FieldGeometry {
            length: 9040.0,
            width: 6050.0,
            goal_width: 1010.0,
            goal_depth: 185.0,
            boundary_width: 250.0,
            boundary_width_goal_line: 250.0,
            ..FieldGeometry::DIVISION_B
        };
        assert_eq!(field, expected);

        let full = GeometryFieldSize {
            boundary_width_goal_line: Some(0),
            penalty_area_depth: Some(1100),
            penalty_area_width: Some(2200),
            center_circle_radius: Some(510),
            line_thickness: Some(12),
            max_robot_radius: Some(89.5),
            ball_radius: Some(21.5),
            ..a_field()
        };
        let geometry = converted(full).unwrap();
        let expected = FieldGeometry {
            boundary_width_goal_line: 0.0,
            penalty_area_depth: 1100.0,
            penalty_area_width: 2200.0,
            center_circle_radius: 510.0,
            line_thickness: 12.0,
            robot_radius: 89.5,
            ..expected
        };
        assert_eq!(geometry.field, expected);
        assert_eq!(geometry.ball, BallHints { radius: Some(21.5), ..Default::default() });
    }

    #[test]
    fn bad_dimensions() {
        for bad in [0, -9000, i32::MAX, i32::MIN] {
            assert!(converted(GeometryFieldSize { field_length: bad, ..a_field() }).is_err());
            assert!(converted(GeometryFieldSize { field_width: bad, ..a_field() }).is_err());
            assert!(converted(GeometryFieldSize { goal_width: bad, ..a_field() }).is_err());
            let field = GeometryFieldSize { penalty_area_depth: Some(bad), ..a_field() };
            assert_eq!(converted(field), converted(a_field()));
        }
        assert!(converted(GeometryFieldSize { goal_depth: -1, ..a_field() }).is_err());
        assert!(converted(GeometryFieldSize { boundary_width: -1, ..a_field() }).is_err());
        for bad in [0.0, -21.0, f32::NAN, f32::INFINITY] {
            let field =
                GeometryFieldSize { ball_radius: Some(bad), max_robot_radius: Some(bad), ..a_field() };
            assert_eq!(converted(field), converted(a_field()));
        }
    }

    /// A camera above (-3000, 2250) at 4 m that looks straight down: half a turn about x.
    fn a_camera() -> GeometryCameraCalibration {
        GeometryCameraCalibration {
            camera_id: 2,
            q0: 1.0,
            tx: 3000.0,
            ty: 2250.0,
            tz: 4000.0,
            derived_camera_world_tx: Some(-3000.0),
            derived_camera_world_ty: Some(2250.0),
            derived_camera_world_tz: Some(4000.0),
            ..Default::default()
        }
    }

    fn cameras(calib: Vec<GeometryCameraCalibration>) -> Geometry {
        geometry(&GeometryData { field: a_field(), calib, models: None }, Division::A).unwrap()
    }

    #[test]
    fn a_camera_position_is_worked_out_when_it_is_not_sent() {
        let above = CameraCalibration { camera: 2, position: Vec3::new(-3000.0, 2250.0, 4000.0) };
        assert_eq!(cameras(vec![a_camera()]).cameras.as_slice(), [above]);
        // TyrSharp puts this camera at (0, 0, 0).
        let without = GeometryCameraCalibration { derived_camera_world_tz: None, ..a_camera() };
        let result = cameras(vec![without]);
        assert_eq!(result.cameras_dropped, 0);
        assert!(result.cameras[0].position.distance(above.position) < 0.01, "{result:?}");
    }

    /// Against a transform built the other way round: choose the pose, derive what is sent.
    #[test]
    fn any_camera_pose_is_recovered() {
        testkit::for_seeds(500, |seed| {
            let mut rng = base::rng::Rng::new(seed);
            let mut unit = || rng.range(-1.0, 1.0) as f64;
            let camera = DVec3::new(unit() * 6000.0, unit() * 4500.0, 4000.0 + unit() * 1000.0);
            let q = [unit(), unit(), unit(), unit() + 1.5];
            let norm = q.iter().map(|v| v * v).sum::<f64>().sqrt();
            let [x, y, z, w] = q.map(|v| v / norm);
            // The columns of the rotation matrix of the quaternion.
            let columns = [
                DVec3::new(1.0 - 2.0 * (y * y + z * z), 2.0 * (x * y + z * w), 2.0 * (x * z - y * w)),
                DVec3::new(2.0 * (x * y - z * w), 1.0 - 2.0 * (x * x + z * z), 2.0 * (y * z + x * w)),
                DVec3::new(2.0 * (x * z + y * w), 2.0 * (y * z - x * w), 1.0 - 2.0 * (x * x + y * y)),
            ];
            let t = -(columns[0] * camera.x + columns[1] * camera.y + columns[2] * camera.z);
            let [q0, q1, q2, q3] = [x, y, z, w].map(|v| v as f32);
            let (tx, ty, tz) = (t.x as f32, t.y as f32, t.z as f32);
            let sent = GeometryCameraCalibration { q0, q1, q2, q3, tx, ty, tz, ..Default::default() };
            let found = cameras(vec![sent]).cameras[0].position;
            assert!(found.distance(camera.as_vec3()) < 0.05, "{found} {camera}");
        });
    }

    #[test]
    fn unusable_cameras_are_counted() {
        let bad = [
            GeometryCameraCalibration { derived_camera_world_tx: Some(f32::NAN), ..a_camera() },
            GeometryCameraCalibration { derived_camera_world_tz: Some(0.0), ..a_camera() },
            GeometryCameraCalibration { derived_camera_world_tz: Some(f32::INFINITY), ..a_camera() },
            GeometryCameraCalibration { derived_camera_world_tx: None, q0: 0.0, ..a_camera() },
            GeometryCameraCalibration { derived_camera_world_tx: None, q0: f32::NAN, ..a_camera() },
            GeometryCameraCalibration { derived_camera_world_tx: None, ty: f32::NAN, ..a_camera() },
        ];
        let result = cameras(bad.to_vec());
        assert_eq!((result.cameras.len(), result.cameras_dropped), (0, 6));
        let result = cameras(vec![a_camera(); MAX_CAMERAS + 3]);
        assert_eq!((result.cameras.len(), result.cameras_dropped), (MAX_CAMERAS, 3));
    }

    #[test]
    fn ball_models() {
        let straight = BallModelStraightTwoPhase { acc_slide: -3.6, acc_roll: -0.4, k_switch: 0.65 };
        let chip =
            BallModelChipFixedLoss { damping_xy_first_hop: 0.75, damping_xy_other_hops: 1.0, damping_z: 0.5 };
        let convert = |straight, chip| {
            let models = GeometryModels { straight_two_phase: Some(straight), chip_fixed_loss: Some(chip) };
            let packet = GeometryData { field: a_field(), models: Some(models), ..Default::default() };
            geometry(&packet, Division::A).unwrap().ball
        };
        let hints = convert(straight, chip);
        let result = hints.straight.unwrap();
        assert_close!(result.slide_deceleration, 3600.0, 1e-3);
        assert_close!(result.roll_deceleration, 400.0, 1e-3);
        assert_eq!(result.k_switch, 0.65);
        let expected = ChipModel { damping_xy_first_hop: 0.75, damping_xy_other_hops: 1.0, damping_z: 0.5 };
        assert_eq!(hints.chip, Some(expected));

        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, 3.0, 0.0] {
            for model in [
                BallModelStraightTwoPhase { acc_slide: bad, ..straight },
                BallModelStraightTwoPhase { acc_roll: bad, ..straight },
                BallModelStraightTwoPhase { k_switch: bad, ..straight },
            ] {
                assert_eq!(convert(model, chip), BallHints { straight: None, ..hints });
            }
        }
        for bad in [f64::NAN, -0.1, 1.1] {
            let model = BallModelChipFixedLoss { damping_z: bad, ..chip };
            assert_eq!(convert(straight, model), BallHints { chip: None, ..hints });
        }
    }
}
