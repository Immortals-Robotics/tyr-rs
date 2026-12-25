//! Tunable parameters: ball physics, per-robot specs, vision, realism, and the
//! top-level simulation config. Defaults are the values settled in
//! `docs/sim/design.md` §5. All of them derive `Config`, so the CLI can load
//! them from TOML and a `default` attribute is the one place where a default is written.

use base::FixedVec;
use base::msg::raw::MAX_CAMERAS;
use config::toml::{Item, Value};
use config::{Config, Kind, Loader, NoRange, ProblemKind};

use crate::types::Vec3;

/// Scripted outages a [`VisionConfig`] can hold. A game has about one, so this is room for a
/// scripted scenario of many short ones.
pub const MAX_OUTAGES: usize = 64;

/// Implements `Config` for a fieldless enum whose TOML names are not its Rust names, which the
/// derive cannot do.
macro_rules! named_variants {
    ($type:ident { $($variant:ident = $name:literal),* $(,)? }) => {
        impl Config for $type {
            type Scalar = NoRange;
            fn kind() -> Kind {
                config::enum_kind(&[$($name),*])
            }
            fn load(&mut self, item: &Item, loader: &mut Loader<'_>) {
                loader.variant(item, self, &[$(($name, Self::$variant)),*]);
            }
            fn to_toml(&self) -> Value {
                Value::from(match self { $(Self::$variant => $name),* })
            }
        }
    };
}

/// Ball physical parameters. These are also what the geometry packet advertises.
#[derive(Debug, Clone, Copy, PartialEq, Config)]
pub struct BallParams {
    /// Radius.
    #[config(default = 0.0215, unit = "m")]
    pub radius: f64,
    /// Mass.
    #[config(default = 0.046, unit = "kg")]
    pub mass: f64,
    /// Sliding deceleration (negative).
    #[config(default = -3.3, unit = "m/s^2")]
    pub acc_slide: f64,
    /// Rolling deceleration at zero speed (negative).
    #[config(default = -0.22, unit = "m/s^2")]
    pub acc_roll: f64,
    /// Extra rolling deceleration per m/s of speed, >= 0. The rolling
    /// deceleration is `acc_roll - roll_speed_coefficient * v` (closed form kept).
    #[config(default = 0.045, unit = "1/s")]
    pub roll_speed_coefficient: f64,
    /// Speed at which the geometry packet advertises `acc_roll` for clients
    /// that assume a constant.
    #[config(default = 1.5, unit = "m/s")]
    pub advertise_roll_speed: f64,
    /// Inertia distribution p = I / (m r^2); 0.4 solid sphere, 0.66 hollow.
    /// The published `k_switch` is `1 / (1 + p)`.
    #[config(default = 0.5)]
    pub inertia_distribution: f64,
    /// Horizontal velocity factor kept on the first bounce of a chip.
    #[config(default = 0.70)]
    pub chip_damping_xy_first_hop: f64,
    /// Horizontal velocity factor kept on later bounces.
    #[config(default = 0.87)]
    pub chip_damping_xy_other_hops: f64,
    /// Vertical velocity factor kept on the first bounce of a chip.
    #[config(default = 0.46)]
    pub chip_damping_z: f64,
    /// Vertical velocity factor kept on later bounces.
    #[config(default = 0.40)]
    pub chip_damping_z_other_hops: f64,
    /// Below this apex height the ball is considered grounded.
    #[config(default = 0.01, unit = "m")]
    pub min_hop_height: f64,
    /// Below this speed the ball snaps to rest.
    #[config(default = 0.01, unit = "m/s")]
    pub rest_speed: f64,
}

impl BallParams {
    /// Published slide-to-roll velocity ratio.
    pub fn k_switch(&self) -> f64 {
        1.0 / (1.0 + self.inertia_distribution)
    }

    /// Rolling deceleration [m/s^2] at speed `v` (negative).
    pub fn acc_roll_at(&self, v: f64) -> f64 {
        self.acc_roll - self.roll_speed_coefficient.max(0.0) * v.abs()
    }

    /// Rolling deceleration advertised in the geometry packet.
    pub fn advertised_acc_roll(&self) -> f64 {
        self.acc_roll_at(self.advertise_roll_speed)
    }

