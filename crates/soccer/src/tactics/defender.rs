//! The two defenders on the edge of our penalty area: each covers one half of the goal, and
//! one of them dives into a shot.

use base::geom::{Line, Rect, intersect};
use base::msg::Kick;
use base::{Angle, Duration, Record, Timestamp, Vec2};
use config::Config as ConfigDerive;
use record::{Color, Style, draw};

use crate::ctx::{Ctx, Game, Me};
use crate::know::Know;
use crate::know::defense::reach_in_box;
use crate::order::Order;
use crate::role::Role;
use crate::skills;

#[derive(ConfigDerive, Clone, Copy, PartialEq, Debug)]
pub struct Cfg {
    /// From this far before a ball right beside the goal, the defender on the far side no
    /// longer follows it round and keeps the middle covered
    #[config(default = Angle::from_deg(40.0), range = 0.0..=90.0)]
    pub tight_start_angle: Angle,
    /// The furthest the defenders stand from our penalty area
    #[config(default = 1100.0, unit = "mm", range = 90.0..=3000.0, step = 50.0)]
    pub max_extension: f32,
    /// How far from the goal the defenders stand, as a share of the ball's distance
    #[config(default = 0.7, range = 0.0..=1.0, step = 0.05)]
    pub ball_distance_share: f32,
    /// How far a saved ball is chipped, to its first touchdown
    #[config(default = 5734.0, unit = "mm", range = 300.0..=10000.0, step = 50.0)]
    pub clear_distance: f32,
    /// The defenders keep diving this long after the ball has stopped rolling at the goal
    #[config(default = Duration::from_millis(100), range = Duration::ZERO..=Duration::from_secs(2))]
    pub dive_hold: Duration,
    /// The other defender has to be closer to the ball's path for this long to take over the
    /// dive
    #[config(default = Duration::from_millis(160), range = Duration::ZERO..=Duration::from_secs(2))]
    pub diver_hold: Duration,
}

/// Room between the two defenders when they stand side by side, mm. Less than a ball.
const PAIR_GAP: f32 = 20.0;

/// What the two defenders remember together. They have to agree on who goes for a shot, so
/// it is decided once per tick for both, in [`update`].
#[derive(Record, Clone, Copy, PartialEq, Debug, Default)]
#[repr(C)]
pub struct State {
    dive: Option<Dive>,
    /// The slot that throws itself into a shot at our goal in this tick, while there is one.
    diver: Option<u8>,
}

/// A shot being blocked.
#[derive(Record, Clone, Copy, PartialEq, Debug, Default)]
#[repr(C)]
struct Dive {
    /// When the ball last rolled at our goal.
    needed: Timestamp,
    /// The slot that goes for the ball. The other one stands beside it.
    diver: u8,
    /// When that slot was last the one closer to the ball's path.
    closest: Timestamp,
}

/// Where defender `slot` (1 or 2) stands while nothing is shot at the goal. Slot 1 covers
/// the half of the goal at +y.
pub fn static_position(ctx: &Ctx<'_>, know: &Know, slot: u8) -> Vec2 {
    let [first, second] = static_positions(ctx, know);
    if slot == 1 { first } else { second }
}

pub fn tick(ctx: &Ctx<'_>, know: &Know, me: &Me, slot: u8, state: &State, order: &mut Order) {
    let path = Line::along(ctx.ball_pos(), ctx.ball_vel());
    if let (Some(diver), Some(path)) = (state.diver, path) {
        block_shot(ctx, know, me, slot, path, diver, order);
        return;
    }
    draw::circle(know.defense.ball_predicted, 100.0, Style::outline(Color::RED, 10.0));
    order.look_at(me, know.defense.ball_predicted);
    let target = static_position(ctx, know, slot);
    let drive = skills::go_to_point(target, ctx.cfg.profiles.normal, order);
    drive.avoid_placement_line = true;
}

/// Where defender `slot` is, or would stand if nobody plays it.
fn position(ctx: &Ctx<'_>, know: &Know, slot: u8) -> Vec2 {
    let robot = ctx.robot_with_role(|role| *role == Role::Defender { slot });
    let robot = robot.and_then(|id| ctx.own().get(id));
    robot.map_or_else(|| static_position(ctx, know, slot), |robot| robot.position)
}

/// Once per tick, before the defenders' own ticks.
pub fn update(ctx: &Ctx<'_>, know: &Know, state: &mut State) {
    state.diver = choose_diver(ctx, know, state);
}

