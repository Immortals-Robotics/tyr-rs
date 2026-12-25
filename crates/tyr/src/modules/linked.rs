//! Soccer and nav as they are linked into a match build. `hot::Ai` has the same functions for a
//! build that can reload them.

use jobs::Jobs;
use record::buffer::Buffer;
use record::sink::{Context, install};

pub struct Ai(Box<soccer::State>);

impl Ai {
    /// [`start`](Self::start) it before its first tick, which needs a seed.
    pub(super) fn new() -> Self {
        Self(Box::new(soccer::State::new(0)))
    }

    pub(super) fn start(&mut self, seed: u64) {
        *self.0 = soccer::State::new(seed);
    }

    pub(super) fn tick(
        &mut self,
        input: &soccer::Input<'_>,
        cfg: &soccer::Config,
        jobs: &mut Jobs,
        debug: &mut Buffer,
        ctx: Context,
        out: &mut soccer::Output,
    ) {
        let _sink = install(debug, ctx);
        soccer::tick(&mut self.0, input, cfg, jobs, out);
    }
}
