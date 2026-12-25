//! Soccer and nav as they are linked into a match build. `hot::Ai` has the same functions for a
//! build that can reload them.

use base::Record;
use base::schema::TypeDesc;
use jobs::Jobs;
use record::buffer::Buffer;
use record::reader::Message;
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

    pub(super) fn desc(&self) -> &'static TypeDesc {
        soccer::State::DESC
    }

    pub(super) fn save(&self, out: &mut [u8]) {
        self.0.write(out);
    }

    pub(super) fn restore(&mut self, message: &Message<'_>) -> bool {
        super::restore(&mut *self.0, message)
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
