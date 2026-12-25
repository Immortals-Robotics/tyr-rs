//! Plays: for each game state, the roles the team needs. Required ones first, in order of
//! how the team is built up, then the ones that are only filled when robots are left.

use base::msg::{Kick, PenaltyPhase};
use base::{Duration, FixedVec, MAX_ROBOTS, Vec2};

use crate::ctx::{Ctx, Game};
use crate::know::Know;
use crate::role::Role;
use crate::tactics::toward;

/// What our kickoff is passed with, mm/s.
const KICKOFF_PASS_SPEED: f32 = 3000.0;
/// How far the free kick is chipped: just over the wall, for a team mate to run on to.
const FREE_KICK_CHIP: f32 = 640.0;
/// The free kick is taken when this little of its time is left. Until then the team gets
/// into place.
const FREE_KICK_LATEST: Duration = Duration::from_secs(2);
/// When the referee does not say how much time is left, the free kick is taken this long
/// after it was given.
const FREE_KICK_WAIT: Duration = Duration::from_secs(3);

/// The roles of one tick. The first `required` of them are required.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Formation {
    pub roles: FixedVec<Role, MAX_ROBOTS>,
    pub required: usize,
}

impl Formation {
    fn of(required: &[Role]) -> Self {
        let mut formation = Self::default();
        formation.required = formation.roles.extend_from_slice(required);
        formation
    }

    /// Adds a role that is filled only when a robot is left for it. False when there is no
    /// robot left.
    fn desire(&mut self, role: Role, robots: usize) -> bool {
        self.roles.len() < robots && self.roles.push(role)
    }
}

/// The roles for this tick, for `know.own_count` robots.
pub fn formation(ctx: &Ctx<'_>, know: &Know) -> Formation {
    let robots = know.own_count;
    let defending = know.defense.is_defending;
    let goal_and_defenders = [Role::Goalie, Role::Defender { slot: 1 }, Role::Defender { slot: 2 }];
    let with = |fourth: Role| {
        Formation::of(&[goal_and_defenders[0], goal_and_defenders[1], goal_and_defenders[2], fourth])
    };

    match ctx.game {
        // Nobody may move, or the robots are being worked on: no roles, every robot stands.
        Game::Halt | Game::Timeout { .. } => Formation::default(),
        Game::Running => {
            let mut formation = with(Role::Attacker { defending, allow_passing: !defending });
            if defending {
                defend(&mut formation, know, robots, true);
            } else {
                support(&mut formation, know, robots, false);
            }
            formation
        }
        Game::Stop => {
            let mut formation = with(Role::StopWall);
            if defending && ctx.cfg.mark_in_stop {
                defend(&mut formation, know, robots, true);
            } else {
                support(&mut formation, know, robots, false);
            }
            formation
        }
        Game::Kickoff { ours: true, ready } => our_kickoff(ctx, ready, robots),
        Game::Kickoff { ours: false, .. } => {
            let mut formation = with(Role::DefenceWall { kickoff: true });
            block_kickoff_lanes(&mut formation, ctx, robots);
            support(&mut formation, know, robots, true);
            formation
        }
        Game::FreeKick { ours: true } => {
            let best = know.zones.by_offence.first().and_then(|zone| know.zones.all.get(*zone as usize));
            let target = best.map_or(ctx.field.opp_goal(), |zone| zone.best_offence);
            let kick =
                if free_kick_is_due(ctx) { Kick::Chip { distance: FREE_KICK_CHIP } } else { Kick::None };
            let mut formation = with(Role::CircleBall { target, kick });
            // The first supporter stands where the chip goes.
            support(&mut formation, know, robots, false);
            formation
        }
        Game::FreeKick { ours: false } => {
            let mut formation = with(Role::DefenceWall { kickoff: false });
            defend(&mut formation, know, robots, false);
            formation
        }
        Game::Penalty { ours: true, .. } => {
            let mut formation = Formation::of(&[Role::Goalie, Role::PenaltyKicker]);
            wait_behind_ball(&mut formation, robots, true);
            formation
        }
        Game::Penalty { ours: false, phase } => {
            let _: PenaltyPhase = phase;
            let mut formation = Formation::of(&[Role::Goalie]);
            wait_behind_ball(&mut formation, robots, false);
            formation
        }
        Game::Placement { ours: true, .. } => {
            let mut formation = Formation::of(&[
                Role::BallPlacer { slot: 1 },
                Role::BallPlacer { slot: 2 },
                Role::Goalie,
                Role::Defender { slot: 1 },
                Role::Defender { slot: 2 },
            ]);
            support(&mut formation, know, robots, false);
            formation
        }
        Game::Placement { ours: false, .. } => {
            let mut formation = with(Role::StopWall);
            support(&mut formation, know, robots, false);
            formation
        }
    }
}

