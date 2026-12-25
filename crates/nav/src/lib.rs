//! Navigation: how each robot gets to where soccer wants it without hitting anything.
//!
//! Soccer hands in one [`Request`] per robot it wants moved. For each, [`tick`] builds the
//! robot's obstacle [`map`] from the world and the rules in force ([`obstacles`]), lets the
//! [`planner`] pick the point to drive to now, lays a bang-bang trajectory ([`traj`]) to it
//! and answers with the velocity to command. The robots are planned in parallel, one job
//! each.
//!
//! The world is the one soccer sees: our goal at -x.

#![forbid(unsafe_code)]
#![forbid(clippy::disallowed_macros, clippy::disallowed_methods, clippy::disallowed_types)]

pub mod map;
pub mod obstacles;
pub mod planner;
pub mod traj;

use base::msg::{TickInfo, WorldFrame};
use base::rng::Rng;
use base::{Duration, MAX_ROBOTS, Record, RobotArray, RobotId, TeamColor, Vec2};
use config::Config as ConfigDerive;
use jobs::Jobs;
use record::{Color, Style, draw, plot};

use crate::map::{Kind, Map, Mask, Shape, TraceCfg};
use crate::obstacles::ObstacleCfg;
use crate::planner::{Memory, PlannerCfg};
use crate::traj::{Chained, Path, Profile, Traj2, bang_bang, full_stop};

/// Everything that can be tuned in navigation.
#[derive(ConfigDerive, Clone, Copy, PartialEq, Debug)]
pub struct Config {
    pub planner: PlannerCfg,
    pub trace: TraceCfg,
    pub obstacles: ObstacleCfg,
    pub brake: BrakeCfg,
    /// Top speed while the referee wants slow robots: during stop and timeouts
    #[config(default = 900.0, unit = "mm/s", range = 0.0..=1500.0, step = 50.0)]
    pub slow_speed: f32,
    /// The longest tick the commanded velocity is advanced by, so that a stalled tick is not
    /// followed by a jump in speed
    #[config(default = Duration::from_millis(30), range = Duration::from_millis(1)..=Duration::from_millis(200))]
    pub max_tick: Duration,
}

/// Braking hard when the robot is about to run into something.
#[derive(ConfigDerive, Clone, Copy, PartialEq, Debug)]
pub struct BrakeCfg {
    /// Brake when the planned trajectory hits a robot, the ball or a goal wall
    #[config(default = false)]
    pub enabled: bool,
    /// A collision below this speed is accepted: the robot brakes only above it and only
    /// down to it
    #[config(default = 500.0, unit = "mm/s", range = 0.0..=4000.0, step = 50.0)]
    pub above_speed: f32,
    /// How hard it brakes
    #[config(default = 8000.0, unit = "mm/s²", range = 500.0..=20000.0, step = 100.0)]
    pub accel: f32,
    /// How far ahead a collision counts, in times of what it takes to brake down to
    /// `above_speed`
    #[config(default = 3.0, range = 1.0..=10.0, step = 0.5)]
    pub lookahead: f32,
}

/// What a robot should do this tick.
#[derive(Record, Clone, Copy, PartialEq, Debug)]
#[repr(u8)]
pub enum Request {
    Move(Move),
    /// Brake straight to rest with this deceleration, mm/s², ignoring obstacles. With none,
    /// rest is commanded at once.
    Brake {
        accel: f32,
    },
}

/// Stays put.
impl Default for Request {
    fn default() -> Self {
        Self::Brake { accel: 0.0 }
    }
}

/// Drive to `target` and stop there.
#[derive(Record, Clone, Copy, PartialEq, Debug)]
#[repr(C)]
pub struct Move {
    pub target: Vec2,
    pub profile: Profile,
    pub ball: BallKeepOut,
    /// Avoid nothing but the edge of the area.
    pub no_obstacles: bool,
    /// Keep robots at their true size instead of growing them with speed. For work close to
    /// the ball.
    pub exact_margins: bool,
    /// Never brake for an imminent collision.
    pub no_brake: bool,
    /// May enter our own penalty area: the goalkeeper.
    pub enter_own_penalty_area: bool,
    /// Stay out of the opponent's half, also when the game state does not ask for it.
    pub avoid_opp_half: bool,
    /// Keep away from the line between the ball and the placement target, also when it is
    /// not their placement.
    pub avoid_placement_line: bool,
}

