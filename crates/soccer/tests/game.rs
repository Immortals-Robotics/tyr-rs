//! Whole games in a small world: the rules and the promises of the tick.
//!
//! The world here is as simple as it can be and still close the loop: robots do exactly what
//! they are told, without delay, and the ball rolls by the ball model and is kicked when a
//! robot that orders a kick has it at its front. Nothing collides. What is asserted is what
//! must hold whatever the tuning: distances the rules ask for, who may kick when, and that
//! the tick is a function of its inputs.

use base::msg::{
    BallState, CommandOwner, Facing, Feedback, GameState, Kick, Manual, ManualOrder, PenaltyPhase,
    RobotCommand, RobotState, TickInfo, WorldFrame,
};
use base::rng::Rng;
use base::{Angle, Duration, RobotId, TeamColor, Timestamp, Vec2};
use jobs::Jobs;
use soccer::role::Role;
use soccer::{Config, Input, Output, State, tick};

#[global_allocator]
static ALLOC: testkit::CountingAlloc = testkit::CountingAlloc;

const US: TeamColor = TeamColor::Blue;
const THEM: TeamColor = TeamColor::Yellow;
const DT: Duration = Duration::from_millis(10);
const KEEPER: usize = 0;
/// Robots turn at most this fast, rad/s.
const TURN_RATE: f32 = 10.0;

fn id(robot: usize) -> RobotId {
    RobotId::from_index(robot)
}

struct Sim {
    world: WorldFrame,
    state: State,
    cfg: Config,
    manual: Manual,
    feedback: Feedback,
    ticks: u64,
}

impl Sim {
    /// `ours` and `theirs` robots scattered over the field by `seed`, the ball at rest in the
    /// centre, and the game halted.
    fn new(seed: u64, ours: usize, theirs: usize) -> Self {
        let mut world = WorldFrame { time: Timestamp::ZERO + Duration::from_secs(1), ..Default::default() };
        world.ball = Some(BallState { last_seen: world.time, ..Default::default() });
        world.referee.game = GameState::Halt;
        world.referee.positive_half = THEM;
        world.referee.goalkeepers[US.index()] = Some(id(KEEPER));
        world.referee.goalkeepers[THEM.index()] = Some(id(KEEPER));

        let mut rng = Rng::new(seed);
        let (length, width) = (world.field.half_length() - 300.0, world.field.half_width() - 300.0);
        let mut taken: Vec<Vec2> = vec![Vec2::ZERO];
        let mut place = |rng: &mut Rng, low: f32, high: f32| loop {
            let spot = Vec2::new(rng.range(low, high), rng.range(-width, width));
            if taken.iter().all(|other| other.distance(spot) > 400.0) {
                taken.push(spot);
                break spot;
            }
        };
        for robot in 0..ours {
            let position = place(&mut rng, -length, 0.0);
            world.robots[US.index()]
                .insert(id(robot), RobotState { position, quality: 1.0, ..Default::default() });
        }
        for robot in 0..theirs {
            let position = place(&mut rng, 0.0, length);
            let angle = Angle::from_deg(180.0);
            let state = RobotState { position, angle, quality: 1.0, ..Default::default() };
            world.robots[THEM.index()].insert(id(robot), state);
        }

        // The world answers at once, so there is nothing to predict.
        let cfg = Config { prediction: Duration::ZERO, ..Default::default() };
        Self {
            world,
            state: State::new(seed),
            cfg,
            manual: Manual { team: US, ..Default::default() },
            feedback: Feedback { team: US, ..Default::default() },
            ticks: 0,
        }
    }

    fn game(&mut self, game: GameState) {
        self.world.referee.game = game;
        self.world.referee.since = self.world.time;
    }

    fn ball(&self) -> Vec2 {
        self.world.ball.expect("the sim always has a ball").position.truncate()
    }

    fn put_ball(&mut self, position: Vec2) {
        self.world.ball = Some(BallState {
            position: position.extend(0.0),
            last_seen: self.world.time,
            ..Default::default()
        });
    }

    fn ours(&self) -> impl Iterator<Item = (RobotId, &RobotState)> {
        self.world.team(US).iter()
    }

