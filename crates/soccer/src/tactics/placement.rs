//! Ball placement: two robots bring the ball to the point the referee names.
//!
//! Slot 1 is the robot on the target's side of the ball and slot 2 the one behind the ball.
//! A near ball is carried between the fronts of the two, a far one is passed by slot 2 to
//! slot 1, and one that a robot cannot get behind is first kicked off the wall. Then both
//! back away.
//!
//! The two robots share one copy of the phases, which [`update`] advances once per tick. A
//! copy for each would fall out of step as soon as one of them were replaced or lost for a
//! moment: one robot would line up again while the other still carried the ball.

use base::geom::{Segment, intersect};
use base::msg::Kick;
use base::{Angle, Duration, Record, Timestamp, Vec2};
use config::Config as ConfigDerive;
use nav::BallKeepOut;
use record::item::Align;
use record::{Color, draw};

use crate::ctx::{Ctx, Me};
use crate::order::Order;
use crate::role::Role;
use crate::skills;
use crate::skills::receive::wait_for_ball;
use crate::tactics::circle_ball;

/// The rules accept a ball that lies this close to the target, mm.
const TOLERANCE: f32 = 150.0;
/// A ball this close to the target is left alone, mm. Less than [`TOLERANCE`], so that the
/// referee's cameras agree with ours.
const PLACED: f32 = 100.0;
/// A ball slower than this is at rest, mm/s.
const REST_SPEED: f32 = 100.0;
/// A ball farther than this from the target is passed, mm. The slow carry would take most of
/// the 30 s.
const PASS_OVER: f32 = 4000.0;
/// A passed ball that comes to rest closer than this is carried the rest of the way, mm.
const PASS_DONE: f32 = 1000.0;
/// How close to its place the receiver must be before the ball is passed, mm.
const RECEIVER_READY: f32 = 100.0;
/// A ball closer than this to a wall leaves no room for a robot behind it, mm.
const WALL_ROOM: f32 = 150.0;
/// How much a ball that touches a wall may seem to be inside it, mm.
const WALL_SLACK: f32 = 10.0;
/// The angle between the wall's normal and the robot that kicks the ball off the wall. The
/// ball leaves on the other side of the normal, past the robot.
const WALL_KICK_ANGLE: f32 = 60.0;
/// A stuck ball that moved this far is looked at afresh, mm. More than the noise of a ball at
/// rest.
const UNSTUCK: f32 = 50.0;
/// Where slot 1 waits while the ball is kicked off the wall, and how close to the ball it may
/// stay if it is already elsewhere, mm.
const WALL_KICK_WAIT: f32 = 600.0;
const WALL_KICK_CLEAR: f32 = 400.0;
/// The carried ball has slipped out when it is this far from the line between the robots, mm.
const LOST: f32 = 150.0;
/// The robots hide the ball they carry, and a hidden ball stays where it was last seen. One
/// that was not seen for this long says nothing about whether it was lost.
const HIDDEN: Duration = Duration::from_millis(150);
/// The same for a ball that was placed.
const FORGOTTEN: Duration = Duration::from_secs(1);
/// How exactly the robots take their places, mm.
const ARRIVED: f32 = 20.0;
/// How far from the ball slot 1 and slot 2 back off, to the robot's centre, mm. The rules ask
/// for 500 mm to its edge, which a robot that stops a little short must still keep. The two
/// differ so that the robots never want the same place.
const RETREAT: [f32; 2] = [700.0, 900.0];
/// The least distance from a placed ball to a robot's edge, mm.
const RULE_DISTANCE: f32 = 500.0;
/// Radius around the ball for a robot that drives next to it without touching it, mm.
const NEXT_TO_BALL: f32 = 60.0;

#[derive(ConfigDerive, Clone, Copy, PartialEq, Debug)]
pub struct Cfg {
    /// How long the robots must be in place before the next step
    #[config(default = Duration::from_millis(333), range = Duration::ZERO..=Duration::from_secs(2))]
    pub settle: Duration,
    /// Distance from the ball at which the two robots line up before they carry it
    #[config(default = 250.0, unit = "mm", range = 170.0..=500.0, step = 10.0)]
    pub line_up_distance: f32,
    /// The most the pass to the robot at the target is kicked with
    #[config(default = 5000.0, unit = "mm/s", range = 0.0..=6500.0, step = 100.0)]
    pub pass_speed: f32,
    /// How far behind the target a pass would roll if nobody received it. More makes the ball
    /// arrive faster
    #[config(default = 800.0, unit = "mm", range = 0.0..=3000.0, step = 100.0)]
    pub pass_beyond: f32,
    /// Speed of the kick that brings the ball off a wall or out of a goal
    #[config(default = 3000.0, unit = "mm/s", range = 0.0..=6500.0, step = 100.0)]
    pub wall_kick_speed: f32,
}

/// What the two placers remember together.
#[derive(Record, Clone, Copy, PartialEq, Debug, Default)]
#[repr(C)]
pub struct State {
    phase: Phase,
    /// Since when the condition for the next phase has held without a break.
    held_since: Option<Timestamp>,
}

#[derive(Record, Clone, Copy, PartialEq, Debug, Default)]
#[repr(u8)]
enum Phase {
    /// Wait for the ball to stop, then pick what to do.
    #[default]
    Idle,
    /// Line up on both sides of the ball.
    LineUp,
    /// Take the ball between the two fronts to the target.
    Carry,
    /// Slot 2 kicks the ball to slot 1.
    Pass { circle: circle_ball::State },
    /// Slot 2 kicks the ball off the wall. `away_from` was picked for a ball at `ball`.
    Stuck { ball: Vec2, away_from: Angle, circle: circle_ball::State },
    /// Back slowly out of contact with the ball.
    Release,
    /// Keep the distance the rules ask for, and watch the ball.
    Done,
}

