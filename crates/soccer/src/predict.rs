//! The world at the moment this tick's commands reach the robots.
//!
//! A camera frame is old when it arrives, and a command takes time to move a robot. The AI
//! therefore plans on a world that is predicted ahead by the length of that loop. The ball
//! follows its model and the opponents their velocity. Our own robots follow the commands
//! that are already on their way to them, which is better than their filtered velocity.

use base::msg::{RobotState, WorldFrame};
use base::{Duration, Record, Ring, Timestamp, Vec2, ball};

/// How many commands are remembered per robot: a prediction of 500 ms at 100 Hz, and one
/// more that is in force when the frame was taken.
pub const HISTORY: usize = 64;

/// A velocity that was commanded, and from when it is in force.
#[derive(Record, Clone, Copy, PartialEq, Debug, Default)]
#[repr(C)]
pub struct Sent {
    /// The time the tick that sent it planned for.
    pub from: Timestamp,
    /// mm/s.
    pub velocity: Vec2,
}

/// The commands sent to one robot, oldest first.
pub type History = Ring<Sent, HISTORY>;

/// Which frame the last tick used and when, to tell how long a frame has been waiting.
#[derive(Record, Clone, Copy, PartialEq, Debug, Default)]
#[repr(C)]
pub struct FrameAge {
    frame: u64,
    first_tick: Timestamp,
    seen: bool,
}

impl FrameAge {
    /// How long ago the tick ran that first used frame `id`. Zero for a new frame.
    pub fn waited(&mut self, id: u64, tick: Timestamp) -> Duration {
        if !self.seen || self.frame != id {
            *self = Self { frame: id, first_tick: tick, seen: true };
        }
        (tick - self.first_tick).max(Duration::ZERO)
    }
}

/// `world` moved ahead to `to`. `histories` are the commands sent to our robots, by id.
pub fn world(world: &WorldFrame, us: base::TeamColor, histories: &[History], to: Timestamp) -> WorldFrame {
    let mut out = *world;
    let ahead = to - world.time;
    if ahead <= Duration::ZERO {
        return out;
    }
    out.time = to;
    if let Some(ball) = &mut out.ball {
        *ball = ball::predict(ball, &world.ball_model, ahead);
    }
    let seconds = ahead.as_secs_f32();
    for (_, robot) in out.robots[us.opposite().index()].iter_mut() {
        robot.position += robot.velocity * seconds;
        robot.angle += base::Angle::from_rad(robot.angular_velocity * seconds);
    }
    for (id, robot) in out.robots[us.index()].iter_mut() {
        robot.position += travelled(robot, &histories[id.index()], world.time, to);
    }
    out
}

/// How far a robot gets from `from` to `to`: each command holds from its time until the
/// next one's, and where no command is known the robot keeps its measured velocity.
fn travelled(robot: &RobotState, history: &History, from: Timestamp, to: Timestamp) -> Vec2 {
    let mut distance = Vec2::ZERO;
    // The stretch up to `covered` is accounted for.
    let mut covered = from;
    let mut current: Option<Vec2> = None;
    for sent in history.iter() {
        if sent.from >= to {
            break;
        }
        if sent.from > covered {
            let velocity = current.unwrap_or(robot.velocity);
            distance += velocity * (sent.from - covered).as_secs_f32();
            covered = sent.from;
        }
        current = Some(sent.velocity);
    }
    distance + current.unwrap_or(robot.velocity) * (to - covered).as_secs_f32()
}

/// Notes that `velocity` is in force for a robot from `from`, and forgets what is older than
/// a frame taken at `frame_time` can need.
pub fn remember(history: &mut History, frame_time: Timestamp, from: Timestamp, velocity: Vec2) {
    // The newest command at or before the frame is still in force when the frame is taken.
    while history.len() >= 2 && history.get(1).is_some_and(|second| second.from <= frame_time) {
        let _ = history.pop_oldest();
    }
    // A clock that went backwards would leave the history out of order.
    if history.newest().is_some_and(|newest| newest.from >= from) {
        history.clear();
    }
    let _ = history.push(Sent { from, velocity });
}

