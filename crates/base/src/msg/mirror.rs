//! Side normalisation: the soccer AI always defends the goal at -x and attacks +x.
//!
//! The mirror is a half turn about the field centre, not a reflection. Left and right stay
//! what they are, so wheel directions, spin and angular velocity need no special case.
//!
//! Mirroring twice gives positions and velocities back exactly, and headings within one
//! rounding step of a half turn (2⁻²² rad): π added to an `f32` below 2 rad has to round.
//!
//! The driver mirrors the frame and the manual input for a team that
//! [defends +x](RefereeState::defends_positive_x), and mirrors the commands back.

use glam::{Vec2, Vec3};

use super::{
    Aim, BallState, Commands, Facing, GameState, Manual, ManualOrder, RefereeState, RobotCommand, RobotState,
    WorldFrame,
};
use crate::ids::TeamColor;

fn half_turn_xy(v: Vec3) -> Vec3 {
    Vec3::new(-v.x, -v.y, v.z)
}

fn half_turn_point(v: &mut Vec2) {
    *v = -*v;
}

impl RefereeState {
    /// Whether `team` has its goal on the +x side and so needs its world mirrored. False
    /// for the result of mirroring.
    pub fn defends_positive_x(&self, team: TeamColor) -> bool {
        self.positive_half == team
    }
}

impl WorldFrame {
    /// Turns the world by half a turn. Doing it twice gives the original back, headings
    /// within 2⁻²² rad.
    pub fn mirror(&mut self) {
        // Destructured so that a new field cannot be forgotten here.
        let Self { id: _, time: _, ball, robots, referee, field: _, ball_model: _ } = self;
        if let Some(BallState { position, velocity, spin, last_seen: _ }) = ball {
            *position = half_turn_xy(*position);
            *velocity = half_turn_xy(*velocity);
            half_turn_point(spin);
        }
        for (_, robot) in robots.iter_mut().flat_map(|team| team.iter_mut()) {
            let RobotState { position, velocity, angle, angular_velocity: _, last_seen: _, quality: _ } =
                robot;
            half_turn_point(position);
            half_turn_point(velocity);
            *angle = angle.opposite();
        }
        let RefereeState {
            game,
            since: _,
            action_time_left: _,
            positive_half,
            goalkeepers: _,
            max_robots: _,
            next_command: _,
        } = referee;
        if let GameState::BallPlacement { target, .. } = game {
            half_turn_point(target);
        }
        *positive_half = positive_half.opposite();
    }
}

impl Commands {
    /// Turns the commands by half a turn. Doing it twice gives the original back, headings
    /// within 2⁻²² rad.
    pub fn mirror(&mut self) {
        for (_, command) in self.robots.iter_mut() {
            let RobotCommand { halt: _, discharge: _, velocity, angle, target_angle, kick: _, dribbler: _ } =
                command;
            half_turn_point(velocity);
            *angle = angle.opposite();
            *target_angle = target_angle.opposite();
        }
    }
}

impl Manual {
    /// Turns the orders by half a turn, except bench commands, which bypass the AI and are
    /// never mirrored. Doing it twice gives the original back, headings within 2⁻²² rad.
    pub fn mirror(&mut self) {
        for (_, order) in self.orders.iter_mut() {
            match order {
                ManualOrder::GoTo { target, facing } => {
                    half_turn_point(target);
                    match facing {
                        Facing::Angle { angle } => *angle = angle.opposite(),
                        Facing::Point { point } => half_turn_point(point),
                    }
                }
                ManualOrder::KickBall { aim, .. }
                | ManualOrder::OneTouch { aim, .. }
                | ManualOrder::TurnAndShoot { aim, .. } => {
                    if let Aim::Point { point } = aim {
                        half_turn_point(point);
                    }
                }
                ManualOrder::WaitForBall { position: point } | ManualOrder::Dribble { target: point } => {
                    half_turn_point(point);
                }
                ManualOrder::Hold
                | ManualOrder::Intercept
                | ManualOrder::Capture
                | ManualOrder::Bench { .. } => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::angle::Angle;
    use crate::ids::RobotId;
    use crate::math::PI;
    use crate::msg::{Dribbler, Kick};
    use crate::time::Timestamp;

    /// The spacing of `f32` between 2 and 4, so one rounding step of a half turn.
    const GRID: f32 = 1.0 / 4_194_304.0;

    /// Xorshift. The state must not be zero.
    struct Rng(u64);
    impl Rng {
        fn new(seed: u64) -> Self {
            Self(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15))
        }
        /// Uniform in `[-1, 1)`.
        fn unit(&mut self) -> f32 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 >> 40) as f32 / 8_388_608.0 - 1.0
        }
        fn vec(&mut self, scale: f32) -> Vec2 {
            Vec2::new(self.unit(), self.unit()) * scale
        }
        fn angle(&mut self) -> Angle {
            Angle::from_rad(self.unit() * PI)
        }
        /// A heading that survives two half turns exactly.
        fn grid_angle(&mut self) -> Angle {
            Angle::from_rad((self.unit() * PI / GRID).round() * GRID)
        }
    }

