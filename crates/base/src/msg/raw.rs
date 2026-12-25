//! The league packets that vision and referee read, in our own types and units.
//!
//! `io::convert` fills them and has already checked them: every number is finite and within
//! sane limits, every robot id is valid. They hold what the modules use and not the whole
//! packet; a recording keeps the wire bytes for the rest.
//!
//! Positions are mm in the league's world frame, as in the other messages.

use crate::Record;
use glam::{Vec2, Vec3};

use crate::angle::Angle;
use crate::containers::FixedVec;
use crate::field::FieldGeometry;
use crate::ids::{MAX_ROBOTS, RobotId, TeamColor};
use crate::time::{Duration, Timestamp};

/// A time on the clock of the computer that sent the packet: a camera computer or the game
/// controller. It is Unix time in nanoseconds as that computer understands it, or a
/// simulation's own time.
///
/// Only two times of the same sender can be subtracted. Comparing one with the stack's clock
/// needs an estimate of the offset between the two, so there is no operator for it.
///
/// From the wire it is from 0 to 9e18 ns, which is the year 2255. The arithmetic saturates, as
/// that of [`Timestamp`] does.
#[derive(Record, Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
#[repr(C)]
pub struct SourceTime {
    ns: i64,
}

impl SourceTime {
    pub const fn from_nanos(ns: i64) -> Self {
        Self { ns }
    }
    pub const fn as_nanos(self) -> i64 {
        self.ns
    }

    /// What has to be added to this time to get `stack`. With the arrival time of a packet it
    /// is the clock offset plus the delay of that packet.
    pub fn offset_to(self, stack: Timestamp) -> Duration {
        Duration::from_nanos(stack.as_nanos().saturating_sub(self.ns))
    }

    /// This moment on the stack's clock, given the `offset` between the clocks.
    pub fn on_stack_clock(self, offset: Duration) -> Timestamp {
        Timestamp::from_nanos(self.ns) + offset
    }
}

impl core::ops::Sub for SourceTime {
    type Output = Duration;
    fn sub(self, rhs: Self) -> Duration {
        Duration::from_nanos(self.ns.saturating_sub(rhs.ns))
    }
}

/// The most balls one camera frame holds. Most of what a camera calls a ball is not one, so
/// this is far more than the ten or so that TyrSharp tracks per camera.
pub const MAX_BALL_DETECTIONS: usize = 32;

/// The most robots of one team that one camera frame holds. One id can be seen twice.
pub const MAX_ROBOT_DETECTIONS: usize = MAX_ROBOTS;

/// The most cameras one geometry packet describes.
pub const MAX_CAMERAS: usize = 16;

/// What one camera saw at one moment.
#[derive(Record, Clone, Copy, Debug, Default, PartialEq)]
#[repr(C)]
pub struct CameraFrame {
    /// As sent. Not an index: any number is possible.
    pub camera: u32,
    /// Counts up by one per frame of this camera. A gap is a lost packet.
    pub number: u32,
    /// When the image reached the camera computer.
    pub captured: SourceTime,
    /// When the camera computer sent the packet.
    pub sent: SourceTime,
    /// When the packet reached us, on the stack's clock.
    pub arrival: Timestamp,
    pub balls: FixedVec<BallDetection, MAX_BALL_DETECTIONS>,
    /// Indexed by [`TeamColor::index`].
    pub robots: [FixedVec<RobotDetection, MAX_ROBOT_DETECTIONS>; 2],
    pub dropped: Dropped,
}

#[derive(Record, Clone, Copy, Debug, Default, PartialEq)]
#[repr(C)]
pub struct BallDetection {
    /// The ball's image projected to the ground. For a ball in the air this is not the point
    /// below it.
    pub position: Vec2,
    /// From 0 to 1, by vision's own measure.
    pub confidence: f32,
}

#[derive(Record, Clone, Copy, Debug, Default, PartialEq)]
#[repr(C)]
pub struct RobotDetection {
    pub id: RobotId,
    pub position: Vec2,
    /// `None` when vision could not tell.
    pub angle: Option<Angle>,
    /// From 0 to 1, by vision's own measure.
    pub confidence: f32,
}