    /// Named presets: `default` (pooled 2026 fit), `go26` (German Open 2026
    /// carpet), `rc26` (RoboCup 2026 carpet), `erforce`, `tigers` (values those
    /// simulators advertise), `grsim`.
    pub fn preset(name: &str) -> Option<Self> {
        let d = Self::default();
        Some(match name.to_ascii_lowercase().as_str() {
            "default" | "measured" => d,
            "go26" => Self { acc_roll: -0.19, acc_slide: -3.42, chip_damping_xy_first_hop: 0.73, ..d },
            "rc26" => Self { acc_roll: -0.26, acc_slide: -3.10, chip_damping_xy_first_hop: 0.67, ..d },
            "erforce" => Self {
                acc_roll: -0.35,
                roll_speed_coefficient: 0.0,
                acc_slide: -3.9,
                inertia_distribution: 1.0 / 0.69 - 1.0,
                chip_damping_xy_first_hop: 0.715,
                chip_damping_xy_other_hops: 1.0,
                chip_damping_z: 0.566,
                chip_damping_z_other_hops: 0.566,
                ..d
            },
            "tigers" => Self {
                acc_roll: -0.26,
                roll_speed_coefficient: 0.0,
                acc_slide: -3.0,
                chip_damping_xy_first_hop: 0.75,
                chip_damping_xy_other_hops: 0.95,
                chip_damping_z: 0.5,
                chip_damping_z_other_hops: 0.5,
                ..d
            },
            "grsim" => Self {
                acc_roll: -0.49,
                roll_speed_coefficient: 0.0,
                acc_slide: -0.49,
                chip_damping_xy_first_hop: 0.6,
                chip_damping_xy_other_hops: 0.96,
                chip_damping_z: 0.42,
                chip_damping_z_other_hops: 0.42,
                ..d
            },
            _ => return None,
        })
    }
}

/// Collision restitution/friction parameters for ball contacts. `damp_normal`
/// = 1 is perfectly inelastic, 0 is perfectly elastic (Sumatra convention).
#[derive(Debug, Clone, Copy, PartialEq, Config)]
pub struct ContactParams {
    /// Ball vs robot hull (round part).
    #[config(default = 0.5)]
    pub ball_robot_normal: f64,
    /// Ball vs robot hull tangential blend toward the surface velocity.
    #[config(default = 0.3)]
    pub ball_robot_tangent: f64,
    /// Ball vs kicker face normal damping.
    #[config(default = 0.8)]
    pub ball_kicker_normal: f64,
    /// Ball vs kicker face tangential blend.
    #[config(default = 0.4)]
    pub ball_kicker_tangent: f64,
    /// Ball vs boundary boards / goal frame normal damping.
    #[config(default = 0.5)]
    pub ball_wall_normal: f64,
    /// Ball vs boundary boards tangential blend.
    #[config(default = 0.0)]
    pub ball_wall_tangent: f64,
    /// Robot vs robot coefficient of restitution.
    #[config(default = 0.2)]
    pub robot_robot_restitution: f64,
    /// Robot vs robot tangential friction blend.
    #[config(default = 0.1)]
    pub robot_robot_friction: f64,
    /// Robot vs boundary restitution.
    #[config(default = 0.1)]
    pub robot_wall_restitution: f64,
    /// Ball landing on a robot's flat top: vertical damping (1 = inelastic).
    #[config(default = 0.54)]
    pub ball_robot_top_normal: f64,
    /// Ball landing on a robot's flat top: horizontal blend toward the robot's surface velocity.
    #[config(default = 0.3)]
    pub ball_robot_top_tangent: f64,
    /// Use the flat front chord in robot-robot contacts (false = discs only).
    #[config(default = true)]
    pub robot_hull_chord_contacts: bool,
}

/// Movement limits enforced by the simulated firmware (protocol `RobotLimits`).
#[derive(Debug, Clone, Copy, PartialEq, Config)]
pub struct RobotLimits {
    /// Max absolute speed-up acceleration.
    #[config(default = 3.5, unit = "m/s^2")]
    pub acc_speedup_absolute_max: f64,
    /// Max angular speed-up acceleration.
    #[config(default = 40.0, unit = "rad/s^2")]
    pub acc_speedup_angular_max: f64,
    /// Max absolute brake acceleration.
    #[config(default = 5.0, unit = "m/s^2")]
    pub acc_brake_absolute_max: f64,
    /// Max angular brake acceleration.
    #[config(default = 40.0, unit = "rad/s^2")]
    pub acc_brake_angular_max: f64,
    /// Max absolute velocity.
    #[config(default = 3.0, unit = "m/s")]
    pub vel_absolute_max: f64,
    /// Max angular velocity.
    #[config(default = 12.0, unit = "rad/s")]
    pub vel_angular_max: f64,
}