    fn random_frame(rng: &mut Rng) -> WorldFrame {
        let mut frame = WorldFrame {
            id: 7,
            time: Timestamp::from_nanos(123),
            ball: Some(BallState {
                position: rng.vec(6000.0).extend(300.0),
                velocity: rng.vec(8000.0).extend(-1200.0),
                spin: rng.vec(300.0),
                last_seen: Timestamp::from_nanos(99),
            }),
            ..Default::default()
        };
        frame.referee.game = GameState::BallPlacement { team: TeamColor::Blue, target: rng.vec(4000.0) };
        for (offset, team) in frame.robots.iter_mut().enumerate() {
            for index in 0..11 {
                let robot = RobotState {
                    position: rng.vec(6000.0),
                    velocity: rng.vec(3000.0),
                    angle: rng.angle(),
                    angular_velocity: rng.unit() * 10.0,
                    last_seen: Timestamp::from_nanos(100),
                    quality: 1.0,
                };
                team.insert(RobotId::from_index(index + offset), robot);
            }
        }
        frame
    }

    /// Checks that `angle` came back from two half turns, then takes the rounding out so that
    /// everything else can be compared exactly.
    #[track_caller]
    fn settle(angle: &mut Angle, original: Angle) {
        assert!(angle.distance(original) <= GRID, "{:e} came back as {:e}", original.rad(), angle.rad());
        *angle = original;
    }

    /// Every float in the frame that mirroring touches, as bits, so that -0.0 is not 0.0.
    fn bits(frame: &WorldFrame) -> Vec<u32> {
        let ball = frame.ball.unwrap();
        let GameState::BallPlacement { target, .. } = frame.referee.game else { panic!() };
        let mut out: Vec<f32> = Vec::new();
        out.extend(ball.position.to_array());
        out.extend(ball.velocity.to_array());
        out.extend(ball.spin.to_array());
        out.extend(target.to_array());
        for (_, robot) in frame.robots.iter().flat_map(|team| team.iter()) {
            out.extend(robot.position.to_array());
            out.extend(robot.velocity.to_array());
            out.extend([robot.angle.rad(), robot.angular_velocity]);
        }
        out.into_iter().map(f32::to_bits).collect()
    }

    #[test]
    fn mirroring_a_frame_twice_gives_it_back() {
        for seed in 1..200 {
            let mut rng = Rng::new(seed);
            let original = random_frame(&mut rng);
            let mut frame = original;
            frame.mirror();
            assert_ne!(frame, original, "seed {seed}");
            frame.mirror();
            for (team, original) in frame.robots.iter_mut().zip(&original.robots) {
                for ((_, robot), (_, original)) in team.iter_mut().zip(original.iter()) {
                    settle(&mut robot.angle, original.angle);
                }
            }
            assert_eq!(frame, original, "seed {seed}");
            assert_eq!(bits(&frame), bits(&original), "seed {seed}");
        }
    }

    #[test]
    fn known_pose() {
        let mut frame = WorldFrame::default();
        let id = RobotId::from_index(3);
        let robot = RobotState {
            position: Vec2::new(4000.0, -1000.0),
            velocity: Vec2::new(500.0, 200.0),
            angle: Angle::from_deg(90.0),
            angular_velocity: 2.0,
            ..Default::default()
        };
        frame.robots[0].insert(id, robot);
        frame.ball = Some(BallState {
            position: Vec3::new(100.0, 200.0, 50.0),
            velocity: Vec3::new(-1000.0, 0.0, 400.0),
            spin: Vec2::new(-10.0, 5.0),
            last_seen: Timestamp::ZERO,
        });
        frame.referee.game =
            GameState::BallPlacement { team: TeamColor::Yellow, target: Vec2::new(-3000.0, 2000.0) };
        frame.referee.positive_half = TeamColor::Blue;
        assert!(frame.referee.defends_positive_x(TeamColor::Blue));
        frame.mirror();

        assert!(!frame.referee.defends_positive_x(TeamColor::Blue));
        let robot = frame.robots[0].get(id).unwrap();
        assert_eq!(robot.position, Vec2::new(-4000.0, 1000.0));
        assert_eq!(robot.velocity, Vec2::new(-500.0, -200.0));
        assert!(robot.angle.distance(Angle::from_deg(-90.0)) < 1e-6);
        assert_eq!(robot.angular_velocity, 2.0);
        let ball = frame.ball.unwrap();
        assert_eq!(ball.position, Vec3::new(-100.0, -200.0, 50.0));
        assert_eq!(ball.velocity, Vec3::new(1000.0, 0.0, 400.0));
        assert_eq!(ball.spin, Vec2::new(10.0, -5.0));
        assert_eq!(
            frame.referee.game,
            GameState::BallPlacement { team: TeamColor::Yellow, target: Vec2::new(3000.0, -2000.0) }
        );
    }

