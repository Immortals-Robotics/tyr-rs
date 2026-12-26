//! Tactics: what a robot does to fill its role, tick after tick. A tactic picks one skill per
//! tick. The ones that go through phases keep their phase in a [`Tactic`], which lives as
//! long as the robot keeps the same role.

pub mod attacker;
pub mod circle_ball;
pub mod defender;
pub mod goalie;
pub mod penalty_kick;
pub mod placement;

use base::{Angle, Record, Vec2};
use config::Config as ConfigDerive;
use nav::BallKeepOut;

use crate::ctx::{Ctx, Game, Me};
use crate::know::Know;
use crate::order::Order;
use crate::role::Role;
use crate::{script, skills};

#[derive(ConfigDerive, Clone, Copy, PartialEq, Debug)]
pub struct Cfg {
    /// Distance from the ball of the robot that stands between it and our goal while the
    /// game is stopped. The rules ask for 500 mm between the ball and the robot's edge
    #[config(default = 650.0, unit = "mm", range = 590.0..=2000.0, step = 10.0)]
    pub stop_distance: f32,
    /// How far a marking robot stands from its opponent, centre to centre
    #[config(default = 220.0, unit = "mm", range = 180.0..=1000.0, step = 10.0)]
    pub mark_distance: f32,
    /// A marking robot guards the goal, not the pass, while its opponent is closer to our
    /// goal than this
    #[config(default = 2500.0, unit = "mm", range = 0.0..=9000.0, step = 100.0)]
    pub mark_goal_distance: f32,
    /// How far behind the ball the robots that are not part of a penalty kick wait. The
    /// rules ask for 1 m
    #[config(default = 1200.0, unit = "mm", range = 1090.0..=4000.0, step = 10.0)]
    pub penalty_wait_behind: f32,
    /// The most the waiting robots are apart during a penalty kick
    #[config(default = 800.0, unit = "mm", range = 200.0..=2000.0, step = 10.0)]
    pub penalty_wait_spacing: f32,
    pub goalie: goalie::Cfg,
    pub defender: defender::Cfg,
    pub circle_ball: circle_ball::Cfg,
    pub placement: placement::Cfg,
    pub penalty_kick: penalty_kick::Cfg,
}

/// What the robots of a team remember together: the decisions that two of them have to agree
/// on. [`update`] makes them once per tick, so no robot can act on another answer than its
/// partner, whatever happened to either of them a moment ago.
#[derive(Record, Clone, Copy, PartialEq, Debug, Default)]
#[repr(C)]
pub struct Team {
    pub defenders: defender::State,
    pub placement: placement::State,
}

/// Once per tick, before the robots' own ticks.
pub fn update(ctx: &Ctx<'_>, know: &Know, team: &mut Team) {
    defender::update(ctx, know, &mut team.defenders);
    placement::update(ctx, &mut team.placement);
}

/// What a robot's tactic remembers. Reset whenever the robot gets another role.
#[derive(Record, Clone, Copy, PartialEq, Debug, Default)]
#[repr(u8)]
pub enum Tactic {
    /// A role whose tactic remembers nothing, or no role.
    #[default]
    None,
    Goalie(goalie::State),
    Attacker(attacker::State),
    CircleBall(circle_ball::State),
    PenaltyKicker(penalty_kick::State),
}

impl Tactic {
    /// A fresh tactic for a robot that has just been given `role`.
    pub fn start(role: &Role) -> Self {
        match role {
            Role::Goalie => Self::Goalie(Default::default()),
            Role::Attacker { .. } => Self::Attacker(Default::default()),
            Role::CircleBall { .. } => Self::CircleBall(Default::default()),
            Role::PenaltyKicker => Self::PenaltyKicker(Default::default()),
            Role::Defender { .. }
            | Role::BallPlacer { .. }
            | Role::Supporter { .. }
            | Role::Mark { .. }
            | Role::StopWall
            | Role::DefenceWall { .. }
            | Role::PenaltyWaiter { .. }
            | Role::Waiter { .. }
            | Role::Runner { .. } => Self::None,
        }
    }
}

