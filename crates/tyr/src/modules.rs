//! The one place where the shell calls module code.
//!
//! [`see`] is vision, [`obey`] the referee and [`think`] soccer, which runs navigation itself.
//! Each calls the real crate or its [stand-in](standin), whichever the state in its hand
//! belongs to, and [`Modules`] says which when a pipeline is built. The `tyr` binary always
//! runs the real ones. The stand-ins are there for the tests of the shell, which need modules
//! that show every input in their output and that panic when asked to.
//!
//! With the `hot-reload` feature soccer is called through a table of functions, so that a team can go
//! on with a newly built one; see the crate `hot`. Without it the call is a plain one.

#[cfg(not(feature = "hot-reload"))]
mod linked;
pub mod standin;

use base::Record;
use base::RobotArray;
use base::hash::Fnv;
use base::ids::{Module, RobotId, TeamColor};
use base::msg::raw;
use base::msg::{Commands, RefereeState, TickInfo, WorldFrame};
use base::time::Timestamp;
use jobs::Jobs;
use record::buffer::Buffer;
use record::reader::Message;
use record::recorder::Producer;
use record::sink::{Context, install};
use soccer::role::Role;

#[cfg(feature = "hot-reload")]
use crate::reload::Code;
use crate::shell_cfg::Cfg;

/// Which modules a pipeline runs.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Modules {
    /// Those that play matches.
    Real,
    /// See [`standin`].
    StandIn,
    /// The same as [`Real`](Self::Real) but for soccer and nav, which come from a library.
    #[cfg(feature = "hot-reload")]
    Loaded(Code),
}

/// The state of vision.
pub enum Vision {
    Real(Box<vision::State>),
    StandIn(Box<standin::Vision>),
}

impl Vision {
    /// One that has seen nothing.
    pub fn new(modules: Modules) -> Self {
        match modules {
            Modules::StandIn => Self::StandIn(Box::default()),
            _ => Self::Real(Box::default()),
        }
    }

    /// Forgets everything, whatever a panic left of it.
    pub fn reset(&mut self) {
        match self {
            Self::Real(state) => **state = vision::State::default(),
            Self::StandIn(state) => **state = standin::Vision::default(),
        }
    }

    /// Puts the state into a snapshot. See [`Producer::state`] for the rest.
    pub fn save(&self, rec: &mut Producer, key: u64, time: Timestamp) -> bool {
        match self {
            Self::Real(state) => save(rec, Module::Vision, key, time, &**state),
            Self::StandIn(state) => save(rec, Module::Vision, key, time, &**state),
        }
    }

    /// Goes on with the state in `message`. False when that is something else than this module's state;
    /// then nothing changes.
    pub fn restore(&mut self, message: &Message<'_>) -> bool {
        match self {
            Self::Real(state) => restore(&mut **state, message),
            Self::StandIn(state) => restore(&mut **state, message),
        }
    }
}

/// What one step of perception gives to vision.
pub struct VisionInput<'a> {
    /// Only the stand-in looks at it. The real vision goes by the times in the frames.
    pub tick: TickInfo,
    /// Oldest first.
    pub frames: &'a [raw::CameraFrame],
    /// The newest in this step, if there was one.
    pub geometry: Option<&'a raw::Geometry>,
}

/// Two modules run in perception, and each has a tick record with its own debug items.
pub struct PerceptionDebug {
    /// What vision drew, plotted and logged in the last step.
    pub vision: Buffer,
    /// The same of the referee module.
    pub referee: Buffer,
}

