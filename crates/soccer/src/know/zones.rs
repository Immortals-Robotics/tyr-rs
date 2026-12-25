//! The field cut into a grid of zones, each scored for attack and for defence. Robots with
//! nothing more urgent to do stand at the best point of a zone.

use base::geom::Rect;
use base::{FixedVec, Record, Vec2};
use config::Config as ConfigDerive;
use record::{Color, Style, draw};

use crate::ctx::{Ctx, Game};
use crate::know::threats::shot_score;
use crate::role::Role;

/// The most zones the grid can have.
pub const MAX_ZONES: usize = 64;

/// A zone with more of our robots in it than this, supporters aside, needs no supporter.
const CROWD: usize = 2;
/// A robot that defends a zone from closer to the ball than this is in the attacker's way.
const MIN_BALL_DISTANCE: f32 = 400.0;

#[derive(ConfigDerive, Clone, Copy, PartialEq, Debug)]
pub struct Cfg {
    /// Zones from goal line to goal line
    #[config(default = 6, range = 1..=8, step = 1)]
    pub columns: u8,
    /// Zones from touch line to touch line
    #[config(default = 4, range = 1..=8, step = 1)]
    pub rows: u8,
}

/// The scores go from 0 to 1. A negative one means that the zone is not to be used, and its
/// best point then says nothing.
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
    /// Column by column from our goal line, each from -y to +y.
    pub all: FixedVec<Zone, MAX_ZONES>,
    /// Indices into `all`, the best zone for an attack first. Without the ones not to be used.
    pub by_offence: FixedVec<u8, MAX_ZONES>,
    /// Indices into `all`, the best zone for defence first. Without the ones not to be used.
    pub by_defence: FixedVec<u8, MAX_ZONES>,
}

pub fn update(ctx: &Ctx<'_>) -> Zones {
    let cfg = &ctx.cfg.know.zones;
    let grid = [cfg.columns, cfg.rows].map(usize::from);
    let field = ctx.field.playing_area(0.0);
    // From the same product on both sides of an edge, so that neighbours share it exactly.
    let corner = |column: usize, row: usize| {
        let share = Vec2::new(column as f32 / grid[0] as f32, row as f32 / grid[1] as f32);
        field.min + field.size() * share
    };
    let mut zones = Zones::default();
    for column in 0..grid[0] {
        for row in 0..grid[1] {
            let rect = Rect { min: corner(column, row), max: corner(column + 1, row + 1) };
            let zone = scored(ctx, rect);
            // The ranges of the config keep the grid within what fits.
            if zones.all.push(zone) {
                show(&zone);
            }
        }
    }
    zones.by_offence = order(&zones.all, |zone| zone.score_offence);
    zones.by_defence = order(&zones.all, |zone| zone.score_defence);
    zones
}

/// Indices of the zones that can be used, highest score first and then lowest index.
fn order(all: &[Zone], score: impl Fn(&Zone) -> f32) -> FixedVec<u8, MAX_ZONES> {
    let usable = (0..all.len()).filter(|zone| score(&all[*zone]) >= 0.0);
    let mut order: FixedVec<u8, MAX_ZONES> = usable.map(|zone| zone as u8).collect();
    order.as_mut_slice().sort_unstable_by(|a, b| {
        score(&all[*b as usize]).total_cmp(&score(&all[*a as usize])).then(a.cmp(b))
    });
    order
}

