//! Plays: for each game state, the roles the team needs. Required ones first, in order of
//! how the team is built up, then the ones that are only filled when robots are left.

use base::msg::Kick;
use base::{Duration, FixedVec, MAX_ROBOTS, Vec2};

use crate::ctx::{Ctx, Game};
use crate::know::Know;
use crate::role::Role;
use crate::script::Script;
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

    /// Adds a required role. The desired ones come after all of these.
    fn require(&mut self, role: Role) {
        debug_assert_eq!(self.required, self.roles.len());
        self.required += usize::from(self.roles.push(role));
    }

    /// Adds a role that is filled only when a robot is left for it. False when there is no
    /// robot left.
    fn desire(&mut self, role: Role, robots: usize) -> bool {
        self.roles.len() < robots && self.roles.push(role)
    }
}

/// The roles for this tick, for `know.own_count` robots.
///
/// While a play from the playbook is on, it says how many defenders stay back, and its runners come
/// before the markers and supporters. They are not required: the referee does not wait for them.
pub fn formation(ctx: &Ctx<'_>, know: &Know, script: &Script) -> Formation {
    let robots = know.team_size();
    let defending = know.defense.is_defending;
    let defenders = script.play().map_or(2, |play| play.defenders);
    let with = |on_ball: &[Role]| {
        let mut formation = Formation::of(on_ball);
        formation.require(Role::Goalie);
        (1..=defenders).for_each(|slot| formation.require(Role::Defender { slot }));
        for runner in script.roles().iter() {
            formation.desire(*runner, robots);
        }
        formation
    };

    let mut formation = match ctx.game {
        // Nobody may move, or the robots are being worked on: no roles, every robot stands.
        Game::Halt | Game::Timeout { .. } => Formation::default(),
        Game::Running => {
            let attacker = [Role::Attacker { defending, allow_passing: !defending }];
            let mut formation = with(if script.is_passing() { &[] } else { &attacker });
            if defending {
                defend(&mut formation, know, script, robots, true);
            } else {
                support(&mut formation, know, script, robots, false);
            }
            formation
        }
        Game::Stop => {
            let mut formation = with(&[Role::StopWall]);
            if defending && ctx.cfg.mark_in_stop {
                defend(&mut formation, know, script, robots, true);
            } else {
                support(&mut formation, know, script, robots, false);
            }
            formation
        }
        Game::Kickoff { ours: true, ready } => our_kickoff(ctx, know, script, ready, robots),
        Game::Kickoff { ours: false, .. } => {
            let mut formation = with(&[Role::DefenceWall { kickoff: true }]);
            block_kickoff_lanes(&mut formation, ctx, robots);
            support(&mut formation, know, script, robots, true);
            formation
        }
        Game::FreeKick { ours: true } => {
            let best = know.zones.by_offence.first().and_then(|zone| know.zones.all.get(*zone as usize));
            let target = best.map_or(ctx.field.opp_goal(), |zone| zone.best_offence);
            let kick =
                if free_kick_is_due(ctx) { Kick::Chip { distance: FREE_KICK_CHIP } } else { Kick::None };
            let (target, kick) = script.kick().unwrap_or((target, kick));
            let mut formation = with(&[Role::CircleBall { target, kick }]);
            // Without a play the first supporter stands where the chip goes.
            support(&mut formation, know, script, robots, false);
            formation
        }
        Game::FreeKick { ours: false } => {
            let mut formation = with(&[Role::DefenceWall { kickoff: false }]);
            defend(&mut formation, know, script, robots, false);
            formation
        }
        Game::Penalty { ours: true, .. } => {
            let mut formation = Formation::of(&[Role::Goalie, Role::PenaltyKicker]);
            wait_behind_ball(&mut formation, robots, true);
            formation
        }
        Game::Penalty { ours: false, .. } => {
            let mut formation = Formation::of(&[Role::Goalie]);
            wait_behind_ball(&mut formation, robots, false);
            formation
        }
        Game::Placement { ours: true, .. } => {
            let mut formation = with(&[Role::BallPlacer { slot: 1 }, Role::BallPlacer { slot: 2 }]);
            support(&mut formation, know, script, robots, false);
            formation
        }
        Game::Placement { ours: false, .. } => {
            // Their free kick comes next. By the ball and not by the target: once the ball is
            // on its way over the halfway line there is still time to change.
            let mut formation = with(&[Role::StopWall]);
            support(&mut formation, know, script, robots, defending);
            formation
        }
    };
    // The kicker of a restart may not play the ball yet. As our only field robot it is
    // better off defending than waiting for a role it cannot take.
    let nobody_for_the_ball = ctx.game == Game::Running && ctx.restart_kicker.is_some() && robots <= 2;
    if !nobody_for_the_ball {
        make_room_for_the_ball(&mut formation, robots);
    }
    formation
}

