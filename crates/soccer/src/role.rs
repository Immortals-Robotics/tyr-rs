//! Roles: the jobs a play hands out, before it is known which robot does which.
//!
//! A role carries the parameters its tactic needs this tick. Which role it *is*, for
//! stickiness and for keeping a tactic's state, is its [`RoleKey`]: the kind and the slot,
//! never the parameters.

use base::msg::Kick;
use base::{Duration, Record, RobotId, Vec2};

use crate::ctx::{Ctx, Me};
use crate::know::{Know, threats};
use crate::tactics;

#[derive(Record, Clone, Copy, PartialEq, Debug, Default)]
#[repr(u8)]
pub enum Role {
    #[default]
    Goalie,
    /// One of the two robots on the edge of our penalty area. `slot` is 1 or 2.
    Defender {
        slot: u8,
    },
    /// The robot on the ball.
    Attacker {
        /// The ball is in our half: clear it instead of building an attack.
        defending: bool,
        allow_passing: bool,
    },
    /// Stands at the best spot of a zone of the field.
    Supporter {
        /// Index into this tick's zones.
        zone: u8,
        /// Stand where the zone defends best, not where it attacks best.
        defensive: bool,
    },
    Mark {
        opponent: RobotId,
    },
    /// Between the ball and our goal at the distance a stopped game asks for.
    StopWall,
    /// Blocks the shot at their free kick or kickoff.
    DefenceWall {
        kickoff: bool,
    },
    /// Goes round the ball until it is between the ball and `target`, then kicks.
    CircleBall {
        target: Vec2,
        kick: Kick,
    },
    /// One of the two robots that carry the ball to the placement target. `slot` is 1 or 2.
    BallPlacer {
        slot: u8,
    },
    PenaltyKicker,
    /// Waits behind the ball during a penalty kick. `index` counts from 0, `count` is how
    /// many wait.
    PenaltyWaiter {
        index: u8,
        count: u8,
        ours: bool,
    },
    /// Stands at `target`. `slot` tells the waiters of one play apart.
    Waiter {
        slot: u8,
        target: Vec2,
        look_at: Option<Vec2>,
    },
    /// Runs in a play from the playbook. `slot` is the number of the runner in the play.
    Runner {
        slot: u8,
        target: Vec2,
        /// The robot that has set off, which nobody takes over from.
        holder: Option<RobotId>,
        /// The ball is on its way: wait for it at the target and step into its way.
        receive: bool,
    },
}

#[derive(Record, Clone, Copy, PartialEq, Eq, Debug, Default)]
#[repr(u8)]
pub enum RoleKind {
    #[default]
    Goalie,
    Defender,
    Attacker,
    Supporter,
    Mark,
    StopWall,
    DefenceWall,
    CircleBall,
    BallPlacer,
    PenaltyKicker,
    PenaltyWaiter,
    Waiter,
    Runner,
}

/// What makes a role the same role from one tick to the next.
#[derive(Record, Clone, Copy, PartialEq, Eq, Debug, Default)]
#[repr(C)]
pub struct RoleKey {
    pub kind: RoleKind,
    /// The defender or placer slot, the zone, the marked opponent, the waiter's or runner's index.
    pub slot: u8,
}

impl Role {
    pub fn key(&self) -> RoleKey {
        let (kind, slot) = match *self {
            Self::Goalie => (RoleKind::Goalie, 0),
            Self::Defender { slot } => (RoleKind::Defender, slot),
            Self::Attacker { .. } => (RoleKind::Attacker, 0),
            Self::Supporter { zone, .. } => (RoleKind::Supporter, zone),
            Self::Mark { opponent } => (RoleKind::Mark, opponent.get()),
            Self::StopWall => (RoleKind::StopWall, 0),
            Self::DefenceWall { .. } => (RoleKind::DefenceWall, 0),
            Self::CircleBall { .. } => (RoleKind::CircleBall, 0),
            Self::BallPlacer { slot } => (RoleKind::BallPlacer, slot),
            Self::PenaltyKicker => (RoleKind::PenaltyKicker, 0),
            Self::PenaltyWaiter { index, .. } => (RoleKind::PenaltyWaiter, index),
            Self::Waiter { slot, .. } => (RoleKind::Waiter, slot),
            Self::Runner { slot, .. } => (RoleKind::Runner, slot),
        };
        RoleKey { kind, slot }
    }

