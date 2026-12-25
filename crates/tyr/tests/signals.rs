//! Its own process, because a signal is for the whole of one.
#![cfg(unix)]

use std::process::Command;
use std::time::Duration;

use tyr::os;

#[test]
fn a_signal_sets_the_flag_and_ends_nothing() {
    os::catch_stop_signals().unwrap();
    assert!(!os::stop_requested());
    // The second and third time too: an impatient user must not cut the final halt short.
    for signal in ["-INT", "-TERM", "-HUP"] {
        let pid = std::process::id().to_string();
        assert!(Command::new("kill").args([signal, &pid]).status().unwrap().success());
    }
    for _ in 0..2000 {
        if os::stop_requested() {
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("the flag was not set");
}
