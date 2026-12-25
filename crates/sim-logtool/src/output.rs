//! The only two places that print: results go to stdout, progress to stderr.

use std::fmt::Arguments;

#[allow(clippy::print_stdout)] // The report is what this program is run for.
pub(crate) fn report(line: Arguments<'_>) {
    println!("{line}");
}

#[allow(clippy::print_stderr)] // Keeps progress out of a redirected report.
pub(crate) fn progress(line: Arguments<'_>) {
    eprintln!("{line}");
}