impl State {
    /// Slot 2 is to pass the ball to slot 1.
    pub fn passing(&self) -> bool {
        matches!(self.phase, Phase::Pass { .. })
    }
}

impl Phase {
    fn name(&self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::LineUp => "line up",
            Self::Carry => "carry",
            Self::Pass { .. } => "pass",
            Self::Stuck { .. } => "stuck",
            Self::Release => "release",
            Self::Done => "done",
        }
    }
}

/// Where placer `slot` (1 or 2) starts from, for the cost of the role: one on each side of
/// the ball on the line to the target, or slot 1 at the target to receive a pass.
///
/// This must be where the robot is sent. Were it next to the ball during a pass, the receiver
/// would look worse the closer it came to the target, and another robot would take over again
/// and again.
pub fn start_position(ctx: &Ctx<'_>, slot: u8) -> Vec2 {
    let ball = ctx.ball_pos();
    let Some(target) = ctx.game.placement() else { return ball };
    if slot == 1 && ctx.placement_pass {
        return target;
    }
    let to_target = target - ball;
    if to_target.length() < 10.0 {
        return ball;
    }
    let side = if slot == 1 { 1.0 } else { -1.0 };
    ball + to_target.normalize() * (side * 2.0 * ctx.robot_radius())
}

/// Once per tick, before the placers' own ticks: moves on to the next phase when its time
/// has come.
pub fn update(ctx: &Ctx<'_>, state: &mut State) {
    let placer =
        |slot: u8| Some((slot, ctx.me(ctx.robot_with_role(|role| *role == Role::BallPlacer { slot })?)?));
    // The role exists only during a placement.
    let (Some(target), Some((slot, me))) = (ctx.game.placement(), placer(1).or_else(|| placer(2))) else {
        *state = State::default();
        return;
    };
    let scene = Scene { ctx, me: &me, slot, target, ball: ctx.ball_pos(), partner: partner(ctx, slot) };
    // A phase may be over as soon as it is entered. No way through them is longer than this.
    for _ in 0..4 {
        let Some(next) = scene.next(state) else { break };
        *state = State { phase: next, held_since: None };
    }
}

pub fn tick(ctx: &Ctx<'_>, me: &Me, slot: u8, state: &mut State, order: &mut Order) {
    let normal = ctx.cfg.profiles.normal;
    let Some(target) = ctx.game.placement() else {
        skills::halt(me, normal, order);
        return;
    };
    let scene = Scene { ctx, me, slot, target, ball: ctx.ball_pos(), partner: partner(ctx, slot) };

    draw::text(
        me.position + Vec2::new(0.0, 300.0),
        100.0,
        Align::BottomCenter,
        Color::LIGHT_GRAY.with_alpha(0.8),
        format_args!("{}", state.phase.name()),
    );

    match &mut state.phase {
        Phase::Idle => skills::halt(me, normal, order),
        Phase::LineUp => {
            order.look_at(me, scene.ball);
            let place = scene.line_up()[scene.index()];
            skills::go_to_point(place, normal, order).ball = BallKeepOut::AtLeast { radius: NEXT_TO_BALL };
        }
        Phase::Carry => scene.carry(order),
        Phase::Pass { circle } => scene.pass(circle, order),
        Phase::Stuck { away_from, circle, .. } => scene.kick_off_wall(*away_from, circle, order),
        Phase::Release => {
            let place = scene.retreat();
            order.look_at(me, scene.placed_ball());
            // Straight away from the ball it cannot be touched, and a keep-out that the robot
            // starts inside of would only push it out sideways.
            let from_ball = me.position - scene.placed_ball();
            let way = (place - me.position).normalize_or_zero();
            let leaving = way.dot(from_ball) >= 0.7 * from_ball.length();
            skills::go_to_point(place, ctx.cfg.profiles.slow, order).ball =
                if leaving { BallKeepOut::Never } else { BallKeepOut::AtLeast { radius: NEXT_TO_BALL } };
        }
        Phase::Done => {
            order.look_at(me, scene.placed_ball());
            skills::go_to_point(scene.retreat(), ctx.cfg.profiles.calm, order).ball =
                BallKeepOut::AtLeast { radius: RULE_DISTANCE };
        }
    }

    // Whatever the phase, a ball that counts as placed is never kicked away again.
    if scene.ball.distance(target) <= TOLERANCE {
        order.kick = Kick::None;
    }
}

fn partner(ctx: &Ctx<'_>, slot: u8) -> Option<Me> {
    let is_partner = |role: &Role| matches!(role, Role::BallPlacer { slot: other } if *other != slot);
    ctx.me(ctx.robot_with_role(is_partner)?)
}

/// What one placer knows about the placement in this tick.
struct Scene<'a> {
    ctx: &'a Ctx<'a>,
    me: &'a Me,
    slot: u8,
    target: Vec2,
    ball: Vec2,
    partner: Option<Me>,
}

