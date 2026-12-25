//! The tick as soccer calls it: whole robots in a whole world.

use base::msg::{GameState, RobotState, TickInfo, WorldFrame};
use base::rng::Rng;
use base::{Duration, RobotArray, RobotId, TeamColor, Timestamp, Vec2};
use jobs::Jobs;
use nav::traj::Profile;
use nav::{Config, Input, Motion, Move, Output, Request, State, tick};
use record::buffer::Buffer;
use record::item::{Body, decode};
use record::sink::{Context, install};

#[global_allocator]
static ALLOC: testkit::CountingAlloc = testkit::CountingAlloc;

const US: TeamColor = TeamColor::Blue;
const THEM: TeamColor = TeamColor::Yellow;
const DT: Duration = Duration::from_millis(10);
const NORMAL: Profile = Profile { speed: 3300.0, accel: 4000.0 };

fn id(robot: usize) -> RobotId {
    RobotId::from_index(robot)
}

fn at(x: f32, y: f32) -> RobotState {
    RobotState { position: Vec2::new(x, y), ..Default::default() }
}

/// A world whose robots of our team do exactly as navigation commands.
struct Sim {
    world: WorldFrame,
    state: State,
    cfg: Config,
    ticks: u64,
}

impl Sim {
    fn new() -> Self {
        Self { world: WorldFrame::default(), state: State::new(1), cfg: Config::default(), ticks: 0 }
    }

    fn add(&mut self, team: TeamColor, robot: usize, state: RobotState) {
        self.world.robots[team.index()].insert(id(robot), state);
    }

    fn ours(&self, robot: usize) -> &RobotState {
        self.world.team(US).get(id(robot)).expect("the robot is in the world")
    }

    fn step(&mut self, requests: &RobotArray<Request>, jobs: &mut Jobs) -> Output {
        let mut out = Output::default();
        self.run(requests, jobs, &mut out);
        for (id, motion) in out.robots.iter() {
            let robot =
                self.world.robots[US.index()].get_mut(id).expect("only robots in the world are moved");
            robot.velocity = motion.velocity;
            robot.position += motion.velocity * DT.as_secs_f32();
        }
        out
    }

    /// One tick that leaves the world as it is.
    fn run(&mut self, requests: &RobotArray<Request>, jobs: &mut Jobs, out: &mut Output) {
        self.ticks += 1;
        let tick_info =
            TickInfo { index: self.ticks, time: Timestamp::ZERO + DT * self.ticks as i64, dt: DT };
        let input = Input { tick: tick_info, world: &self.world, team: US, requests };
        tick(&mut self.state, &input, &self.cfg, jobs, out);
    }

    /// One tick that leaves the world as it is, with drawing and logging on as when a game
    /// is recorded. Gives the lines it logged.
    fn run_recorded(&mut self, requests: &RobotArray<Request>, out: &mut Output) -> Vec<String> {
        let mut buffer = Buffer::new(1 << 18);
        {
            let ctx = Context { module: 0, team: Some(US), tick: 0, time: Timestamp::ZERO, mirror: false };
            let _sink = install(&mut buffer, ctx);
            self.run(requests, &mut Jobs::inline(), out);
        }
        let text = |item: record::item::Item<'_>| match item.body {
            Body::Log { text, .. } => Some(text.to_owned()),
            _ => None,
        };
        decode(buffer.as_bytes()).filter_map(text).collect()
    }
}

fn one(robot: usize, request: Request) -> RobotArray<Request> {
    let mut requests = RobotArray::new();
    requests.insert(id(robot), request);
    requests
}

fn go_to(x: f32, y: f32) -> Request {
    Request::Move(Move::to(Vec2::new(x, y), NORMAL))
}

/// Both teams complete, scattered over the field, each of ours with somewhere to go.
fn full_field(seed: u64) -> (Sim, RobotArray<Request>) {
    let mut rng = Rng::new(seed);
    let mut sim = Sim::new();
    let mut requests = RobotArray::new();
    let (low, high) = (Vec2::new(-5500.0, -4000.0), Vec2::new(5500.0, 4000.0));
    for robot in 0..11 {
        sim.add(US, robot, RobotState { position: rng.in_rect(low, high), ..Default::default() });
        let velocity = rng.in_circle(Vec2::ZERO, 1500.0);
        sim.add(THEM, robot, RobotState { position: rng.in_rect(low, high), velocity, ..Default::default() });
        requests.insert(id(robot), Request::Move(Move::to(rng.in_rect(low, high), NORMAL)));
    }
    (sim, requests)
}