impl RobotLimits {
    /// Named presets fitted from 2026 game logs: `default`, `tigers`,
    /// `erforce`, `kiks`, `immortals`, `fast` (upper envelope), `grsim`
    /// (grSim's limits).
    pub fn preset(name: &str) -> Option<Self> {
        let d = Self::default();
        Some(match name.to_ascii_lowercase().as_str() {
            "default" | "measured" => d,
            "tigers" => Self {
                acc_speedup_absolute_max: 3.2,
                acc_brake_absolute_max: 4.2,
                vel_absolute_max: 3.3,
                acc_speedup_angular_max: 45.0,
                acc_brake_angular_max: 45.0,
                ..d
            },
            "erforce" => Self {
                acc_speedup_absolute_max: 3.7,
                acc_brake_absolute_max: 5.5,
                vel_absolute_max: 3.0,
                acc_speedup_angular_max: 45.0,
                acc_brake_angular_max: 45.0,
                ..d
            },
            "kiks" => Self {
                acc_speedup_absolute_max: 4.2,
                acc_brake_absolute_max: 5.5,
                vel_absolute_max: 3.4,
                acc_speedup_angular_max: 45.0,
                acc_brake_angular_max: 45.0,
                ..d
            },
            "immortals" => Self {
                acc_speedup_absolute_max: 3.2,
                acc_brake_absolute_max: 4.1,
                vel_absolute_max: 3.4,
                acc_speedup_angular_max: 40.0,
                acc_brake_angular_max: 40.0,
                vel_angular_max: 10.0,
            },
            "fast" => Self {
                acc_speedup_absolute_max: 4.5,
                acc_brake_absolute_max: 6.0,
                vel_absolute_max: 3.5,
                acc_speedup_angular_max: 50.0,
                acc_brake_angular_max: 50.0,
                vel_angular_max: 15.0,
            },
            "grsim" => Self {
                acc_speedup_absolute_max: 4.0,
                acc_brake_absolute_max: 4.0,
                vel_absolute_max: 5.0,
                acc_speedup_angular_max: 50.0,
                acc_brake_angular_max: 50.0,
                vel_angular_max: 20.0,
            },
            _ => return None,
        })
    }
}

/// Wheel mounting angles, CCW from robot +x (forward) to the wheel's
/// radial direction. Protocol order. The protocol documents them clockwise;
/// `sim-net` negates on the way in.
#[derive(Debug, Clone, Copy, PartialEq, Config)]
pub struct WheelAngles {
    /// Front right.
    #[config(default = (-60.0f64).to_radians(), unit = "rad")]
    pub front_right: f64,
    /// Back right.
    #[config(default = (-135.0f64).to_radians(), unit = "rad")]
    pub back_right: f64,
    /// Back left.
    #[config(default = (135.0f64).to_radians(), unit = "rad")]
    pub back_left: f64,
    /// Front left.
    #[config(default = (60.0f64).to_radians(), unit = "rad")]
    pub front_left: f64,
}

impl WheelAngles {
    /// Angles in protocol order.
    pub fn as_array(&self) -> [f64; 4] {
        [self.front_right, self.back_right, self.back_left, self.front_left]
    }
}

/// How the robot body is driven.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DriveModel {
    /// Four omni wheels with motor force and traction limits (default).
    Wheels,
    /// Kinematic: the firmware-limited setpoint is integrated directly.
    Ideal,
}

named_variants!(DriveModel { Wheels = "wheels", Ideal = "ideal" });

/// Motor and traction parameters for the wheel drive model.
#[derive(Debug, Clone, Copy, PartialEq, Config)]
pub struct DriveParams {
    /// Drive model.
    #[config(default = DriveModel::Wheels)]
    pub model: DriveModel,
    /// Wheel radius.
    #[config(default = 0.027, unit = "m")]
    pub wheel_radius: f64,
    /// Distance from robot centre to wheel contact point.
    #[config(default = 0.0875, unit = "m")]
    pub wheel_mount_radius: f64,
    /// Max wheel surface speed.
    #[config(default = 5.0, unit = "m/s")]
    pub max_wheel_speed: f64,
    /// Max drive force per wheel (motor torque / wheel radius).
    #[config(default = 8.0, unit = "N")]
    pub max_wheel_force: f64,
    /// Time constant of the velocity controller: each body axis follows its
    /// setpoint as a first-order lag while no wheel saturates.
    #[config(default = 0.02, unit = "s")]
    pub velocity_time_constant: f64,
    /// Friction coefficient along the wheel drive direction.
    #[config(default = 1.2)]
    pub mu_drive: f64,
    /// Friction coefficient along the roller (free) direction.
    #[config(default = 0.05)]
    pub mu_lateral: f64,
    /// Deceleration when motors are off.
    #[config(default = 8.0, unit = "m/s^2")]
    pub coast_decel: f64,
    /// Angular deceleration when motors are off.
    #[config(default = 50.0, unit = "rad/s^2")]
    pub coast_angular_decel: f64,
}

