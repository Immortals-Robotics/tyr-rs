//! The edge of the stack: sockets, wire formats and the conversion between wire units and
//! ours. Nothing here spawns a thread or reads a clock; the `tyr` binary owns both.

// Wire to internal and back.
pub mod convert;
pub mod gamelog;

// Sockets.
pub mod control;
pub mod discovery;
pub mod net;
pub mod netif;
pub mod robots;
pub mod udp;
pub mod zmq;