impl Move {
    /// To `target`, avoiding everything the game state asks for.
    pub fn to(target: Vec2, profile: Profile) -> Self {
        Self {
            target,
            profile,
            ball: BallKeepOut::Rules,
            no_obstacles: false,
            exact_margins: false,
            no_brake: false,
            enter_own_penalty_area: false,
            avoid_opp_half: false,
            avoid_placement_line: false,
        }
    }
}

/// How far to stay from the ball.
#[derive(Record, Clone, Copy, PartialEq, Debug, Default)]
#[repr(u8)]
pub enum BallKeepOut {
    /// As far as the rules ask in this game state, which is not at all while we may play.
    #[default]
    Rules,
    /// Not at all, whatever the game state: for the robot that has to touch the ball.
    Never,
    /// The full distance of a stopped game.
    Full,
    /// `radius` mm, or the full distance when the rules ask for it.
    AtLeast { radius: f32 },
    /// `radius` mm, whatever the game state.
    Exactly { radius: f32 },
}

/// What one tick of navigation is given.
pub struct Input<'a> {
    pub tick: TickInfo,
    /// As soccer sees it: predicted to the tick time, our goal at -x.
    pub world: &'a WorldFrame,
    /// The team the requests are for.
    pub team: TeamColor,
    /// A robot without a request gets no motion, and neither does one that is not in the
    /// world or whose position is not a number.
    pub requests: &'a RobotArray<Request>,
}

/// What one tick of navigation gives.
#[derive(Record, Clone, Copy, PartialEq, Debug, Default)]
#[repr(C)]
pub struct Output {
    /// One entry per request that was served.
    pub robots: RobotArray<Motion>,
}

/// What to do with one robot now.
#[derive(Record, Clone, Copy, PartialEq, Debug, Default)]
#[repr(C)]
pub struct Motion {
    /// The velocity to command, mm/s.
    pub velocity: Vec2,
    /// Where the robot is driving right now: its target, or a point on the way round what is
    /// between.
    pub waypoint: Vec2,
    /// Braking hard because a collision is imminent.
    pub braking: bool,
}

/// What navigation remembers between ticks.
#[derive(Record, Clone, Copy, PartialEq, Debug)]
#[repr(C)]
pub struct State {
    pub robots: [RobotNav; MAX_ROBOTS],
}

/// What navigation remembers about one robot.
#[derive(Record, Clone, Copy, PartialEq, Debug)]
#[repr(C)]
pub struct RobotNav {
    /// The velocity commanded last tick, which the next plan starts from. Zero for a robot
    /// that was not moved.
    pub motion: Vec2,
    pub memory: Memory,
}

impl State {
    /// Every robot draws its random numbers from a stream of its own, so a plan does not
    /// depend on which other robots are planned or on which thread.
    pub fn new(seed: u64) -> Self {
        Self {
            robots: core::array::from_fn(|robot| RobotNav {
                motion: Vec2::ZERO,
                memory: Memory::new(Rng::stream(seed, robot as u64)),
            }),
        }
    }

    /// The velocity last commanded to `id`.
    pub fn motion(&self, id: RobotId) -> Vec2 {
        self.robots[id.index()].motion
    }
}

/// One robot's job: what goes in, and what comes out for the state, the output and the
/// drawing.
#[derive(Clone, Copy)]
struct Slot {
    request: Option<Request>,
    nav: RobotNav,
    done: Option<Done>,
}

#[derive(Clone, Copy)]
struct Done {
    motion: Motion,
    /// What the robot follows from now.
    trajectory: Traj2,
    /// The whole way to the target, when it is not straight.
    detour: Option<Chained>,
    target: Vec2,
    stats: planner::Stats,
    dropped_obstacles: u32,
    /// The way is not clear and no way round was found.
    stuck: bool,
}

