//! Its own process, because a signal is for the whole of one.
#![cfg(unix)]
// clippy.toml allows it inside `#[test]` functions, but not in the helpers beside them.
#![allow(clippy::unwrap_used)]

use std::io::{BufRead as _, BufReader, Write as _};
use std::os::unix::process::ExitStatusExt as _;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::thread::sleep;
use std::time::Duration;

use tyr::os;

fn send(signal: &str, pid: u32) {
    assert!(Command::new("kill").args([signal, &pid.to_string()]).status().unwrap().success());
}

#[test]
fn a_signal_sets_the_flag_and_ends_nothing() {
    os::catch_stop_signals().unwrap();
    assert!(!os::stop_requested());
    // The second time too: an impatient user must not cut the final halt short.
    for signal in ["-INT", "-TERM"] {
        send(signal, std::process::id());
    }
    for _ in 0..2000 {
        if os::stop_requested() {
            return;
        }
        sleep(Duration::from_millis(5));
    }
    panic!("the flag was not set");
}

/// A process that catches the signals and then does nothing about them.
#[test]
#[ignore = "the tests below start it"]
fn hang() {
    os::catch_stop_signals().unwrap();
    writeln!(std::io::stdout(), "\nready").unwrap();
    sleep(Duration::from_secs(30));
}

struct Hung(Child);

impl Hung {
    /// Runs [`hang`] in a new process, after `setup` in the shell that starts it.
    fn start(setup: &str) -> Self {
        let script = format!("{setup} exec \"$0\" --exact hang --ignored --nocapture");
        let test = std::env::current_exe().unwrap();
        let mut shell = Command::new("sh");
        let mut child = shell.arg("-c").arg(script).arg(test).stdout(Stdio::piped()).spawn().unwrap();
        let lines = BufReader::new(child.stdout.take().unwrap()).lines();
        assert!(lines.map_while(Result::ok).any(|line| line == "ready"));
        Self(child)
    }

    /// Sends a signal and waits up to `centis` hundredths of a second for the process to end.
    fn send(&mut self, signal: &str, centis: u32) -> Option<ExitStatus> {
        send(signal, self.0.id());
        for _ in 0..centis {
            sleep(Duration::from_millis(10));
            if let Some(status) = self.0.try_wait().unwrap() {
                return Some(status);
            }
        }
        None
    }

    /// A signal that must not end it. Without the wait, two signals can become one.
    fn survives(&mut self, signal: &str) {
        assert_eq!(self.send(signal, 20), None, "{signal}");
    }

    fn ends_by(&mut self, signal: &str) -> ExitStatus {
        self.send(signal, 1000).expect("it has ended")
    }
}

impl Drop for Hung {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn the_third_signal_ends_a_process_that_hangs() {
    let mut process = Hung::start("");
    process.survives("-INT");
    process.survives("-HUP");
    let status = process.ends_by("-INT");
    assert_eq!((status.code(), status.signal()), (Some(128 + 2), None));
}

/// Prevents: `nohup tyr` stops when the terminal closes.
#[test]
fn a_hangup_that_was_ignored_stays_ignored() {
    let mut process = Hung::start("trap '' HUP;");
    // Were they caught, the third would end it.
    for signal in ["-HUP", "-HUP", "-HUP", "-TERM", "-TERM"] {
        process.survives(signal);
    }
    process.ends_by("-TERM");
}
