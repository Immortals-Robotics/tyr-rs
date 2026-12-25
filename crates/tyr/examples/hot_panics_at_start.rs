//! For `tests/hot.rs`: an AI that cannot make its state, which is another one than the real AI's.

#![allow(unsafe_code)]

use hot::Code;
use jobs::Jobs;

struct Panics;

impl Code for Panics {
    type State = u64;

    fn start(seed: u64) -> u64 {
        assert!(seed == 1, "no state for the seed {seed}");
        seed
    }

    fn tick(_: &mut u64, _: &soccer::Input<'_>, _: &soccer::Config, _: &mut Jobs, _: &mut soccer::Output) {}
}

hot::export!(Panics);