/// Detections that were in the packet and are not in the [`CameraFrame`].
#[derive(Record, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(C)]
pub struct Dropped {
    /// A number that is not finite, a position far outside any field, an orientation beyond two
    /// turns, a confidence outside 0 to 1, or a robot id above 15.
    pub invalid: u32,
    /// Robots whose id vision could not read.
    pub unidentified: u32,
    /// More than the frame holds.
    pub overflow: u32,
}

/// The field, the cameras and the ball as the vision computers are set up. Sent every few
/// seconds.
#[derive(Record, Clone, Copy, Debug, Default, PartialEq)]
#[repr(C)]
pub struct Geometry {
    pub field: FieldGeometry,
    /// Not always all of them: with one vision process per camera, each sends its own. A
    /// camera that is not in here keeps the calibration it had.
    pub cameras: FixedVec<CameraCalibration, MAX_CAMERAS>,
    /// Calibrations left out because they were unusable or too many.
    pub cameras_dropped: u32,
    pub ball: BallHints,
}

#[derive(Record, Clone, Copy, Debug, Default, PartialEq)]
#[repr(C)]
pub struct CameraCalibration {
    /// Matches [`CameraFrame::camera`].
    pub camera: u32,
    /// Where the camera is. The line from here to a detection passes through the ball, also
    /// when it is in the air. `z` is above 0.
    pub position: Vec3,
}

/// What vision says about the ball. Whether to use it instead of the configured
/// [`BallModel`](super::BallModel) is up to perception.
#[derive(Record, Clone, Copy, Debug, Default, PartialEq)]
#[repr(C)]
pub struct BallHints {
    /// Mm.
    pub radius: Option<f32>,
    pub straight: Option<StraightModel>,
    pub chip: Option<ChipModel>,
}

/// A ball kicked along the ground: it slides, then rolls.
#[derive(Record, Clone, Copy, Debug, Default, PartialEq)]
#[repr(C)]
pub struct StraightModel {
    /// Mm/s², positive. The wire has it negative.
    pub slide_deceleration: f32,
    /// Mm/s², positive. The wire has it negative.
    pub roll_deceleration: f32,
    /// The fraction of the kick speed at which the ball starts to roll, between 0 and 1. See
    /// [`BallModel::inertia_factor_from_k_switch`](super::BallModel::inertia_factor_from_k_switch).
    pub k_switch: f32,
}

/// The fraction of the speed a chipped ball keeps at a bounce, from 0 to 1.
#[derive(Record, Clone, Copy, Debug, Default, PartialEq)]
#[repr(C)]
pub struct ChipModel {
    pub damping_xy_first_hop: f32,
    pub damping_xy_other_hops: f32,
    pub damping_z: f32,
}

/// One packet of the game controller, which repeats the current state many times a second.
#[derive(Record, Clone, Copy, Debug, Default, PartialEq)]
#[repr(C)]
pub struct Referee {
    /// When the packet reached us, on the stack's clock.
    pub arrival: Timestamp,
    /// When the game controller sent it.
    pub sent: SourceTime,
    /// `None` for a stage this build does not know: a newer game controller must not cost us
    /// the command.
    pub stage: Option<Stage>,
    pub command: Command,
    /// Changes with every new command, also when it is the same as the one before. Wraps, and
    /// starts again when the game controller does.
    pub command_counter: u32,
    /// When the command was given.
    pub command_time: SourceTime,
    /// What will follow the current stop, if the game controller has decided it.
    pub next_command: Option<Command>,
    /// Where the ball has to be placed.
    pub designated_position: Option<Vec2>,
    /// The team whose goal is on the +x side.
    pub positive_half: Option<TeamColor>,
    /// Time left for the current action. Negative once it has run out. At most a day either way.
    pub action_time_left: Option<Duration>,
    /// Indexed by [`TeamColor::index`]. `None` when the operator entered an id no robot has.
    pub goalkeepers: [Option<RobotId>; 2],
    /// How many robots each team may have on the field, with its cards taken into account.
    /// Indexed by [`TeamColor::index`].
    pub max_robots: [Option<u8>; 2],
}

