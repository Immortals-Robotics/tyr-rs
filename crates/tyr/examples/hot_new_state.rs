//! For `tests/hot.rs`: an AI that remembers one thing more than the real one.

#![allow(unsafe_code)]

use base::Record;
use hot::{Code, Soccer};
use jobs::Jobs;

struct NewState;

#[derive(Record, Clone, Copy)]
#[repr(C)]
struct State {
    /// First, so that the memory of the old state would make no sense.
    ticks: u32,
    soccer: soccer::State,
}

impl Code for NewState {
    type State = State;

    fn start(seed: u64) -> State {
        State { ticks: 0, soccer: Soccer::start(seed) }
    }

    fn tick(
        state: &mut State,
        input: &soccer::Input<'_>,
        cfg: &soccer::Config,
        jobs: &mut Jobs,
        out: &mut soccer::Output,
    ) {
        state.ticks += 1;
        Soccer::tick(&mut state.soccer, input, cfg, jobs, out);
        for (_, command) in out.commands.robots.iter_mut() {
            command.halt = false;
            command.velocity.x = state.ticks as f32;
        }
    }
}

hot::export!(NewState);