impl Scene<'_> {
    /// 0 for slot 1, 1 for slot 2.
    fn index(&self) -> usize {
        usize::from(self.slot != 1)
    }

    /// Both placers, slot 1 first.
    fn placers(&self) -> Option<[Me; 2]> {
        let partner = self.partner?;
        Some(if self.slot == 1 { [*self.me, partner] } else { [partner, *self.me] })
    }

    fn cfg(&self) -> &Cfg {
        &self.ctx.cfg.tactics.placement
    }

    /// How far behind the ball the robot that is about to kick it stands.
    fn kick_room(&self) -> f32 {
        self.ctx.cfg.tactics.circle_ball.radius
    }

    fn ball_at_rest(&self) -> bool {
        self.ctx.ball_speed() <= REST_SPEED
    }

    fn ball_seen_within(&self, age: Duration) -> bool {
        // `now` is ahead of the newest picture by the prediction.
        self.ctx.now - self.ctx.ball.last_seen - self.ctx.cfg.prediction < age
    }

    /// The direction from the ball to the target, and some direction for a ball on it.
    fn way(&self) -> Vec2 {
        (self.target - self.ball).normalize_or(Vec2::X)
    }

    /// The phase that follows the current one now, if its time has come.
    fn next(&self, state: &mut State) -> Option<Phase> {
        let settle = self.cfg().settle;
        let (ready, delay, next) = match state.phase {
            Phase::Idle => (self.ball_at_rest(), Duration::ZERO, self.choose()),
            Phase::LineUp => {
                let placed = self.ball.distance(self.target) <= PLACED;
                if !self.ball_at_rest() || !self.can_carry() || placed {
                    return Some(Phase::Idle);
                }
                let places = self.line_up();
                let arrived = self.placers().is_some_and(|placers| {
                    placers.iter().zip(places).all(|(robot, place)| robot.position.distance(place) < ARRIVED)
                });
                (arrived, settle, Phase::Carry)
            }
            Phase::Carry => {
                let Some([front, back]) = self.placers() else { return Some(Phase::Idle) };
                let between = Segment::new(front.position, back.position);
                if between.distance(self.ball) > LOST && self.ball_seen_within(HIDDEN) {
                    return Some(Phase::Idle);
                }
                let middle = front.position.midpoint(back.position);
                // A ball that still rolls would roll on once the robots let go of it.
                (middle.distance(self.target) < PLACED && self.ball_at_rest(), settle, Phase::Release)
            }
            Phase::Pass { .. } => {
                let near = self.ball.distance(self.target) < PASS_DONE;
                (self.ball_at_rest() && (near || !self.can_pass()), Duration::ZERO, Phase::Idle)
            }
            Phase::Stuck { ball, .. } => {
                let moved = ball.distance(self.ball) > UNSTUCK;
                let placed = self.ball.distance(self.target) <= TOLERANCE;
                (moved || placed, Duration::ZERO, Phase::Idle)
            }
            Phase::Release => (self.clear_of_ball(), settle, Phase::Done),
            Phase::Done => {
                let away = self.ball.distance(self.target) > PLACED && self.ball_seen_within(FORGOTTEN);
                (away, settle, Phase::Idle)
            }
        };
        if !ready {
            state.held_since = None;
            return None;
        }
        let since = *state.held_since.get_or_insert(self.ctx.now);
        (self.ctx.now - since >= delay).then_some(next)
    }

    /// What to do with a ball at rest.
    fn choose(&self) -> Phase {
        let distance = self.ball.distance(self.target);
        if distance > PLACED {
            let (wall_distance, _) = self.nearest_wall();
            let stuck = wall_distance < WALL_ROOM || crate::know::ball_in_goal(self.ctx);
            if !stuck && distance > PASS_OVER && self.can_pass() {
                return Phase::Pass { circle: Default::default() };
            }
            if !stuck && distance <= PASS_OVER && self.can_carry() {
                return Phase::LineUp;
            }
            if distance > TOLERANCE {
                let away_from = self.wall_kick_side();
                return Phase::Stuck { ball: self.ball, away_from, circle: Default::default() };
            }
        }
        // From here on the ball is good where it is.
        if self.clear_of_ball() { Phase::Done } else { Phase::Release }
    }

    /// Both robots are as far from the placed ball as the rules ask.
    fn clear_of_ball(&self) -> bool {
        let clear = |robot: &Me| {
            robot.position.distance(self.placed_ball()) >= RULE_DISTANCE + self.ctx.robot_radius()
        };
        clear(self.me) && self.partner.as_ref().is_none_or(clear)
    }

    /// Where the two robots line up, slot 1 first.
    fn line_up(&self) -> [Vec2; 2] {
        let offset = self.way() * self.cfg().line_up_distance;
        [self.ball + offset, self.ball - offset]
    }

    /// Both robots have room beside the ball, and no goal stands in their way.
    fn can_carry(&self) -> bool {
        let places = self.line_up();
        let radius = self.ctx.robot_radius();
        places.iter().all(|place| self.standable(*place, 0.0))
            && self.clear_of_goals(Segment::new(places[1], places[0]), radius)
            && self.clear_of_goals(Segment::new(places[1], self.target + self.way() * radius), radius)
    }

    /// The kicker has room behind the ball, and no goal stands in the ball's way.
    fn can_pass(&self) -> bool {
        let kicker = self.ball - self.way() * self.kick_room();
        self.standable(kicker, 0.0)
            && self.clear_of_goals(Segment::new(kicker, self.target), self.ctx.ball_radius())
    }

    fn carry(&self, order: &mut Order) {
        let ctx = self.ctx;
        let Some([front, back]) = self.placers() else { return };
        // The line between the robots, not the one to the target: that one turns around when
        // the robots get there.
        let axis = (back.position - front.position).normalize_or(-self.way());
        let outward = if self.slot == 1 { -axis } else { axis };
        order.face = Angle::from_vec(-outward);
        // Each robot's front goes to the target itself. The ball is in between, so both keep
        // pressing it.
        let place = self.target + outward * self.me.front;
        let drive = skills::go_to_point(place, ctx.cfg.profiles.slow, order);
        drive.no_obstacles = true;
        drive.ball = BallKeepOut::Never;
    }

    fn pass(&self, circle: &mut circle_ball::State, order: &mut Order) {
        // The ball that touches the receiver's front lies on the target.
        let receive_at = |robot: &Me| self.target + self.way() * (robot.front + self.ctx.ball_radius());
        if self.slot == 1 {
            wait_for_ball(self.ctx, self.me, receive_at(self.me), order);
            return;
        }
        if self.ball.distance(self.target) < PASS_DONE {
            // Still rolling towards the receiver. A second kick from here would bounce off it.
            order.look_at(self.me, self.ball);
            return;
        }
        let ready =
            self.partner.is_some_and(|robot| robot.position.distance(receive_at(&robot)) < RECEIVER_READY);
        let kick = if ready { Kick::Flat { speed: self.pass_speed() } } else { Kick::None };
        circle_ball::tick(self.ctx, self.me, Angle::from_vec(-self.way()), kick, circle, order);
    }

    /// Hard enough for the ball to get to the receiver, and no harder than it can stop.
    fn pass_speed(&self) -> f32 {
        let distance = self.ball.distance(self.target) + self.cfg().pass_beyond;
        skills::kick::speed_to_roll(self.ctx, distance, self.cfg().pass_speed)
    }

    fn kick_off_wall(&self, away_from: Angle, circle: &mut circle_ball::State, order: &mut Order) {
        if self.slot != 1 {
            let kick = Kick::Flat { speed: self.cfg().wall_kick_speed };
            circle_ball::tick(self.ctx, self.me, away_from, kick, circle, order);
            return;
        }
        // Out of the kicker's place and out of the ball's way.
        order.look_at(self.me, self.ball);
        if self.me.position.distance(self.ball) < WALL_KICK_CLEAR {
            let (_, normal) = self.nearest_wall();
            let area = self.ctx.field.walled_area(self.ctx.robot_radius());
            let place = area.nearest_inside(self.ball + normal * WALL_KICK_WAIT);
            skills::go_to_point(place, self.ctx.cfg.profiles.normal, order).ball =
                BallKeepOut::AtLeast { radius: NEXT_TO_BALL };
        }
    }

    /// The side of a ball at a wall from which to kick it, as a direction from the ball.
    ///
    /// Of the two sides that let the ball bounce past the robot, one may be inside the wall or
    /// a goal. Of two free ones, that from which the ball bounces towards the target is better.
    fn wall_kick_side(&self) -> Angle {
        let (_, normal) = self.nearest_wall();
        let normal = Angle::from_vec(normal);
        let turn = Angle::from_deg(WALL_KICK_ANGLE);
        let sides = [normal + turn, normal - turn];
        let [left, right] = sides.map(|side| {
            let place = self.ball + side.to_vec() * self.kick_room();
            // Free space on the far side of a wall is no use.
            self.standable(place, WALL_SLACK) && self.clear_of_goals(Segment::new(self.ball, place), 0.0)
        });
        match (left, right) {
            (true, false) => sides[0],
            (false, true) => sides[1],
            // Straight at the wall: the only side left.
            (false, false) => normal,
            (true, true) => {
                // From the left the ball leaves to the right.
                let to_right = sides[1].to_vec() - sides[0].to_vec();
                let gain = to_right.dot(self.target - self.ball);
                // With the target straight ahead, towards the middle of the field.
                let gain = if gain.abs() > 1.0 { gain } else { to_right.dot(-self.ball) };
                if gain >= 0.0 { sides[0] } else { sides[1] }
            }
        }
    }

    /// The placed ball. One that is hidden may seem to lie where the robots picked it up.
    fn placed_ball(&self) -> Vec2 {
        if self.ball.distance(self.target) <= TOLERANCE { self.ball } else { self.target }
    }

    /// Where this robot goes when the ball is placed: straight away from the ball, or as close
    /// to that as the walls allow.
    fn retreat(&self) -> Vec2 {
        const STEP: f32 = 15.0;
        let ball = self.placed_ball();
        let away = self.me.position - ball;
        let away = if away.length() > 1.0 { Angle::from_vec(away) } else { self.me.angle.opposite() };
        let distance = RETREAT[self.index()];
        let at = |angle: Angle| ball + angle.to_vec() * distance;
        for step in 0..=(180.0 / STEP) as u8 {
            let turn = Angle::from_deg(f32::from(step) * STEP);
            let best = [at(away + turn), at(away - turn)]
                .into_iter()
                .filter(|place| self.standable(*place, 0.0))
                .min_by(|a, b| a.length_squared().total_cmp(&b.length_squared()));
            if let Some(place) = best {
                return place;
            }
        }
        at(away)
    }

    /// A robot fits at `place`, or would if the walls were `slack` mm farther away.
    fn standable(&self, place: Vec2, slack: f32) -> bool {
        let room = self.ctx.robot_radius() - slack;
        self.ctx.field.walled_area(room).contains(place)
            && self.goal_walls().iter().all(|wall| wall.distance(place) >= room)
    }

    /// Something of `radius` can move along `way` without hitting a goal.
    fn clear_of_goals(&self, way: Segment, radius: f32) -> bool {
        self.goal_walls().iter().all(|wall| {
            intersect::segment_segment(way, *wall).is_none()
                && wall.distance(way.start) >= radius
                && wall.distance(way.end) >= radius
                && way.distance(wall.start) >= radius
                && way.distance(wall.end) >= radius
        })
    }

    /// The walls of both goals. The side walls go on to the wall behind the field, as nothing
    /// fits behind a goal.
    fn goal_walls(&self) -> [Segment; 6] {
        let field = self.ctx.field;
        let line = field.half_length();
        let back = line + field.goal_depth;
        let end = line + field.boundary_width_goal_line.max(field.goal_depth);
        let mouth = field.goal_width / 2.0;
        let wall = |x: f32, a: Vec2, b: Vec2| Segment::new(Vec2::new(x * a.x, a.y), Vec2::new(x * b.x, b.y));
        let side = |x: f32, y: f32| wall(x, Vec2::new(line, y), Vec2::new(end, y));
        let behind = |x: f32| wall(x, Vec2::new(back, -mouth), Vec2::new(back, mouth));
        [
            side(-1.0, -mouth),
            side(-1.0, mouth),
            behind(-1.0),
            side(1.0, -mouth),
            side(1.0, mouth),
            behind(1.0),
        ]
    }

    /// The distance of the ball from the nearest wall, and the direction from that wall into
    /// the free space. The distance is negative for a ball that seems to be beyond the walls.
    fn nearest_wall(&self) -> (f32, Vec2) {
        let ball = self.ball;
        let outer = self.ctx.field.walled_area(0.0).max;
        // Towards the field also when the ball is seen a little inside the wall.
        let inward = |along: f32| if along > 0.0 { -1.0 } else { 1.0 };
        let mut nearest = (outer.x - ball.x.abs(), Vec2::new(inward(ball.x), 0.0));
        let to_side = outer.y - ball.y.abs();
        if to_side < nearest.0 {
            nearest = (to_side, Vec2::new(0.0, inward(ball.y)));
        }
        for wall in self.goal_walls() {
            let from_wall = ball - wall.closest_point(ball);
            if from_wall.length() < nearest.0 {
                nearest = (from_wall.length(), from_wall.normalize_or(-ball.normalize_or(Vec2::X)));
            }
        }
        nearest
    }
}

