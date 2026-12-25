//! The one place where the shell calls module code.
//!
//! [`see`] is vision, [`obey`] the referee and [`think`] soccer, which runs navigation itself.
//! Each calls the real crate or its [stand-in](standin), whichever the state in its hand
//! belongs to, and [`Modules`] says which when a pipeline is built. The `tyr` binary always
//! runs the real ones. The stand-ins are there for the tests of the shell, which need modules
//! that show every input in their output and that panic when asked to.
//!
//! (With hot reload, `think` becomes the call through the function table.)

pub mod standin;

use base::hash::Fnv;
use base::ids::TeamColor;
use base::msg::raw;
use base::msg::{BallState, Commands, Feedback, Manual, RefereeState, TickInfo, WorldFrame};
use base::time::Timestamp;
use bumpalo::Bump;
use jobs::Jobs;
use record::buffer::Buffer;

use crate::shell_cfg::Cfg;

/// Which modules a pipeline runs.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Modules {
    Real,
    /// See [`standin`].
    StandIn,
}

pub enum Vision {
    Real(Box<vision::State>),
    StandIn(Box<standin::Vision>),
}

impl Vision {
    pub fn new(modules: Modules) -> Self {
        match modules {
            Modules::Real => Self::Real(Box::default()),
            Modules::StandIn => Self::StandIn(Box::default()),
        }
    }

    /// Forgets everything, whatever a panic left of it.
    pub fn reset(&mut self) {
        match self {
            Self::Real(state) => **state = vision::State::default(),
            Self::StandIn(state) => **state = standin::Vision::default(),
        }
    }
}

pub struct VisionInput<'a> {
    pub tick: TickInfo,
    /// Oldest first.
    pub frames: &'a [raw::CameraFrame],
    /// The newest in this step, if there was one.
    pub geometry: Option<&'a raw::Geometry>,
}

/// Two modules run in perception, and each has a tick record with its own debug items.
pub struct PerceptionDebug {
    pub vision: Buffer,
    pub referee: Buffer,
}

/// Fills in `out` but for the `id`, which the pipeline counts, and the referee's state, which
/// [`obey`] makes.
pub fn see(state: &mut Vision, input: &VisionInput<'_>, cfg: &Cfg, jobs: &mut Jobs, out: &mut WorldFrame) {
    let state = match state {
        Vision::Real(state) => state,
        Vision::StandIn(state) => return standin::see(state, input, cfg, jobs, out),
    };
    // Vision takes one frame at a time, and a step without any has a world too. The geometry
    // goes first, so that all frames of the step are seen on the field it describes.
    let first = vision::Input { detection: input.frames.first(), geometry: input.geometry };
    vision::tick(state, &first, &cfg.vision, out);
    for frame in input.frames.iter().skip(1) {
        let next = vision::Input { detection: Some(frame), geometry: None };
        vision::tick(state, &next, &cfg.vision, out);
    }
}

pub enum Referee {
    Real(referee::State),
    StandIn(standin::Referee),
}

impl Referee {
    pub fn new(modules: Modules) -> Self {
        match modules {
            Modules::Real => Self::Real(referee::State::default()),
            Modules::StandIn => Self::StandIn(standin::Referee::default()),
        }
    }

    /// Forgets everything, whatever a panic left of it.
    pub fn reset(&mut self) {
        match self {
            Self::Real(state) => *state = referee::State::default(),
            Self::StandIn(state) => *state = standin::Referee::default(),
        }
    }
}

pub struct RefereeInput<'a> {
    pub tick: TickInfo,
    /// Oldest first.
    pub packets: &'a [raw::Referee],
    /// Where vision sees the ball in this step, or saw it before when it panicked in this one.
    pub ball: Option<BallState>,
}

pub fn obey(state: &mut Referee, input: &RefereeInput<'_>, cfg: &Cfg, out: &mut RefereeState) {
    match state {
        Referee::Real(state) => {
            let RefereeInput { tick, packets, ball } = *input;
            referee::tick(state, &referee::Input { tick, packets, ball }, &cfg.referee, out);
        }
        Referee::StandIn(state) => standin::obey(state, input, cfg, out),
    }
}

/// The state of soccer and nav for one team.
pub enum Ai {
    Real(Box<soccer::State>),
    StandIn(standin::Ai),
}

impl Ai {
    /// [`reset`](Self::reset) it before its first tick, which needs a seed.
    pub fn new(modules: Modules) -> Self {
        match modules {
            Modules::Real => Self::Real(Box::new(soccer::State::new(0))),
            Modules::StandIn => Self::StandIn(standin::Ai::default()),
        }
    }

    /// Forgets everything, whatever a panic left of it, and draws its random numbers from `seed`.
    pub fn reset(&mut self, seed: u64) {
        match self {
            Self::Real(state) => **state = soccer::State::new(seed),
            Self::StandIn(state) => *state = standin::Ai::default(),
        }
    }
}

/// The seed of the AI of `team` when it starts afresh at tick `index` of a run with `run_seed`.
/// All three are in the recording, so replay finds the same one.
pub fn ai_seed(run_seed: u64, team: TeamColor, index: u64) -> u64 {
    let mut hash = Fnv::new();
    for part in [run_seed, team.index() as u64, index] {
        hash.write(&part.to_le_bytes());
    }
    hash.finish()
}

pub struct AiInput<'a> {
    pub tick: TickInfo,
    pub team: TeamColor,
    /// Turned so that `team` attacks +x.
    pub world: &'a WorldFrame,
    /// [`World::frame_arrival`](crate::pipeline::World::frame_arrival) of that world.
    pub world_arrival: Option<Timestamp>,
    /// Turned the same way.
    pub manual: &'a Manual,
    /// Whether to play. When false the AI is switched off and only carries out the orders in
    /// `manual`; the arbiter halts the robots without one, whatever the AI says about them.
    /// `false` comes only with an order to carry out.
    pub play: bool,
    pub feedback: &'a Feedback,
}

/// One tick. `commands` comes in empty. `arena` was reset and is only for this tick.
pub fn think(
    state: &mut Ai,
    input: &AiInput<'_>,
    cfg: &Cfg,
    jobs: &mut Jobs,
    arena: &Bump,
    commands: &mut Commands,
) {
    match state {
        Ai::Real(state) => {
            let AiInput { tick, team, world, world_arrival, manual, play, feedback } = *input;
            let input = soccer::Input { tick, world, world_arrival, team, feedback, manual, play };
            let mut out = soccer::Output::default();
            soccer::tick(state, &input, &cfg.soccer, jobs, &mut out);
            *commands = out.commands;
        }
        Ai::StandIn(state) => standin::think(state, input, cfg, jobs, arena, commands),
    }
}