    #[test]
    fn angles_off_the_grid_round_once() {
        assert_eq!(PI / GRID, (PI / GRID).round(), "π itself is on the grid");
        assert_eq!(Angle::ZERO.opposite(), Angle::HALF_TURN);
        assert_eq!(Angle::HALF_TURN.opposite(), Angle::ZERO);
        let mut rng = Rng::new(42);
        assert!((0..1000).map(|_| rng.grid_angle()).all(|a| a.opposite().opposite() == a));
        let tiny = [1e-7, -1e-7, 1e-20, -1e-20].map(Angle::from_rad);
        for angle in (0..100_000).map(|_| Angle::from_rad(rng.unit() * 3.1)).chain(tiny) {
            let turned = angle.opposite();
            let back = turned.opposite();
            assert!((turned.sin() + angle.sin()).abs() < 1e-6 && (turned.cos() + angle.cos()).abs() < 1e-6);
            assert!(angle.distance(back) <= GRID / 2.0, "{:e}", angle.rad());
            assert_eq!(back.opposite(), turned, "{:e}", angle.rad());
        }
    }

    #[test]
    fn commands_come_back() {
        for seed in 1..100 {
            let mut rng = Rng::new(seed);
            let mut commands = Commands { team: TeamColor::Blue, ..Default::default() };
            for index in 0..16 {
                let command = RobotCommand {
                    halt: false,
                    discharge: false,
                    velocity: rng.vec(3000.0),
                    angle: rng.angle(),
                    target_angle: rng.angle(),
                    kick: Kick::Chip { distance: 2000.0 },
                    dribbler: Some(Dribbler { speed: 2000.0, force: 2.0 }),
                };
                commands.robots.insert(RobotId::from_index(index), command);
            }
            let original = commands;
            commands.mirror();
            let id = RobotId::from_index(4);
            let (before, after) = (original.robots.get(id).unwrap(), commands.robots.get(id).unwrap());
            assert_eq!(after.velocity, -before.velocity);
            // The motion as the robot itself sees it does not change.
            let own_frame = |c: &RobotCommand| Vec2::from_angle(-c.angle.rad()).rotate(c.velocity);
            assert!(own_frame(before).distance(own_frame(after)) < 0.01, "seed {seed}");
            assert_eq!((after.kick, after.dribbler), (before.kick, before.dribbler));
            commands.mirror();
            for ((_, command), (_, original)) in commands.robots.iter_mut().zip(original.robots.iter()) {
                settle(&mut command.angle, original.angle);
                settle(&mut command.target_angle, original.target_angle);
            }
            assert_eq!(commands, original, "seed {seed}");
        }
    }

    #[test]
    fn manual_orders_mirror_except_bench() {
        let point = Vec2::new(1000.0, -500.0);
        let kick = Kick::Flat { speed: 6000.0 };
        let angle = Angle::QUARTER_TURN;
        let bench = ManualOrder::Bench {
            command: RobotCommand { halt: false, velocity: point, ..RobotCommand::HALT },
        };
        let mirrored = |order| {
            let id = RobotId::from_index(0);
            let mut manual = Manual::default();
            manual.orders.insert(id, order);
            let original = manual;
            manual.mirror();
            let result = *manual.orders.get(id).unwrap();
            manual.mirror();
            assert_eq!(manual, original);
            result
        };
        let to = |target, facing| ManualOrder::GoTo { target, facing };
        assert_eq!(
            mirrored(to(point, Facing::Angle { angle })),
            to(-point, Facing::Angle { angle: angle.opposite() })
        );
        assert_eq!(mirrored(to(point, Facing::Point { point })), to(-point, Facing::Point { point: -point }));
        let aim = |point| ManualOrder::OneTouch { aim: Aim::Point { point }, kick };
        assert_eq!(mirrored(aim(point)), aim(-point));
        assert_eq!(mirrored(ManualOrder::Dribble { target: point }), ManualOrder::Dribble { target: -point });
        let open_goal = ManualOrder::KickBall { aim: Aim::OpenGoal, kick };
        for unchanged in [ManualOrder::Hold, ManualOrder::Capture, open_goal, bench] {
            assert_eq!(mirrored(unchanged), unchanged);
        }
    }
}