    /// One tick of the AI that leaves the world as it is.
    fn run(&mut self, jobs: &mut Jobs, out: &mut Output) {
        self.ticks += 1;
        self.world.id = self.ticks;
        let info = TickInfo { index: self.ticks, time: self.world.time, dt: DT };
        let input = Input {
            tick: info,
            world: &self.world,
            team: US,
            feedback: &self.feedback,
            manual: &self.manual,
        };
        tick(&mut self.state, &input, &self.cfg, jobs, out);
    }

    /// One tick of the AI and of the world.
    fn step(&mut self, jobs: &mut Jobs) -> Output {
        let mut out = Output::default();
        self.run(jobs, &mut out);
        let dt = DT.as_secs_f32();
        let model = self.world.ball_model;
        let mut ball = self.world.ball.expect("the sim always has a ball");

        for (id, command) in out.commands.robots.iter() {
            let radius = self.world.field.robot_radius;
            let robot =
                self.world.robots[US.index()].get_mut(id).expect("commands are for robots in the world");
            let velocity = if command.halt { Vec2::ZERO } else { command.velocity };
            robot.velocity = velocity;
            robot.position += velocity * dt;
            let turn = (command.target_angle - robot.angle).rad().clamp(-TURN_RATE * dt, TURN_RATE * dt);
            robot.angle += Angle::from_rad(turn);

            // A kick takes a ball that lies at the robot's front.
            let front = robot.position + robot.angle.to_vec() * radius;
            if front.distance(ball.position.truncate()) < 60.0 {
                match command.kick {
                    Kick::Flat { speed } => {
                        ball.velocity = (robot.angle.to_vec() * speed).extend(0.0);
                        ball.spin = Vec2::ZERO;
                    }
                    Kick::Chip { distance } => {
                        // 45 degrees: v^2 / g = distance.
                        let speed =
                            (distance * base::ball::GRAVITY).sqrt() * core::f32::consts::FRAC_1_SQRT_2;
                        ball.velocity = (robot.angle.to_vec() * speed).extend(speed);
                        ball.spin = Vec2::ZERO;
                    }
                    Kick::None => {}
                }
            }
        }

        self.world.time += DT;
        ball = base::ball::predict(&ball, &model, DT);
        ball.last_seen = self.world.time;
        self.world.ball = Some(ball);
        out
    }

    /// Runs for `seconds`, calling `check` with the world after each tick and what the AI
    /// said in it.
    fn play(&mut self, seconds: f32, mut check: impl FnMut(&Sim, &Output, f32)) {
        let mut jobs = Jobs::inline();
        let ticks = (seconds / DT.as_secs_f32()) as usize;
        for tick in 0..ticks {
            let out = self.step(&mut jobs);
            check(self, &out, tick as f32 * DT.as_secs_f32());
        }
    }
}

fn kicks(out: &Output) -> usize {
    out.commands.robots.iter().filter(|(_, command)| command.kick != Kick::None).count()
}

fn assert_sane(out: &Output, cfg: &Config) {
    for (id, command) in out.commands.robots.iter() {
        assert!(command.velocity.is_finite(), "robot {id}: {command:?}");
        assert!(command.target_angle.rad().is_finite(), "robot {id}: {command:?}");
        assert!(command.velocity.length() <= cfg.profiles.fast.speed * 1.01, "robot {id}: {command:?}");
        assert!(!command.discharge, "robot {id} asks for a discharge");
    }
}

#[test]
fn a_halt_stops_everyone() {
    let mut sim = Sim::new(1, 11, 11);
    sim.game(GameState::Running);
    sim.play(1.0, |_, _, _| {});
    sim.game(GameState::Halt);
    sim.play(1.0, |sim, out, time| {
        assert_eq!(out.commands.robots.len(), 11);
        assert!(out.roles.iter().all(Option::is_none));
        assert_eq!(kicks(out), 0);
        // Robots brake as hard as they can; none speeds up or starts.
        if time > 1.5 * sim.cfg.profiles.fast.speed / sim.cfg.profiles.normal.accel {
            for (id, command) in out.commands.robots.iter() {
                assert_eq!(command.velocity, Vec2::ZERO, "robot {id} still moves {time} s into the halt");
            }
        }
    });
}