/// One tick of `me` playing `role`.
pub fn tick(
    ctx: &Ctx<'_>,
    know: &Know,
    team: &mut Team,
    me: &Me,
    role: &Role,
    tactic: &mut Tactic,
    order: &mut Order,
) {
    let normal = ctx.cfg.profiles.normal;
    match (*role, tactic) {
        (Role::Goalie, Tactic::Goalie(state)) => goalie::tick(ctx, know, me, state, order),
        (Role::Defender { slot }, _) => defender::tick(ctx, know, me, slot, &team.defenders, order),
        (Role::Attacker { defending, allow_passing }, Tactic::Attacker(state)) => {
            attacker::tick(ctx, know, me, defending, allow_passing, state, order)
        }
        (Role::CircleBall { target, kick }, Tactic::CircleBall(state)) => {
            // The robot ends up behind the ball as seen from the target.
            let away_from = Angle::from_vec(ctx.ball_pos() - target);
            if ctx.game == (Game::Kickoff { ours: true, ready: false }) {
                return wait_for_kickoff(ctx, me, away_from, order);
            }
            let kick = if ctx.game.can_kick_ball() { kick } else { base::msg::Kick::None };
            circle_ball::tick(ctx, me, away_from, kick, state, order);
        }
        (Role::BallPlacer { slot }, _) => placement::tick(ctx, me, slot, &mut team.placement, order),
        (Role::PenaltyKicker, Tactic::PenaltyKicker(state)) => penalty_kick::tick(ctx, me, state, order),
        (Role::Supporter { zone, defensive }, _) => {
            // The zones of a tick that has none are gone: stay.
            let Some(zone) = know.zones.all.get(zone as usize) else { return };
            let target = if defensive { zone.best_defence } else { zone.best_offence };
            order.look_at(me, ctx.ball_pos());
            skills::go_to_point(target, normal, order);
        }
        (Role::Waiter { target, look_at, .. }, _) => {
            order.look_at(me, look_at.unwrap_or(ctx.ball_pos()));
            skills::go_to_point(target, normal, order);
        }
        (Role::Runner { target, receive, .. }, _) => script::tick(ctx, me, target, receive, order),
        (Role::StopWall, _) => {
            order.look_at(me, ctx.ball_pos());
            skills::go_to_point(stop_wall_target(ctx), ctx.cfg.profiles.calm, order);
        }
        (Role::DefenceWall { kickoff }, _) => skills::defend::defence_wall(ctx, me, kickoff, order),
        (Role::Mark { opponent }, _) => mark(ctx, me, opponent, order),
        (Role::PenaltyWaiter { index, count, ours }, _) => {
            order.look_at(me, ctx.field.opp_goal());
            let wait = skills::go_to_point(penalty_wait_position(ctx, index, count, ours), normal, order);
            wait.ball = BallKeepOut::Full;
        }
        // The state belongs to another role: `Tactic::start` was not called for this one.
        // Standing still for a tick is the safe answer.
        (Role::Goalie | Role::Attacker { .. } | Role::CircleBall { .. } | Role::PenaltyKicker, _) => {
            record::log::error!("robot {}: its tactic state does not match its role", me.id)
        }
    }
}

/// Guard the pass or guard the shot, whichever the opponent is more dangerous with.
fn mark(ctx: &Ctx<'_>, me: &Me, opponent: base::RobotId, order: &mut Order) {
    let cfg = &ctx.cfg.tactics;
    let Some(robot) = ctx.opp().get(opponent) else {
        // The opponent left the field. The role goes away next tick.
        return;
    };
    let goal = ctx.field.own_goal();
    let to_ball = (ctx.ball_pos() - robot.position).normalize_or_zero();
    let to_goal = (goal - robot.position).normalize_or_zero();
    // An opponent that can turn the ball towards our goal in one touch, or is close to it,
    // is kept from shooting. Any other is kept from getting the ball.
    if to_ball.dot(to_goal) > 0.0 || robot.position.distance(goal) < cfg.mark_goal_distance {
        skills::defend::mark_to_goal(ctx, me, opponent, cfg.mark_distance, order);
    } else {
        skills::defend::mark_to_ball(ctx, me, opponent, cfg.mark_distance, order);
    }
}

/// Where the stop wall stands: on the way from the ball to our goal.
pub fn stop_wall_target(ctx: &Ctx<'_>) -> Vec2 {
    toward(ctx.ball_pos(), ctx.field.own_goal(), ctx.cfg.tactics.stop_distance)
}

/// Roughly where the defence wall stands, for the cost of the role.
pub fn defence_wall_start(ctx: &Ctx<'_>) -> Vec2 {
    toward(ctx.ball_pos(), ctx.field.own_goal(), ctx.cfg.skills.defend.wall_distance + ctx.robot_radius())
}

/// The point `distance` mm from `from` on the way to `to`. `from` itself when the two
/// coincide.
pub fn toward(from: Vec2, to: Vec2, distance: f32) -> Vec2 {
    from + (to - from).normalize_or_zero() * distance
}

/// Where waiter `index` of `count` stands during a penalty kick: on a line across the field
/// behind the ball, which for their kick is the side away from our goal.
pub fn penalty_wait_position(ctx: &Ctx<'_>, index: u8, count: u8, ours: bool) -> Vec2 {
    let cfg = &ctx.cfg.tactics;
    let field = ctx.field;
    // We shoot towards +x and they towards -x, so "behind the ball" has the other sign.
    let behind = if ours { -1.0 } else { 1.0 };
    let reach = field.half_length() - field.robot_radius;
    let x = (ctx.ball_pos().x + behind * cfg.penalty_wait_behind).clamp(-reach, reach);

    let usable = 2.0 * (field.half_width() - 2.0 * field.robot_radius);
    let gaps = count.saturating_sub(1).max(1) as f32;
    let spacing = cfg.penalty_wait_spacing.min(usable / gaps);
    let y = (index as f32 - (count.max(1) - 1) as f32 / 2.0) * spacing;
    Vec2::new(x, y)
}

