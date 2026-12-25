//! For `tests/hot.rs`: an AI that panics in the jobs of its planner.

#![allow(unsafe_code)]

use base::MAX_ROBOTS;
use hot::{Code, Soccer};
use jobs::Jobs;

struct Panics;

impl Code for Panics {
    type State = soccer::State;

    fn start(seed: u64) -> soccer::State {
        Soccer::start(seed)
    }

    fn tick(
        _: &mut soccer::State,
        _: &soccer::Input<'_>,
        _: &soccer::Config,
        jobs: &mut Jobs,
        _: &mut soccer::Output,
    ) {
        jobs.for_each(&mut [0; MAX_ROBOTS], |robot, _| assert!(robot < 2, "no plan for robot {robot}"));
    }
}

hot::export!(Panics);
