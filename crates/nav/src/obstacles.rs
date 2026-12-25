//! Which obstacles a robot has: the other robots, the ball, the goals and the areas that
//! the rules close in the current game state.

use base::field::FieldGeometry;
use base::geom::{Circle, Rect};
use base::msg::{GameState, RobotState, WorldFrame};
use base::{RobotId, TeamColor, Vec2};
use config::Config;

use crate::map::{Kind, Map, Shape};
use crate::{BallKeepOut, Config as NavCfg, Move};

/// Another robot's circle does not grow while the two approach slower than this, mm/s.
const FREE_CLOSING_SPEED: f32 = 300.0;
/// How much faster than [`FREE_CLOSING_SPEED`] gives the whole growth, mm/s.
const CLOSING_SPEED_RANGE: f32 = 1500.0;

/// How much room a robot leaves to the ball on the way out of the keep-out around it, mm. With
/// none it would graze the ball, and robots are not that exact.
const BALL_CLEARANCE: f32 = 60.0;

/// How thick the walls of a goal are, mm.
const GOAL_WALL: f32 = 20.0;

#[derive(Config, Clone, Copy, PartialEq, Debug)]
pub struct ObstacleCfg {
    /// Distance to keep from the ball while the rules forbid being near it. The rules say
    /// 500 mm; the rest is slack
    #[config(default = 550.0, unit = "mm", range = 0.0..=2000.0, step = 10.0)]
    pub ball_keep_out: f32,
    /// How far the closed penalty areas reach behind the goal lines
    #[config(default = 300.0, unit = "mm", range = 0.0..=2000.0, step = 10.0)]
    pub penalty_area_behind: f32,
    /// Distance to keep from the opponent's penalty area during stop and free kicks. The
    /// rules say 200 mm; the rest is slack
    #[config(default = 220.0, unit = "mm", range = 0.0..=2000.0, step = 10.0)]
    pub penalty_area_margin: f32,
    /// Distance to keep from the line between the ball and the target of a ball placement.
    /// The rules say 500 mm; the rest is slack
    #[config(default = 1100.0, unit = "mm", range = 0.0..=2000.0, step = 10.0)]
    pub placement_keep_out: f32,
    /// The most that another robot's circle grows because the two approach each other: all
    /// of it from 1800 mm/s, none below 300 mm/s. Zero keeps every robot at its true size
    #[config(default = 150.0, unit = "mm", range = 0.0..=500.0, step = 10.0)]
    pub closing_growth: f32,
}

/// The map of robot `id` of `team` for this tick.
pub fn build(world: &WorldFrame, team: TeamColor, id: RobotId, order: &Move, cfg: &NavCfg) -> Map {
    let field = &world.field;
    let game = &world.referee.game;
    let area = field.walled_area(field.robot_radius);
    if order.no_obstacles {
        return Map::new(area, 0.0, &cfg.trace);
    }

    let me = world.team(team).get(id);
    let margin = match me {
        Some(me) if !order.exact_margins => own_radius(me, field.robot_radius),
        _ => field.robot_radius,
    };
    let mut map = Map::new(area, margin, &cfg.trace);

    let teammates = world.team(team).iter().filter(|(other, _)| *other != id);
    let opponents = world.team(team.opposite()).iter();
    for (_, other) in teammates.chain(opponents) {
        let radius = match me {
            Some(me) if !order.exact_margins => {
                other_radius(me, other, field.robot_radius, cfg.obstacles.closing_growth)
            }
            _ => field.robot_radius,
        };
        map.add(Shape::Circle(Circle::new(other.position, radius)), Kind::Physical);
    }

    if let Some(ball) = &world.ball {
        let position = ball.position.truncate();
        let keep_out = ball_keep_out(order.ball, near_ball_allowed(game, team), cfg.obstacles.ball_keep_out);
        // Without a keep-out the ball is no obstacle at all: the robot has to touch it.
        if keep_out > 0.0 {
            // Only this one counts for a robot that starts inside the keep-out. An order for less
            // room is one to get that close.
            let ball = world.ball_model.radius;
            let radius = (ball + BALL_CLEARANCE).min(keep_out).max(ball);
            map.add(Shape::Circle(Circle::new(position, radius)), Kind::Physical);
            map.add(Shape::Circle(Circle::new(position, keep_out)), Kind::Virtual);
        }
        if let GameState::BallPlacement { team: placing, target } = *game
            && (placing != team || order.avoid_placement_line)
        {
            let radius = cfg.obstacles.placement_keep_out;
            map.add(Shape::Capsule { from: position, to: target, radius }, Kind::Virtual);
        }
    }

    add_goals(&mut map, field);
    add_closed_areas(&mut map, field, game, team, order, &cfg.obstacles);
    map
}