/// Our kicker before the whistle. The rules let it into the whole centre circle, but the game
/// controller does not go on by itself before every robot, the kicker too, is in its own half.
///
/// It stands off the ball, on the side it will kick from, so that it is there soon and touches
/// nothing before.
fn wait_for_kickoff(ctx: &Ctx<'_>, me: &Me, away_from: Angle, order: &mut Order) {
    /// From the ball to the robot's centre, mm.
    const DISTANCE: f32 = 300.0;
    /// From the ball to the robot's hull on the way there, mm.
    const ROOM: f32 = 130.0;
    order.look_at(me, ctx.ball_pos());
    let spot = ctx.ball_pos() + away_from.to_vec() * DISTANCE;
    let drive = skills::go_to_point(spot, ctx.cfg.profiles.normal, order);
    drive.ball = BallKeepOut::AtLeast { radius: ROOM };
    keep_in_own_half(ctx, drive);
}

/// Keeps a robot on our side of the halfway line, and far enough from it that the game
/// controller, which sees it through the cameras, agrees.
pub fn keep_in_own_half(ctx: &Ctx<'_>, drive: &mut nav::Move) {
    /// Between the robot's hull and the line, mm: more than vision is off by.
    const ROOM: f32 = 50.0;
    drive.avoid_opp_half = true;
    drive.target.x = drive.target.x.min(-ctx.robot_radius() - ROOM);
}

#[cfg(test)]
mod tests {
    use base::msg::{GameState, PenaltyPhase};

    use super::*;
    use crate::know;
    use crate::testing::{Scene, US};

    #[test]
    fn penalty_waiters_stand_behind_the_ball_on_the_field() {
        for ours in [true, false] {
            // Up to a whole team less the keeper, also on the narrow field.
            for field in [base::field::FieldGeometry::DIVISION_A, base::field::FieldGeometry::DIVISION_B] {
                let mut scene = Scene::new();
                scene.world.field = field;
                let team = if ours { US } else { US.opposite() };
                scene.game(GameState::Penalty { team, phase: PenaltyPhase::Prepare });
                // The mark is in front of the goal that is shot at.
                let shot_at = if ours { field.opp_goal() } else { field.own_goal() };
                let ball = shot_at * 0.3;
                scene.ball(ball, Vec2::ZERO);
                let ctx = scene.ctx();
                for count in 1..=15_u8 {
                    let places: [Vec2; 15] =
                        core::array::from_fn(|index| penalty_wait_position(&ctx, index as u8, count, ours));
                    let places = &places[..count as usize];
                    for place in places {
                        assert!(field.playing_area(-field.robot_radius).contains(*place), "{place}");
                        // 1 m behind the ball as seen from the goal, to the robot's edge.
                        let behind = (ball - *place).dot((shot_at - ball).normalize());
                        assert!(
                            behind - field.robot_radius >= 1000.0,
                            "ours {ours}: {place} with the ball at {ball}"
                        );
                    }
                    for (index, place) in places.iter().enumerate() {
                        for other in &places[index + 1..] {
                            assert!(
                                place.distance(*other) > 2.0 * field.robot_radius,
                                "{count} robots overlap"
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn a_defensive_supporter_goes_to_the_defence_point() {
        let mut scene = Scene::new();
        scene.us(1, 0.0, 0.0);
        let ctx = scene.ctx();
        let mut know = know::update(&mut know::Memory::default(), &ctx, 1, true);
        // Two points that cannot be mistaken for each other.
        let zone = 5;
        know.zones.all[zone].best_offence = Vec2::new(1000.0, 500.0);
        know.zones.all[zone].best_defence = Vec2::new(-1000.0, -500.0);
        let me = scene.me(1);
        for defensive in [true, false] {
            let role = Role::Supporter { zone: zone as u8, defensive };
            let mut order = Order::new(&me);
            tick(&ctx, &know, &mut Team::default(), &me, &role, &mut Tactic::start(&role), &mut order);
            let wanted =
                if defensive { know.zones.all[zone].best_defence } else { know.zones.all[zone].best_offence };
            assert_eq!(order.target(), Some(wanted));
        }
    }

    #[test]
    fn the_stop_wall_keeps_the_stop_distance() {
        let mut scene = Scene::new();
        scene.game(GameState::Stop);
        for ball in [Vec2::new(2000.0, 1500.0), Vec2::new(-4000.0, -2500.0), Vec2::ZERO] {
            scene.ball(ball, Vec2::ZERO);
            let ctx = scene.ctx();
            let wall = stop_wall_target(&ctx);
            assert!(wall.distance(ball) - ctx.robot_radius() >= 500.0);
            // Between the ball and our goal.
            assert!(wall.distance(ctx.field.own_goal()) < ball.distance(ctx.field.own_goal()));
        }
    }
}