#[cfg(test)]
mod tests {
    use base::Vec3;
    use base::msg::GameState;
    use base::rng::Rng;
    use testkit::assert_close;

    use super::*;
    use crate::testing::{self, US, id};

    const TARGET: Vec2 = Vec2::new(1000.0, 500.0);

    /// Our placement at `target` with the ball at rest, and robot 1 as slot 1, robot 2 as
    /// slot 2.
    fn scene(target: Vec2, ball: Vec2, placers: [Vec2; 2]) -> testing::Scene {
        let mut scene = testing::Scene::new();
        scene.game(GameState::BallPlacement { team: US, target });
        scene.ball(ball, Vec2::ZERO);
        for (index, place) in placers.into_iter().enumerate() {
            scene.us(index + 1, place.x, place.y);
            scene.roles[index + 1] = Some(Role::BallPlacer { slot: index as u8 + 1 });
        }
        scene
    }

    /// One tick of both placers.
    fn step(scene: &testing::Scene, state: &mut State) -> [Order; 2] {
        update(&scene.ctx(), state);
        core::array::from_fn(|index| {
            let me = scene.me(index + 1);
            let mut order = Order::new(&me);
            tick(&scene.ctx(), &me, index as u8 + 1, state, &mut order);
            order
        })
    }

    /// Moves the robots as ordered, as if they could turn on the spot and had no inertia.
    fn follow(scene: &mut testing::Scene, orders: &[Order; 2], dt: Duration) {
        scene.world.time += dt;
        if let Some(ball) = &mut scene.world.ball {
            ball.last_seen = scene.world.time;
        }
        for (index, order) in orders.iter().enumerate() {
            let nav::Request::Move(drive) = order.drive else { continue };
            let robot = scene.world.robots[US.index()].get_mut(id(index + 1)).unwrap();
            let step =
                (drive.target - robot.position).clamp_length_max(drive.profile.speed * dt.as_secs_f32());
            robot.position += step;
            robot.angle = order.face;
        }
    }

