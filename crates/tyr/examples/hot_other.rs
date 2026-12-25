//! For the tests: an AI with the same state as the real one, that sends every robot along x.

#![allow(unsafe_code)]

use base::{MAX_ROBOTS, Vec2};
use hot::{Code, Soccer};
use jobs::Jobs;

struct Other;

impl Code for Other {
    type State = soccer::State;

    fn start(seed: u64) -> soccer::State {
        Soccer::start(seed)
    }

    fn tick(
        state: &mut soccer::State,
        input: &soccer::Input<'_>,
        cfg: &soccer::Config,
        jobs: &mut Jobs,
        out: &mut soccer::Output,
    ) {
        Soccer::tick(state, input, cfg, jobs, out);
        record::log::info!("along x");
        let mut speeds = [0.0; MAX_ROBOTS];
        jobs.for_each(&mut speeds, |_, speed| *speed = 100.0);
        for (id, command) in out.commands.robots.iter_mut() {
            command.halt = false;
            command.velocity = Vec2::new(speeds[id.index()], 0.0);
        }
    }
}

hot::export!(Other);