/// Kicker parameters.
#[derive(Debug, Clone, Copy, PartialEq, Config)]
pub struct KickerParams {
    /// Max straight kick speed.
    #[config(default = 6.5, unit = "m/s")]
    pub max_linear_speed: f64,
    /// Max chip kick speed.
    #[config(default = 5.5, unit = "m/s")]
    pub max_chip_speed: f64,
    /// Minimum kick speed; commands below this are ignored.
    #[config(default = 0.05, unit = "m/s")]
    pub min_speed: f64,
    /// Time to recharge after a kick.
    #[config(default = 0.1, unit = "s")]
    pub charge_time: f64,
    /// Ball centre must be below this height to be kicked.
    #[config(default = 0.05, unit = "m")]
    pub max_ball_height: f64,
    /// Fraction of the ball's incoming normal velocity cancelled by the kick (0..1).
    #[config(default = 1.0)]
    pub incoming_damping: f64,
}

/// Dribbler parameters.
#[derive(Debug, Clone, Copy, PartialEq, Config)]
pub struct DribblerParams {
    /// Speed at which the holding force is at its maximum.
    #[config(default = 10_000.0, unit = "rpm")]
    pub max_speed_rpm: f64,
    /// Mean max acceleration the dribbler can impart to the ball at full speed.
    #[config(default = 3.0, unit = "m/s^2")]
    pub hold_accel: f64,
    /// Per-robot spread of `hold_accel`; each robot draws its own value
    /// from N(hold_accel, hold_accel_stddev) with the seeded physics stream (0 = identical robots).
    #[config(default = 1.0, unit = "m/s^2")]
    pub hold_accel_stddev: f64,
    /// Lower clamp for the per-robot draw.
    #[config(default = 1.5, unit = "m/s^2")]
    pub hold_accel_min: f64,
    /// Depth behind the kicker face where the ball is pulled to (seated point).
    #[config(default = 0.0, unit = "m")]
    pub seat_depth: f64,
    /// Perfect "glue" mode: ball is snapped to the seated point while dribbling.
    /// `World` sets it from `Realism::simulate_dribbling`.
    #[config(default = false)]
    pub glue: bool,
}

/// Complete per-robot specification. Applied live from `RobotSpecs` messages;
/// missing fields keep their current values.
#[derive(Debug, Clone, Copy, PartialEq, Config)]
pub struct RobotSpecs {
    /// Hull radius.
    #[config(default = 0.09, unit = "m")]
    pub radius: f64,
    /// Height.
    #[config(default = 0.15, unit = "m")]
    pub height: f64,
    /// Mass.
    #[config(default = 2.5, unit = "kg")]
    pub mass: f64,
    /// Yaw moment of inertia; `None` = 0.5 m r^2.
    #[config(default = None, unit = "kg m^2")]
    pub inertia_z: Option<f64>,
    /// Distance from centre to the kicker face; defines the flat front chord.
    #[config(default = 0.075, unit = "m")]
    pub center_to_dribbler: f64,
    /// Width of the dribbler bar.
    #[config(default = 0.07, unit = "m")]
    pub dribbler_width: f64,
    /// Ball centre distance from robot centre when seated on the dribbler.
    /// Must be >= center_to_dribbler + ball radius - dribbler.seat_depth so the
    /// seated ball sits in front of the kicker face (the hull chord is solid).
    /// Measured 0.097-0.099 m in 2026 games (ball touching the face plane).
    #[config(default = 0.0965, unit = "m")]
    pub shoot_radius: f64,
    /// Firmware limits.
    pub limits: RobotLimits,
    /// Wheel angles.
    pub wheel_angles: WheelAngles,
    /// Drive model parameters.
    pub drive: DriveParams,
    /// Kicker.
    pub kicker: KickerParams,
    /// Dribbler.
    pub dribbler: DribblerParams,
}

impl RobotSpecs {
    /// Default specs with a named `RobotLimits` preset applied.
    pub fn with_limits_preset(name: &str) -> Option<Self> {
        RobotLimits::preset(name).map(|limits| Self { limits, ..Self::default() })
    }

