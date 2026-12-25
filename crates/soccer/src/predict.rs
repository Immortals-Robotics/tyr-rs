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
///
/// A frame is known by its time, not its number: perception may hand out a new number for a
/// world that no camera has added to, and such a world is as old as the one before.
#[derive(Record, Clone, Copy, PartialEq, Debug, Default)]
#[repr(C)]
pub struct FrameAge {
    frame_time: Timestamp,
    first_tick: Timestamp,
    seen: bool,
}

impl FrameAge {
    /// How long ago the tick ran that first used a frame taken at `frame_time`. Zero for a
    /// new frame.
    pub fn waited(&mut self, frame_time: Timestamp, tick: Timestamp) -> Duration {
        if !self.seen || self.frame_time != frame_time {
            *self = Self { frame_time, first_tick: tick, seen: true };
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
    // The history stays in order of time: what was planned for this moment or a later one is
    // replaced by the new command. That happens when the prediction is turned down, or the
    // clock of the frames steps back.
    if history.newest().is_some_and(|newest| newest.from >= from) {
        let mut earlier = History::new();
        for sent in history.iter().filter(|sent| sent.from < from) {
            let _ = earlier.push(*sent);
        }
        *history = earlier;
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
        // give 20 mm.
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
        assert_eq!(age.waited(at(0), at(10)), Duration::ZERO);
        assert_eq!(age.waited(at(0), at(20)), Duration::from_millis(10));
        assert_eq!(age.waited(at(16), at(30)), Duration::ZERO);
    }

    #[test]
    fn a_command_for_the_same_moment_replaces_the_old_one_and_keeps_the_rest() {
        let mut history = History::new();
        for tick in 0..5 {
            remember(&mut history, at(0), at(100 + 10 * tick), Vec2::X * tick as f32);
        }
        remember(&mut history, at(0), at(130), Vec2::Y);
        let times: Vec<_> = history.iter().map(|sent| sent.from).collect();
        assert_eq!(times, [at(100), at(110), at(120), at(130)]);
        assert_eq!(history.newest().map(|sent| sent.velocity), Some(Vec2::Y));
    }

    /// The whole loop as the tick runs it, with a robot that does what it is told a fixed
    /// time after the tick: how far the predicted position is from where the robot is when
    /// the tick's command takes hold, at worst.
    fn worst_error(frame_every: i64) -> f32 {
        // A frame is this old when it arrives, and a command takes this long to take hold.
        const SEEN_AFTER: i64 = 60;
        const ACTS_AFTER: i64 = 60;
        let prediction = Duration::from_millis(SEEN_AFTER + ACTS_AFTER);
        let mut age = FrameAge::default();
        let mut history = History::new();
        // The velocity the robot has at each moment, and the position that leads to.
        let velocity = |ms: i64| Vec2::new(2000.0 * base::math::sin(ms as f32 / 300.0), 500.0);
        let position = |ms: i64| (0..ms).map(|step| velocity(step) * 0.001).sum::<Vec2>();
        let mut worst = 0.0_f32;
        for tick in 0..200 {
            let now = 10 * tick;
            // Frames come less often than ticks, so the newest one is used more than once.
            let frame_time = (now - SEEN_AFTER) / frame_every * frame_every;
            let waited = age.waited(at(frame_time), at(now));
            let to = at(frame_time) + prediction + waited;
            let seen = RobotState { position: position(frame_time), ..Default::default() };
            let predicted = seen.position + travelled(&seen, &history, at(frame_time), to);
            let acts = now + ACTS_AFTER;
            if tick > 30 {
                worst = worst.max(predicted.distance(position(acts)));
            }
            // The command of this tick is what the robot does for one tick from `acts`.
            let command = (acts..acts + 10).map(velocity).sum::<Vec2>() / 10.0;
            remember(&mut history, at(frame_time), to, command);
        }
        worst
    }

    #[test]
    fn the_prediction_is_where_the_robot_will_be_however_often_frames_come() {
        // One frame per tick, and one every other tick (the same world twice).
        for frame_every in [10, 20] {
            let worst = worst_error(frame_every);
            assert!(worst < 1.0, "a frame every {frame_every} ms: {worst} mm off");
        }
        // Frames that do not line up with the ticks arrive up to a tick before the tick that
        // sees them first. Nothing tells how long, so that much travel is the limit.
        let one_tick = Vec2::new(2000.0, 500.0).length() * 0.01;
        let worst = worst_error(16);
        assert!(worst < one_tick, "a frame every 16 ms: {worst} mm off");
    }
}