/// The slot that throws itself into a shot at our goal this tick: the defender closer to the
/// ball's path, held for a while so that the two do not swap in the middle of a shot. `None`
/// while nothing is shot at the goal.
fn choose_diver(ctx: &Ctx<'_>, know: &Know, state: &mut State) -> Option<u8> {
    let cfg = &ctx.cfg.tactics.defender;
    if ctx.game != Game::Running {
        // The ball is not ours to touch, or it rolls because we place it.
        state.dive = None;
    } else if know.defense.ball_is_goaling {
        state.dive.get_or_insert_default().needed = ctx.now;
    } else if let Some(dive) = state.dive
        && ctx.now - dive.needed >= cfg.dive_hold
    {
        state.dive = None;
    }
    let dive = state.dive.as_mut()?;
    let path = Line::along(ctx.ball_pos(), ctx.ball_vel())?;

    let distance = |slot: u8| path.distance(position(ctx, know, slot));
    let closer = if distance(1) < distance(2) { 1 } else { 2 };
    if dive.diver == closer {
        dive.closest = ctx.now;
    } else if dive.diver == 0 || ctx.now - dive.closest >= cfg.diver_hold {
        dive.diver = closer;
        dive.closest = ctx.now;
    }
    Some(dive.diver)
}

/// The diver throws itself into the ball's path, the other defender closes up to its side.
fn block_shot(ctx: &Ctx<'_>, know: &Know, me: &Me, slot: u8, path: Line, diver: u8, order: &mut Order) {
    let cfg = &ctx.cfg.tactics.defender;
    let closed = ctx.field.own_penalty_area(ctx.robot_radius(), ctx.field.boundary_width_goal_line);
    let touch = meeting_point(path, ctx.ball_pos(), position(ctx, know, diver), closed);
    let (target, kick) = if slot == diver {
        draw::circle(touch, 180.0, Style::outline(Color::RED, 10.0));
        (touch, Kick::Chip { distance: cfg.clear_distance })
    } else {
        let offset = path.signed_distance(me.position);
        // Right on the path neither side is closer; as seen by a ball that comes at the goal
        // slot 1 is on the right.
        let to_left = if offset == 0.0 { slot != 1 } else { offset > 0.0 };
        let side = if to_left { path.dir.perp() } else { -path.dir.perp() };
        let target = closed.nearest_outside(touch + side * (2.0 * ctx.robot_radius()));
        draw::circle(target, 180.0, Style::outline(Color::YELLOW, 10.0));
        (target, Kick::None)
    };
    skills::defend::dive(ctx, me, target, ctx.cfg.profiles.fast, kick, order);
}

/// Where a defender at `from` gets in the way of a ball rolling along `path`: at the closest
/// point, or where the ball enters the area that is `closed` to it.
fn meeting_point(path: Line, ball: Vec2, from: Vec2, closed: Rect) -> Vec2 {
    let closest = path.closest_point(from);
    if !closed.contains(closest) {
        return closest;
    }
    match intersect::line_rect(path, closed).first() {
        Some(entry) if !closed.contains(ball) => *entry,
        // The ball is past the defenders.
        _ => closed.nearest_outside(closest),
    }
}

/// Where the two defenders stand: on the edge of our penalty area grown towards the ball,
/// each with its outer side on the way from the ball to its post. Close to the ball, where
/// these two ways are narrower than two robots, they stand shoulder to shoulder.
fn static_positions(ctx: &Ctx<'_>, know: &Know) -> [Vec2; 2] {
    let cfg = &ctx.cfg.tactics.defender;
    let field = ctx.field;
    let radius = field.robot_radius;
    // From here on relative to the middle of our goal.
    let ball = know.defense.ball_from_goal(ctx);
    let direction = ball.normalize_or(Vec2::X);

    let extension = (ball.length() * cfg.ball_distance_share - field.penalty_area_depth)
        .clamp(radius, cfg.max_extension.max(radius));
    let edge = Edge {
        depth: field.penalty_area_depth + extension,
        half_width: field.penalty_area_width / 2.0 + extension,
    };
    let area = edge.rect();
    draw::rectangle(field.own_goal() + area.min, field.own_goal() + area.max, Color::BLUE);

    // The ways to the posts only make sense for a ball outside of the edge.
    let outside = reach_in_box(direction, edge.depth + radius, edge.half_width + radius);
    let ball_distance = ball.length().max(outside);
    let bearing = Angle::from_vec(direction);
    let steepest = Angle::QUARTER_TURN.rad() - cfg.tight_start_angle.rad();

    let place = |side: f32| {
        let far_side = bearing.rad() * side < 0.0;
        let seen_from = if far_side && bearing.abs_rad() > steepest {
            Angle::from_rad(-side * steepest).to_vec() * ball_distance
        } else {
            direction * ball_distance
        };
        let post = Vec2::new(0.0, side * field.goal_width / 2.0);
        // Looking from the ball to the goal, the middle of the goal is to the left of the
        // post at +y and to the right of the one at -y.
        let way = Line::through(seen_from, post)
            .map(|way| Line { point: way.point + way.dir.perp() * (side * radius), ..way });
        let entry = way.and_then(|way| intersect::line_rect(way, area).first().copied());
        edge.along(entry.unwrap_or(direction * reach_in_box(direction, edge.depth, edge.half_width)))
    };
    let places = side_by_side(&edge, [place(1.0), place(-1.0)], 2.0 * radius + PAIR_GAP);

    // Both stay in front of the goal line.
    let end = edge.length() - radius;
    let first = places[0].clamp(-end + 2.0 * radius + PAIR_GAP, end);
    let second = places[1].clamp(-end, end - 2.0 * radius - PAIR_GAP);
    [first, second].map(|place| field.own_goal() + edge.at(place))
}