    /// Effective yaw inertia.
    pub fn inertia(&self) -> f64 {
        self.inertia_z.unwrap_or(0.5 * self.mass * self.radius * self.radius)
    }

    /// Half of the mouth opening angle [rad]: `acos(center_to_dribbler / radius)`.
    pub fn mouth_half_angle(&self) -> f64 {
        (self.center_to_dribbler / self.radius).clamp(-1.0, 1.0).acos()
    }

    /// Half width of the flat front chord [m].
    pub fn front_half_width(&self) -> f64 {
        (self.radius * self.radius - self.center_to_dribbler * self.center_to_dribbler).max(0.0).sqrt()
    }
}

/// Relationship between the capture instants of the cameras.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CameraPhase {
    /// Hardware-triggered: all cameras capture at fixed offsets from a common clock.
    Locked,
    /// Free-running: each camera's phase is a uniformly random constant drawn from the seed.
    FreeRunning,
}

named_variants!(CameraPhase { Locked = "locked", FreeRunning = "free_running" });

/// Implements `Config` for an item of a list through `$table`, which derives it and holds the
/// same values. Unlike a derived struct, an item needs all its keys: a camera without a position
/// is a mistake in the file and not a camera at the origin.
macro_rules! complete_item {
    ($type:ident, $table:ident) => {
        impl Config for $type {
            type Scalar = NoRange;
            const GROUP: bool = true;
            fn kind() -> Kind {
                $table::kind()
            }
            fn load(&mut self, item: &Item, loader: &mut Loader<'_>) {
                let mut table = $table::from(*self);
                table.load(item, loader);
                *self = table.into();
                report_missing_keys(&table.to_toml(), item, loader);
            }
            fn to_toml(&self) -> Value {
                $table::from(*self).to_toml()
            }
            fn describe(&self, path: &str, out: &mut Vec<config::Entry>) {
                $table::from(*self).describe(path, out);
            }
        }
    };
}

/// Reports the keys of `complete` that the table `item` does not have.
fn report_missing_keys(complete: &Value, item: &Item, loader: &mut Loader<'_>) {
    let (Some(complete), Some(table)) = (complete.as_inline_table(), item.as_table_like()) else {
        return;
    };
    for (key, _) in complete.iter().filter(|(key, _)| !table.contains_key(key)) {
        loader.problem(item, ProblemKind::WrongType, format!("`{key}` is missing"));
    }
}

/// A scripted vision outage.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct VisionOutage {
    /// Start in sim time, in seconds.
    pub start: f64,
    /// Duration in seconds.
    pub duration: f64,
}

#[derive(Clone, Copy, Config)]
struct VisionOutageTable {
    /// Start in sim time.
    #[config(default = 0.0, unit = "s")]
    start: f64,
    /// Duration.
    #[config(default = 0.0, unit = "s")]
    duration: f64,
}

impl From<VisionOutage> for VisionOutageTable {
    fn from(VisionOutage { start, duration }: VisionOutage) -> Self {
        Self { start, duration }
    }
}

impl From<VisionOutageTable> for VisionOutage {
    fn from(VisionOutageTable { start, duration }: VisionOutageTable) -> Self {
        Self { start, duration }
    }
}

complete_item!(VisionOutage, VisionOutageTable);

/// One simulated camera.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct CameraConfig {
    /// Camera id as reported in detection frames.
    pub id: u32,
    /// True position of the optical centre, in metres.
    pub position: Vec3,
}

#[derive(Clone, Copy, Config)]
struct CameraTable {
    /// Camera id as reported in detection frames.
    #[config(default = 0)]
    id: u32,
    /// True position of the optical centre.
    #[config(default = [0.0; 3], unit = "m")]
    position: [f64; 3],
}

impl From<CameraConfig> for CameraTable {
    fn from(CameraConfig { id, position }: CameraConfig) -> Self {
        Self { id, position: position.to_array() }
    }
}

impl From<CameraTable> for CameraConfig {
    fn from(CameraTable { id, position }: CameraTable) -> Self {
        Self { id, position: Vec3::from_array(position) }
    }
}

complete_item!(CameraConfig, CameraTable);

