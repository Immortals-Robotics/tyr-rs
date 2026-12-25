//! What perception publishes: one consistent snapshot of the field.

use crate::Record;
use glam::{Vec2, Vec3};

use super::referee::RefereeState;
use crate::angle::Angle;
use crate::containers::RobotArray;
use crate::field::FieldGeometry;
use crate::ids::TeamColor;
use crate::time::Timestamp;

/// The filtered world at one moment, with the rules and the geometry in force at that moment.
#[derive(Record, Clone, Copy, Debug, Default, PartialEq)]
#[repr(C)]
pub struct WorldFrame {
    /// Counts up by one per published frame. The tick table refers to frames by it.
    pub id: u64,
    /// The moment the ball and robot states describe: the newest capture time among the
    /// cameras. Never decreases.
    pub time: Timestamp,
    /// `None` until the ball is seen for the first time. A ball that is lost stays here, at
    /// rest where it was last seen, and `last_seen` tells how old it is.
    pub ball: Option<BallState>,
    /// Indexed by [`TeamColor::index`]. A robot is present while it is tracked.
    pub robots: [RobotArray<RobotState>; 2],
    pub referee: RefereeState,
    pub field: FieldGeometry,
    pub ball_model: BallModel,
}

impl WorldFrame {
    pub fn team(&self, team: TeamColor) -> &RobotArray<RobotState> {
        &self.robots[team.index()]
    }
}

#[derive(Record, Clone, Copy, Debug, Default, PartialEq)]
#[repr(C)]
pub struct RobotState {
    /// Centre of the robot, mm.
    pub position: Vec2,
    /// mm/s, in the same frame as `position` (not the robot's own).
    pub velocity: Vec2,
    /// The direction the kicker faces.
    pub angle: Angle,
    /// rad/s, counter-clockwise positive.
    pub angular_velocity: f32,
    /// Capture time of the newest detection behind this state.
    pub last_seen: Timestamp,
    /// How well the robot is tracked, in `(0, 1]`. Whether it is tracked at all is its
    /// presence in the array, not a zero here.
    pub quality: f32,
}

/// The ball, with everything the trajectory model needs to predict it.
#[derive(Record, Clone, Copy, Debug, Default, PartialEq)]
#[repr(C)]
pub struct BallState {
    /// Mm. `z` is the height above the rolling position, so a ball on the ground has 0.
    pub position: Vec3,
    /// mm/s.
    pub velocity: Vec3,
    /// Spin in rad/s, as the direction the ball would roll in: a ball that rolls without
    /// slipping has `spin * radius == velocity.xy`.
    pub spin: Vec2,
    /// Capture time of the newest detection behind this state. Predicting the ball leaves it
    /// alone, so its age is `frame.time - last_seen`.
    pub last_seen: Timestamp,
}

impl BallState {
    /// Off the ground or about to be. Selects the chip model over the flat one.
    pub fn is_airborne(&self) -> bool {
        self.position.z > 0.0 || self.velocity.z != 0.0
    }
}

/// The parameters of the ball trajectory model in force.
///
/// They come from config or, when enabled, from the vision geometry packet, so they are data
/// in the frame. The default is TyrSharp's tuning.
#[derive(Record, Clone, Copy, Debug, PartialEq)]
#[repr(C)]
pub struct BallModel {
    /// Mm.
    pub radius: f32,
    /// How fast a sliding ball loses speed, mm/s², positive.
    pub slide_deceleration: f32,
    /// How fast a rolling ball loses speed, mm/s², positive.
    pub roll_deceleration: f32,
    /// Moment of inertia over `mass * radius²`: 0.4 for a solid sphere, 0.67 for a shell.
    /// Decides at what speed a sliding ball starts to roll.
    pub inertia_factor: f32,
    /// Fraction of the horizontal speed kept at the first bounce of a chip.
    pub chip_damping_xy_first_hop: f32,
    /// Fraction of the horizontal speed kept at every later bounce.
    pub chip_damping_xy_other_hops: f32,
    /// Fraction of the vertical speed kept at every bounce.
    pub chip_damping_z: f32,
    /// A hop lower than this counts as rolling, mm.
    pub min_hop_height: f32,
}

impl BallModel {
    /// The [`inertia_factor`](Self::inertia_factor) that matches vision's `k_switch`, the
    /// fraction of its kick speed at which a ball kicked without spin starts to roll.
    /// `None` unless `k_switch` is between 0 and 1.
    ///
    /// Friction slows the ball by `v = v0 - a t` and spins it up by `r w = a t / I`. The two
    /// meet at `v = v0 / (1 + I)`.
    pub fn inertia_factor_from_k_switch(k_switch: f32) -> Option<f32> {
        (k_switch > 0.0 && k_switch < 1.0).then(|| 1.0 / k_switch - 1.0)
    }
}

impl Default for BallModel {
    fn default() -> Self {
        Self {
            radius: 21.0,
            slide_deceleration: 3000.0,
            roll_deceleration: 260.0,
            inertia_factor: 0.5,
            chip_damping_xy_first_hop: 0.8,
            chip_damping_xy_other_hops: 0.85,
            chip_damping_z: 0.47,
            min_hop_height: 10.0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_frame_is_empty() {
        let frame = WorldFrame::default();
        assert_eq!(frame.ball, None);
        assert!(TeamColor::BOTH.iter().all(|team| frame.team(*team).is_empty()));
        assert_eq!(frame.field, FieldGeometry::DIVISION_A);
        assert!(frame.ball_model.roll_deceleration > 0.0);
    }

    #[test]
    fn frame_is_cheap_to_copy() {
        assert!(size_of::<RobotState>() <= 40, "{}", size_of::<RobotState>());
        assert!(size_of::<WorldFrame>() <= 1536, "{}", size_of::<WorldFrame>());
    }

    #[test]
    fn airborne_ball() {
        let mut ball = BallState { velocity: Vec3::new(2000.0, 0.0, 0.0), ..Default::default() };
        assert!(!ball.is_airborne());
        ball.velocity.z = -500.0;
        assert!(ball.is_airborne());
        // The top of a hop.
        ball.velocity.z = 0.0;
        ball.position.z = 80.0;
        assert!(ball.is_airborne());
    }

    #[test]
    fn k_switch_sets_the_inertia() {
        // A solid sphere starts to roll at 5/7 of its kick speed.
        let solid = BallModel::inertia_factor_from_k_switch(5.0 / 7.0).unwrap();
        assert!((solid - 0.4).abs() < 1e-6);
        // Integrating the slide gives the same switch speed.
        let inertia = BallModel::inertia_factor_from_k_switch(0.64).unwrap();
        let (mut speed, mut surface_speed, dt) = (6000.0_f64, 0.0_f64, 1e-6);
        while surface_speed < speed {
            speed -= 3000.0 * dt;
            surface_speed += 3000.0 / inertia as f64 * dt;
        }
        assert!((speed / 6000.0 - 0.64).abs() < 1e-3, "{speed}");
        for bad in [0.0, -1.0, 1.0, 2.0, f32::NAN, f32::INFINITY] {
            assert_eq!(BallModel::inertia_factor_from_k_switch(bad), None);
        }
    }
}