    fn in_phase(phase: Phase) -> State {
        State { phase, held_since: None }
    }

    fn wall_kick(target: Vec2, ball: Vec2) -> Option<Angle> {
        let scene = scene(target, ball, [Vec2::ZERO, Vec2::new(0.0, 1000.0)]);
        let mut state = State::default();
        step(&scene, &mut state);
        match state.phase {
            Phase::Stuck { away_from, .. } => Some(away_from),
            _ => None,
        }
    }

    #[test]
    fn placers_leave_a_placed_ball_alone_and_get_clear() {
        // The ball 90 mm off the target, in the direction the robots leave in.
        for offset in [Vec2::ZERO, Vec2::new(90.0, 0.0), Vec2::new(-90.0, 0.0)] {
            let ball = TARGET + offset;
            let places = [ball + Vec2::new(96.0, 0.0), ball - Vec2::new(96.0, 0.0)];
            let mut scene = scene(TARGET, ball, places);
            let mut state = State::default();
            for _ in 0..400 {
                let orders = step(&scene, &mut state);
                for order in orders {
                    assert_eq!((order.kick, order.dribbler), (Kick::None, None));
                }
                follow(&mut scene, &orders, Duration::from_millis(10));
            }
            assert_eq!(state.phase, Phase::Done);
            for robot in [1, 2] {
                let distance = scene.me(robot).position.distance(ball);
                assert!(
                    distance >= RULE_DISTANCE + 90.0,
                    "robot {robot}: {distance} mm, ball off by {offset}"
                );
            }
        }
    }