/// Moves two places on the edge apart, around the middle between them, until they are
/// `distance` from each other. The first one ends up on the +y side.
fn side_by_side(edge: &Edge, [first, second]: [f32; 2], distance: f32) -> [f32; 2] {
    if first > second && edge.at(first).distance(edge.at(second)) >= distance {
        return [first, second];
    }
    let middle = (first + second) / 2.0;
    let half = distance / 2.0;
    // With a corner between the two, the line from one to the other cuts it, so they have to
    // be further apart along the edge. The legs at the corner are `apart - to_corner` and
    // `apart + to_corner`, and their squares add up to that of `distance`.
    let to_corner = (middle.abs() - edge.half_width).abs();
    let apart = if to_corner < half { (2.0 * half * half - to_corner * to_corner).sqrt() } else { half };
    [middle + apart, middle - apart]
}

/// The part of the edge of a box in front of our goal that is on the field, relative to the
/// middle of the goal. A place on it is the distance along the edge from the middle of the
/// front, positive towards +y.
struct Edge {
    depth: f32,
    half_width: f32,
}

impl Edge {
    fn rect(&self) -> Rect {
        Rect { min: Vec2::new(0.0, -self.half_width), max: Vec2::new(self.depth, self.half_width) }
    }

    /// The place at the goal line.
    fn length(&self) -> f32 {
        self.half_width + self.depth
    }

    fn at(&self, place: f32) -> Vec2 {
        let past_corner = place.abs() - self.half_width;
        if past_corner <= 0.0 {
            Vec2::new(self.depth, place)
        } else {
            Vec2::new(self.depth - past_corner, self.half_width.copysign(place))
        }
    }

    /// The place of a point on the edge.
    fn along(&self, point: Vec2) -> f32 {
        let from_front = self.depth - point.x;
        if from_front <= self.half_width - point.y.abs() {
            point.y
        } else {
            (self.half_width + from_front).copysign(point.y)
        }
    }
}

#[cfg(test)]
mod tests {
    use base::field::FieldGeometry;
    use base::msg::GameState;
    use base::rng::Rng;
    use nav::Request;
    use testkit::assert_close;

    use super::*;
    use crate::know;
    use crate::testing::{Scene, US};

    fn know(scene: &Scene, goaling: bool) -> Know {
        let mut know = know::update(&mut know::Memory::default(), &scene.ctx(), 2, true);
        know.defense.ball_predicted = scene.ctx().ball_pos();
        know.defense.ball_is_goaling = goaling;
        know
    }

    fn positions(field: FieldGeometry, ball: Vec2) -> [Vec2; 2] {
        let mut scene = Scene::new();
        scene.world.field = field;
        scene.ball(ball, Vec2::ZERO);
        let know = know(&scene, false);
        [1, 2].map(|slot| static_position(&scene.ctx(), &know, slot))
    }