/// Plans every robot that has a request and is in the world. Draws and plots what it did.
pub fn tick(state: &mut State, input: &Input<'_>, cfg: &Config, jobs: &mut Jobs, out: &mut Output) {
    let robots = input.world.team(input.team);
    let mut slots: [Slot; MAX_ROBOTS] = core::array::from_fn(|robot| Slot {
        request: input.requests.get(RobotId::from_index(robot)).copied(),
        nav: state.robots[robot],
        done: None,
    });

    // How far along its trajectory the robot is when the command takes effect: one tick.
    let dt = input.tick.dt.max(Duration::ZERO).min(cfg.max_tick).as_secs_f32();
    jobs.for_each(&mut slots, |robot, slot| {
        let id = RobotId::from_index(robot);
        // A robot at a place that is not a number is as good as not seen.
        if let (Some(request), Some(robot)) = (slot.request, robots.get(id))
            && robot.position.is_finite()
        {
            let mut done = drive(id, robot.position, request, &mut slot.nav, input, cfg, dt);
            // Whatever else came in, nothing that is not a number goes out or is kept for
            // the next tick to start from.
            if !done.motion.velocity.is_finite() {
                done.motion.velocity = Vec2::ZERO;
            }
            if !done.motion.waypoint.is_finite() {
                done.motion.waypoint = robot.position;
            }
            slot.done = Some(done);
        }
        slot.nav.motion = slot.done.map_or(Vec2::ZERO, |done| done.motion.velocity);
        // The detour of a move that is over says nothing about the next one.
        let memory = &mut slot.nav.memory;
        if !matches!((slot.request, &slot.done), (Some(Request::Move(_)), Some(_))) {
            memory.waypoint = None;
        }
        memory.waypoint = memory.waypoint.filter(|point| point.is_finite());
        memory.nearest_free = memory.nearest_free.filter(|point| point.is_finite());
    });

    out.robots.clear();
    for (robot, slot) in slots.iter().enumerate() {
        let id = RobotId::from_index(robot);
        state.robots[robot] = slot.nav;
        let (Some(done), Some(world)) = (&slot.done, robots.get(id)) else { continue };
        out.robots.insert(id, done.motion);
        show(robot, world.position, done, input.world.field.robot_radius);
    }
    record::layer("obstacles", || {
        for (id, request) in input.requests.iter() {
            if let Request::Move(order) = request {
                show_obstacles(&obstacles::build(input.world, input.team, id, order, cfg));
            }
        }
    });
}

/// Plans one robot. Runs on a worker thread, where nothing can be drawn or logged.
fn drive(
    id: RobotId,
    position: Vec2,
    request: Request,
    nav: &mut RobotNav,
    input: &Input<'_>,
    cfg: &Config,
    dt: f32,
) -> Done {
    let stop = |accel: f32, target: Vec2| {
        let trajectory = full_stop(position, nav.motion, accel);
        Done {
            motion: Motion {
                velocity: trajectory.vel(dt),
                waypoint: trajectory.pos(f32::MAX),
                braking: false,
            },
            trajectory,
            detour: None,
            target,
            stats: planner::Stats::default(),
            dropped_obstacles: 0,
            stuck: false,
        }
    };
    let order = match request {
        Request::Move(order) if order.target.is_finite() => order,
        // There is no way to nowhere. `show` reports it.
        Request::Move(order) => return stop(order.profile.accel, order.target),
        Request::Brake { accel } => return stop(accel, position),
    };

    let map = obstacles::build(input.world, input.team, id, &order, cfg);
    let mut profile = order.profile;
    if obstacles::slow(&input.world.referee.game) {
        profile.speed = profile.speed.min(cfg.slow_speed);
    }

    let query = planner::Query {
        start: position,
        velocity: nav.motion,
        target: order.target,
        profile,
        robot_radius: input.world.field.robot_radius,
    };
    let plan = planner::plan(&map, &mut nav.memory, &query, &cfg.planner);
    let waypoint = map.area().nearest_inside(plan.waypoint);
    let mut trajectory = bang_bang(position, nav.motion, waypoint, profile);

    let mut braking = false;
    let too_fast = nav.motion.length() - cfg.brake.above_speed;
    if cfg.brake.enabled && !order.no_brake && too_fast > 0.0 && cfg.brake.accel > 0.0 {
        let lookahead = cfg.brake.lookahead * too_fast / cfg.brake.accel;
        if map.first_collision(&trajectory, lookahead, Mask::Physical).is_some() {
            trajectory = full_stop(position, nav.motion, cfg.brake.accel);
            braking = true;
        }
    }

    Done {
        motion: Motion { velocity: trajectory.vel(dt), waypoint, braking },
        trajectory,
        detour: plan.detour,
        target: order.target,
        stats: plan.stats,
        dropped_obstacles: map.dropped(),
        stuck: plan.detour.is_none() && plan.stats.candidates > 0,
    }
}

