//! The shell: everything the drivers need around the pure modules. This is the one crate
//! that reads clocks, spawns threads and writes to the terminal.
//!
//! A library beside the binary, so that tests and benchmarks can reach the parts.

pub mod cli;
pub mod clock;
pub mod headless;
pub mod live;
pub mod logging;
pub mod modules;
pub mod os;
pub mod pipeline;
#[cfg(feature = "hot-reload")]
pub mod reload;
pub mod replay;
pub mod safety;
pub mod session;
pub mod shell_cfg;
pub mod simdrive;
pub mod streams;
pub mod sync;
pub mod ticker;
pub mod tryout;