/// Fills up with supporters in the best zones, for attack or for defence.
fn support(formation: &mut Formation, know: &Know, robots: usize, defensive: bool) {
    let order = if defensive { &know.zones.by_defence } else { &know.zones.by_offence };
    for zone in order.iter() {
        // Two robots sent to one zone would stand on the same spot.
        let taken = formation
            .roles
            .iter()
            .any(|role| matches!(role, Role::Supporter { zone: other, .. } if other == zone));
        if !taken && !formation.desire(Role::Supporter { zone: *zone, defensive }, robots) {
            break;
        }
    }
}

/// Fills up for a ball in our half: a marker for every dangerous opponent, then, if asked
/// for, one robot left up front for the counter-attack, then supporters in the zones that
/// defend best.
fn defend(formation: &mut Formation, know: &Know, robots: usize, keep_one_forward: bool) {
    for threat in know.threats.iter() {
        if !formation.desire(Role::Mark { opponent: threat.opponent }, robots) {
            return;
        }
    }
    if keep_one_forward && let Some(zone) = know.zones.by_offence.first() {
        formation.desire(Role::Supporter { zone: *zone, defensive: false }, robots);
    }
    support(formation, know, robots, true);
}

fn our_kickoff(ctx: &Ctx<'_>, ready: bool, robots: usize) -> Formation {
    let ball = ctx.ball_pos();
    let goal = ctx.field.own_goal();
    // Two receivers just behind the halfway line near the touch lines, two straight behind
    // the ball.
    let wing = ctx.field.half_width() - 300.0;
    let waiters = [
        Vec2::new(ball.x - 150.0, wing),
        Vec2::new(ball.x - 150.0, -wing),
        toward(ball, goal, 1000.0),
        toward(ball, goal, 2000.0),
    ];
    let kick = if ready { Kick::Flat { speed: KICKOFF_PASS_SPEED } } else { Kick::None };
    let mut formation = Formation::of(&[
        Role::Goalie,
        Role::Defender { slot: 1 },
        Role::Defender { slot: 2 },
        Role::CircleBall { target: waiters[0], kick },
    ]);
    for (slot, target) in waiters.into_iter().enumerate() {
        formation.desire(Role::Waiter { slot: slot as u8, target, look_at: None }, robots);
    }
    formation
}

/// At their kickoff, an opponent near the halfway line and out on a wing is whom the ball is
/// passed to. One of ours stands on its way to our goal, on each wing.
fn block_kickoff_lanes(formation: &mut Formation, ctx: &Ctx<'_>, robots: usize) {
    const MAX_X: f32 = 1500.0;
    const MIN_Y: f32 = 600.0;
    let goal = ctx.field.own_goal();
    // By wing: -y, then +y. The last such opponent on a wing decides.
    let mut lanes: [Option<Vec2>; 2] = [None; 2];
    for (_, opponent) in ctx.opp().iter() {
        let position = opponent.position;
        if position.x.abs() >= MAX_X || position.y.abs() <= MIN_Y {
            continue;
        }
        let distance = (position.x.abs() + 140.0) * 2.5;
        lanes[usize::from(position.y > 0.0)] = Some(toward(position, goal, distance));
    }
    for (slot, target) in lanes.into_iter().enumerate() {
        if let Some(target) = target {
            let look_at = Some(ctx.field.opp_goal());
            formation.desire(Role::Waiter { slot: slot as u8, target, look_at }, robots);
        }
    }
}

fn wait_behind_ball(formation: &mut Formation, robots: usize, ours: bool) {
    let count = robots.saturating_sub(formation.roles.len()).min(MAX_ROBOTS) as u8;
    for index in 0..count {
        formation.desire(Role::PenaltyWaiter { index, count, ours }, robots);
    }
}

/// Whether it is time to take our free kick.
fn free_kick_is_due(ctx: &Ctx<'_>) -> bool {
    match ctx.world.referee.action_time_left {
        Some(left) => left < FREE_KICK_LATEST,
        None => ctx.game_elapsed() > FREE_KICK_WAIT,
    }
}
