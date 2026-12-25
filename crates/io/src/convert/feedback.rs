use base::msg::{Feedback, Imu, Kicker, KickerFaults, KickerState, Motor, RobotFeedback};
use base::{Duration, RobotId, Timestamp, Vec3};
use proto::Error;
use proto::robot::zmq::Status;
use proto::sim::RobotControlResponse;

use super::ZmqCfg;

/// Enters what a simulator reports into `feedback`, which must be the one of the team whose
/// commands this answers: the packet does not name it, so each team needs its own socket.
///
/// Returns how many robots were left out because their id is above 15.
pub fn sim_feedback(packet: &RobotControlResponse, arrival: Timestamp, feedback: &mut Feedback) -> u32 {
    let mut dropped = 0;
    for robot in &packet.feedback {
        let Some(id) = RobotId::new(robot.id) else {
            dropped += 1;
            continue;
        };
        // A simulator that does not say has not seen a contact.
        let ball_contact = robot.dribbler_ball_contact.unwrap_or(false);
        feedback.robots.insert(id, RobotFeedback { time: arrival, ball_contact, ..Default::default() });
    }
    dropped
}

/// Enters one status message of a real robot into what is known about that robot.
///
/// A message with a number that is not finite is an error and changes nothing.
pub fn robot_status(
    status: &Status,
    arrival: Timestamp,
    cfg: &ZmqCfg,
    robot: &mut RobotFeedback,
) -> Result<(), Error> {
    let finite = |values: &[f32], what| {
        if values.iter().all(|v| v.is_finite()) { Ok(()) } else { Err(Error::Value(what)) }
    };
    match status {
        Status::Imu(imu) => {
            let acceleration = Vec3::new(imu.accel_x, imu.accel_y, imu.accel_z) * cfg.imu_acceleration_unit;
            let angular_velocity = Vec3::new(imu.gyro_x, imu.gyro_y, imu.gyro_z) * cfg.imu_gyro_unit;
            finite(&acceleration.to_array(), "ImuStatus")?;
            finite(&angular_velocity.to_array(), "ImuStatus")?;
            robot.imu = Some(Imu { acceleration, angular_velocity });
        }
        Status::Motors(motors) => {
            let motors = motors.motors.as_slice();
            for motor in motors {
                finite(&[motor.target, motor.actual], "MotorStatus")?;
            }
            robot.motors = motors.iter().map(|m| Motor { target: m.target, actual: m.actual }).collect();
        }
        Status::Power(power) => {
            finite(&[power.v24_voltage], "PowerStatus")?;
            robot.battery = Some(power.v24_voltage);
        }
        Status::Mikona(kicker) => {
            finite(&[kicker.voltage], "MikonaStatus")?;
            robot.kicker = Some(Kicker {
                state: if kicker.charging {
                    KickerState::Charging
                } else if kicker.discharging {
                    KickerState::Discharging
                } else if kicker.done {
                    KickerState::Charged
                } else {
                    KickerState::Idle
                },
                voltage: kicker.voltage,
                fault: kicker.fault,
                faults: KickerFaults {
                    invalid_command: kicker.fault_invalid_cmd,
                    charge_timeout: kicker.fault_charge_timeout,
                    discharge_stuck: kicker.fault_discharge_stuck,
                    kick_a_no_drop: kicker.fault_kick_a_no_drop,
                    kick_b_no_drop: kicker.fault_kick_b_no_drop,
                },
            });
        }
        Status::Diag(diag) => {
            finite(&[diag.imu_temp], "DiagStatus")?;
            robot.temperature = Some(diag.imu_temp);
        }
        Status::IrSensor(ir) => robot.ir_blocked = Some(ir.blocked),
        Status::DribblerFeedback(dribbler) => {
            finite(&[dribbler.actual_force], "DribblerFeedbackStatus")?;
            robot.dribbler_force = Some(dribbler.actual_force);
        }
        // Switches and a button. The connection already says which robot it is.
        Status::Info(_) => {}
    }
    // The barrier alone also trips when a ball rolls past, and the force alone when the
    // dribbler rubs on something. Each keeps its last value, however old, while any other status
    // still arrives, as in TyrSharp.
    robot.ball_contact = robot.ir_blocked == Some(true)
        && robot.dribbler_force.is_some_and(|force| force >= cfg.contact_force);
    robot.time = arrival;
    Ok(())
}

/// Removes the robots whose last report is older than `max_age`.
pub fn expire(feedback: &mut Feedback, now: Timestamp, max_age: Duration) {
    for id in RobotId::all() {
        if feedback.robots.get(id).is_some_and(|robot| now - robot.time > max_age) {
            feedback.robots.remove(id);
        }
    }
}

#[cfg(test)]
mod tests {
    use base::TeamColor;
    use proto::robot::zmq::{
        DiagStatus, DribblerFeedbackStatus, ImuStatus, IrSensorStatus, MikonaStatus, PowerStatus, RobotInfo,
    };
    use proto::sim;

    use super::*;

    fn at(ms: i64) -> Timestamp {
        Timestamp::ZERO + Duration::from_millis(ms)
    }

    fn id(index: usize) -> RobotId {
        RobotId::from_index(index)
    }

