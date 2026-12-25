//! The messages between modules are recordable: they encode to fixed bytes and read back.

use base::msg::{
    BallState, Commands, Feedback, GameState, Kick, Manual, ManualOrder, RobotCommand, RobotState, WorldFrame,
};
use base::schema::{Record, layout_hash, to_bytes};
use base::{Angle, Duration, RobotId, TeamColor, Timestamp, Vec2, Vec3};

fn round_trip<T: Record + PartialEq + core::fmt::Debug>(value: &T) -> usize {
    let bytes = to_bytes(value);
    assert_eq!(bytes.len(), T::SIZE);
    assert_eq!(T::read(&bytes).as_ref(), Some(value));
    T::SIZE
}

#[test]
fn a_full_world_frame_round_trips() {
    let mut frame = WorldFrame { id: 7, time: Timestamp::from_nanos(123_456_789), ..Default::default() };
    frame.ball = Some(BallState {
        position: Vec3::new(10.0, -20.0, 30.0),
        velocity: Vec3::new(1000.0, 2000.0, -300.0),
        spin: Vec2::new(4.0, 5.0),
        last_seen: Timestamp::from_nanos(123_000_000),
    });
    for (team, color) in TeamColor::BOTH.into_iter().enumerate() {
        for id in [0, 5, 15] {
            frame.robots[color.index()].insert(
                RobotId::from_index(id),
                RobotState {
                    position: Vec2::new(id as f32 * 100.0, team as f32),
                    velocity: Vec2::new(1.0, 2.0),
                    angle: Angle::from_deg(45.0 * id as f32),
                    angular_velocity: -3.0,
                    last_seen: Timestamp::from_nanos(1),
                    quality: 0.5,
                },
            );
        }
    }
    frame.referee.game = GameState::BallPlacement { team: TeamColor::Blue, target: Vec2::new(-1.0, 2.0) };
    frame.referee.action_time_left = Some(Duration::from_millis(-250));
    frame.referee.goalkeepers = [RobotId::new(3), None];
    frame.referee.max_robots = [Some(11), Some(9)];
    let size = round_trip(&frame);
    assert!(size <= 2048, "{size}");

    // A viewer finds the type again by this hash, so two builds of the same source agree.
    assert_eq!(layout_hash(WorldFrame::DESC), layout_hash(WorldFrame::DESC));
    assert_ne!(layout_hash(WorldFrame::DESC), layout_hash(Commands::DESC));
}

#[test]
fn commands_feedback_and_manual_round_trip() {
    let mut commands =
        Commands { team: TeamColor::Blue, time: Timestamp::from_nanos(9), ..Default::default() };
    commands.robots.insert(
        RobotId::from_index(2),
        RobotCommand { halt: false, kick: Kick::Chip { distance: 2500.0 }, ..RobotCommand::HALT },
    );
    round_trip(&commands);
    round_trip(&Feedback::default());
    let mut manual = Manual::default();
    manual.orders.insert(RobotId::from_index(4), ManualOrder::Bench { command: RobotCommand::HALT });
    round_trip(&manual);
}