#[test]
fn a_robot_goes_round_others_to_its_target() {
    testkit::for_seeds(20, |seed| {
        let mut rng = Rng::new(seed);
        let mut sim = Sim::new();
        sim.add(US, 3, at(-2000.0, 0.0));
        let mut others = [Vec2::ZERO; 9];
        for (robot, other) in others.iter_mut().enumerate() {
            // A loose wall across the way.
            *other =
                Vec2::new(rng.range(-300.0, 300.0), (robot as f32 - 4.0) * 250.0 + rng.range(-40.0, 40.0));
            sim.add(THEM, robot, at(other.x, other.y));
        }

        let requests = one(3, go_to(2000.0, 0.0));
        let mut jobs = Jobs::inline();
        let mut closest = f32::MAX;
        let mut arrived = None;
        for tick in 0..600 {
            sim.step(&requests, &mut jobs);
            let position = sim.ours(3).position;
            closest = others.iter().fold(closest, |closest, other| closest.min(other.distance(position)));
            if arrived.is_none() && position.distance(Vec2::new(2000.0, 0.0)) < 5.0 {
                arrived = Some(tick);
            }
        }
        assert!(arrived.is_some(), "never arrived, ended at {:?}", sim.ours(3).position);
        // Two robots touch at 180 mm between their centres.
        assert!(closest > 175.0, "came within {closest} mm of a robot");
        assert!(sim.ours(3).velocity.length() < 1.0);
    });
}

#[test]
fn threads_do_not_change_the_result() {
    let mut inline = Jobs::inline();
    let mut pool = Jobs::new(4, "nav-test-", None);
    let (mut alone, requests) = full_field(7);
    let (mut together, _) = full_field(7);
    for _ in 0..150 {
        let one = alone.step(&requests, &mut inline);
        let four = together.step(&requests, &mut pool);
        assert_eq!(one, four);
    }
    assert_eq!(alone.state, together.state);
}

#[test]
fn the_same_seed_gives_the_same_game() {
    let mut jobs = Jobs::inline();
    let (mut first, requests) = full_field(3);
    let (mut second, _) = full_field(3);
    let (mut other_seed, _) = full_field(3);
    other_seed.state = State::new(2);
    let mut differs = false;
    for _ in 0..150 {
        let out = first.step(&requests, &mut jobs);
        assert_eq!(out, second.step(&requests, &mut jobs));
        differs |= out != other_seed.step(&requests, &mut jobs);
    }
    assert!(differs, "the seed must matter, or the planner draws nothing");
}

#[test]
fn a_tick_does_not_allocate() {
    let mut jobs = Jobs::inline();
    let (mut sim, requests) = full_field(5);
    // A stopped game has the most obstacles.
    sim.world.referee.game = GameState::Stop;
    sim.world.ball = Some(Default::default());
    let mut out = Output::default();
    for _ in 0..50 {
        testkit::assert_no_alloc(|| sim.run(&requests, &mut jobs, &mut out));
        assert_eq!(out.robots.iter().count(), 11);
        sim.step(&requests, &mut jobs);
    }
}

/// The top speed a robot reaches on a long straight way.
fn top_speed(game: GameState, profile: Profile) -> f32 {
    let mut sim = Sim::new();
    sim.world.referee.game = game;
    sim.add(US, 0, at(-4000.0, 3000.0));
    let requests = one(0, Request::Move(Move::to(Vec2::new(4000.0, 3000.0), profile)));
    let mut jobs = Jobs::inline();
    (0..300)
        .map(|_| {
            sim.step(&requests, &mut jobs).robots.get(id(0)).expect("it was asked to move").velocity.length()
        })
        .fold(0.0, f32::max)
}