#[test]
fn in_a_stop_everyone_keeps_away_from_the_ball_and_drives_slowly() {
    testkit::for_seeds(5, |seed| {
        let mut sim = Sim::new(seed, 11, 11);
        // A ball the robots have to make room around, not in the empty centre.
        sim.put_ball(Vec2::new(-2500.0, 1200.0));
        sim.game(GameState::Stop);
        let radius = sim.world.field.robot_radius;
        sim.play(8.0, |sim, out, time| {
            assert_sane(out, &sim.cfg);
            assert_eq!(kicks(out), 0, "seed {seed}: a kick in a stop");
            for (id, command) in out.commands.robots.iter() {
                // The rules allow 1.5 m/s.
                assert!(command.velocity.length() <= 1500.0, "seed {seed}: robot {id} at {command:?}");
            }
            if time > 5.0 {
                for (id, robot) in sim.ours() {
                    let gap = robot.position.distance(sim.ball()) - radius;
                    assert!(gap >= 500.0, "seed {seed}: robot {id} is {gap} mm from the ball in a stop");
                }
            }
        });
    });
}

#[test]
fn at_their_free_kick_everyone_keeps_away_from_the_ball() {
    testkit::for_seeds(5, |seed| {
        let mut sim = Sim::new(seed, 11, 11);
        sim.put_ball(Vec2::new(-1500.0, -2000.0));
        sim.game(GameState::Stop);
        sim.play(5.0, |_, _, _| {});
        sim.game(GameState::FreeKick { team: THEM });
        let radius = sim.world.field.robot_radius;
        sim.play(4.0, |sim, out, _| {
            assert_eq!(kicks(out), 0, "seed {seed}: a kick at their free kick");
            for (id, robot) in sim.ours() {
                let gap = robot.position.distance(sim.ball()) - radius;
                assert!(gap >= 500.0, "seed {seed}: robot {id} is {gap} mm from the ball");
            }
        });
    });
}

#[test]
fn at_a_kickoff_everyone_stays_in_our_half() {
    for (team, ready) in [(THEM, false), (THEM, true), (US, false)] {
        testkit::for_seeds(3, |seed| {
            let mut sim = Sim::new(seed, 11, 11);
            sim.game(GameState::Stop);
            sim.play(4.0, |_, _, _| {});
            sim.game(GameState::Kickoff { team, ready });
            let radius = sim.world.field.robot_radius;
            sim.play(6.0, |sim, out, time| {
                if team == THEM || !ready {
                    assert_eq!(kicks(out), 0, "seed {seed}: a kick before the kickoff is ours to take");
                }
                for (id, robot) in sim.ours() {
                    let kicker = matches!(out.roles[id.index()], Some(Role::CircleBall { .. }));
                    // The rules let the kicker alone stand anywhere near the ball.
                    if kicker {
                        continue;
                    }
                    // Whoever was in the other half has had the time to come back.
                    if time > 4.0 {
                        assert!(
                            robot.position.x <= -radius + 20.0,
                            "seed {seed}: robot {id} at {} in a kickoff of {team:?}",
                            robot.position
                        );
                        let gap = robot.position.distance(sim.ball()) - radius;
                        assert!(gap >= 500.0, "seed {seed}: robot {id} is {gap} mm from the ball");
                    }
                }
            });
        });
    }
}

#[test]
fn at_a_penalty_everyone_but_keeper_and_kicker_waits_behind_the_ball() {
    for team in [US, THEM] {
        testkit::for_seeds(3, |seed| {
            let mut sim = Sim::new(seed, 11, 11);
            let goal_x =
                if team == US { sim.world.field.half_length() } else { -sim.world.field.half_length() };
            // The mark is 8 m from the goal in division A.
            let mark = Vec2::new(goal_x - goal_x.signum() * 8000.0, 0.0);
            sim.put_ball(mark);
            sim.game(GameState::Stop);
            sim.play(4.0, |_, _, _| {});
            sim.game(GameState::Penalty { team, phase: PenaltyPhase::Prepare });
            let radius = sim.world.field.robot_radius;
            sim.play(8.0, |sim, out, time| {
                assert_eq!(kicks(out), 0, "seed {seed}: a kick while the penalty is prepared");
                if time < 6.0 {
                    return;
                }
                for (id, robot) in sim.ours() {
                    let role = out.roles[id.index()];
                    if matches!(role, Some(Role::Goalie | Role::PenaltyKicker)) {
                        continue;
                    }
                    // Behind the ball as seen from the goal that is shot at, by 1 m.
                    let behind = (mark.x - robot.position.x) * goal_x.signum() - radius;
                    assert!(
                        behind >= 1000.0,
                        "seed {seed}: robot {id} ({role:?}) at {} is {behind} mm behind the ball",
                        robot.position
                    );
                }
                if team == THEM {
                    let keeper = sim.world.team(US).get(id(KEEPER)).expect("the keeper is on the field");
                    assert!(
                        (keeper.position.x - goal_x).abs() <= radius,
                        "seed {seed}: the keeper at {} is off its line",
                        keeper.position
                    );
                }
            });
        });
    }
}

