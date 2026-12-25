//! The viewer binary. Everything is in the library beside it, so that tests can reach the parts.

use std::process::ExitCode;

fn main() -> ExitCode {
    tyr_gui::run(std::env::args_os().skip(1))
}