/// Both best points are the centre of the zone, which keeps the robots of neighbouring zones
/// apart.
fn scored(ctx: &Ctx<'_>, rect: Rect) -> Zone {
    let ball = ctx.ball_pos();
    let center = rect.center();
    let zone = |defence: f32, offence: f32| Zone {
        rect,
        best_defence: center,
        best_offence: center,
        score_defence: defence,
        score_offence: offence,
    };

    let radius = ctx.robot_radius();
    let in_penalty_area = ctx.field.own_penalty_area(radius, 0.0).contains(center)
        || ctx.field.opp_penalty_area(radius, 0.0).contains(center);
    // Until the ball is kicked off, everyone stays in their own half.
    let over_halfway = matches!(ctx.game, Game::Kickoff { .. }) && center.x > -radius;
    if in_penalty_area || over_halfway {
        return zone(-1.0, -1.0);
    }
    // Supporters do not count: one that made its own zone crowded by arriving would be sent
    // away again, and come back, for ever.
    let supports = |id: base::RobotId| matches!(ctx.roles[id.index()], Some(Role::Supporter { .. }));
    let inside =
        ctx.own().iter().filter(|(id, robot)| rect.contains(robot.position) && !supports(*id)).count();
    if rect.contains(ball) || inside > CROWD {
        return zone(0.0, 0.0);
    }

    // Defence keeps the opponents from where they would shoot well.
    let defence = if center.distance(ball) < MIN_BALL_DISTANCE {
        -1.0
    } else {
        shot_score(ball, center, ctx.field.own_goal_posts())
    };
    let offence =
        if blocks_shot(ctx, center) { 0.0 } else { shot_score(ball, center, ctx.field.opp_goal_posts()) };
    zone(defence, offence)
}

/// A robot at `point` stands between the ball and the opponent's goal.
fn blocks_shot(ctx: &Ctx<'_>, point: Vec2) -> bool {
    let ball = ctx.ball_pos();
    let to_point = point - ball;
    let to_goal_line = ctx.field.half_length() - ball.x;
    if to_point.x <= 0.0 || to_goal_line <= 0.0 {
        return false;
    }
    let y = ball.y + to_point.y * to_goal_line / to_point.x;
    y.abs() < ctx.field.goal_width / 2.0
}

fn show(zone: &Zone) {
    let (score, color) = if zone.score_offence > zone.score_defence {
        (zone.score_offence, Color::RED)
    } else {
        (zone.score_defence, Color::BLUE)
    };
    if score > 0.0 {
        draw::rectangle(zone.rect.min, zone.rect.max, Style::filled(color.with_alpha(score / 2.0)));
    }
}

#[cfg(test)]
mod tests {
    use base::msg::GameState;
    use base::rng::Rng;
    use testkit::{assert_close, for_seeds};

    use super::*;
    use crate::testing::{Scene, THEM};

    fn random_scene(rng: &mut Rng) -> Scene {
        let mut scene = Scene::new();
        scene.cfg.know.zones = Cfg { columns: 1 + rng.below(8) as u8, rows: 1 + rng.below(8) as u8 };
        if rng.below(2) == 0 {
            scene.world.field = base::field::FieldGeometry::DIVISION_B;
        }
        let Rect { min, max } = scene.world.field.playing_area(0.0);
        scene.ball(rng.in_rect(min, max), Vec2::ZERO);
        for robot in 0..8 {
            let at = rng.in_rect(min, max);
            scene.us(robot, at.x, at.y);
        }
        if rng.below(4) == 0 {
            scene.game(GameState::Kickoff { team: THEM, ready: false });
        }
        scene
    }

    #[test]
    fn the_grid_covers_the_field_once_and_its_points_are_allowed() {
        for_seeds(200, |seed| {
            let mut rng = Rng::new(seed);
            let scene = random_scene(&mut rng);
            let (ctx, zones) = (scene.ctx(), update(&scene.ctx()));
            let grid = &scene.cfg.know.zones;
            assert_eq!(zones.all.len(), usize::from(grid.columns) * usize::from(grid.rows));
            let field = ctx.field.playing_area(0.0);
            for _ in 0..100 {
                let point = rng.in_rect(field.min, field.max);
                // A point on a shared edge is in both.
                let near_edge = zones.all.iter().any(|zone| zone.rect.distance(point).abs() < 0.1);
                let holders = zones.all.iter().filter(|zone| zone.rect.contains(point)).count();
                assert!(near_edge || holders == 1, "seed {seed}: {point} is in {holders} zones");
            }
            let offered = |order: &FixedVec<u8, MAX_ZONES>, point: fn(&Zone) -> Vec2| {
                for index in order.iter() {
                    let zone = &zones.all[usize::from(*index)];
                    let point = point(zone);
                    assert!(zone.rect.contains(point) && field.contains(point), "seed {seed}: {point}");
                    let own = ctx.field.own_penalty_area(0.0, 0.0).contains(point);
                    let opp = ctx.field.opp_penalty_area(0.0, 0.0).contains(point);
                    assert!(!own && !opp, "seed {seed}: {point}");
                }
            };
            offered(&zones.by_offence, |zone| zone.best_offence);
            offered(&zones.by_defence, |zone| zone.best_defence);
        });
    }