/// The radius of the robot the map is for, which grows with its speed.
fn own_radius(me: &RobotState, robot_radius: f32) -> f32 {
    let growth = (me.velocity.length() - 1000.0) / 9000.0;
    // A velocity that is not a number grows nothing. With a margin that is not a number,
    // every obstacle of the map would contain nothing.
    robot_radius * (1.0 + if growth.is_finite() { growth.max(0.0) } else { 0.0 })
}

/// The radius of another robot, which grows by up to `growth` with the speed at which the
/// two approach.
fn other_radius(me: &RobotState, other: &RobotState, robot_radius: f32, growth: f32) -> f32 {
    // Two robots at the same place approach from no direction, which must not become NaN.
    let towards_other = (other.position - me.position).normalize_or_zero();
    let closing_speed = (me.velocity - other.velocity).dot(towards_other);
    let share = (closing_speed - FREE_CLOSING_SPEED) / CLOSING_SPEED_RANGE;
    // `clamp` would keep a NaN, and the circle would then contain nothing.
    robot_radius + growth * if share.is_nan() { 0.0 } else { share.clamp(0.0, 1.0) }
}

/// Whether the rules let `team` near the ball.
fn near_ball_allowed(game: &GameState, team: TeamColor) -> bool {
    match *game {
        // Only manual control moves robots then, and it has to reach the ball.
        GameState::Unknown | GameState::Running => true,
        GameState::Halt | GameState::Lost | GameState::Stop | GameState::Timeout { .. } => false,
        GameState::Kickoff { team: playing, .. }
        | GameState::Penalty { team: playing, .. }
        | GameState::FreeKick { team: playing }
        | GameState::BallPlacement { team: playing, .. } => playing == team,
    }
}

/// How far to stay from the ball, where `full` is the distance for a stopped game.
fn ball_keep_out(asked: BallKeepOut, near_allowed: bool, full: f32) -> f32 {
    match asked {
        BallKeepOut::Never => 0.0,
        BallKeepOut::Full => full,
        BallKeepOut::Exactly { radius } => radius,
        BallKeepOut::Rules => {
            if near_allowed {
                0.0
            } else {
                full
            }
        }
        BallKeepOut::AtLeast { radius } => {
            if near_allowed {
                radius
            } else {
                full.max(radius)
            }
        }
    }
}

/// The walls of both goals. The side walls go on to the wall behind the field, so that no
/// path leads behind a goal.
fn add_goals(map: &mut Map, field: &FieldGeometry) {
    let goal_line = field.half_length();
    let back = goal_line + field.goal_depth;
    let side_end = goal_line + (field.goal_depth + GOAL_WALL).max(field.boundary_width_goal_line);
    let mouth = field.goal_width / 2.0;
    for x in [-1.0, 1.0] {
        let mut wall = |a: Vec2, b: Vec2| {
            let side = Vec2::new(x, 1.0);
            map.add(Shape::Rect(Rect::from_corners(a * side, b * side)), Kind::Physical);
        };
        for y in [-1.0, 1.0] {
            // The goal is measured on the inside, so its walls are outside that.
            wall(Vec2::new(goal_line, y * mouth), Vec2::new(side_end, y * (mouth + GOAL_WALL)));
        }
        wall(Vec2::new(back, -mouth), Vec2::new(back + GOAL_WALL, mouth));
    }
}