/// With too few robots for the required roles, a play that has the ball to play gives up
/// its defenders, the second before the first. A restart that nobody takes is lost anyway,
/// and a team that never goes for the ball in open play cannot score; the goalkeeper stays.
fn make_room_for_the_ball(formation: &mut Formation, robots: usize) {
    let plays_ball = |role: &Role| {
        matches!(
            role,
            Role::Attacker { .. } | Role::CircleBall { .. } | Role::BallPlacer { .. } | Role::PenaltyKicker
        )
    };
    if !formation.roles[..formation.required].iter().any(plays_ball) {
        return;
    }
    for slot in [2, 1] {
        if formation.required <= robots {
            return;
        }
        let defender = |role: &Role| *role == Role::Defender { slot };
        if let Some(index) = formation.roles[..formation.required].iter().position(defender) {
            formation.roles.remove(index);
            formation.required -= 1;
        }
    }
}

/// Fills up with supporters in the best zones, for attack or for defence.
fn support(formation: &mut Formation, know: &Know, script: &Script, robots: usize, defensive: bool) {
    let order = if defensive { &know.zones.by_defence } else { &know.zones.by_offence };
    for zone in order.iter() {
        // Two robots sent to one zone would stand on the same spot. One sent to where a runner or
        // the ball goes would bring an opponent there.
        let taken = formation
            .roles
            .iter()
            .any(|role| matches!(role, Role::Supporter { zone: other, .. } if other == zone))
            || know.zones.all.get(*zone as usize).is_some_and(|zone| script.uses(zone.rect));
        if !taken && !formation.desire(Role::Supporter { zone: *zone, defensive }, robots) {
            break;
        }
    }
}

/// Fills up for a ball in our half: a marker for every dangerous opponent, then, if asked
/// for, one robot left up front for the counter-attack, then supporters in the zones that
/// defend best.
fn defend(formation: &mut Formation, know: &Know, script: &Script, robots: usize, keep_one_forward: bool) {
    for threat in know.threats.iter() {
        if !formation.desire(Role::Mark { opponent: threat.opponent }, robots) {
            return;
        }
    }
    if keep_one_forward && let Some(zone) = know.zones.by_offence.first() {
        formation.desire(Role::Supporter { zone: *zone, defensive: false }, robots);
    }
    support(formation, know, script, robots, true);
}