#[test]
fn nobody_kicks_while_the_ball_may_not_be_touched() {
    let target = Vec2::new(1000.0, 1000.0);
    let states = [
        GameState::Stop,
        GameState::FreeKick { team: THEM },
        GameState::Kickoff { team: THEM, ready: true },
        GameState::Kickoff { team: US, ready: false },
        GameState::Penalty { team: THEM, phase: PenaltyPhase::Ready },
        GameState::Penalty { team: US, phase: PenaltyPhase::Prepare },
        GameState::BallPlacement { team: THEM, target },
        GameState::Timeout { team: US },
        GameState::Unknown,
        GameState::Lost,
    ];
    for game in states {
        let mut sim = Sim::new(3, 8, 8);
        // Right in front of a robot that faces it, where a kick would count.
        let robot = *sim.world.team(US).get(id(3)).expect("robot 3 is on the field");
        sim.put_ball(robot.position + Vec2::new(sim.world.field.robot_radius + 22.0, 0.0));
        sim.feedback.robots.insert(
            id(3),
            base::msg::RobotFeedback { time: sim.world.time, ball_contact: true, ..Default::default() },
        );
        sim.game(game);
        sim.play(3.0, |_, out, time| {
            assert_eq!(kicks(out), 0, "a kick {time} s into {game:?}");
        });
    }
}

#[test]
fn the_keeper_stays_in_its_area_and_the_others_out_of_it() {
    testkit::for_seeds(3, |seed| {
        let mut sim = Sim::new(seed, 11, 11);
        sim.game(GameState::Stop);
        sim.play(4.0, |_, _, _| {});
        sim.game(GameState::Running);
        let area = sim.world.field.own_penalty_area(0.0, 400.0);
        sim.play(12.0, |sim, out, time| {
            assert_sane(out, &sim.cfg);
            for (id, robot) in sim.ours() {
                let inside = area.contains(robot.position);
                if id.index() == KEEPER {
                    // It may step out a little to clear a ball just outside.
                    assert!(
                        area.expanded(300.0).contains(robot.position),
                        "seed {seed}: the keeper is at {} after {time} s",
                        robot.position
                    );
                } else {
                    assert!(
                        !inside,
                        "seed {seed}: robot {id} is in our area at {} after {time} s",
                        robot.position
                    );
                }
            }
        });
    });
}

#[test]
fn manual_and_benched_robots_take_no_role() {
    let mut sim = Sim::new(4, 8, 8);
    sim.game(GameState::Running);
    let target = Vec2::new(-1000.0, 3000.0);
    sim.manual
        .orders
        .insert(id(2), ManualOrder::GoTo { target, facing: Facing::Point { point: Vec2::ZERO } });
    sim.manual.orders.insert(id(5), ManualOrder::Bench { command: RobotCommand::HALT });
    assert_eq!(sim.manual.owner(id(2)), CommandOwner::Manual);
    assert_eq!(sim.manual.owner(id(5)), CommandOwner::Bench);

    sim.play(4.0, |_, out, _| {
        assert_eq!(out.roles[2], None);
        assert_eq!(out.roles[5], None);
        // The driver sends the bench command; the AI has none for that robot.
        assert_eq!(out.commands.robots.get(id(5)), None);
        assert_eq!(out.commands.robots.len(), 7);
        // Six robots are left for the required roles.
        assert!(out.roles.iter().flatten().any(|role| *role == Role::Goalie));
    });
    let robot = sim.world.team(US).get(id(2)).expect("robot 2 is on the field");
    assert!(robot.position.distance(target) < 50.0, "the manual robot is at {}", robot.position);
}