/// The parts of the field that the rules or the order close.
fn add_closed_areas(
    map: &mut Map,
    field: &FieldGeometry,
    game: &GameState,
    team: TeamColor,
    order: &Move,
    cfg: &ObstacleCfg,
) {
    let mut close = |area: Rect| map.add(Shape::Rect(area), Kind::Virtual);
    let behind = cfg.penalty_area_behind;

    let our_placement = matches!(*game, GameState::BallPlacement { team: placing, .. } if placing == team);
    if !order.enter_own_penalty_area && !our_placement {
        close(field.own_penalty_area(0.0, behind));
    }
    match game {
        GameState::Stop | GameState::FreeKick { .. } => {
            close(field.opp_penalty_area(cfg.penalty_area_margin, behind));
        }
        GameState::BallPlacement { .. } => {}
        _ => close(field.opp_penalty_area(0.0, behind)),
    }
    let their_kickoff = matches!(*game, GameState::Kickoff { team: playing, .. } if playing != team);
    if their_kickoff || order.avoid_opp_half {
        close(field.opp_half());
    }
}

/// Whether the referee wants robots slow.
pub fn slow(game: &GameState) -> bool {
    matches!(game, GameState::Stop | GameState::Timeout { .. })
}

#[cfg(test)]
mod tests {
    use base::msg::{BallState, PenaltyPhase};
    use base::{MAX_ROBOTS, Vec3};

    use super::*;
    use crate::map::{MAX_OBSTACLES, Mask, Obstacle};
    use crate::traj::Profile;

    const ME: usize = 3;
    const BALL: Vec2 = Vec2::new(1000.0, 500.0);
    const TARGET: Vec2 = Vec2::new(-2000.0, -3000.0);

    fn robot(position: (f32, f32), velocity: (f32, f32)) -> RobotState {
        RobotState { position: position.into(), velocity: velocity.into(), ..Default::default() }
    }

    fn insert(world: &mut WorldFrame, team: TeamColor, id: usize, robot: RobotState) {
        world.robots[team.index()].insert(RobotId::from_index(id), robot);
    }

    /// Robot `ME` of `team` at rest far from everything, and the ball at `BALL`.
    fn world(team: TeamColor, game: GameState) -> WorldFrame {
        let mut world = WorldFrame::default();
        world.referee.game = game;
        world.ball = Some(BallState { position: BALL.extend(0.0), ..Default::default() });
        insert(&mut world, team, ME, robot((-3000.0, 4000.0), (0.0, 0.0)));
        world
    }

    fn order() -> Move {
        Move::to(Vec2::ZERO, Profile { speed: 3300.0, accel: 4000.0 })
    }

    fn map(world: &WorldFrame, team: TeamColor, order: &Move) -> Map {
        build(world, team, RobotId::from_index(ME), order, &NavCfg::default())
    }

    /// The radii of the circles around `center`, in the order they were added.
    fn radii(map: &Map, center: Vec2, kind: Kind) -> Vec<f32> {
        let radius = |obstacle: &Obstacle| match obstacle.shape {
            Shape::Circle(circle) if circle.center == center && obstacle.kind == kind => Some(circle.radius),
            _ => None,
        };
        map.obstacles().iter().filter_map(radius).collect()
    }

    fn rects(map: &Map, kind: Kind) -> Vec<Rect> {
        let rect = |obstacle: &Obstacle| match obstacle.shape {
            Shape::Rect(rect) if obstacle.kind == kind => Some(rect),
            _ => None,
        };
        map.obstacles().iter().filter_map(rect).collect()
    }

    fn capsules(map: &Map) -> Vec<Obstacle> {
        let capsule = |obstacle: &&Obstacle| matches!(obstacle.shape, Shape::Capsule { .. });
        map.obstacles().iter().filter(capsule).copied().collect()
    }

    fn rect(min: (f32, f32), max: (f32, f32)) -> Rect {
        Rect { min: min.into(), max: max.into() }
    }

    fn close_to(a: f32, b: f32) -> bool {
        (a - b).abs() < 0.01
    }

    /// Every game state there is, sided ones for both teams.
    fn games() -> Vec<GameState> {
        let mut games =
            vec![GameState::Unknown, GameState::Halt, GameState::Lost, GameState::Stop, GameState::Running];
        for team in TeamColor::BOTH {
            games.push(GameState::Timeout { team });
            games.push(GameState::FreeKick { team });
            games.push(GameState::BallPlacement { team, target: TARGET });
            for ready in [false, true] {
                games.push(GameState::Kickoff { team, ready });
            }
            for phase in [PenaltyPhase::Prepare, PenaltyPhase::Ready, PenaltyPhase::InPlay] {
                games.push(GameState::Penalty { team, phase });
            }
        }
        games
    }