fn our_kickoff(ctx: &Ctx<'_>, know: &Know, script: &Script, ready: bool, robots: usize) -> Formation {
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
    // Whoever is left must be in our half too, so it needs a place there.
    support(&mut formation, know, script, robots, true);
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

#[cfg(test)]
mod tests {
    use base::msg::GameState;

    use super::*;
    use crate::know;
    use crate::testing::{Scene, US};

    /// The formation for `robots` of ours in `scene`.
    fn formation_of(scene: &Scene, robots: usize) -> Formation {
        let ctx = scene.ctx();
        let know = know::update(&mut know::Memory::default(), &ctx, robots, true);
        formation(&ctx, &know, &Script::new(1))
    }

    fn full_field() -> Scene {
        let mut scene = Scene::new();
        for robot in 0..11 {
            scene.us(robot, -5000.0 + 400.0 * robot as f32, -2000.0 + 350.0 * robot as f32);
            scene.them(robot, 800.0 + 400.0 * robot as f32, 2000.0 - 350.0 * robot as f32);
        }
        scene
    }

    #[test]
    fn no_two_supporters_share_a_zone() {
        let target = Vec2::new(500.0, 500.0);
        let games = [
            GameState::Running,
            GameState::Stop,
            GameState::Kickoff { team: US, ready: false },
            GameState::Kickoff { team: US.opposite(), ready: false },
            GameState::FreeKick { team: US },
            GameState::FreeKick { team: US.opposite() },
            GameState::BallPlacement { team: US, target },
            GameState::BallPlacement { team: US.opposite(), target },
        ];
        for game in games {
            // The ball in either half, since a play may attack with one and defend with the other.
            for ball_x in [-2500.0, 2500.0] {
                let mut scene = full_field();
                scene.ball(Vec2::new(ball_x, 300.0), Vec2::ZERO);
                scene.game(game);
                // More robots than any play has other roles for.
                let formation = formation_of(&scene, 16);
                let zones = formation.roles.iter().filter_map(|role| match role {
                    Role::Supporter { zone, .. } => Some(*zone),
                    _ => None,
                });
                let mut seen = [false; know::zones::MAX_ZONES];
                for zone in zones {
                    assert!(!seen[zone as usize], "{game:?}: two supporters in zone {zone}");
                    seen[zone as usize] = true;
                }
                assert!(seen.iter().any(|seen| *seen), "{game:?}: no supporter at all");
            }
        }
    }

    #[test]
    fn roles_differ_and_the_required_come_first() {
        for robots in 1..=16 {
            let mut scene = full_field();
            scene.game(GameState::Running);
            let formation = formation_of(&scene, robots);
            assert!(formation.required <= formation.roles.len());
            assert!(formation.roles.len() <= robots.max(formation.required));
            for (index, role) in formation.roles.iter().enumerate() {
                let twice = formation.roles.iter().skip(index + 1).any(|other| other.key() == role.key());
                assert!(!twice, "{:?} twice with {robots} robots", role.key());
            }
        }
    }

    #[test]
    fn with_few_robots_the_ball_is_still_played() {
        let games = [
            GameState::Running,
            GameState::Kickoff { team: US, ready: true },
            GameState::FreeKick { team: US },
        ];
        let defenders =
            |required: &[Role]| required.iter().filter(|role| matches!(role, Role::Defender { .. })).count();
        for game in games {
            for robots in 2..=3 {
                let mut scene = full_field();
                scene.game(game);
                let formation = formation_of(&scene, robots);
                let required = &formation.roles[..formation.required];
                let on_ball = |role: &Role| matches!(role, Role::Attacker { .. } | Role::CircleBall { .. });
                assert!(required.iter().any(on_ball), "{game:?} with {robots} robots: {required:?}");
                assert!(required.contains(&Role::Goalie), "{game:?} with {robots} robots: {required:?}");
                // The keeper, the robot on the ball, and a defender only if a robot is left.
                assert_eq!(required.len(), robots, "{game:?}: {required:?}");
                assert_eq!(defenders(required), robots - 2, "{game:?}: {required:?}");
            }
            // With enough robots both defenders are there.
            let mut scene = full_field();
            scene.game(game);
            let formation = formation_of(&scene, 6);
            assert_eq!(defenders(&formation.roles), 2, "{game:?}");
        }

        // The ball is placed by two robots; a keeper and two others do that before anything
        // else.
        let mut scene = full_field();
        scene.game(GameState::BallPlacement { team: US, target: Vec2::new(1000.0, 1000.0) });
        let formation = formation_of(&scene, 3);
        let expected = [Role::BallPlacer { slot: 1 }, Role::BallPlacer { slot: 2 }, Role::Goalie];
        assert_eq!(formation.roles[..formation.required], expected);
    }

    #[test]
    fn supporters_defend_their_ball_placement_in_our_half() {
        for (ball_x, wanted) in [(-2000.0, true), (2000.0, false)] {
            let mut scene = full_field();
            scene.ball(Vec2::new(ball_x, 500.0), Vec2::ZERO);
            let target = Vec2::new(ball_x, -500.0);
            scene.game(GameState::BallPlacement { team: US.opposite(), target });
            let formation = formation_of(&scene, 11);
            let supporters: Vec<bool> = formation
                .roles
                .iter()
                .filter_map(|role| match role {
                    Role::Supporter { defensive, .. } => Some(*defensive),
                    _ => None,
                })
                .collect();
            assert!(!supporters.is_empty());
            assert!(
                supporters.iter().all(|defensive| *defensive == wanted),
                "ball at {ball_x}: {supporters:?}"
            );
        }
    }

    #[test]
    fn a_lone_field_robot_that_took_the_restart_defends() {
        let mut scene = full_field();
        scene.game(GameState::Running);
        scene.restart_kicker = Some(crate::testing::id(1));
        let formation = formation_of(&scene, 2);
        assert!(formation.roles.iter().any(|role| matches!(role, Role::Defender { .. })), "{formation:?}");
        // With a second field robot that one plays the ball.
        let formation = formation_of(&scene, 3);
        let required = &formation.roles[..formation.required];
        assert!(required.iter().any(|role| matches!(role, Role::Attacker { .. })), "{required:?}");
        assert_eq!(required.len(), 3);
    }

    #[test]
    fn a_free_kick_is_taken_without_a_countdown() {
        let kick_of = |scene: &Scene| {
            let formation = formation_of(scene, 8);
            let kicker = formation.roles.iter().find_map(|role| match role {
                Role::CircleBall { kick, .. } => Some(*kick),
                _ => None,
            });
            kicker.expect("our free kick has a kicker")
        };
        let mut scene = full_field();
        scene.game(GameState::FreeKick { team: US });

        // No countdown from the referee: only the time in the state tells.
        scene.world.referee.action_time_left = None;
        scene.world.referee.since = scene.world.time;
        assert_eq!(kick_of(&scene), Kick::None);
        scene.world.referee.since = scene.world.time - FREE_KICK_WAIT - Duration::from_millis(100);
        assert!(matches!(kick_of(&scene), Kick::Chip { .. }));

        // With one, it decides.
        scene.world.referee.action_time_left = Some(Duration::from_secs(4));
        assert_eq!(kick_of(&scene), Kick::None);
        scene.world.referee.action_time_left = Some(Duration::from_secs(1));
        assert!(matches!(kick_of(&scene), Kick::Chip { .. }));
    }

    #[test]
    fn nobody_has_a_role_in_a_halt() {
        let mut scene = full_field();
        scene.game(GameState::Halt);
        assert!(formation_of(&scene, 11).roles.is_empty());
    }
}
