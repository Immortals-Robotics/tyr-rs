//! For `tests/hot.rs`: an AI whose configuration is another one than the stack's.

#![allow(unsafe_code)]

use std::sync::OnceLock;

use hot::{Soccer, Table};

#[unsafe(no_mangle)]
pub extern "C" fn tyr_ai() -> *const Table {
    static TABLE: OnceLock<Table> = OnceLock::new();
    TABLE.get_or_init(|| {
        let mut table = Table::new::<Soccer>();
        table.interface[3] ^= 1;
        table
    })
}