    /// The radius of the other robot `ME` sees when the two move like this, for a teammate
    /// and for an opponent.
    fn seen_radii(me: RobotState, other: RobotState, order: &Move) -> [f32; 2] {
        let team = TeamColor::Yellow;
        [team, team.opposite()].map(|others| {
            let mut world = world(team, GameState::Running);
            insert(&mut world, team, ME, me);
            insert(&mut world, others, 7, other);
            let radii = radii(&map(&world, team, order), other.position, Kind::Physical);
            assert_eq!(radii.len(), 1);
            radii[0]
        })
    }

    #[test]
    fn the_margin_is_our_radius_and_grows_with_our_speed() {
        for team in TeamColor::BOTH {
            for (speed, radius) in [(0.0, 90.0), (1000.0, 90.0), (4000.0, 120.0)] {
                let mut world = world(team, GameState::Running);
                insert(&mut world, team, ME, robot((0.0, 0.0), (0.0, -speed)));
                assert!(close_to(map(&world, team, &order()).margin(), radius));
                let exact = Move { exact_margins: true, ..order() };
                assert_eq!(map(&world, team, &exact).margin(), 90.0);
            }
        }
    }

    #[test]
    fn everyone_else_is_an_obstacle() {
        for team in TeamColor::BOTH {
            let mut world = world(team, GameState::Running);
            insert(&mut world, team, 5, robot((0.0, 2000.0), (0.0, 0.0)));
            // An opponent with our own id is still another robot.
            insert(&mut world, team.opposite(), ME, robot((0.0, -2000.0), (0.0, 0.0)));
            let map = map(&world, team, &order());
            assert!(map.blocked(Vec2::new(0.0, 2179.0), 0.0, Mask::Physical));
            assert!(!map.blocked(Vec2::new(0.0, 2181.0), 0.0, Mask::Physical));
            assert!(map.blocked(Vec2::new(0.0, -2179.0), 0.0, Mask::Physical));
            assert!(!map.blocked(Vec2::new(-3000.0, 4000.0), 0.0, Mask::All), "blocked by itself");
        }
    }

    #[test]
    fn a_teammate_grows_with_the_closing_speed_and_not_with_ours() {
        // We are fast, but pass the other robot sideways.
        let passing = robot((0.0, 0.0), (0.0, 4000.0));
        assert_eq!(seen_radii(passing, robot((1000.0, 0.0), (0.0, 0.0)), &order()), [90.0; 2]);
        // We stand still, and it comes at us.
        let still = robot((0.0, 0.0), (0.0, 0.0));
        assert_eq!(seen_radii(still, robot((1000.0, 0.0), (-3000.0, 0.0)), &order()), [240.0; 2]);
    }

    #[test]
    fn robots_grow_when_they_approach_and_not_when_they_separate() {
        let radii = |mine: f32, theirs: f32| {
            seen_radii(robot((0.0, 0.0), (mine, 0.0)), robot((1000.0, 0.0), (theirs, 0.0)), &order())
        };
        assert_eq!(radii(1000.0, -1000.0), [240.0; 2]);
        assert_eq!(radii(-1000.0, 1000.0), [90.0; 2]);
        // From nothing at 300 mm/s to everything at 1800 mm/s.
        assert_eq!(radii(300.0, 0.0), [90.0; 2]);
        assert!(radii(1050.0, 0.0).iter().all(|radius| close_to(*radius, 165.0)));
        assert!(radii(1800.0, 0.0).iter().all(|radius| close_to(*radius, 240.0)));
        // Driving in line at the same speed.
        assert_eq!(radii(3000.0, 3000.0), [90.0; 2]);
    }

    #[test]
    fn exact_margins_hold_for_teammates_and_opponents() {
        let exact = Move { exact_margins: true, ..order() };
        let radii =
            seen_radii(robot((0.0, 0.0), (2000.0, 0.0)), robot((1000.0, 0.0), (-2000.0, 0.0)), &exact);
        assert_eq!(radii, [90.0; 2]);
    }

