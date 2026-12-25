//! The field cut into a grid of zones, each scored for attack and for defence. Robots with
//! nothing more urgent to do stand at the best point of a zone.

use base::geom::Rect;
use base::{FixedVec, Record, Vec2};
use config::Config as ConfigDerive;

use crate::ctx::Ctx;

/// The most zones the grid can have.
pub const MAX_ZONES: usize = 64;

#[derive(ConfigDerive, Clone, PartialEq, Debug)]
pub struct Cfg {}

#[derive(Record, Clone, Copy, PartialEq, Debug, Default)]
#[repr(C)]
pub struct Zone {
    pub rect: Rect,
    /// Where in the zone a robot defends best.
    pub best_defence: Vec2,
    /// Where in the zone a robot is most useful to an attack.
    pub best_offence: Vec2,
    pub score_defence: f32,
    pub score_offence: f32,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Zones {
    pub all: FixedVec<Zone, MAX_ZONES>,
    /// Indices into `all`, the best zone for an attack first.
    pub by_offence: FixedVec<u8, MAX_ZONES>,
    /// Indices into `all`, the best zone for defence first.
    pub by_defence: FixedVec<u8, MAX_ZONES>,
}

pub fn update(_ctx: &Ctx<'_>) -> Zones {
    Zones::default()
}