#[derive(Record, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum Command {
    #[default]
    Halt,
    Stop,
    /// Carry out the kickoff or penalty that was prepared.
    NormalStart,
    ForceStart,
    PrepareKickoff {
        team: TeamColor,
    },
    PreparePenalty {
        team: TeamColor,
    },
    /// Also stands for the indirect free kick, which the rules no longer have and old game
    /// logs do.
    FreeKick {
        team: TeamColor,
    },
    Timeout {
        team: TeamColor,
    },
    /// Deprecated, but the game controller still sends one packet of it per goal, with a new
    /// command counter, and then repeats the running command under that counter. It does
    /// not change the state of play.
    Goal {
        team: TeamColor,
    },
    /// The place is [`Referee::designated_position`].
    BallPlacement {
        team: TeamColor,
    },
}

/// The part of the match. `Pre` is the wait for the kickoff that starts the part.
#[derive(Record, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum Stage {
    #[default]
    FirstHalfPre,
    FirstHalf,
    HalfTime,
    SecondHalfPre,
    SecondHalf,
    ExtraTimeBreak,
    ExtraFirstHalfPre,
    ExtraFirstHalf,
    ExtraHalfTime,
    ExtraSecondHalfPre,
    ExtraSecondHalf,
    PenaltyShootoutBreak,
    PenaltyShootout,
    PostGame,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema::to_bytes;

    #[test]
    fn two_clocks_meet_through_an_offset() {
        let captured = SourceTime::from_nanos(5_000_000_000);
        let sent = SourceTime::from_nanos(5_004_000_000);
        assert_eq!(sent - captured, Duration::from_millis(4));
        let arrival = Timestamp::from_nanos(90_000_000_000);
        let offset = sent.offset_to(arrival);
        assert_eq!(offset, Duration::from_secs(85) - Duration::from_millis(4));
        assert_eq!(captured.on_stack_clock(offset), arrival - Duration::from_millis(4));
    }

    #[test]
    fn source_time_arithmetic_saturates() {
        let (low, high) = (SourceTime::from_nanos(i64::MIN), SourceTime::from_nanos(i64::MAX));
        assert_eq!(high - low, Duration::MAX);
        assert_eq!((low - high).as_nanos(), i64::MIN);
        assert_eq!(low.offset_to(Timestamp::MAX), Duration::MAX);
        assert_eq!(high.on_stack_clock(Duration::from_millis(5)), Timestamp::MAX);
    }

    #[test]
    fn messages_are_recordable_and_cheap_to_copy() {
        let mut frame = CameraFrame { camera: 3, number: 9, ..Default::default() };
        assert!(frame.balls.push(BallDetection { position: Vec2::new(1.0, 2.0), confidence: 0.5 }));
        assert!(frame.robots[1].push(RobotDetection {
            id: RobotId::from_index(15),
            position: Vec2::new(-1.0, 4.0),
            angle: Some(Angle::QUARTER_TURN),
            confidence: 1.0,
        }));
        assert_eq!(CameraFrame::read(&to_bytes(&frame)), Some(frame));

        let referee = Referee {
            command: Command::BallPlacement { team: TeamColor::Blue },
            next_command: Some(Command::FreeKick { team: TeamColor::Yellow }),
            stage: Some(Stage::PostGame),
            action_time_left: Some(-Duration::from_millis(3)),
            goalkeepers: [None, RobotId::new(4)],
            ..Default::default()
        };
        assert_eq!(Referee::read(&to_bytes(&referee)), Some(referee));

        let mut geometry = Geometry::default();
        assert!(
            geometry.cameras.push(CameraCalibration { camera: 1, position: Vec3::new(1.0, 2.0, 4000.0) })
        );
        geometry.ball.chip = Some(ChipModel { damping_z: 0.5, ..Default::default() });
        assert_eq!(Geometry::read(&to_bytes(&geometry)), Some(geometry));

        assert!(size_of::<CameraFrame>() <= 1400, "{}", size_of::<CameraFrame>());
        assert!(size_of::<Referee>() <= 128, "{}", size_of::<Referee>());
    }
}