    #[test]
    fn the_best_comes_first() {
        for_seeds(100, |seed| {
            let scene = random_scene(&mut Rng::new(seed));
            let zones = update(&scene.ctx());
            let zone = |index: &u8| &zones.all[usize::from(*index)];
            assert!(zones.by_offence.iter().map(|i| zone(i).score_offence).is_sorted_by(|a, b| a >= b));
            assert!(zones.by_defence.iter().map(|i| zone(i).score_defence).is_sorted_by(|a, b| a >= b));
        });
    }

    #[test]
    fn attack_looks_at_their_goal_and_defence_at_ours() {
        let scene = Scene::new();
        let zones = update(&scene.ctx());
        let attack = &zones.all[usize::from(zones.by_offence[0])];
        let defence = &zones.all[usize::from(zones.by_defence[0])];
        assert!(attack.best_offence.x > 0.0 && defence.best_defence.x < 0.0, "{attack:?} {defence:?}");
        // With the ball in the middle, the field turned round is the same but for the shot
        // that a robot of ours must not block.
        for zone in zones.all.iter().filter(|zone| zone.score_offence > 0.0) {
            let opposite = zones.all.iter().find(|other| other.rect.contains(-zone.rect.center()));
            assert_close!(opposite.expect("the grid is symmetric").score_defence, zone.score_offence, 1e-4);
        }
    }

    #[test]
    fn a_kickoff_offers_only_our_half() {
        let mut scene = Scene::new();
        for team in [THEM, THEM.opposite()] {
            scene.game(GameState::Kickoff { team, ready: true });
            let zones = update(&scene.ctx());
            assert!(!zones.by_defence.is_empty() && !zones.by_offence.is_empty());
            for index in zones.by_defence.iter().chain(zones.by_offence.iter()) {
                assert!(zones.all[usize::from(*index)].rect.center().x < 0.0);
            }
        }
    }

    #[test]
    fn a_supporter_does_not_stand_in_front_of_the_goal() {
        let mut scene = Scene::new();
        scene.cfg.know.zones = Cfg { columns: 6, rows: 3 };
        scene.ball(Vec2::new(-500.0, 0.0), Vec2::ZERO);
        let zones = update(&scene.ctx());
        let zone = zones.all.iter().find(|zone| zone.rect.contains(Vec2::new(3000.0, 0.0)));
        assert_eq!(zone.expect("in the field").score_offence, 0.0);
    }

    /// Seen from straight in front of our goal, the directions to the two posts are on
    /// different sides of the ±180° seam.
    #[test]
    fn our_goal_does_not_look_wide_across_the_seam() {
        let mut scene = Scene::new();
        scene.cfg.know.zones = Cfg { columns: 8, rows: 3 };
        scene.world.field.goal_width = 500.0;
        let zones = update(&scene.ctx());
        let zone = zones.all.iter().find(|zone| zone.rect.contains(Vec2::new(-3750.0, 0.0)));
        let view = 2.0 * base::math::atan2(250.0, 2250.0).to_degrees();
        assert_close!(zone.expect("in the field").score_defence, view / 15.0, 1e-4);
    }
}