/// Vision generation configuration (geometry of the camera system; noise lives in [`Realism`]).
#[derive(Debug, Clone, PartialEq, Config)]
pub struct VisionConfig {
    /// Cameras. Empty = derive `default_camera_count` cameras from the field size.
    #[config(default = FixedVec::new())]
    pub cameras: FixedVec<CameraConfig, MAX_CAMERAS>,
    /// Cameras to auto-place when `cameras` is empty (4 or 2, or 1).
    #[config(default = 2)]
    pub default_camera_count: u32,
    /// Camera height used for auto-placement.
    #[config(default = 6.4, unit = "m")]
    pub default_camera_height: f64,
    /// Auto-placed camera x as a fraction of the field length (2-camera rigs
    /// measured at +-0.20 L; the classic assumption is 0.25).
    #[config(default = 0.20)]
    pub default_camera_x_fraction: f64,
    /// Radius around each camera's nadir beyond which it detects nothing
    /// (hard field-of-view edge); 0 = unlimited.
    #[config(default = 6.6, unit = "m")]
    pub fov_radius: f64,
    /// How the cameras' capture instants relate.
    #[config(default = CameraPhase::Locked)]
    pub camera_phase: CameraPhase,
    /// Per-camera capture offsets within the frame period (used by `Locked`); missing = 0.
    #[config(default = FixedVec::new(), unit = "s")]
    pub phase_offsets: FixedVec<f64, MAX_CAMERAS>,
    /// Emit `SSL_DetectionBall.area` (a whole tournament ran without it).
    #[config(default = true)]
    pub report_area: bool,
    /// Blob area of a ball on the floor near the nadir; the area model scales this.
    #[config(default = 63.0, unit = "px")]
    pub area_at_nadir_px: f64,
    /// Area reported for spurious dribbler-LED balls.
    #[config(default = 32.0, unit = "px")]
    pub spurious_ball_area_px: f64,
    /// Spurious dribbler balls sit on the robot centreline this far ahead of the centre.
    #[config(default = 0.13, unit = "m")]
    pub spurious_ball_forward: f64,
    /// Lateral spread of spurious dribbler balls.
    #[config(default = 0.07, unit = "m")]
    pub spurious_ball_lateral_stddev: f64,
    /// Mean reported robot confidence.
    #[config(default = 0.9)]
    pub robot_confidence_mean: f64,
    /// Mean reported ball confidence.
    #[config(default = 0.9)]
    pub ball_confidence_mean: f64,
    /// Spread of reported confidences (clamped to 0..1).
    #[config(default = 0.05)]
    pub confidence_stddev: f64,
    /// Probability per robot detection of an extra duplicate entry with the same id.
    #[config(default = 3.0e-5)]
    pub duplicate_robot_rate: f64,
    /// Scripted vision outages (no packets at all) in sim time.
    #[config(default = FixedVec::new())]
    pub outages: FixedVec<VisionOutage, MAX_OUTAGES>,
    /// Detection frame rate, all cameras.
    #[config(default = 73.3, unit = "Hz")]
    pub frame_rate: f64,
    /// Attach the geometry packet every N frames (1 = every frame).
    #[config(default = 73)]
    pub geometry_every_n_frames: u32,
    /// Report the true ball height in `SSL_DetectionBall.z` (off = omitted, like real vision).
    #[config(default = false)]
    pub report_ball_z: bool,
    /// Offset added to reported timestamps so they look like Unix time.
    #[config(default = 0.0, unit = "s")]
    pub timestamp_epoch_offset: f64,
    /// Pinhole focal length used for the ball `area` model.
    #[config(default = 1420.0, unit = "px")]
    pub focal_length_px: f64,
}