    /// How much a second of this role's cost weighs against a second of another's.
    pub fn importance(&self) -> f32 {
        match self {
            Self::Goalie | Self::BallPlacer { .. } | Self::PenaltyKicker => 100.0,
            Self::Defender { .. } | Self::PenaltyWaiter { .. } => 10.0,
            Self::Attacker { .. } => 5.0,
            Self::CircleBall { .. } => 1.0,
            Self::StopWall | Self::DefenceWall { .. } => 0.8,
            Self::Mark { .. } => 0.7,
            Self::Supporter { .. } | Self::Waiter { .. } | Self::Runner { .. } => 0.5,
        }
    }

    /// Seconds by which the role is cheaper for the robot that already has it.
    pub fn stickiness(&self, ctx: &Ctx<'_>) -> f32 {
        match self {
            Self::BallPlacer { .. } => ctx.cfg.placer_stickiness.as_secs_f32(),
            _ => ctx.cfg.stickiness.as_secs_f32(),
        }
    }

    /// What it costs to give this role to `me`, in seconds: for most roles the time to get
    /// where the role starts. `None` when the robot cannot take the role at all.
    pub fn cost(&self, ctx: &Ctx<'_>, know: &Know, me: &Me) -> Option<f32> {
        let normal = ctx.cfg.profiles.normal;
        let time_to = |target: Vec2| me.reach_time(target, normal);
        Some(match *self {
            // Only the robot the referee names keeps the goal.
            Self::Goalie => {
                if ctx.our_keeper() == Some(me.id) {
                    0.0
                } else {
                    return None;
                }
            }
            Self::Defender { slot } => time_to(tactics::defender::static_position(ctx, know, slot)),
            Self::Attacker { .. } => {
                // Whoever took the restart may not touch the ball again before another robot
                // has.
                if ctx.restart_kicker == Some(me.id) {
                    return None;
                }
                know.attack.cost(me.id)?
            }
            Self::Supporter { zone, .. } => time_to(know.zones.all.get(zone as usize)?.rect.center()),
            Self::Mark { opponent } => threats::mark_cost(ctx, me, opponent)?,
            Self::StopWall => time_to(tactics::stop_wall_target(ctx)),
            Self::DefenceWall { .. } => time_to(tactics::defence_wall_start(ctx)),
            // A restart is a kick. Which kind is only known once it is due, so the robot
            // should have both.
            Self::CircleBall { .. } | Self::PenaltyKicker => {
                let can_kick = me.caps.flat_kick && (me.caps.chip_kick || *self == Self::PenaltyKicker);
                let penalty = if can_kick { Duration::ZERO } else { ctx.cfg.know.attack.no_kick_penalty };
                time_to(ctx.ball_pos()) + penalty.as_secs_f32()
            }
            Self::BallPlacer { slot } => {
                let mut cost = time_to(tactics::placement::start_position(ctx, slot));
                // Swapping the two placers restarts the placement.
                let other_slot = matches!(
                    ctx.roles[me.id.index()],
                    Some(Self::BallPlacer { slot: previous }) if previous != slot
                );
                if other_slot {
                    cost += 0.6;
                }
                if !me.caps.flat_kick {
                    cost += 10.0;
                }
                cost
            }
            Self::PenaltyWaiter { index, count, ours } => {
                time_to(tactics::penalty_wait_position(ctx, index, count, ours))
            }
            Self::Waiter { target, .. } | Self::Runner { target, holder: None, .. } => time_to(target),
            Self::Runner { holder: Some(holder), .. } => {
                if holder == me.id {
                    0.0
                } else {
                    return None;
                }
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_role_keeps_its_key_when_its_parameters_change() {
        let near = Role::Waiter { slot: 2, target: Vec2::new(100.0, 0.0), look_at: None };
        let far = Role::Waiter { slot: 2, target: Vec2::new(900.0, 50.0), look_at: Some(Vec2::ZERO) };
        assert_eq!(near.key(), far.key());
        let attack = Role::Attacker { defending: false, allow_passing: true };
        let clear = Role::Attacker { defending: true, allow_passing: false };
        assert_eq!(attack.key(), clear.key());

        let id = |robot| RobotId::from_index(robot);
        assert_ne!(Role::Mark { opponent: id(3) }.key(), Role::Mark { opponent: id(4) }.key());
        assert_ne!(Role::Defender { slot: 1 }.key(), Role::Defender { slot: 2 }.key());
        assert_ne!(Role::Defender { slot: 1 }.key(), Role::BallPlacer { slot: 1 }.key());
        assert_ne!(
            Role::Supporter { zone: 5, defensive: false }.key(),
            Role::Supporter { zone: 6, defensive: false }.key()
        );
    }
}
