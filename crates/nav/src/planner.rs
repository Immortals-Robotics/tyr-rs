//! Picks where a robot drives now: straight to its target if the way is clear, else to the
//! best of a set of points around it.

use base::rng::Rng;
use base::{Duration, Record, Vec2};
use config::Config;

use crate::map::Map;
use crate::traj::{Chained, Profile};

#[derive(Config, Clone, PartialEq, Debug)]
pub struct PlannerCfg {
    /// How far ahead a path is checked
    #[config(default = Duration::from_secs(3), range = Duration::from_millis(100)..=Duration::from_secs(10))]
    pub lookahead: Duration,
    /// Number of rings of detour points around the robot
    #[config(default = 3, range = 1..=8)]
    pub rings: u32,
    /// Detour points on each ring
    #[config(default = 16, range = 4..=32)]
    pub points_per_ring: u32,
    /// Radius of the innermost ring, before the random offset
    #[config(default = 50.0, unit = "mm", range = 0.0..=2000.0, step = 10.0)]
    pub min_radius: f32,
    /// Distance from one ring to the next, and the size of the random offset of all rings
    #[config(default = 1000.0, unit = "mm", range = 10.0..=5000.0, step = 10.0)]
    pub ring_step: f32,
    /// Time between the points along the way to a detour point from which the rest of the
    /// way to the target is tried
    #[config(default = Duration::from_millis(200), range = Duration::from_millis(10)..=Duration::from_secs(2))]
    pub chain_step: Duration,
    /// Room to leave to the obstacles when a robot that starts inside one picks where to
    /// get out
    #[config(default = 100.0, unit = "mm", range = 0.0..=1000.0, step = 10.0)]
    pub escape_margin: f32,
    pub nearest_free: NearestFreeCfg,
}

/// The search for a free point near a blocked one.
#[derive(Config, Clone, PartialEq, Debug)]
pub struct NearestFreeCfg {
    /// A free point this close to the blocked one ends the search
    #[config(default = 50.0, unit = "mm", range = 0.0..=1000.0, step = 5.0)]
    pub accept_distance: f32,
    /// Distance between the rings that are searched
    #[config(default = 120.0, unit = "mm", range = 10.0..=1000.0, step = 5.0)]
    pub ring_spacing: f32,
    /// Random points tried after the rings to find a closer one
    #[config(default = 1000, range = 0..=10000)]
    pub random_samples: u32,
}

/// What the planner remembers about one robot between ticks.
#[derive(Record, Clone, Copy, PartialEq, Debug)]
#[repr(C)]
pub struct Memory {
    /// The detour point of the last plan, which is kept while nothing clearly better turns
    /// up, so the robot does not switch sides in front of an obstacle.
    pub waypoint: Option<Vec2>,
    /// The last free point found for a blocked one.
    pub nearest_free: Option<Vec2>,
    pub rng: Rng,
}

impl Memory {
    pub fn new(rng: Rng) -> Self {
        Self { waypoint: None, nearest_free: None, rng }
    }
}

/// How much work a plan took.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Stats {
    /// Trajectories computed.
    pub trajectories: u32,
    /// Paths checked against the map.
    pub traces: u32,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Plan {
    /// Where to drive now.
    pub waypoint: Vec2,
    /// The way to the target through the waypoint, when it is not straight.
    pub detour: Option<Chained>,
    pub stats: Stats,
}

/// Where a robot at `start`, last commanded `velocity`, drives now to get to `target`.
pub fn plan(
    map: &Map,
    memory: &mut Memory,
    start: Vec2,
    velocity: Vec2,
    target: Vec2,
    profile: Profile,
    cfg: &PlannerCfg,
) -> Plan {
    let _ = (map, memory, start, velocity, profile, cfg);
    Plan { waypoint: target, detour: None, stats: Stats::default() }
}