/// Realism knobs. Field-for-field compatible with ER-Force's
/// `RealismConfigErForce` (units converted to SI), plus simulator-specific extras.
#[derive(Debug, Clone, PartialEq, Config)]
pub struct Realism {
    /// Gaussian noise on reported ball position.
    #[config(default = 0.0007, unit = "m")]
    pub stddev_ball_p: f64,
    /// Gaussian noise on reported robot position.
    #[config(default = 0.0005, unit = "m")]
    pub stddev_robot_p: f64,
    /// Gaussian noise on reported robot orientation.
    #[config(default = 0.005, unit = "rad")]
    pub stddev_robot_phi: f64,
    /// Gaussian noise on reported ball area.
    #[config(default = 3.3, unit = "px")]
    pub stddev_ball_area: f64,
    /// Simulate the ball being hidden behind robots.
    #[config(default = true)]
    pub enable_invisible_ball: bool,
    /// Visible fraction below which the ball is not reported (0..1).
    #[config(default = 0.4)]
    pub ball_visibility_threshold: f64,
    /// Half of the camera overlap band (regions overlap by `2 * camera_overlap`).
    #[config(default = 0.8, unit = "m")]
    pub camera_overlap: f64,
    /// Rate of spurious ball detections at robot dribblers.
    #[config(default = 0.02, unit = "1/s/robot")]
    pub dribbler_ball_detections: f64,
    /// Error injected into the reported camera calibration positions.
    #[config(default = 0.02, unit = "m")]
    pub camera_position_error: f64,
    /// Probability a robot command datagram is dropped (0..1).
    #[config(default = 0.01)]
    pub robot_command_loss: f64,
    /// Probability a robot response datagram is dropped (0..1).
    #[config(default = 0.01)]
    pub robot_response_loss: f64,
    /// Probability the ball is missing from a camera frame (0..1).
    #[config(default = 0.007)]
    pub missing_ball_detections: f64,
    /// Probability a robot is missing from a camera frame (0..1).
    #[config(default = 0.002)]
    pub missing_robot_detections: f64,
    /// Delay between capture and packet send.
    #[config(default = 0.022, unit = "s")]
    pub vision_delay: f64,
    /// Difference between `t_sent` and `t_capture`.
    #[config(default = 0.0073, unit = "s")]
    pub vision_processing_time: f64,
    /// Physical dribbler (true) or glue (false).
    #[config(default = true)]
    pub simulate_dribbling: bool,
    /// Fixed per-camera radial offset applied to all reported objects.
    #[config(default = 0.02, unit = "m")]
    pub object_position_offset: f64,
    /// Radio latency: a robot command acts this long after it was sent. The default is assumed
    /// for a 60 Hz nRF link; it is not measured on the real radios yet.
    /// At most 64 commands per robot are in flight (the oldest is dropped), so
    /// keep `command_delay * command rate` below that.
    #[config(default = 0.010, unit = "s")]
    pub command_delay: f64,
    /// Std of the smooth per-camera position warp (spatially varying calibration error).
    #[config(default = 0.012, unit = "m")]
    pub calibration_warp_stddev: f64,
    /// Spatial scale of the warp (larger = smoother).
    #[config(default = 3.0, unit = "m")]
    pub calibration_warp_length: f64,
    /// Constant per-camera orientation offset (random sign per camera).
    #[config(default = 0.02, unit = "rad")]
    pub calibration_orientation_offset: f64,
    /// Std of the spatially varying orientation warp.
    #[config(default = 0.02, unit = "rad")]
    pub calibration_orientation_warp: f64,
    /// Kick direction error, one draw per kick.
    #[config(default = 2.5f64.to_radians(), unit = "rad")]
    pub kick_direction_stddev: f64,
    /// Chip launch elevation error, one draw per chip.
    #[config(default = 6.0f64.to_radians(), unit = "rad")]
    pub chip_angle_stddev: f64,
    /// Multiplicative kick speed error (std of the factor), one draw per kick.
    #[config(default = 0.10)]
    pub kick_speed_factor_stddev: f64,
}

impl Realism {
    /// No noise, no losses, perfect vision except the standard 35 ms delay.
    pub fn none() -> Self {
        Self {
            stddev_ball_p: 0.0,
            stddev_robot_p: 0.0,
            stddev_robot_phi: 0.0,
            stddev_ball_area: 0.0,
            enable_invisible_ball: true,
            ball_visibility_threshold: 0.4,
            camera_overlap: 0.3,
            dribbler_ball_detections: 0.0,
            camera_position_error: 0.0,
            robot_command_loss: 0.0,
            robot_response_loss: 0.0,
            missing_ball_detections: 0.0,
            missing_robot_detections: 0.0,
            vision_delay: 0.035,
            vision_processing_time: 0.005,
            simulate_dribbling: true,
            object_position_offset: 0.0,
            command_delay: 0.0,
            calibration_warp_stddev: 0.0,
            calibration_warp_length: 3.0,
            calibration_orientation_offset: 0.0,
            calibration_orientation_warp: 0.0,
            kick_direction_stddev: 0.0,
            chip_angle_stddev: 0.0,
            kick_speed_factor_stddev: 0.0,
        }
    }

    /// ER-Force "Friendly" preset.
    pub fn erforce_friendly() -> Self {
        Self {
            stddev_ball_p: 0.0004,
            stddev_robot_p: 0.0003,
            stddev_robot_phi: 0.003,
            stddev_ball_area: 1.0,
            camera_overlap: 1.0,
            dribbler_ball_detections: 0.001,
            camera_position_error: 0.05,
            robot_command_loss: 0.01,
            robot_response_loss: 0.01,
            missing_ball_detections: 0.05,
            missing_robot_detections: 0.02,
            vision_processing_time: 0.010,
            object_position_offset: 0.02,
            ..Self::none()
        }
    }

