//! The edge of the stack: sockets, wire formats and the conversion between wire units and
//! ours. Nothing here spawns a thread; the `tyr` binary owns them. Every time that ends up in a message
//! or decides about one comes from the caller. Only the calls of `control::Client` that wait, to connect
//! or for a reply, look at the monotonic clock themselves to know when to give up.

// Wire to internal and back.
pub mod convert;
pub mod gamelog;
mod json;

// Sockets.
pub mod control;
pub mod discovery;
pub mod gc;
pub mod net;
pub mod netif;
pub mod rcon;
pub mod robots;
pub mod sim_control;
pub mod udp;
mod websocket;