/// Fills in `out` but for the `id`, which the pipeline counts, and the referee's state, which
/// [`obey`] makes.
pub fn see(state: &mut Vision, input: &VisionInput<'_>, cfg: &Cfg, out: &mut WorldFrame) {
    let state = match state {
        Vision::Real(state) => state,
        Vision::StandIn(state) => return standin::see(state, input, cfg, out),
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

/// The state of the referee module.
pub enum Referee {
    Real(referee::State),
    StandIn(standin::Referee),
}

impl Referee {
    /// One that has heard nothing.
    pub fn new(modules: Modules) -> Self {
        match modules {
            Modules::StandIn => Self::StandIn(standin::Referee::default()),
            _ => Self::Real(referee::State::default()),
        }
    }

    /// Forgets everything, whatever a panic left of it.
    pub fn reset(&mut self) {
        match self {
            Self::Real(state) => *state = referee::State::default(),
            Self::StandIn(state) => *state = standin::Referee::default(),
        }
    }

    /// Puts the state into a snapshot. See [`Producer::state`] for the rest.
    pub fn save(&self, rec: &mut Producer, key: u64, time: Timestamp) -> bool {
        match self {
            Self::Real(state) => save(rec, Module::Referee, key, time, state),
            Self::StandIn(state) => save(rec, Module::Referee, key, time, state),
        }
    }

    /// Goes on with the state in `message`. False when that is something else than this module's state;
    /// then nothing changes.
    pub fn restore(&mut self, message: &Message<'_>) -> bool {
        match self {
            Self::Real(state) => restore(state, message),
            Self::StandIn(state) => restore(state, message),
        }
    }
}

/// Brings the state of the game up to date, with or without packets.
pub fn obey(state: &mut Referee, input: &referee::Input<'_>, cfg: &Cfg, out: &mut RefereeState) {
    match state {
        Referee::Real(state) => referee::tick(state, input, &cfg.referee, out),
        Referee::StandIn(state) => standin::obey(state, input, cfg, out),
    }
}

/// The state of soccer and nav for one team.
pub enum Ai {
    #[cfg(not(feature = "hot-reload"))]
    Real(linked::Ai),
    /// And the code that goes with it.
    #[cfg(feature = "hot-reload")]
    Real(hot::Ai),
    StandIn(standin::Ai),
}

impl Ai {
    /// [`reset`](Self::reset) it before its first tick, which needs a seed.
    pub fn new(modules: Modules) -> Self {
        match modules {
            #[cfg(not(feature = "hot-reload"))]
            Modules::Real => Self::Real(linked::Ai::new()),
            #[cfg(feature = "hot-reload")]
            Modules::Real => Self::Real(hot::Ai::new(hot::linked())),
            #[cfg(feature = "hot-reload")]
            Modules::Loaded(code) => Self::Real(hot::Ai::new(code.table())),
            Modules::StandIn => Self::StandIn(standin::Ai::default()),
        }
    }

    /// Forgets everything, whatever a panic left of it, and draws its random numbers from `seed`.
    pub fn reset(&mut self, seed: u64) {
        match self {
            Self::Real(ai) => ai.start(seed),
            Self::StandIn(state) => *state = standin::Ai::default(),
        }
    }

    /// Puts the state into a snapshot, once there is one: after the first [`reset`](Self::reset). See
    /// [`Producer::state`] for the rest.
    pub fn save(&self, rec: &mut Producer, team: TeamColor, key: u64, time: Timestamp) -> bool {
        let (soccer, team) = (Module::Soccer as u8, Some(team));
        match self {
            Self::Real(ai) => rec.state(soccer, team, key, time, ai.desc(), |out| ai.save(out)),
            Self::StandIn(ai) => rec.state(soccer, team, key, time, standin::Ai::DESC, |out| ai.write(out)),
        }
    }

    /// Goes on with the state in `message`. False when that is something else than a state of this AI;
    /// then it has to be [`reset`](Self::reset).
    pub fn restore(&mut self, message: &Message<'_>) -> bool {
        match self {
            Self::Real(ai) => ai.restore(message),
            Self::StandIn(ai) => restore(ai, message),
        }
    }
}

/// For a module that has no team.
fn save<T: Record>(rec: &mut Producer, module: Module, key: u64, time: Timestamp, state: &T) -> bool {
    rec.state(module as u8, None, key, time, T::DESC, |out| state.write(out))
}

fn restore<T: Record>(state: &mut T, message: &Message<'_>) -> bool {
    message.read().map(|read| *state = read).is_ok()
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

/// What each robot was there for in a tick of the AI. The robots without a role are not in it.
#[derive(Record, Clone, Copy, PartialEq, Debug, Default)]
#[repr(C)]
pub struct Roles {
    /// Places in a role are in the frame of the commands beside it.
    pub robots: RobotArray<Role>,
}

impl Roles {
    /// Turns the places in the roles by half a turn, as [`Commands::mirror`] does with the commands.
    pub fn mirror(&mut self) {
        for (_, role) in self.robots.iter_mut() {
            // Every role is named, so that a place in a new one cannot be forgotten here.
            match role {
                Role::CircleBall { target, kick: _ } => *target = -*target,
                Role::Runner { slot: _, target, holder: _, receive: _ } => *target = -*target,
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

/// One tick. `commands` comes in empty. Gives the roles behind the commands, which the stand-in does not
/// have.
///
/// `world` and `manual` are turned so that the team attacks +x. Without `play` there is an order to carry
/// out; the arbiter halts the robots that have none, whatever the AI says about them.
///
/// The debug items go to `debug`. Loaded code has to install it on its own side.
pub fn think(
    state: &mut Ai,
    input: &soccer::Input<'_>,
    cfg: &Cfg,
    jobs: &mut Jobs,
    debug: &mut Buffer,
    ctx: Context,
    commands: &mut Commands,
) -> Option<Roles> {
    match state {
        Ai::Real(ai) => {
            let mut out = soccer::Output::default();
            ai.tick(input, &cfg.soccer, jobs, debug, ctx, &mut out);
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
            let _sink = install(debug, ctx);
            standin::think(state, input, cfg, jobs, commands);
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
            Role::Runner { slot: 3, target: place, holder: None, receive: true },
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
            Role::Runner { slot: 3, target: -place, holder: None, receive: true },
            Role::StopWall,
        ];
        assert_eq!(roles, expected);
        turned.mirror();
        assert_eq!(turned, before);
    }
}