    #[test]
    fn placers_find_room_to_retreat_next_to_a_wall() {
        // A hall with walls close to the lines, and the target near the corner.
        let mut field = base::field::FieldGeometry::DIVISION_B;
        (field.boundary_width, field.boundary_width_goal_line) = (250.0, 250.0);
        let target = Vec2::new(4300.0, 2800.0);
        for angle in 0..36 {
            let from = Angle::from_deg(angle as f32 * 10.0).to_vec() * 100.0;
            let mut scene = scene(target, target, [target + from, target - from]);
            scene.world.field = field;
            let orders = step(&scene, &mut State::default());
            let places = orders.map(|order| order.target().unwrap());
            for place in places {
                assert!(field.walled_area(field.robot_radius).contains(place), "{place}");
                assert!(place.distance(target) >= RULE_DISTANCE + field.robot_radius - 0.1);
            }
            assert!(places[0].distance(places[1]) > 2.0 * field.robot_radius);
        }
    }

    #[test]
    fn the_carry_ends_with_the_ball_on_the_target() {
        // Also with the middle between the robots past the target, or on it.
        for middle in [TARGET - Vec2::new(300.0, 0.0), TARGET, TARGET + Vec2::new(5.0, -3.0)] {
            let axis = Vec2::new(96.0, 0.0);
            let mut scene = scene(TARGET, middle, [middle + axis, middle - axis]);
            scene.cfg.robots[2].center_to_dribbler = 80.0;
            let orders = step(&scene, &mut in_phase(Phase::Carry));
            for (index, order) in orders.iter().enumerate() {
                let front = order.target().unwrap() + order.face.to_vec() * scene.me(index + 1).front;
                assert!(front.distance(TARGET) < 0.1, "{front}");
            }
            // Slot 1 stays the one on the far side.
            assert!(orders[0].target().unwrap().x > orders[1].target().unwrap().x);
            assert_close!(orders[0].face.distance(orders[1].face), base::math::PI, 1e-3);
        }
    }

    #[test]
    fn a_ball_that_still_rolls_is_not_released() {
        let axis = Vec2::new(150.0, 0.0);
        let mut scene = scene(TARGET, TARGET, [TARGET + axis, TARGET - axis]);
        scene.ball(TARGET, Vec2::new(300.0, 0.0));
        let mut state = in_phase(Phase::Carry);
        for _ in 0..100 {
            step(&scene, &mut state);
            scene.world.time += Duration::from_millis(10);
        }
        assert_eq!(state, in_phase(Phase::Carry));
        scene.ball(TARGET, Vec2::ZERO);
        for _ in 0..50 {
            step(&scene, &mut state);
            scene.world.time += Duration::from_millis(10);
        }
        assert_eq!(state.phase, Phase::Release);
    }

    #[test]
    fn a_hidden_ball_is_not_a_lost_one() {
        let ball = TARGET - Vec2::new(1000.0, 0.0);
        let axis = Vec2::new(96.0, 0.0);
        let middle = ball + Vec2::new(400.0, 0.0);
        let mut scene = scene(TARGET, ball, [middle + axis, middle - axis]);
        let mut state = in_phase(Phase::Carry);
        scene.world.time += Duration::from_millis(800);
        step(&scene, &mut state);
        assert_eq!(state.phase, Phase::Carry);
        // Seen where the robots are not: they lost it.
        scene.ball(ball, Vec2::ZERO);
        step(&scene, &mut state);
        assert_eq!(state.phase, Phase::LineUp);
    }

    #[test]
    fn a_placer_that_takes_over_in_a_carry_carries_on() {
        let middle = TARGET - Vec2::new(500.0, 0.0);
        let axis = Vec2::new(96.0, 0.0);
        let mut scene = scene(TARGET, middle, [middle + axis, middle - axis]);
        let mut state = in_phase(Phase::Carry);
        step(&scene, &mut state);
        // Robot 1 is gone, and robot 3 beside it is slot 1 now.
        scene.world.robots[US.index()].remove(id(1));
        scene.roles[1] = None;
        scene.us(3, middle.x + 96.0, middle.y + 10.0);
        scene.roles[3] = Some(Role::BallPlacer { slot: 1 });
        update(&scene.ctx(), &mut state);
        assert_eq!(state.phase, Phase::Carry);
        for (robot, slot) in [(3, 1), (2, 2)] {
            let me = scene.me(robot);
            let mut order = Order::new(&me);
            tick(&scene.ctx(), &me, slot, &mut state, &mut order);
            let nav::Request::Move(drive) = order.drive else { panic!("robot {robot} stands still") };
            // Both press the ball towards the target.
            assert_eq!(drive.ball, BallKeepOut::Never, "robot {robot}");
            assert!(drive.target.distance(TARGET) < 100.0, "robot {robot}: {}", drive.target);
        }
    }

    #[test]
    fn a_ball_that_ends_up_on_the_target_is_not_lined_up_for() {
        let places = [TARGET + Vec2::new(250.0, 0.0), TARGET - Vec2::new(250.0, 0.0)];
        let scene = scene(TARGET, TARGET + Vec2::new(30.0, 0.0), places);
        let mut state = in_phase(Phase::LineUp);
        step(&scene, &mut state);
        assert_eq!(state.phase, Phase::Release);
    }