#[cfg(test)]
mod tests {
    use base::Angle;

    use super::*;

    fn at(ms: i64) -> Timestamp {
        Timestamp::ZERO + Duration::from_millis(ms)
    }

    fn robot(velocity: Vec2) -> RobotState {
        RobotState { velocity, ..Default::default() }
    }

    #[test]
    fn a_command_holds_until_the_next_one() {
        // TyrSharp applied each command to the stretch before it and left out the stretch
        // after the newest one (`Common/Vision/Data/FilteredRobot.cs:28-39`): here it would
        // give 10 mm.
        let mut history = History::new();
        let _ = history.push(Sent { from: at(100), velocity: Vec2::new(1000.0, 0.0) });
        let _ = history.push(Sent { from: at(110), velocity: Vec2::new(2000.0, 0.0) });
        let moved = travelled(&robot(Vec2::ZERO), &history, at(100), at(120));
        testkit::assert_close!(moved.x, 10.0 + 20.0, 1e-3);
    }

    #[test]
    fn before_the_first_command_the_measured_velocity_counts() {
        let mut history = History::new();
        let _ = history.push(Sent { from: at(110), velocity: Vec2::new(0.0, 3000.0) });
        let moved = travelled(&robot(Vec2::new(500.0, 0.0)), &history, at(100), at(120));
        testkit::assert_close!(moved.x, 5.0, 1e-3);
        testkit::assert_close!(moved.y, 30.0, 1e-3);
        let moved = travelled(&robot(Vec2::new(500.0, 0.0)), &History::new(), at(100), at(120));
        testkit::assert_close!(moved.x, 10.0, 1e-3);
    }

    #[test]
    fn the_command_in_force_at_the_frame_is_kept() {
        let mut history = History::new();
        for tick in 0..40 {
            remember(&mut history, at(10 * tick), at(10 * tick + 125), Vec2::X * tick as f32);
        }
        // The frame of the last tick was taken at 390, when the command from 385 was in force.
        assert_eq!(history.oldest().map(|sent| sent.from), Some(at(385)));
        assert!(history.len() < 20);
        let moved = travelled(&robot(Vec2::ZERO), &history, at(390), at(390 + 125));
        assert!(moved.x > 0.0);
    }

    #[test]
    fn everything_moves_ahead() {
        let us = base::TeamColor::Blue;
        let mut frame = WorldFrame { time: at(1000), ..Default::default() };
        frame.ball =
            Some(base::msg::BallState { velocity: base::Vec3::new(1000.0, 0.0, 0.0), ..Default::default() });
        let id = base::RobotId::from_index(3);
        let spinning =
            RobotState { velocity: Vec2::new(0.0, 1000.0), angular_velocity: 1.0, ..Default::default() };
        frame.robots[us.opposite().index()].insert(id, spinning);
        frame.robots[us.index()].insert(id, robot(Vec2::new(-1000.0, 0.0)));
        let histories = [History::new(); base::MAX_ROBOTS];

        let ahead = world(&frame, us, &histories, at(1100));
        assert_eq!(ahead.time, at(1100));
        let ball = ahead.ball.unwrap().position;
        assert!(ball.x > 50.0 && ball.x < 100.0, "the ball rolls and slows down: {ball}");
        let them = ahead.team(us.opposite()).get(id).unwrap();
        testkit::assert_close!(them.position.y, 100.0, 1e-3);
        testkit::assert_close!(them.angle.rad(), Angle::from_rad(0.1).rad(), 1e-5);
        testkit::assert_close!(ahead.team(us).get(id).unwrap().position.x, -100.0, 1e-3);
        // Not ahead at all: the frame as it is.
        assert_eq!(world(&frame, us, &histories, at(900)), frame);
    }

    #[test]
    fn a_frame_that_is_used_again_has_waited() {
        let mut age = FrameAge::default();
        assert_eq!(age.waited(0, at(10)), Duration::ZERO);
        assert_eq!(age.waited(0, at(20)), Duration::from_millis(10));
        assert_eq!(age.waited(1, at(30)), Duration::ZERO);
    }
}
