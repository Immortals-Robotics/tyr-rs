//! Debug draw, plot and log, per-thread buffers and the memory-mapped recording.
//!
//! Two halves. Emitting: module code calls [`draw`], [`mod@plot`] and [`log`], which write into
//! the [`buffer::Buffer`] the driver installed for this tick through [`sink`]. Storing: the
//! [`recorder`] thread appends those buffers, raw inputs and module outputs to a session
//! [`store`], and a [`reader`] in any process maps the session to read it back.

// Emitting.
pub mod buffer;
pub mod color;
pub mod draw;
pub mod item;
pub mod log;
pub mod plot;
pub mod sink;

pub use color::{Color, Style};
pub use sink::layer;

// Storing.
mod pack;
pub mod reader;
pub mod recorder;
pub mod schema;
mod segment;
pub mod sessions;
pub mod store;