    #[test]
    fn the_placement_is_done_when_both_robots_are_clear_of_the_ball() {
        let far = RULE_DISTANCE + 200.0;
        let mut scene = scene(TARGET, TARGET, [TARGET + Vec2::new(far, 0.0), TARGET - Vec2::new(150.0, 0.0)]);
        let mut state = in_phase(Phase::Release);
        for _ in 0..100 {
            step(&scene, &mut state);
            scene.world.time += Duration::from_millis(10);
        }
        // Slot 2 is still at the ball.
        assert_eq!(state.phase, Phase::Release);
        scene.us(2, TARGET.x - far, TARGET.y);
        for _ in 0..100 {
            step(&scene, &mut state);
            scene.world.time += Duration::from_millis(10);
        }
        assert_eq!(state.phase, Phase::Done);
    }

    #[test]
    fn the_receiver_of_a_pass_is_judged_by_the_way_to_the_target() {
        let (ball, target) = (Vec2::new(-2500.0, 0.0), Vec2::new(2500.0, 500.0));
        let mut scene = scene(target, ball, [target, ball - Vec2::new(200.0, 0.0)]);
        let mut state = State::default();
        for passing in [false, true] {
            if passing {
                state = in_phase(Phase::Pass { circle: circle_ball::State::default() });
            }
            scene.placement_pass = state.passing();
            assert_eq!(state.passing(), passing);
            let [receiver, kicker] = [1, 2].map(|slot| start_position(&scene.ctx(), slot));
            assert_eq!(receiver == target, passing, "{receiver}");
            assert_eq!(receiver.distance(ball) < 300.0, !passing, "{receiver}");
            assert!(kicker.distance(ball) < 300.0, "{kicker}");
        }
    }

    #[test]
    fn a_pass_is_kicked_hard_enough_to_arrive() {
        for distance in [4500.0, 6000.0, 9000.0] {
            let ball = Vec2::new(-4500.0, 0.0);
            let target = ball + Vec2::new(distance, 0.0);
            let scene = scene(target, ball, [target, ball]);
            let ctx = scene.ctx();
            let me = scene.me(2);
            let placement = Scene { ctx: &ctx, me: &me, slot: 2, target, ball, partner: None };
            let speed = placement.pass_speed();
            let kicked = base::msg::BallState {
                position: ball.extend(0.0),
                velocity: Vec3::new(speed, 0.0, 0.0),
                ..Default::default()
            };
            let rest = base::ball::rest_position(&kicked, &ctx.world.ball_model);
            assert!(speed <= scene.cfg.tactics.placement.pass_speed);
            assert!(rest.x >= target.x, "{distance} mm at {speed} mm/s stops {} mm short", target.x - rest.x);
            // And not much harder than that: the receiver has to stop it.
            assert!(rest.x <= target.x + scene.cfg.tactics.placement.pass_beyond + 10.0, "{speed} mm/s");
        }
    }

    #[test]
    fn the_wall_kicker_stands_where_a_robot_fits() {
        let field = base::field::FieldGeometry::DIVISION_A;
        let outer = field.walled_area(21.0).max;
        let mouth = field.goal_width / 2.0;
        let back = field.half_length() + field.goal_depth;
        for (x, y) in [
            (outer.x, outer.y),
            (outer.x, 3000.0),
            (0.0, outer.y),
            // In the goal: in its corner, at a side, at the back.
            (back - 21.0, mouth - 21.0),
            (back - 100.0, mouth - 21.0),
            (back - 21.0, 0.0),
            // Outside, beside the goal.
            (outer.x, mouth + 21.0),
        ] {
            for (sx, sy) in [(1.0, 1.0), (1.0, -1.0), (-1.0, 1.0), (-1.0, -1.0)] {
                let ball = Vec2::new(sx * x, sy * y);
                let side = wall_kick(Vec2::new(sx * 3000.0, sy * 2500.0), ball).expect("the ball is stuck");
                let place = ball + side.to_vec() * crate::Config::default().tactics.circle_ball.radius;
                assert!(field.walled_area(field.robot_radius - 1.0).contains(place), "{ball}: {place}");
                let inside_net = place.y.abs() < mouth && place.x.abs() > back - field.robot_radius + 1.0;
                assert!(!inside_net, "{ball}: {place}");
            }
        }
    }

    #[test]
    fn a_ball_seen_inside_a_wall_is_kicked_from_the_field() {
        let field = base::field::FieldGeometry::DIVISION_A;
        let ball = Vec2::new(0.0, field.walled_area(0.0).max.y + 5.0);
        let side = wall_kick(Vec2::new(0.0, 4300.0), ball).expect("the ball is stuck");
        assert!(side.to_vec().y < 0.0, "{side:?}");
    }

    #[test]
    fn without_room_behind_the_ball_the_robots_settle_on_the_wall_kick() {
        // 200 mm from the wall: far enough to not be at it, too close to stand behind it. The
        // second target is far enough for a pass.
        for (target, x) in [(Vec2::new(0.0, 4300.0), 0.0), (Vec2::new(0.0, 0.0), 0.0)] {
            let mut scene = scene(target, Vec2::new(x, 5000.0), [Vec2::ZERO, Vec2::new(500.0, 0.0)]);
            let mut state = State::default();
            step(&scene, &mut state);
            assert!(matches!(state.phase, Phase::Stuck { .. }), "{state:?}");
            for _ in 0..50 {
                scene.world.time += Duration::from_millis(10);
                step(&scene, &mut state);
                assert!(matches!(state.phase, Phase::Stuck { .. }), "{state:?}");
            }
        }
    }

    #[test]
    fn a_pass_that_ends_at_a_wall_does_not_wait_forever() {
        let ball = Vec2::new(-3000.0, 5150.0);
        let scene = scene(Vec2::new(3000.0, 4300.0), ball, [Vec2::ZERO, Vec2::new(500.0, 0.0)]);
        let mut state = in_phase(Phase::Pass { circle: Default::default() });
        step(&scene, &mut state);
        assert!(matches!(state.phase, Phase::Stuck { .. }), "{state:?}");
    }