/// The longest stretch of a path that is drawn. A path can last any time at all, with a
/// profile or a brake that makes no sense, and drawing walks every point of it.
const DRAWN: f32 = 20.0;

/// Points along the first `until` seconds of a path, close enough to draw it.
fn sampled(path: &impl Path, until: f32) -> impl Iterator<Item = Vec2> {
    const STEP: f32 = 0.05;
    let end = path.duration().min(until).min(DRAWN);
    let steps = (end / STEP).ceil() as usize;
    (0..=steps).map(move |step| path.pos((step as f32 * STEP).min(end)))
}

fn show(robot: usize, position: Vec2, done: &Done, robot_radius: f32) {
    if !done.target.is_finite() {
        record::log::warn!("robot {robot}: asked to move to a target that is not a number");
    }
    if done.stuck {
        record::log::debug!("robot {robot}: found no way to its target");
    }
    if done.dropped_obstacles > 0 {
        record::log::warn!("robot {robot}: {} obstacles did not fit in the map", done.dropped_obstacles);
    }
    if position.distance(done.target) > 100.0 {
        draw::point(done.target, Color::BLACK);
    }
    if let Some(detour) = &done.detour {
        draw::polyline(sampled(detour, 3.0), Color::BLUE);
        draw::circle(done.motion.waypoint, 40.0, Style::filled(Color::RED));
    }
    draw::polyline(sampled(&done.trajectory, DRAWN), Color::BLACK);
    if done.motion.braking {
        draw::circle(position, robot_radius * 1.5, Style::outline(Color::RED, 50.0));
    }
    plot!("nav trajectories"[robot], done.stats.trajectories);
    plot!("nav traces"[robot], done.stats.traces);
}

fn show_obstacles(map: &Map) {
    for obstacle in map.obstacles() {
        let color = match obstacle.kind {
            Kind::Physical => Color::PINK,
            Kind::Virtual => Color::VIOLET,
        };
        let style = Style::filled(color.with_alpha(0.5));
        match obstacle.shape {
            Shape::Circle(circle) => draw::circle(circle.center, circle.radius, style),
            Shape::Rect(rect) => draw::rectangle(rect.min, rect.max, style),
            Shape::Capsule { from, to, radius } => {
                draw::circle(from, radius, style);
                draw::circle(to, radius, style);
                draw::segment(from, to, Style::outline(color.with_alpha(0.5), 2.0 * radius));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use base::msg::RobotState;
    use base::rng::Rng;

    use super::*;

    /// What a robot of ours at `position` does on its way to `target`, opponents at `others`.
    fn driven(position: Vec2, others: &[Vec2], target: Vec2) -> Done {
        let me = RobotId::from_index(0);
        let mut world = WorldFrame::default();
        let at = |position| RobotState { position, ..Default::default() };
        world.robots[TeamColor::Blue.index()].insert(me, at(position));
        for (other, position) in others.iter().enumerate() {
            world.robots[TeamColor::Yellow.index()].insert(RobotId::from_index(other), at(*position));
        }
        let requests = RobotArray::new();
        let input =
            Input { tick: TickInfo::default(), world: &world, team: TeamColor::Blue, requests: &requests };
        let mut nav = RobotNav { motion: Vec2::ZERO, memory: Memory::new(Rng::new(1)) };
        let order = Move::to(target, Profile { speed: 3300.0, accel: 4000.0 });
        drive(me, position, Request::Move(order), &mut nav, &input, &Config::default(), 0.01)
    }

    #[test]
    fn a_robot_is_stuck_when_no_way_gets_it_out_of_where_it_is() {
        let target = Vec2::new(3000.0, 0.0);
        // A clear way, and one with a robot on it.
        assert!(!driven(Vec2::ZERO, &[], target).stuck);
        let round = driven(Vec2::ZERO, &[Vec2::new(1500.0, 0.0)], target);
        assert!(round.detour.is_some() && !round.stuck);
        // Further outside the field than it gets in the time the planner looks ahead.
        assert!(driven(Vec2::new(30_000.0, 0.0), &[], target).stuck);
    }
}