    /// The rules for a pair of defenders, whatever the ball does.
    fn check(field: &FieldGeometry, ball: Vec2, pair: [Vec2; 2], hint: &str) {
        for position in pair {
            assert!(position.is_finite(), "{hint}: {ball} {pair:?}");
            let from_area = field.own_penalty_area(0.0, 1000.0).distance(position);
            assert!(from_area >= 89.9, "{hint}: {ball} {pair:?}");
            assert!(field.playing_area(-89.9).contains(position), "{hint}: {ball} {pair:?}");
        }
        assert!(pair[0].distance(pair[1]) >= 199.9, "{hint}: {ball} {pair:?}");
        let mirror = Vec2::new(1.0, -1.0);
        let mirrored = positions(*field, ball * mirror);
        assert!(pair[0].distance(mirrored[1] * mirror) < 0.1, "{hint}: {ball} {pair:?} {mirrored:?}");
        assert!(pair[1].distance(mirrored[0] * mirror) < 0.1, "{hint}: {ball} {pair:?} {mirrored:?}");
    }

    #[test]
    fn a_pair_stands_outside_the_area_side_by_side() {
        let seed = 32;
        let mut rng = Rng::new(seed);
        for field in [FieldGeometry::DIVISION_A, FieldGeometry::DIVISION_B] {
            let corner = field.playing_area(200.0).max;
            for _ in 0..3000 {
                let ball = rng.in_rect(-corner, corner);
                check(&field, ball, positions(field, ball), &format!("seed {seed}"));
            }
        }
    }

    #[test]
    fn degenerate_balls_have_a_wall_too() {
        let field = FieldGeometry::DIVISION_A;
        let balls = [
            (-6000.0, 0.0),    // the middle of the goal
            (-6100.0, 0.0),    // in the goal
            (-6100.0, 300.0),  // in the goal, at the side
            (-6200.0, 3000.0), // behind the goal line
            (-6000.0, 900.0),  // at the post
            (-6000.0, 4500.0), // the corner flag
            (-5000.0, 500.0),  // in our area
            (-4200.0, 1800.0), // the corner of our area
            (-4100.0, 0.0),    // straight in front, touching the area
            (0.0, 0.0),
            (6000.0, 0.0),
        ];
        for ball in balls {
            let ball = Vec2::from(ball);
            check(&field, ball, positions(field, ball), "degenerate");
        }
    }

    #[test]
    fn they_do_not_cross_in_front_of_a_close_ball() {
        // Here the ways to the two posts are 100 mm apart: moving both defenders by a radius
        // towards the middle would swap them.
        let pair = positions(FieldGeometry::DIVISION_A, Vec2::new(-4000.0, 0.0));
        assert!(pair[0].y > 0.0 && pair[1].y < 0.0, "{pair:?}");
        assert_close!(pair[0].distance(pair[1]), 200.0, 0.1);
    }

    #[test]
    fn a_far_ball_sees_a_robot_in_front_of_each_post() {
        let field = FieldGeometry::DIVISION_A;
        for y in [-2000.0, 0.0, 700.0, 2000.0] {
            let ball = Vec2::new(1000.0, y);
            let pair = positions(field, ball);
            for (position, post) in pair.into_iter().zip([900.0, -900.0]) {
                let way = Line::through(ball, Vec2::new(-6000.0, post)).unwrap();
                assert_close!(way.distance(position), 90.0, 0.1, "{ball} {pair:?}");
            }
        }
    }

    #[test]
    fn positions_do_not_jump_with_the_ball() {
        let field = FieldGeometry::DIVISION_A;
        let mut last: Option<[Vec2; 2]> = None;
        for step in 0..=1800 {
            let bearing = Angle::from_deg(-90.0 + step as f32 * 0.1);
            // Keeps clear of the goal line, where the ball counts as in front of it.
            let ball = field.own_goal() + Vec2::new(30.0, 0.0) + bearing.to_vec() * 3000.0;
            let pair = positions(field, ball);
            if let Some(last) = last {
                for (now, before) in pair.into_iter().zip(last) {
                    assert!(now.distance(before) < 60.0, "{bearing}: {before} to {now}");
                }
            }
            last = Some(pair);
        }
    }

    /// A shot past the two defenders, and what each of them does about it.
    fn shot(from: Vec2, to: Vec2, robots: [Vec2; 2], game: GameState) -> [Order; 2] {
        let mut scene = Scene::new();
        scene.game(game);
        for (robot, position) in robots.into_iter().enumerate() {
            scene.us(robot + 1, position.x, position.y);
            scene.roles[robot + 1] = Some(Role::Defender { slot: robot as u8 + 1 });
        }
        scene.ball(from, (to - from).normalize() * 4000.0);
        let know = know(&scene, true);
        let mut state = State::default();
        update(&scene.ctx(), &know, &mut state);
        [1, 2].map(|slot| {
            let me = scene.me(slot);
            let mut order = Order::new(&me);
            tick(&scene.ctx(), &know, &me, slot as u8, &state, &mut order);
            order
        })
    }

