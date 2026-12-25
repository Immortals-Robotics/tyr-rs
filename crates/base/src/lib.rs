//! Plain data and maths shared by every crate.
//!
//! Nothing here touches a socket, a clock, a thread or a global. Distances are millimetres
//! and `f32`, speeds mm/s, angles [`Angle`], times [`Timestamp`] and [`Duration`].

#![forbid(unsafe_code)]

// The `Record` derive names `::base::...`, also when it is used inside this crate.
#[allow(unused_extern_crates)]
extern crate self as base;

pub mod angle;
pub mod containers;
pub mod field;
// `geom` drops the results of pushes that cannot overflow.
#[allow(unused_must_use)]
pub mod geom;
pub mod hash;
pub mod ids;
pub mod math;
pub mod msg;
pub mod numeric;
pub mod rng;
pub mod schema;
pub mod time;

pub use angle::Angle;
pub use containers::{FixedStr, FixedVec, Ring, RobotArray};
/// glam is named by this crate only, so one version bump touches one manifest.
pub use glam::{DVec2, DVec3, Vec2, Vec3};
pub use ids::{MAX_ROBOTS, Module, RobotId, TeamColor};
pub use macros::Record;
pub use schema::Record;
pub use time::{Duration, Timestamp};
