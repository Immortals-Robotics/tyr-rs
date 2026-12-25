//! Names the compiler, which decides how the types are laid out that host and library share.

use std::env;
use std::process::Command;

fn main() {
    let rustc = env::var_os("RUSTC").expect("cargo sets it for build scripts");
    let version = Command::new(rustc).arg("-V").output().expect("it has just compiled this program");
    let version = String::from_utf8_lossy(&version.stdout);
    println!("cargo::rustc-env=TYR_RUSTC={}", version.trim());
    println!("cargo::rerun-if-changed=build.rs");
}