    #[test]
    fn one_dives_into_the_shot_and_the_other_closes_up() {
        let robots = [Vec2::new(-3500.0, 400.0), Vec2::new(-3500.0, -400.0)];
        for side in [1.0, -1.0] {
            let y = 250.0 * side;
            let orders = shot(Vec2::new(0.0, y), Vec2::new(-6000.0, y), robots, GameState::Running);
            let (diver, partner) = if side > 0.0 { (0, 1) } else { (1, 0) };
            let targets = orders.map(|order| order.target().unwrap());
            assert!(targets[diver].distance(Vec2::new(-3500.0, y)) < 0.1, "{targets:?}");
            assert!(targets[partner].distance(Vec2::new(-3500.0, y - 180.0 * side)) < 0.1, "{targets:?}");
            assert!(matches!(orders[diver].kick, Kick::Chip { .. }));
            assert_eq!(orders[partner].kick, Kick::None);
        }
    }

    #[test]
    fn a_dive_never_leads_into_the_area() {
        let seed = 33;
        let mut rng = Rng::new(seed);
        let field = FieldGeometry::DIVISION_A;
        for _ in 0..1000 {
            let from = rng.in_rect(Vec2::new(-5900.0, -4400.0), Vec2::new(3000.0, 4400.0));
            let to = Vec2::new(-6000.0, rng.range(-1000.0, 1000.0));
            let robots = positions(field, from);
            for order in shot(from, to, robots, GameState::Running) {
                let target = order.target().unwrap();
                assert!(target.is_finite(), "seed {seed}: {from} {to}");
                let from_area = field.own_penalty_area(0.0, 0.0).distance(target);
                assert!(from_area >= 89.9, "seed {seed}: {from} {to} {target}");
            }
        }
        // A slanted shot whose closest point is inside: met where it enters.
        let (from, to) = (Vec2::new(-3000.0, 2500.0), Vec2::new(-6000.0, 0.0));
        let robots = [Vec2::new(-4110.0, 1000.0), Vec2::new(-4110.0, 800.0)];
        let target = shot(from, to, robots, GameState::Running)[0].target().unwrap();
        assert!(Line::through(from, to).unwrap().distance(target) < 0.1, "{target}");
    }

    #[test]
    fn a_partner_on_the_ball_path_still_gets_a_place() {
        let robots = [Vec2::new(-3500.0, 0.0), Vec2::new(-3300.0, 0.0)];
        let orders = shot(Vec2::ZERO, Vec2::new(-6000.0, 0.0), robots, GameState::Running);
        let targets = orders.map(|order| order.target().unwrap());
        assert!(targets[0].is_finite() && targets[1].is_finite());
        assert_close!(targets[0].distance(targets[1]), 180.0, 0.1);
    }

    #[test]
    fn nobody_dives_into_a_ball_we_place() {
        let robots = [Vec2::new(-3500.0, 400.0), Vec2::new(-3500.0, -400.0)];
        let placement = GameState::BallPlacement { team: US, target: Vec2::new(-5000.0, 3000.0) };
        for game in [placement, GameState::Stop] {
            for order in shot(Vec2::ZERO, Vec2::new(-6000.0, 0.0), robots, game) {
                assert_eq!(order.kick, Kick::None);
                let Request::Move(drive) = order.drive else { panic!("told to drive") };
                assert!(drive.avoid_placement_line);
                assert!(!drive.enter_own_penalty_area);
            }
        }
    }

    #[test]
    fn the_diver_changes_only_after_the_other_was_closer_for_a_while() {
        let mut scene = Scene::new();
        scene.us(1, -3500.0, 100.0);
        scene.us(2, -3500.0, -200.0);
        scene.roles[1] = Some(Role::Defender { slot: 1 });
        scene.roles[2] = Some(Role::Defender { slot: 2 });
        let mut state = State::default();
        let mut diver = |scene: &Scene| choose_diver(&scene.ctx(), &know(scene, true), &mut state).unwrap();
        scene.ball(Vec2::ZERO, Vec2::new(-3000.0, 0.0));
        assert_eq!(diver(&scene), 1);
        scene.ball(Vec2::new(0.0, -200.0), Vec2::new(-3000.0, 0.0));
        scene.world.time += Duration::from_millis(100);
        assert_eq!(diver(&scene), 1);
        scene.world.time += Duration::from_millis(100);
        assert_eq!(diver(&scene), 2);
    }
}