#[test]
fn slow_game_states_only_lower_the_speed() {
    let crawl = Profile { speed: 500.0, accel: 1800.0 };
    assert!((top_speed(GameState::Running, NORMAL) - 3300.0).abs() < 1.0);
    assert!((top_speed(GameState::Stop, NORMAL) - 900.0).abs() < 1.0);
    assert!((top_speed(GameState::Timeout { team: THEM }, NORMAL) - 900.0).abs() < 1.0);
    // TyrSharp set the speed to 900 here, faster than the profile asked for.
    assert!((top_speed(GameState::Stop, crawl) - 500.0).abs() < 1.0);
    assert!((top_speed(GameState::Running, crawl) - 500.0).abs() < 1.0);
}

#[test]
fn a_brake_request_stops_the_robot_in_a_straight_line() {
    let mut sim = Sim::new();
    sim.add(US, 2, at(0.0, 0.0));
    let mut jobs = Jobs::inline();
    let motion = Vec2::new(1200.0, -1600.0);
    sim.state.robots[2].motion = motion;

    let requests = one(2, Request::Brake { accel: 4000.0 });
    let first = *sim.step(&requests, &mut jobs).robots.get(id(2)).expect("it was asked to brake");
    // 40 mm/s less after 10 ms at 4 m/s², in the same direction.
    testkit::assert_close!(first.velocity.length(), 1960.0, 0.01);
    assert!(first.velocity.perp_dot(motion).abs() < 1.0);
    assert!(!first.braking);
    for _ in 0..60 {
        sim.step(&requests, &mut jobs);
    }
    assert_eq!(sim.state.motion(id(2)), Vec2::ZERO);
    // 2 m/s over 0.5 s.
    testkit::assert_close!(sim.ours(2).position.length(), 500.0, 15.0);

    // The request a robot has by default commands rest at once.
    sim.state.robots[2].motion = motion;
    let out = sim.step(&one(2, Request::default()), &mut jobs);
    assert_eq!(out.robots.get(id(2)).map(|motion| motion.velocity), Some(Vec2::ZERO));
}

/// One tick of a robot at the centre that drives at `speed` towards another one close by.
fn towards_a_robot(speed: f32, change: impl FnOnce(&mut Config, &mut Move)) -> Motion {
    let mut sim = Sim::new();
    sim.add(US, 0, RobotState { velocity: Vec2::new(speed, 0.0), ..at(0.0, 0.0) });
    sim.add(THEM, 0, at(450.0, 0.0));
    sim.state.robots[0].motion = Vec2::new(speed, 0.0);
    let mut order = Move::to(Vec2::new(3000.0, 0.0), NORMAL);
    change(&mut sim.cfg, &mut order);
    *sim.step(&one(0, Request::Move(order)), &mut Jobs::inline())
        .robots
        .get(id(0))
        .expect("it was asked to move")
}

#[test]
fn a_robot_about_to_hit_another_brakes_hard() {
    // At 3 m/s nothing gets it round a robot 450 mm ahead.
    let on = |cfg: &mut Config| cfg.brake.enabled = true;
    let motion = towards_a_robot(3000.0, |cfg, _| on(cfg));
    assert!(motion.braking);
    // 8 m/s² for 10 ms, straight.
    testkit::assert_close!(motion.velocity.x, 2920.0, 0.01);
    assert_eq!(motion.velocity.y, 0.0);

    // Not unless it is switched on.
    assert!(!towards_a_robot(3000.0, |_, _| {}).braking);
    let unless = |change: fn(&mut Move)| {
        let motion = towards_a_robot(3000.0, |cfg, order| {
            on(cfg);
            change(order);
        });
        !motion.braking
    };
    assert!(unless(|order| order.no_brake = true));
    assert!(unless(|order| order.no_obstacles = true));
    // Slow enough to bump into it.
    assert!(!towards_a_robot(450.0, |cfg, _| on(cfg)).braking);
}

/// How fast a robot at full speed still is when it touches another one that turns up 900 mm
/// ahead of it, if it does.
fn speed_into_a_sudden_robot(brake: bool) -> Option<f32> {
    let mut sim = Sim::new();
    sim.cfg.brake.enabled = brake;
    sim.add(US, 0, at(-3000.0, 0.0));
    let requests = one(0, go_to(3000.0, 0.0));
    let mut jobs = Jobs::inline();
    while sim.ours(0).position.x < -900.0 {
        sim.step(&requests, &mut jobs);
    }
    assert!(sim.ours(0).velocity.x > 3000.0);
    sim.add(THEM, 0, at(0.0, 0.0));
    let touching = 2.0 * sim.world.field.robot_radius;
    (0..200).find_map(|_| {
        sim.step(&requests, &mut jobs);
        let robot = sim.ours(0);
        (robot.position.length() < touching).then(|| robot.velocity.length())
    })
}

