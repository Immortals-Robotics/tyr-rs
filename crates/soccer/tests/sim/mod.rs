//! A world as simple as it can be and still close the loop around the AI: robots do exactly
//! what they are told, without delay, and the ball rolls by the ball model and is kicked
//! when a robot that orders a kick has it at its front. Nothing collides.

use base::msg::{BallState, Feedback, GameState, Kick, Manual, RobotState, TickInfo, WorldFrame};
use base::rng::Rng;
use base::{Angle, Duration, RobotId, TeamColor, Timestamp, Vec2};
use jobs::Jobs;
use soccer::{Config, Input, Output, State, tick};

pub(crate) const US: TeamColor = TeamColor::Blue;
pub(crate) const THEM: TeamColor = TeamColor::Yellow;
pub(crate) const DT: Duration = Duration::from_millis(10);
pub(crate) const KEEPER: usize = 0;
/// Robots turn at most this fast, rad/s.
const TURN_RATE: f32 = 10.0;

pub(crate) fn id(robot: usize) -> RobotId {
    RobotId::from_index(robot)
}

pub(crate) struct Sim {
    pub(crate) world: WorldFrame,
    pub(crate) state: State,
    pub(crate) cfg: Config,
    pub(crate) manual: Manual,
    pub(crate) feedback: Feedback,
    /// When the newest camera frame arrived, for a tick that is told.
    pub(crate) arrival: Option<Timestamp>,
    /// Whether the team is switched on.
    pub(crate) on: bool,
    ticks: u64,
}

impl Sim {
    /// `ours` and `theirs` robots scattered over the field by `seed`, the ball at rest in the
    /// centre, and the game halted.
    pub(crate) fn new(seed: u64, ours: usize, theirs: usize) -> Self {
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
            arrival: None,
            on: true,
            ticks: 0,
        }
    }

    pub(crate) fn game(&mut self, game: GameState) {
        self.world.referee.game = game;
        self.world.referee.since = self.world.time;
    }

    pub(crate) fn ball(&self) -> Vec2 {
        self.world.ball.expect("the sim always has a ball").position.truncate()
    }

    pub(crate) fn put_ball(&mut self, position: Vec2) {
        self.world.ball = Some(BallState {
            position: position.extend(0.0),
            last_seen: self.world.time,
            ..Default::default()
        });
    }

    /// Sends the ball on its way along the ground from where it is.
    pub(crate) fn kick_ball(&mut self, velocity: Vec2) {
        self.world.ball.as_mut().expect("the sim always has a ball").velocity = velocity.extend(0.0);
    }

    pub(crate) fn ours(&self) -> impl Iterator<Item = (RobotId, &RobotState)> {
        self.world.team(US).iter()
    }

    /// One tick of the AI that leaves the world as it is.
    pub(crate) fn run(&mut self, jobs: &mut Jobs, out: &mut Output) {
        self.ticks += 1;
        self.world.id = self.ticks;
        let info = TickInfo { index: self.ticks, time: self.world.time, dt: DT };
        let input = Input {
            tick: info,
            world: &self.world,
            world_arrival: self.arrival,
            team: US,
            feedback: &self.feedback,
            manual: &self.manual,
            play: self.on,
        };
        tick(&mut self.state, &input, &self.cfg, jobs, out);
    }

    /// One tick of the AI and of the world.
    pub(crate) fn step(&mut self, jobs: &mut Jobs) -> Output {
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

            // A kick takes a ball that touches the robot's front, or nearly.
            let front = robot.position + robot.angle.to_vec() * radius;
            if front.distance(ball.position.truncate()) < 40.0 {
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
    pub(crate) fn play(&mut self, seconds: f32, mut check: impl FnMut(&Sim, &Output, f32)) {
        let mut jobs = Jobs::inline();
        let ticks = (seconds / DT.as_secs_f32()) as usize;
        for tick in 0..ticks {
            let out = self.step(&mut jobs);
            check(self, &out, tick as f32 * DT.as_secs_f32());
        }
    }
}
