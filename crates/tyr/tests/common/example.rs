//! The libraries with an AI that are examples of this package.

#![allow(unreachable_pub, clippy::unwrap_used)]

use std::path::PathBuf;

/// Where cargo has put the library of an example.
pub fn example(name: &str) -> PathBuf {
    let program = PathBuf::from(env!("CARGO_BIN_EXE_tyr"));
    let name = format!("{}{name}{}", std::env::consts::DLL_PREFIX, std::env::consts::DLL_SUFFIX);
    let path = program.with_file_name("examples").join(name);
    assert!(
        path.exists(),
        "{} is not built: a test with a name of its own needs `cargo build --examples` first",
        path.display()
    );
    path
}