#[test]
fn a_world_that_was_not_turned_halts_everyone() {
    let mut sim = Sim::new(5, 6, 6);
    sim.game(GameState::Running);
    sim.world.referee.positive_half = US;
    sim.play(0.5, |_, out, _| {
        assert_eq!(out.commands.robots.len(), 6);
        assert!(out.commands.robots.iter().all(|(_, command)| *command == RobotCommand::HALT));
    });
}

#[test]
fn every_robot_on_the_field_gets_one_role_and_no_role_is_given_twice() {
    let target = Vec2::new(-2000.0, 1500.0);
    let states = [
        GameState::Stop,
        GameState::Running,
        GameState::FreeKick { team: US },
        GameState::FreeKick { team: THEM },
        GameState::Kickoff { team: US, ready: true },
        GameState::Kickoff { team: THEM, ready: false },
        GameState::Penalty { team: US, phase: PenaltyPhase::Ready },
        GameState::Penalty { team: THEM, phase: PenaltyPhase::InPlay },
        GameState::BallPlacement { team: US, target },
        GameState::BallPlacement { team: THEM, target },
    ];
    for game in states {
        for robots in [1, 3, 6, 8, 11, 16] {
            let mut sim = Sim::new(robots as u64, robots, 11);
            sim.game(game);
            sim.play(1.0, |_, out, _| {
                let mut keys = Vec::new();
                for role in out.roles.iter().take(robots) {
                    let role =
                        role.unwrap_or_else(|| panic!("a robot without a role in {game:?} with {robots}"));
                    assert!(!keys.contains(&role.key()), "{:?} twice in {game:?}", role.key());
                    keys.push(role.key());
                }
                assert_eq!(out.roles[KEEPER], Some(Role::Goalie), "{game:?} with {robots}");
            });
        }
    }
}

#[test]
fn the_same_inputs_give_the_same_outputs() {
    let mut inline = Jobs::inline();
    let mut pool = Jobs::new(4, "soccer-test-", None);
    let mut alone = Sim::new(9, 11, 11);
    let mut together = Sim::new(9, 11, 11);
    for game in [GameState::Stop, GameState::Running, GameState::FreeKick { team: US }] {
        alone.game(game);
        together.game(game);
        for _ in 0..300 {
            let one = alone.step(&mut inline);
            let four = together.step(&mut pool);
            assert_eq!(one, four);
        }
    }
    assert_eq!(alone.state, together.state);
    assert_eq!(alone.world, together.world);
}

#[test]
fn a_tick_does_not_allocate() {
    let target = Vec2::new(-2000.0, 1500.0);
    let states = [
        GameState::Halt,
        GameState::Stop,
        GameState::Running,
        GameState::FreeKick { team: US },
        GameState::FreeKick { team: THEM },
        GameState::Kickoff { team: US, ready: true },
        GameState::Kickoff { team: THEM, ready: false },
        GameState::Penalty { team: US, phase: PenaltyPhase::Ready },
        GameState::Penalty { team: THEM, phase: PenaltyPhase::Prepare },
        GameState::BallPlacement { team: US, target },
        GameState::BallPlacement { team: THEM, target },
    ];
    let mut jobs = Jobs::inline();
    let mut sim = Sim::new(11, 11, 11);
    sim.manual.orders.insert(id(7), ManualOrder::Intercept);
    let mut out = Output::default();
    for game in states {
        sim.game(game);
        for _ in 0..150 {
            sim.step(&mut jobs);
            testkit::assert_no_alloc(|| sim.run(&mut jobs, &mut out));
        }
    }
}

#[test]
fn the_state_survives_being_written_and_read() {
    use base::schema::Record;
    // What a reload or a recording does with the state, after a game has filled it.
    let mut sim = Sim::new(12, 11, 11);
    for game in [GameState::Stop, GameState::Running] {
        sim.game(game);
        sim.play(3.0, |_, _, _| {});
    }
    let mut bytes = vec![0; <State as Record>::SIZE];
    sim.state.write(&mut bytes);
    assert_eq!(State::read(&bytes), Some(sim.state));
}
