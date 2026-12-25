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

use base::Record;
use base::RobotArray;
use base::hash::Fnv;
use base::ids::{RobotId, TeamColor};
use base::msg::raw;
use base::msg::{BallState, Commands, Feedback, Manual, RefereeState, TickInfo, WorldFrame};
use base::time::Timestamp;
use bumpalo::Bump;
use jobs::Jobs;
use record::buffer::Buffer;
use soccer::role::Role;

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

/// The seed of the AI of `team` in a run with `run_seed`, the same each time it starts afresh.
/// Both are in the recording, so replay finds the same one.
pub fn ai_seed(run_seed: u32, team: TeamColor) -> u64 {
    let mut hash = Fnv::new();
    for part in [run_seed, team.index() as u32] {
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

/// What each robot was there for in a tick of the AI. The robots without a role are not in it.
#[derive(Record, Clone, Copy, PartialEq, Debug, Default)]
#[repr(C)]
pub struct Roles {
    pub robots: RobotArray<Role>,
}

impl Roles {
    /// Turns the places in the roles by half a turn, as [`Commands::mirror`] does with the commands.
    pub fn mirror(&mut self) {
        for (_, role) in self.robots.iter_mut() {
            // Every role is named, so that a place in a new one cannot be forgotten here.
            match role {
                Role::CircleBall { target, kick: _ } => *target = -*target,
                Role::Waiter { slot: _, target, look_at } => {
                    *target = -*target;
                    *look_at = look_at.map(|place| -place);
                }
                Role::Goalie
                | Role::Defender { slot: _ }
                | Role::Attacker { defending: _, allow_passing: _ }
                | Role::Supporter { zone: _, defensive: _ }
                | Role::Mark { opponent: _ }
                | Role::StopWall
                | Role::DefenceWall { kickoff: _ }
                | Role::BallPlacer { slot: _ }
                | Role::PenaltyKicker
                | Role::PenaltyWaiter { index: _, count: _, ours: _ } => {}
            }
        }
    }
}

/// One tick. `commands` comes in empty. `arena` was reset and is only for this tick. Gives the roles
/// behind the commands, which the stand-in does not have.
pub fn think(
    state: &mut Ai,
    input: &AiInput<'_>,
    cfg: &Cfg,
    jobs: &mut Jobs,
    arena: &Bump,
    commands: &mut Commands,
) -> Option<Roles> {
    match state {
        Ai::Real(state) => {
            let AiInput { tick, team, world, world_arrival, manual, play, feedback } = *input;
            let input = soccer::Input { tick, world, world_arrival, team, feedback, manual, play };
            let mut out = soccer::Output::default();
            soccer::tick(state, &input, &cfg.soccer, jobs, &mut out);
            *commands = out.commands;
            let mut roles = Roles::default();
            for (id, role) in RobotId::all().zip(out.roles) {
                if let Some(role) = role {
                    roles.robots.insert(id, role);
                }
            }
            Some(roles)
        }
        Ai::StandIn(state) => {
            standin::think(state, input, cfg, jobs, arena, commands);
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use base::Vec2;
    use base::msg::Kick;

    use super::*;

    /// Prevents: both teams draw the same random numbers, or a run always the same ones.
    #[test]
    fn every_team_of_every_run_has_its_own_seed() {
        let runs = [0, 1, 2, u32::MAX];
        let mut seeds = runs.map(|run| TeamColor::BOTH.map(|team| ai_seed(run, team))).concat();
        seeds.sort_unstable();
        seeds.dedup();
        assert_eq!(seeds.len(), 2 * runs.len());
    }

    #[test]
    fn the_places_in_the_roles_turn() {
        let place = Vec2::new(1500.0, -200.0);
        let mut before = Roles::default();
        let kick = Kick::Chip { distance: 1000.0 };
        for (i, role) in [
            Role::CircleBall { target: place, kick },
            Role::Waiter { slot: 1, target: place, look_at: Some(Vec2::Y) },
            Role::Waiter { slot: 2, target: place, look_at: None },
            Role::StopWall,
        ]
        .into_iter()
        .enumerate()
        {
            before.robots.insert(RobotId::from_index(3 * i), role);
        }
        let mut turned = before;
        turned.mirror();
        let roles: Vec<_> = turned.robots.iter().map(|(_, role)| *role).collect();
        let expected = [
            Role::CircleBall { target: -place, kick },
            Role::Waiter { slot: 1, target: -place, look_at: Some(-Vec2::Y) },
            Role::Waiter { slot: 2, target: -place, look_at: None },
            Role::StopWall,
        ];
        assert_eq!(roles, expected);
        turned.mirror();
        assert_eq!(turned, before);
    }
}
