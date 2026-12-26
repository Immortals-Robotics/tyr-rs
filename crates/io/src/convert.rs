//! Between wire units and ours. This is the only place where units change.
//!
//! In: decode with the validators of `proto`, then convert.
//!
//! ```no_run
//! # fn receive(bytes: &[u8], arrival: base::Timestamp) -> Result<(), proto::Error> {
//! let packet = proto::vision::decode(bytes)?;
//! if let Some(detection) = &packet.detection {
//!     let frame = io::convert::camera_frame(detection, arrival)?;
//! }
//! if let Some(geometry) = &packet.geometry {
//!     let geometry = io::convert::geometry(geometry, base::field::Division::A)?;
//! }
//! # Ok(()) }
//! ```
//!
//! What is wrong with a packet decides what happens to it:
//!
//! - A bad value that the message cannot do without is an error.
//! - A bad value that the wire may leave out counts as left out.
//! - A bad detection is left out and counted, and the others are kept.
//!
//! Out: one function per link turns [`Commands`](base::msg::Commands) into what that link
//! sends. On all of them a robot that is not in the array, is halted, or has a command with a
//! number that is not finite gets a halt. So does one whose numbers stop being finite on the
//! way to the wire. Speeds, dribbler and kick are limited to what [`LinkCfg`] allows.
//! None of them looks at [`Commands::time`](base::msg::Commands::time): the shell halts commands
//! that are too old just before it calls them (`check_at_link` in `tyr`).
//!
//! None of these functions allocates, except that [`sim_control`] grows the caller's vector
//! the first time.

mod command;
mod feedback;
pub(crate) mod referee;
mod vision;

pub use command::{
    KickCurve, KickerCfg, LinkCfg, NrfCfg, SimCfg, UdpCfg, nrf_datagram, robot_command, sim_control,
};
pub use feedback::{expire, robot_status, sim_feedback};
pub use referee::referee;
pub use vision::{camera_frame, geometry};

use base::Vec2;
use base::msg::raw::SourceTime;

/// Far outside any field, and small enough that squares and sums stay exact enough.
const MAX_COORDINATE: f32 = 50_000.0;

/// A position in mm, unless a coordinate is not finite or no field is that large.
fn position(x: f32, y: f32) -> Option<Vec2> {
    // NaN fails both comparisons.
    (x.abs() <= MAX_COORDINATE && y.abs() <= MAX_COORDINATE).then_some(Vec2::new(x, y))
}

/// The first time that is too late, in nanoseconds: the year 2255. It leaves 7 years to the end
/// of an `i64`.
pub(crate) const MAX_TIME: i64 = 9_000_000_000_000_000_000;

/// A time from the wire, unless it is before 1970 or absurdly late.
fn source_time(ns: i64) -> Option<SourceTime> {
    (0..MAX_TIME).contains(&ns).then_some(SourceTime::from_nanos(ns))
}