    #[test]
    fn the_ball_is_not_carried_through_a_goal() {
        // Behind the goal line on one side of the goal, with the target on the other.
        let ball = Vec2::new(6250.0, 1300.0);
        let scene = scene(Vec2::new(5900.0, -1300.0), ball, [Vec2::ZERO, Vec2::new(500.0, 0.0)]);
        let mut state = State::default();
        step(&scene, &mut state);
        assert!(matches!(state.phase, Phase::Stuck { .. }), "{state:?}");
    }

    #[test]
    fn orders_are_finite_apart_and_never_kick_a_placed_ball() {
        let mut rng = Rng::new(7);
        for case in 0..2000 {
            let field = base::field::FieldGeometry::DIVISION_A;
            let point = |rng: &mut Rng, area: base::geom::Rect| {
                Vec2::new(rng.range(area.min.x, area.max.x), rng.range(area.min.y, area.max.y))
            };
            let target = point(&mut rng, field.playing_area(-200.0));
            let ball = match case % 3 {
                0 => target,
                1 => target + rng.in_circle(Vec2::ZERO, 150.0),
                _ => point(&mut rng, field.walled_area(21.0)),
            };
            let places = [ball + rng.in_circle(Vec2::ZERO, 900.0), ball + rng.in_circle(Vec2::ZERO, 900.0)];
            let scene = scene(target, ball, places);
            let start = Vec2::new(ball.x + 60.0, ball.y);
            for phase in [
                Phase::Idle,
                Phase::LineUp,
                Phase::Carry,
                Phase::Pass { circle: Default::default() },
                Phase::Stuck { ball: start, away_from: Angle::ZERO, circle: Default::default() },
                Phase::Release,
                Phase::Done,
            ] {
                let mut state = in_phase(phase);
                let orders = step(&scene, &mut state);
                let targets = orders.map(|order| order.target());
                assert!(targets.iter().flatten().all(|target| target.is_finite()), "case {case}, {phase:?}");
                // On its way round the ball the wall kicker heads for a point that depends on
                // where it is, which is a waypoint and no place to stand.
                let circling = matches!(state.phase, Phase::Stuck { .. });
                if let ([Some(a), Some(b)], false) = (targets, circling) {
                    assert!(a.distance(b) > 100.0, "case {case}, {phase:?}: {a} and {b}");
                }
                if state.phase == Phase::LineUp {
                    let area = field.walled_area(field.robot_radius);
                    assert!(targets.iter().flatten().all(|target| area.contains(*target)), "case {case}");
                }
                if ball.distance(target) <= TOLERANCE {
                    assert!(orders.iter().all(|order| order.kick == Kick::None), "case {case}, {phase:?}");
                }
            }
        }
    }

    #[test]
    fn phases_change_after_a_time_and_not_after_a_number_of_ticks() {
        let ball = TARGET - Vec2::new(1000.0, 0.0);
        let places = [ball + Vec2::new(250.0, 0.0), ball - Vec2::new(250.0, 0.0)];
        for dt in [Duration::from_millis(4), Duration::from_millis(16)] {
            let mut scene = scene(TARGET, ball, places);
            let start = scene.world.time;
            let mut state = State::default();
            while state.phase != Phase::Carry {
                scene.world.time += dt;
                step(&scene, &mut state);
                assert!(scene.world.time - start < Duration::from_secs(1));
            }
            let settle = scene.cfg.tactics.placement.settle;
            let took = scene.world.time - start;
            // The first tick starts the clock.
            assert!(took >= settle + dt && took <= settle + dt * 2, "{took:?} at {dt:?}");
        }
    }

    #[test]
    fn a_mirrored_scene_gives_mirrored_orders() {
        let mirror = |point: Vec2| Vec2::new(point.x, -point.y);
        let mut rng = Rng::new(11);
        let area = base::field::FieldGeometry::DIVISION_A.walled_area(21.0).max;
        for case in 0..2000 {
            let mut point = |size: Vec2| Vec2::new(rng.range(-size.x, size.x), rng.range(-size.y, size.y));
            let target = point(Vec2::new(5800.0, 4300.0));
            let ball = match case % 4 {
                0 => target + point(Vec2::splat(100.0)),
                1 => target + point(Vec2::splat(1500.0)),
                // At the touch line's wall.
                2 => Vec2::new(point(area).x, area.y),
                _ => point(area),
            };
            let places = [ball + point(Vec2::splat(700.0)), ball + point(Vec2::splat(700.0))];
            let mut state = State::default();
            let mut mirrored = state;
            let orders = step(&scene(target, ball, places), &mut state);
            let other = step(&scene(mirror(target), mirror(ball), places.map(mirror)), &mut mirrored);
            let (a, b) = (state.phase, mirrored.phase);
            assert_eq!(a.name(), b.name(), "case {case}");
            if let (Phase::Stuck { away_from: a, .. }, Phase::Stuck { away_from: b, .. }) = (a, b) {
                assert_close!(a.distance(-b), 0.0, 1e-3, "case {case}");
            }
            for index in 0..2 {
                assert_close!(orders[index].face.distance(-other[index].face), 0.0, 1e-3, "case {case}");
                match (orders[index].target(), other[index].target()) {
                    (Some(a), Some(b)) => assert!(a.distance(mirror(b)) < 1.0, "case {case}: {a}, {b}"),
                    (a, b) => assert_eq!(a, b, "case {case}"),
                }
            }
        }
    }
}