    #[test]
    fn simulated_contact() {
        let robot =
            |id, dribbler_ball_contact| sim::RobotFeedback { id, dribbler_ball_contact, custom: None };
        let mut feedback = Feedback { team: TeamColor::Blue, ..Default::default() };
        let packet = RobotControlResponse {
            feedback: vec![
                robot(3, Some(true)),
                robot(4, Some(false)),
                robot(5, None),
                robot(16, Some(true)),
            ],
            errors: vec![],
        };
        assert_eq!(sim_feedback(&packet, at(10), &mut feedback), 1);
        let contacts: Vec<_> = feedback.robots.iter().map(|(id, r)| (id.index(), r.ball_contact)).collect();
        assert_eq!(contacts, [(3, true), (4, false), (5, false)]);
        assert_eq!(feedback.robots.get(id(3)).unwrap().time, at(10));

        // A robot that is no longer sure has lost the ball.
        let packet = RobotControlResponse { feedback: vec![robot(3, None)], errors: vec![] };
        sim_feedback(&packet, at(20), &mut feedback);
        assert!(!feedback.robots.get(id(3)).unwrap().ball_contact);
    }

    #[test]
    fn a_silent_robot_is_removed() {
        let mut feedback = Feedback::default();
        for (index, ms) in [(0, 0), (1, 100), (2, 400)] {
            let robot = RobotFeedback { time: at(ms), ball_contact: true, ..Default::default() };
            feedback.robots.insert(id(index), robot);
        }
        expire(&mut feedback, at(400), Duration::from_millis(300));
        assert_eq!(feedback.robots.ids().collect::<Vec<_>>(), [id(1), id(2)]);
    }

    #[test]
    fn status_messages_add_up() {
        let cfg = ZmqCfg::default();
        let mut robot = RobotFeedback::default();
        let mut apply = |ms, status| {
            robot_status(&status, at(ms), &cfg, &mut robot).unwrap();
            robot
        };
        let ir = |blocked| Status::IrSensor(IrSensorStatus { blocked });
        let force = |actual_force| Status::DribblerFeedback(DribblerFeedbackStatus { actual_force });
        // Contact takes both sensors, in either order.
        assert!(!apply(1, ir(true)).ball_contact);
        assert!(apply(2, force(1.0)).ball_contact);
        assert!(!apply(3, force(0.9)).ball_contact);
        assert!(!apply(4, ir(false)).ball_contact);
        assert!(!apply(5, force(3.0)).ball_contact);
        let result = apply(6, ir(true));
        assert!(result.ball_contact);
        assert_eq!((result.ir_blocked, result.dribbler_force), (Some(true), Some(3.0)));
        assert_eq!((result.battery, result.temperature), (None, None));

        apply(7, Status::Power(PowerStatus { v24_voltage: 25.2, ..Default::default() }));
        apply(8, Status::Diag(DiagStatus { imu_temp: 41.5, ..Default::default() }));
        apply(9, Status::Imu(ImuStatus { accel_z: 9.81, gyro_z: -2.0, ..Default::default() }));
        let done = MikonaStatus { done: true, voltage: 180.0, ..Default::default() };
        apply(10, Status::Mikona(done));
        let result = apply(11, Status::Info(RobotInfo::default()));
        assert!(result.ball_contact, "the other readings stay");
        assert_eq!((result.battery, result.temperature, result.time), (Some(25.2), Some(41.5), at(11)));
        let imu = result.imu.unwrap();
        testkit::assert_close!(imu.acceleration.z, 9810.0, 0.01);
        assert_eq!(imu.angular_velocity, Vec3::new(0.0, 0.0, -2.0));
        let kicker = result.kicker.unwrap();
        assert_eq!((kicker.state, kicker.voltage, kicker.fault), (KickerState::Charged, 180.0, false));

        let state = |status| apply(12, Status::Mikona(status)).kicker.unwrap();
        let mut state = state;
        assert_eq!(state(MikonaStatus { charging: true, ..done }).state, KickerState::Charging);
        assert_eq!(state(MikonaStatus { discharging: true, ..done }).state, KickerState::Discharging);
        let faulty = MikonaStatus { fault: true, fault_kick_b_no_drop: true, ..Default::default() };
        let kicker = state(faulty);
        assert_eq!((kicker.state, kicker.fault), (KickerState::Idle, true));
        assert_eq!(kicker.faults, KickerFaults { kick_b_no_drop: true, ..Default::default() });
    }

    #[test]
    fn motors_from_the_wire() {
        // Field 2 twice: { target: 1, actual: 2 } and { target: -3 }.
        let payload =
            [0x12, 10, 0x0d, 0, 0, 0x80, 0x3f, 0x15, 0, 0, 0, 0x40, 0x12, 5, 0x0d, 0, 0, 0x40, 0xc0];
        let status = Status::decode(&[1], &payload).unwrap();
        let mut robot = RobotFeedback::default();
        robot_status(&status, at(1), &ZmqCfg::default(), &mut robot).unwrap();
        let expected = [Motor { target: 1.0, actual: 2.0 }, Motor { target: -3.0, actual: 0.0 }];
        assert_eq!(robot.motors.as_slice(), expected);
    }

    #[test]
    fn a_status_that_is_not_finite_changes_nothing() {
        let before = RobotFeedback { battery: Some(24.0), time: at(5), ..Default::default() };
        for bad in [f32::NAN, f32::INFINITY] {
            for status in [
                Status::Imu(ImuStatus { accel_x: bad, ..Default::default() }),
                Status::Imu(ImuStatus { gyro_y: bad, ..Default::default() }),
                Status::Power(PowerStatus { v24_voltage: bad, ..Default::default() }),
                Status::Mikona(MikonaStatus { voltage: bad, ..Default::default() }),
                Status::Diag(DiagStatus { imu_temp: bad, ..Default::default() }),
                Status::DribblerFeedback(DribblerFeedbackStatus { actual_force: bad }),
            ] {
                let mut robot = before;
                assert!(robot_status(&status, at(9), &ZmqCfg::default(), &mut robot).is_err());
                assert_eq!(robot, before);
            }
        }
    }
}
