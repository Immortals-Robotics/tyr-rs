//! League protobuf types and the robot link protocol.
//!
//! The league types come from the `.proto` files in `proto/` (see `proto/SOURCES.md`). The
//! generated code is committed; `tests/drift.rs` checks it and says how to rewrite it. The files
//! declare no package, so each goes to the module below that fits it, and names lose their `SSL_`
//! prefix: `SSL_DetectionFrame` is [`vision::DetectionFrame`].
//!
//! Receive packets with [`vision::decode`], [`referee::decode`] and [`sim::decode_feedback`], not
//! with `prost::Message::decode`: prost reads a missing required field as its default, so an empty
//! packet would be a valid referee message with the command HALT. The [`tracker`] types and
//! the other simulator replies ([`sim::SimulatorResponse`], [`sim::SimulationSyncResponse`]) have
//! no such decoder because the stack does not receive them: add one before it does. Nor have the
//! requests to a simulator ([`grsim`] and the commands in [`sim`]). `sim-net` receives those with
//! prost alone, so it takes a missing required field as its default. What the game controller sends a
//! team's remote control ([`rcon`]) has no required fields, so prost is enough for it.
//!
//! Everything here is in wire units. Conversion belongs to `io`.

#![forbid(unsafe_code)]

mod check;
pub mod referee;
pub mod robot;
pub mod sim;
pub mod vision;
mod wire;

pub use generated::{common, grsim, rcon, tracker};

#[path = "gen"]
#[rustfmt::skip]
#[allow(clippy::all, unreachable_pub)]
mod generated {
    pub mod common;
    pub mod grsim;
    pub mod rcon;
    pub mod referee;
    pub mod sim;
    pub mod tracker;
    pub mod vision;
}

/// Has `encode`, for the packets we send.
pub use prost::Message;

use std::fmt;

/// Why received bytes were rejected.
#[derive(Clone, Debug, PartialEq)]
pub enum Error {
    /// Not valid protobuf for the expected message.
    Protobuf(prost::DecodeError),
    /// A zero-length packet.
    Empty,
    /// A required protobuf field is absent.
    Missing { message: &'static str, field: u32 },
    /// A field holds a value its type does not define or the protocol does not allow.
    Value(&'static str),
    /// The packet or a field in it is shorter or longer than the protocol allows.
    Length(&'static str),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Protobuf(e) => write!(f, "{e}"),
            Error::Empty => write!(f, "empty packet"),
            Error::Missing { message, field } => write!(f, "{message}: required field {field} is missing"),
            Error::Value(what) => write!(f, "{what}: value out of range"),
            Error::Length(what) => write!(f, "{what}: wrong length"),
        }
    }
}

impl std::error::Error for Error {}