#[test]
fn the_brake_takes_the_speed_out_of_a_crash() {
    // Going round alone is not enough at this speed, which is what the brake is for.
    let unbraked = speed_into_a_sudden_robot(false).expect("too close to go round");
    println!("without the brake it hits at {unbraked} mm/s");
    assert!(unbraked > 1500.0);
    // With it, the robot misses or bumps in no faster than the speed that is accepted.
    let braked = speed_into_a_sudden_robot(true);
    println!("with the brake: {braked:?}");
    assert!(braked.is_none_or(|speed| speed <= Config::default().brake.above_speed + 100.0));
}

/// Drives robot 0 from `from` towards `to` for 8 s and gives every place it was at.
fn route(sim: &mut Sim, from: (f32, f32), order: Move) -> Vec<Vec2> {
    sim.add(US, 0, at(from.0, from.1));
    let requests = one(0, Request::Move(order));
    let mut jobs = Jobs::inline();
    (0..800)
        .map(|_| {
            sim.step(&requests, &mut jobs);
            sim.ours(0).position
        })
        .collect()
}

fn to(x: f32, y: f32) -> Move {
    Move::to(Vec2::new(x, y), NORMAL)
}

#[test]
fn a_stopped_game_keeps_robots_from_the_ball() {
    let mut sim = Sim::new();
    sim.world.referee.game = GameState::Stop;
    sim.world.ball = Some(Default::default());
    let route = route(&mut sim, (-2000.0, 100.0), to(2000.0, 100.0));
    let radius = sim.world.field.robot_radius;
    // The rules ask for 500 mm between the ball and any part of a robot.
    assert!(route.iter().all(|position| position.length() > 500.0 + radius));
    assert!(route.last().expect("it has a route").distance(Vec2::new(2000.0, 100.0)) < 5.0);
}

#[test]
fn their_kickoff_keeps_us_in_our_half() {
    let mut sim = Sim::new();
    sim.world.referee.game = GameState::Kickoff { team: THEM, ready: false };
    sim.world.ball = Some(Default::default());
    let radius = sim.world.field.robot_radius;
    let route = route(&mut sim, (-1500.0, 2000.0), to(1500.0, 2500.0));
    assert!(route.iter().all(|position| position.x <= -radius + 1.0), "crossed the halfway line");
    // As near to where it was sent as the rules allow.
    assert!(route.last().expect("it has a route").x > -radius - 150.0);

    // In our own kickoff nothing holds it back.
    let mut sim = Sim::new();
    sim.world.referee.game = GameState::Kickoff { team: US, ready: false };
    let route = self::route(&mut sim, (-1500.0, 2000.0), to(1500.0, 2500.0));
    assert!(route.last().expect("it has a route").distance(Vec2::new(1500.0, 2500.0)) < 5.0);
}

#[test]
fn only_the_keeper_enters_our_penalty_area() {
    let field = WorldFrame::default().field;
    let area = field.own_penalty_area(0.0, 0.0);
    let touches = |position: &Vec2| area.expanded(field.robot_radius - 1.0).contains(*position);
    let (from, target) = ((-5000.0, 2500.0), Vec2::new(-5000.0, -2500.0));

    let around = route(&mut Sim::new(), from, to(target.x, target.y));
    assert!(!around.iter().any(touches));
    assert!(around.last().expect("it has a route").distance(target) < 5.0);

    let keeper = Move { enter_own_penalty_area: true, ..to(target.x, target.y) };
    let through = route(&mut Sim::new(), from, keeper);
    assert!(through.iter().any(touches));
}

/// A number that is as likely nonsense as not.
fn dubious(rng: &mut Rng, size: f32) -> f32 {
    match rng.below(12) {
        0 => f32::NAN,
        1 => f32::INFINITY,
        2 => f32::NEG_INFINITY,
        3 => 1e30,
        4 => -1e30,
        5 => 0.0,
        _ => rng.range(-size, size),
    }
}

