use base::msg::{Feedback, Imu, Kicker, KickerFaults, KickerState, Motor, RobotFeedback};
use base::{Duration, RobotId, Timestamp, Vec3};
use proto::Error;
use proto::robot::udp::{self, Status};
use proto::sim::RobotControlResponse;

use super::UdpCfg;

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

/// What one of the newer robots reports, in our units.
///
/// A number that is not finite is an error.
pub fn robot_status(status: &Status, arrival: Timestamp, cfg: &UdpCfg) -> Result<RobotFeedback, Error> {
    const MM_PER_M: f32 = 1000.0;
    let acceleration = Vec3::from_array(status.acceleration) * MM_PER_M;
    let angular_velocity = Vec3::from_array(status.angular_velocity);
    let scalars = [status.battery, status.kicker_voltage, status.dribbler_force, status.temperature];
    let vectors = acceleration.to_array().into_iter().chain(angular_velocity.to_array());
    let motors = status.motor_target.into_iter().zip(status.motor_actual);
    let finite = scalars.into_iter().chain(vectors).all(f32::is_finite)
        && motors.clone().all(|(target, actual)| target.is_finite() && actual.is_finite());
    if !finite {
        return Err(Error::Value("robot status"));
    }
    let fault = |bit: u8| status.kicker_faults & bit != 0;
    Ok(RobotFeedback {
        time: arrival,
        // The barrier alone also trips when a ball rolls past, and the force alone when the
        // dribbler rubs on something.
        ball_contact: status.ball && status.dribbler_force >= cfg.contact_force,
        ir_blocked: Some(status.ball),
        dribbler_force: Some(status.dribbler_force),
        battery: Some(status.battery),
        temperature: Some(status.temperature),
        imu: Some(Imu { acceleration, angular_velocity }),
        kicker: Some(Kicker {
            state: match status.kicker {
                udp::KickerState::Idle => KickerState::Idle,
                udp::KickerState::Charging => KickerState::Charging,
                udp::KickerState::Charged => KickerState::Charged,
                udp::KickerState::Discharging => KickerState::Discharging,
            },
            voltage: status.kicker_voltage,
            fault: fault(Status::FAULT),
            faults: KickerFaults {
                invalid_command: fault(Status::FAULT_INVALID_COMMAND),
                charge_timeout: fault(Status::FAULT_CHARGE_TIMEOUT),
                discharge_stuck: fault(Status::FAULT_DISCHARGE_STUCK),
                kick_a_no_drop: fault(Status::FAULT_FLAT_NO_DROP),
                kick_b_no_drop: fault(Status::FAULT_CHIP_NO_DROP),
            },
        }),
        motors: motors.map(|(target, actual)| Motor { target, actual }).collect(),
    })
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
    use proto::sim;
    use testkit::assert_close;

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

    fn convert(status: Status) -> RobotFeedback {
        robot_status(&status, at(9), &UdpCfg::default()).unwrap()
    }

    #[test]
    fn a_status_in_our_units() {
        let robot = convert(Status {
            ball: true,
            battery: 25.2,
            kicker_voltage: 180.0,
            dribbler_force: 1.5,
            temperature: 41.5,
            acceleration: [1.0, -0.5, 9.81],
            angular_velocity: [0.25, 0.5, -2.0],
            motor_target: [1.0, 2.0, 3.0, 4.0, 5.0],
            motor_actual: [-1.0, -2.0, -3.0, -4.0, -5.0],
            ..Status::default()
        });
        assert_eq!((robot.time, robot.ir_blocked, robot.dribbler_force), (at(9), Some(true), Some(1.5)));
        assert_eq!((robot.battery, robot.temperature), (Some(25.2), Some(41.5)));
        let imu = robot.imu.unwrap();
        assert_close!(imu.acceleration.x, 1000.0, 0.01);
        assert_close!(imu.acceleration.y, -500.0, 0.01);
        assert_close!(imu.acceleration.z, 9810.0, 0.01);
        assert_eq!(imu.angular_velocity, Vec3::new(0.25, 0.5, -2.0));
        assert_eq!(robot.kicker.unwrap().voltage, 180.0);
        let motors = [1.0, 2.0, 3.0, 4.0, 5.0].map(|speed| Motor { target: speed, actual: -speed });
        assert_eq!(robot.motors.as_slice(), motors);
    }

    #[test]
    fn contact_takes_the_barrier_and_the_force() {
        let contact = |ball, dribbler_force, contact_force| {
            let cfg = UdpCfg { contact_force, ..UdpCfg::default() };
            let status = Status { ball, dribbler_force, ..Status::default() };
            let robot = robot_status(&status, at(1), &cfg).unwrap();
            assert_eq!((robot.ir_blocked, robot.dribbler_force), (Some(ball), Some(dribbler_force)));
            robot.ball_contact
        };
        assert!(contact(true, 1.0, 1.0));
        assert!(!contact(true, 0.9, 1.0));
        assert!(!contact(false, 3.0, 1.0));
        assert!(!contact(false, 0.0, 0.0));
        assert!(!contact(true, 1.0, 1.1), "the force is a setting");
        assert!(contact(true, 0.0, 0.0), "at 0 the barrier alone decides");
    }

    #[test]
    fn the_kicker_state_and_each_fault() {
        for (wire, ours) in [
            (udp::KickerState::Idle, KickerState::Idle),
            (udp::KickerState::Charging, KickerState::Charging),
            (udp::KickerState::Charged, KickerState::Charged),
            (udp::KickerState::Discharging, KickerState::Discharging),
        ] {
            let kicker = convert(Status { kicker: wire, ..Status::default() }).kicker.unwrap();
            assert_eq!(kicker, Kicker { state: ours, ..Kicker::default() });
        }
        let none = KickerFaults::default();
        for (bit, fault, faults) in [
            (Status::FAULT, true, none),
            (Status::FAULT_INVALID_COMMAND, false, KickerFaults { invalid_command: true, ..none }),
            (Status::FAULT_CHARGE_TIMEOUT, false, KickerFaults { charge_timeout: true, ..none }),
            (Status::FAULT_DISCHARGE_STUCK, false, KickerFaults { discharge_stuck: true, ..none }),
            (Status::FAULT_FLAT_NO_DROP, false, KickerFaults { kick_a_no_drop: true, ..none }),
            (Status::FAULT_CHIP_NO_DROP, false, KickerFaults { kick_b_no_drop: true, ..none }),
            (0xc0, false, none),
        ] {
            let kicker = convert(Status { kicker_faults: bit, ..Status::default() }).kicker.unwrap();
            assert_eq!((kicker.fault, kicker.faults), (fault, faults), "bit {bit}");
        }
    }

    #[test]
    fn a_status_that_is_not_finite_is_an_error() {
        let good = Status::default();
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            for status in [
                Status { battery: bad, ..good },
                Status { kicker_voltage: bad, ..good },
                Status { dribbler_force: bad, ..good },
                Status { temperature: bad, ..good },
                Status { acceleration: [bad, 0.0, 0.0], ..good },
                Status { angular_velocity: [0.0, bad, 0.0], ..good },
                Status { motor_target: [0.0, 0.0, 0.0, 0.0, bad], ..good },
                Status { motor_actual: [bad, 0.0, 0.0, 0.0, 0.0], ..good },
                // Finite in m/s² and not in mm/s².
                Status { acceleration: [0.0, 0.0, f32::MAX], ..good },
            ] {
                let result = robot_status(&status, at(9), &UdpCfg::default());
                assert_eq!(result, Err(Error::Value("robot status")), "{status:?}");
            }
        }
        assert!(robot_status(&good, at(9), &UdpCfg::default()).is_ok());
    }
}