    /// ER-Force "Realistic" preset.
    pub fn erforce_realistic() -> Self {
        Self {
            stddev_ball_p: 0.0014,
            stddev_robot_p: 0.0013,
            stddev_robot_phi: 0.01,
            stddev_ball_area: 6.5,
            camera_overlap: 1.0,
            dribbler_ball_detections: 0.05,
            camera_position_error: 0.1,
            robot_command_loss: 0.03,
            robot_response_loss: 0.1,
            missing_ball_detections: 0.05,
            missing_robot_detections: 0.02,
            vision_processing_time: 0.010,
            object_position_offset: 0.02,
            ..Self::none()
        }
    }

    /// ER-Force "RC2021" preset (tournament conditions, glued dribbler).
    pub fn erforce_rc2021() -> Self {
        Self {
            stddev_ball_p: 0.0010,
            stddev_robot_p: 0.0013,
            stddev_robot_phi: 0.01,
            stddev_ball_area: 6.5,
            camera_overlap: 1.0,
            dribbler_ball_detections: 0.02,
            camera_position_error: 0.0,
            robot_command_loss: 0.03,
            robot_response_loss: 0.1,
            missing_ball_detections: 0.05,
            missing_robot_detections: 0.0,
            vision_processing_time: 0.010,
            simulate_dribbling: false,
            object_position_offset: 0.0,
            ..Self::none()
        }
    }

    /// Measured from ten 2026 game logs (German Open + RoboCup, pooled). The
    /// default. See `docs/sim/calibration/vision.md` and `dynamics.md`.
    pub fn realistic() -> Self {
        Self::default()
    }

    /// German Open 2026 venue: no `area`, many dribbler-LED false balls, no constant camera offset.
    pub fn go26() -> Self {
        Self {
            dribbler_ball_detections: 0.06,
            object_position_offset: 0.005,
            calibration_warp_stddev: 0.014,
            ..Self::realistic()
        }
    }

    /// RoboCup 2026 venue: `area` reported, few false balls, 2-2.6 cm constant x offset between cameras.
    pub fn rc26() -> Self {
        Self {
            dribbler_ball_detections: 0.0015,
            object_position_offset: 0.023,
            calibration_warp_stddev: 0.009,
            ..Self::realistic()
        }
    }

    /// Look up a preset by name (case-insensitive): `none`, `realistic`
    /// (measured, default), `go26`, `rc26`, `erforce_friendly`,
    /// `erforce_realistic`, `erforce_rc2021` (aliases `friendly`, `rc2021`).
    pub fn preset(name: &str) -> Option<Self> {
        match name.to_ascii_lowercase().as_str() {
            "none" => Some(Self::none()),
            "realistic" | "measured" | "default" => Some(Self::realistic()),
            "go26" => Some(Self::go26()),
            "rc26" => Some(Self::rc26()),
            "erforce_friendly" | "friendly" => Some(Self::erforce_friendly()),
            "erforce_realistic" => Some(Self::erforce_realistic()),
            "erforce_rc2021" | "rc2021" => Some(Self::erforce_rc2021()),
            _ => None,
        }
    }
}

/// Top-level simulation configuration.
#[derive(Debug, Clone, PartialEq, Config)]
pub struct SimConfig {
    /// Physics substep. Default 1 ms.
    #[config(default = 0.001, unit = "s")]
    pub substep: f64,
    /// Seed for every random stream.
    #[config(default = 0)]
    pub seed: u64,
    /// Seconds without a command before a robot coasts to a stop.
    #[config(default = 0.1)]
    pub command_timeout: f64,
    /// Ball parameters.
    pub ball: BallParams,
    /// Contact parameters.
    pub contact: ContactParams,
    /// Default specs for blue robots.
    pub blue_specs: RobotSpecs,
    /// Default specs for yellow robots.
    pub yellow_specs: RobotSpecs,
    /// Vision geometry.
    pub vision: VisionConfig,
    /// Realism.
    pub realism: Realism,
    /// Height of the boundary boards; the ball clears them above this.
    #[config(default = 0.10, unit = "m")]
    pub wall_height: f64,
    /// Robots placed per team at start (0..=16).
    #[config(default = 11, range = 0..=16)]
    pub initial_robots_per_team: u8,
}

impl SimConfig {
    /// Substep as [`crate::SimTime`].
    pub fn substep_time(&self) -> crate::SimTime {
        crate::SimTime::from_secs_f64(self.substep)
    }
}