#[test]
fn nonsense_in_gives_numbers_out() {
    testkit::for_seeds(400, |seed| {
        let mut rng = Rng::new(seed);
        let mut sim = Sim::new();
        let point = |rng: &mut Rng, size: f32| Vec2::new(dubious(rng, size), dubious(rng, size));
        let mut requests = RobotArray::new();
        for robot in 0..8 {
            for team in [US, THEM] {
                let state = RobotState {
                    position: point(&mut rng, 6000.0),
                    velocity: point(&mut rng, 4000.0),
                    ..Default::default()
                };
                sim.add(team, robot, state);
            }
            let profile = Profile { speed: dubious(&mut rng, 4000.0), accel: dubious(&mut rng, 4000.0) };
            let request = match rng.below(4) {
                0 => Request::Brake { accel: dubious(&mut rng, 8000.0) },
                _ => Request::Move(Move::to(point(&mut rng, 6000.0), profile)),
            };
            requests.insert(id(robot), request);
            sim.state.robots[robot].motion = point(&mut rng, 4000.0);
        }
        let ball = point(&mut rng, 6000.0);
        sim.world.ball = Some(base::msg::BallState { position: ball.extend(0.0), ..Default::default() });
        sim.world.referee.game = match rng.below(4) {
            0 => GameState::Stop,
            1 => GameState::BallPlacement { team: THEM, target: point(&mut rng, 6000.0) },
            2 => GameState::Kickoff { team: THEM, ready: false },
            _ => GameState::Running,
        };
        if rng.below(4) == 0 {
            sim.world.field.robot_radius = dubious(&mut rng, 200.0);
            sim.world.field.goal_width = dubious(&mut rng, 2000.0);
            sim.world.field.boundary_width = dubious(&mut rng, 1000.0);
        }
        sim.cfg.brake.enabled = rng.below(2) == 0;

        let mut jobs = Jobs::inline();
        let mut out = Output::default();
        for round in 0..3 {
            // Drawing walks along what was planned, which must end too.
            if round == 0 {
                sim.run_recorded(&requests, &mut out);
            } else {
                sim.run(&requests, &mut jobs, &mut out);
            }
            for (_, motion) in out.robots.iter() {
                assert!(motion.velocity.is_finite() && motion.waypoint.is_finite(), "{motion:?}");
            }
            for robot in &sim.state.robots {
                let kept = [robot.memory.waypoint, robot.memory.nearest_free];
                assert!(robot.motion.is_finite() && kept.iter().flatten().all(|point| point.is_finite()));
            }
        }
    });
}

#[test]
fn only_robots_with_a_request_that_are_in_the_world_move() {
    let mut sim = Sim::new();
    sim.add(US, 1, at(0.0, 0.0));
    sim.add(US, 2, at(0.0, 1000.0));
    for robot in [2, 4] {
        sim.state.robots[robot].motion = Vec2::new(500.0, 0.0);
        sim.state.robots[robot].memory.waypoint = Some(Vec2::new(300.0, 300.0));
    }
    let mut requests = one(1, go_to(1000.0, 0.0));
    requests.insert(id(4), go_to(1000.0, 0.0));

    let out = sim.step(&requests, &mut Jobs::inline());
    assert_eq!(out.robots.ids().collect::<Vec<_>>(), [id(1)]);
    // What is not driven keeps neither a velocity to start from next time nor a detour.
    for robot in [2, 4] {
        assert_eq!(sim.state.motion(id(robot)), Vec2::ZERO);
        assert_eq!(sim.state.robots[robot].memory.waypoint, None);
    }
    assert!(sim.state.motion(id(1)).x > 0.0);
}

#[test]
fn a_target_that_is_not_a_number_stops_the_robot() {
    for bad in [Vec2::new(f32::NAN, 0.0), Vec2::new(0.0, f32::INFINITY)] {
        let mut sim = Sim::new();
        sim.add(US, 0, at(0.0, 0.0));
        sim.state.robots[0].motion = Vec2::new(1000.0, 0.0);
        let out = sim.step(&one(0, Request::Move(Move::to(bad, NORMAL))), &mut Jobs::inline());
        let motion = out.robots.get(id(0)).expect("it was asked to move");
        testkit::assert_close!(motion.velocity.x, 960.0, 0.01);
        assert!(motion.velocity.is_finite() && motion.waypoint.is_finite());
    }
}
