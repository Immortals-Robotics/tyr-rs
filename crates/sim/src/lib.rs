//! Deterministic RoboCup Small Size League simulation core.
//!
//! The core has no I/O, no threads and no protobuf. It owns a [`World`] that is
//! advanced in fixed substeps of [`SimConfig::substep`] and produces
//! [`vision::DetectionFrame`]s and ground-truth [`WorldSnapshot`]s. All units
//! are SI (m, s, rad, kg). The design is in `docs/sim/design.md`.
//!
//! Two things stand between this and the outside. The module [`adapter`] is the stack's side:
//! one step function in the stack's own types and units, for running a match in the stack's
//! process. The crate `sim-net` is the wire's side: the league's protocols over UDP.

#![forbid(unsafe_code)]

pub mod adapter;
pub mod ball;
pub mod collision;
pub mod field;
pub mod params;
pub mod physics;
pub mod rng;
pub mod robot;
pub mod types;
pub mod vision;
pub mod world;

pub use ball::Ball;
pub use field::FieldGeometry;
pub use params::{BallParams, Realism, RobotSpecs, SimConfig, VisionConfig};
pub use robot::Robot;
pub use types::*;
pub use world::{World, WorldSnapshot};

/// Gravitational acceleration [m/s²].
pub const GRAVITY: f64 = 9.81;