    #[test]
    fn robots_at_the_same_place_still_block() {
        let here = |velocity| robot((500.0, 500.0), velocity);
        assert_eq!(seen_radii(here((2000.0, 0.0)), here((-2000.0, 0.0)), &order()), [90.0; 2]);
        let mut world = world(TeamColor::Blue, GameState::Running);
        insert(&mut world, TeamColor::Blue, ME, here((0.0, 0.0)));
        insert(&mut world, TeamColor::Yellow, 0, here((0.0, 0.0)));
        assert!(map(&world, TeamColor::Blue, &order()).blocked(Vec2::new(500.0, 500.0), 0.0, Mask::Physical));
    }

    #[test]
    fn a_velocity_that_is_not_a_number_shrinks_nothing() {
        let still = |position| robot(position, (0.0, 0.0));
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            for velocity in [(bad, 0.0), (0.0, bad), (bad, bad)] {
                let mut world = world(TeamColor::Blue, GameState::Running);
                insert(&mut world, TeamColor::Blue, ME, robot((0.0, 0.0), velocity));
                assert_eq!(map(&world, TeamColor::Blue, &order()).margin(), 90.0, "{velocity:?}");

                let near = (500.0, 500.0);
                let seen = [
                    seen_radii(robot((0.0, 0.0), velocity), still(near), &order()),
                    seen_radii(still((0.0, 0.0)), robot(near, velocity), &order()),
                ];
                let grown = 90.0 + ObstacleCfg::default().closing_growth;
                assert!(seen.as_flattened().iter().all(|radius| (90.0..=grown).contains(radius)), "{seen:?}");
            }
        }
    }

    #[test]
    fn a_robot_that_is_not_there_gets_a_plain_map() {
        for team in TeamColor::BOTH {
            let mut world = world(team, GameState::Stop);
            world.robots[team.index()].clear();
            insert(&mut world, team.opposite(), 2, robot((0.0, 0.0), (3000.0, 0.0)));
            let map = map(&world, team, &order());
            assert_eq!(map.margin(), 90.0);
            assert_eq!(radii(&map, Vec2::ZERO, Kind::Physical), [90.0]);
        }
    }

    #[test]
    fn no_obstacles_leaves_only_the_area() {
        let order = Move { no_obstacles: true, avoid_opp_half: true, ball: BallKeepOut::Full, ..order() };
        for team in TeamColor::BOTH {
            for game in games() {
                let map = map(&world(team, game), team, &order);
                assert_eq!((map.obstacles().len(), map.margin()), (0, 0.0));
                assert!(!map.blocked(Vec2::new(6600.0, 5100.0), 0.0, Mask::All));
                assert!(map.blocked(Vec2::new(6630.0, 0.0), 0.0, Mask::All));
                assert!(map.blocked(Vec2::new(0.0, -5130.0), 0.0, Mask::All));
            }
        }
    }

    #[test]
    fn the_ball_is_kept_as_far_as_the_rules_and_the_order_say() {
        for team in TeamColor::BOTH {
            for game in games() {
                let allowed = match game {
                    GameState::Running | GameState::Unknown => true,
                    GameState::Halt | GameState::Lost | GameState::Stop | GameState::Timeout { .. } => false,
                    _ => game.team() == Some(team),
                };
                let by_rule = |free: f32| if allowed { free } else { 550.0 };
                for (ball, radius) in [
                    (BallKeepOut::Rules, by_rule(0.0)),
                    (BallKeepOut::Never, 0.0),
                    (BallKeepOut::Full, 550.0),
                    (BallKeepOut::AtLeast { radius: 230.0 }, by_rule(230.0)),
                    (BallKeepOut::AtLeast { radius: 700.0 }, 700.0),
                    (BallKeepOut::Exactly { radius: 60.0 }, 60.0),
                    (BallKeepOut::Exactly { radius: 21.0 }, 21.0),
                    (BallKeepOut::Exactly { radius: -70.0 }, 0.0),
                ] {
                    let map = map(&world(team, game), team, &Move { ball, ..order() });
                    // The ball itself with some room, which is no more than what was asked for.
                    let ball = f32::min(radius, 21.0 + BALL_CLEARANCE);
                    let (thing, rule) =
                        if radius > 0.0 { (vec![ball], vec![radius]) } else { (vec![], vec![]) };
                    assert_eq!(radii(&map, BALL, Kind::Physical), thing, "{team} {game:?} {ball:?}");
                    assert_eq!(radii(&map, BALL, Kind::Virtual), rule, "{team} {game:?} {ball:?}");
                }
            }
        }
    }

    #[test]
    fn without_a_referee_the_ball_can_be_reached() {
        let team = TeamColor::Blue;
        assert!(!map(&world(team, GameState::Unknown), team, &order()).blocked(BALL, 0.0, Mask::All));
        assert!(map(&world(team, GameState::Halt), team, &order()).blocked(BALL, 0.0, Mask::All));
    }

    #[test]
    fn a_flying_ball_is_avoided_where_it_is_above_the_field() {
        let mut world = world(TeamColor::Blue, GameState::Stop);
        world.ball = Some(BallState { position: Vec3::new(100.0, 200.0, 900.0), ..Default::default() });
        let map = map(&world, TeamColor::Blue, &order());
        assert_eq!(radii(&map, Vec2::new(100.0, 200.0), Kind::Virtual), [550.0]);
    }

    #[test]
    fn without_a_ball_there_is_nothing_around_it() {
        let order = Move { ball: BallKeepOut::Full, avoid_placement_line: true, ..order() };
        for team in TeamColor::BOTH {
            for game in games() {
                let mut world = world(team, game);
                world.ball = None;
                let map = map(&world, team, &order);
                assert!(map.obstacles().iter().all(|obstacle| matches!(obstacle.shape, Shape::Rect(_))));
            }
        }
    }

    #[test]
    fn goal_walls_are_outside_the_mouth() {
        let team = TeamColor::Yellow;
        let map = map(&world(team, GameState::Running), team, &order());
        let blocked = |x: f32, y: f32| map.blocked(Vec2::new(x, y), 0.0, Mask::Physical);
        for x in [-1.0, 1.0] {
            for y in [-1.0, 1.0] {
                // Inside the goal, a robot fits up to its radius from the post at 900.
                assert!(!blocked(x * 6050.0, y * 805.0) && blocked(x * 6050.0, y * 815.0));
                // Beside it, up to its radius from the outside of the wall at 920.
                assert!(blocked(x * 6050.0, y * 1005.0) && !blocked(x * 6050.0, y * 1015.0));
                // The side wall goes on behind the goal, all the way to the edge.
                assert!(blocked(x * 6400.0, y * 910.0) && blocked(x * 6610.0, y * 910.0));
            }
            // The back wall.
            assert!(!blocked(x * 6085.0, 0.0) && blocked(x * 6095.0, 0.0));
            assert!(!blocked(x * 6295.0, 0.0));
        }
    }

    #[test]
    fn goal_walls_are_mirror_images() {
        let sorted = |mut walls: Vec<Rect>| {
            walls.sort_by(|a, b| a.min.x.total_cmp(&b.min.x).then(a.min.y.total_cmp(&b.min.y)));
            walls
        };
        for field in [FieldGeometry::DIVISION_A, FieldGeometry::DIVISION_B] {
            let mut world = world(TeamColor::Blue, GameState::Running);
            world.field = field;
            let walls = rects(&map(&world, TeamColor::Blue, &order()), Kind::Physical);
            assert_eq!(walls.len(), 6);
            for flip in [Vec2::new(-1.0, 1.0), Vec2::new(1.0, -1.0)] {
                let mirrored =
                    walls.iter().map(|wall| Rect::from_corners(wall.min * flip, wall.max * flip)).collect();
                assert_eq!(sorted(walls.clone()), sorted(mirrored));
            }
        }
    }

    #[test]
    fn side_walls_are_as_long_as_the_goal_when_the_field_ends_first() {
        let mut world = world(TeamColor::Blue, GameState::Running);
        world.field.boundary_width_goal_line = 100.0;
        let walls = rects(&map(&world, TeamColor::Blue, &order()), Kind::Physical);
        assert!(walls.contains(&rect((6000.0, 900.0), (6200.0, 920.0))), "{walls:?}");
    }

    #[test]
    fn areas_close_with_the_game_state() {
        let own = rect((-6300.0, -1800.0), (-4200.0, 1800.0));
        let opp = rect((4200.0, -1800.0), (6300.0, 1800.0));
        let opp_grown = rect((3980.0, -2020.0), (6300.0, 2020.0));
        let half = rect((0.0, -5200.0), (6700.0, 5200.0));
        for team in TeamColor::BOTH {
            for game in games() {
                let ours = game.team() == Some(team);
                let expected = match game {
                    GameState::Stop | GameState::FreeKick { .. } => vec![own, opp_grown],
                    GameState::BallPlacement { .. } if ours => vec![],
                    GameState::BallPlacement { .. } => vec![own],
                    GameState::Kickoff { .. } if !ours => vec![own, opp, half],
                    _ => vec![own, opp],
                };
                let world = world(team, game);
                let closed = |order: &Move| rects(&map(&world, team, order), Kind::Virtual);
                assert_eq!(closed(&order()), expected, "{team} {game:?}");

                // The goalkeeper may be in our area, whoever is playing.
                let keeper = Move { enter_own_penalty_area: true, ..order() };
                assert!(!closed(&keeper).contains(&own));
                // An order can close the opponent's half, and it is closed once.
                let back = closed(&Move { avoid_opp_half: true, ..order() });
                assert_eq!(back.iter().filter(|area| **area == half).count(), 1);
            }
        }
    }

    #[test]
    fn the_placement_line_is_closed_to_the_other_team() {
        for team in TeamColor::BOTH {
            for game in games() {
                let world = world(team, game);
                let placement = matches!(game, GameState::BallPlacement { .. });
                let theirs = placement && game.team() != Some(team);
                let line = Obstacle {
                    shape: Shape::Capsule { from: BALL, to: TARGET, radius: 1100.0 },
                    kind: Kind::Virtual,
                };
                let expected = |closed| if closed { vec![line] } else { vec![] };
                assert_eq!(capsules(&map(&world, team, &order())), expected(theirs), "{team} {game:?}");
                let avoiding = Move { avoid_placement_line: true, ..order() };
                assert_eq!(capsules(&map(&world, team, &avoiding)), expected(placement), "{team} {game:?}");
            }
        }
    }

    #[test]
    fn the_placement_line_is_equally_wide_everywhere() {
        let game = GameState::BallPlacement { team: TeamColor::Blue, target: TARGET };
        let map = map(&world(TeamColor::Yellow, game), TeamColor::Yellow, &order());
        let along = (TARGET - BALL).normalize();
        for step in 0..=100 {
            let on_line = BALL.lerp(TARGET, step as f32 / 100.0);
            for side in [along.perp(), -along.perp()] {
                assert!(map.blocked(on_line + side * 1185.0, 0.0, Mask::All), "{step}");
                assert!(!map.blocked(on_line + side * 1195.0, 0.0, Mask::All), "{step}");
            }
        }
        assert!(map.blocked(TARGET + along * 1185.0, 0.0, Mask::All));
        assert!(!map.blocked(TARGET + along * 1195.0, 0.0, Mask::All));
    }

    #[test]
    fn a_full_game_fits_in_the_map() {
        let full = |per_team: usize, game: GameState, order: &Move| {
            let team = TeamColor::Blue;
            let mut world = world(team, game);
            for id in 0..per_team {
                insert(&mut world, team, id, robot((-500.0, 300.0 * id as f32), (0.0, 0.0)));
                insert(&mut world, team.opposite(), id, robot((500.0, 300.0 * id as f32), (0.0, 0.0)));
            }
            let map = map(&world, team, order);
            assert_eq!(map.dropped(), 0);
            map.obstacles().len()
        };
        // 21 robots, the ball and its keep-out, 6 goal walls and 2 penalty areas.
        assert_eq!(full(11, GameState::Stop, &order()), 31);

        // Every robot that vision can report, and everything an order can ask for.
        let all =
            Move { ball: BallKeepOut::Full, avoid_opp_half: true, avoid_placement_line: true, ..order() };
        for game in games() {
            let count = full(MAX_ROBOTS, game, &all);
            assert!(count + 16 < MAX_OBSTACLES, "{count} in {game:?}");
        }
    }
}
