//! The edge of the stack: sockets, wire formats and the conversion between wire units and
//! ours. Nothing here spawns a thread; the `tyr` binary owns them. Every time that ends up in a message
//! or decides about one comes from the caller. Only calls that wait, to connect or for a reply, look
//! at the monotonic clock themselves to know when to give up: `control::Client` and `zmq`.

// Wire to internal and back.
pub mod convert;
pub mod gamelog;

// Sockets.
pub mod control;
pub mod discovery;
pub mod net;
pub mod netif;
pub mod udp;
pub mod zmq;
