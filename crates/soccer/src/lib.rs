//! The soccer AI: what each of our robots does, given the world and the referee's state.
//!
//! One tick goes through the layers from the whole team down to one robot:
//!
//! 1. [`predict`] moves the world ahead to when the commands take effect.
//! 2. [`know`] works out what everything below needs to know about the game.
//! 3. A play ([`plays`]) names the roles the game state needs. At our free kick those include
//!    the runners of the play from the playbook that is on ([`script`]).
//! 4. [`assign`] gives each role to the robot it costs least.
//! 5. Each robot's tactic ([`tactics`]) picks a skill ([`skills`]), which fills in the
//!    robot's [`order::Order`]: where to drive and face, and what to do with the ball.
//! 6. Navigation plans the moves, and the orders become [`Commands`].
//!
//! The world is side-normalised by the driver: our goal is at -x and we attack +x.

#![forbid(unsafe_code)]
#![forbid(clippy::disallowed_macros, clippy::disallowed_methods, clippy::disallowed_types)]

pub mod assign;
pub mod cfg;
pub mod ctx;
pub mod know;
pub mod manual;
pub mod order;
pub mod plays;
pub mod predict;
pub mod role;
pub mod script;
pub mod skills;
pub mod tactics;
#[cfg(test)]
#[allow(dead_code, reason = "a kit: not every test file uses every piece")]
pub(crate) mod testing;

use base::msg::{CommandOwner, Commands, Feedback, Kick, Manual, RobotCommand, TickInfo, WorldFrame};
use base::{Angle, Duration, MAX_ROBOTS, Record, RobotArray, RobotId, TeamColor, Timestamp, Vec2};
use jobs::Jobs;
use nav::{BallKeepOut, Request};
use record::draw;
use record::item::Align;
use record::{Color, Style};

pub use crate::cfg::Config;
use crate::ctx::{Ctx, Game, Me};
use crate::order::Order;
use crate::role::Role;
use crate::script::Script;
use crate::tactics::Tactic;

/// What one tick of the AI is given.
pub struct Input<'a> {
    pub tick: TickInfo,
    /// The newest world, turned so that our goal is at -x.
    pub world: &'a WorldFrame,
    /// When the newest camera frame behind `world` arrived, on the stack's clock; `None` when
    /// unknown.
    pub world_arrival: Option<Timestamp>,
    /// The team this AI plays for.
    pub team: TeamColor,
    /// What our robots report about themselves.
    pub feedback: &'a Feedback,
    /// The robots a person controls, turned like the world.
    pub manual: &'a Manual,
    /// False while the team is switched off: the manual orders are still carried out, and
    /// every other robot halts.
    pub play: bool,
}

/// What one tick of the AI gives.
#[derive(Record, Clone, Copy, PartialEq, Debug, Default)]
#[repr(C)]
pub struct Output {
    /// For every robot of ours on the field that the AI's code drives, which leaves out the
    /// ones on the bench. In the AI's frame: the driver turns them back.
    pub commands: Commands,
    /// The role of each robot, by id, for display.
    pub roles: [Option<Role>; MAX_ROBOTS],
}

/// Everything the AI remembers between ticks. The driver starts a new one when the teams
/// change ends.
#[derive(Record, Clone, Copy, PartialEq, Debug)]
#[repr(C)]
pub struct State {
    pub nav: nav::State,
    pub robots: [RobotMemory; MAX_ROBOTS],
    pub know: know::Memory,
    /// The commands on their way to each robot, by id.
    pub sent: [predict::History; MAX_ROBOTS],
    pub frame_age: predict::FrameAge,
    pub ball_moving: bool,
    pub team: tactics::Team,
    /// See [`Ctx::restart_kicker`].
    pub restart_kicker: Option<RobotId>,
    /// The play from the playbook that is on.
    pub script: Script,
    /// Which required roles had no robot last tick, to report a change once.
    pub unfilled: u32,
    /// The last world was not side-normalised, to report it once.
    pub not_normalised: bool,
}

/// What is remembered about one robot.
#[derive(Record, Clone, Copy, PartialEq, Debug, Default)]
#[repr(C)]
pub struct RobotMemory {
    /// The role it played last tick.
    pub role: Option<Role>,
    pub tactic: Tactic,
    /// Where it was last told to face.
    pub facing: Option<Angle>,
    /// While the ball is at the robot's hull.
    pub carry: Option<Carry>,
    pub manual: manual::Memory,
}

/// How a robot has the ball.
#[derive(Record, Clone, Copy, PartialEq, Debug)]
#[repr(C)]
pub struct Carry {
    /// Where the ball was when the robot came to it.
    pub from: Vec2,
    /// Since when the robot gets away from it.
    pub let_go_since: Option<Timestamp>,
}

impl State {
    /// `seed` is for the random numbers: of navigation, and of which play is chosen.
    pub fn new(seed: u64) -> Self {
        Self {
            nav: nav::State::new(seed),
            robots: [RobotMemory::default(); MAX_ROBOTS],
            know: know::Memory::default(),
            sent: [predict::History::new(); MAX_ROBOTS],
            frame_age: predict::FrameAge::default(),
            ball_moving: false,
            team: tactics::Team::default(),
            restart_kicker: None,
            script: Script::new(seed),
            unfilled: 0,
            not_normalised: false,
        }
    }
}

/// One tick: from the world to a command for each robot.
pub fn tick(state: &mut State, input: &Input<'_>, cfg: &Config, jobs: &mut Jobs, out: &mut Output) {
    let team = input.team;
    *out = Output {
        commands: Commands { team, time: input.tick.time, robots: RobotArray::new() },
        roles: [None; MAX_ROBOTS],
    };

    // A world that still has our goal at +x was not turned. Playing on it would attack our
    // own goal.
    let not_normalised = input.world.referee.defends_positive_x(team);
    if not_normalised && !state.not_normalised {
        record::log::error!("the world is not side-normalised: every robot halts");
    }
    state.not_normalised = not_normalised;
    if not_normalised {
        for id in input.world.team(team).ids() {
            out.commands.robots.insert(id, RobotCommand::HALT);
        }
        return;
    }

    // The prediction is for a frame that is used as it arrives. This one may have waited for the
    // tick, or have been used before.
    let waited = state.frame_age.waited(input.world.time, input.world_arrival, input.tick.time);
    let now = input.world.time + cfg.prediction + waited;
    let world = predict::world(input.world, team, &state.sent, now);

    let commanded: [Vec2; MAX_ROBOTS] =
        core::array::from_fn(|robot| state.nav.motion(RobotId::from_index(robot)));
    let facing: [Angle; MAX_ROBOTS] = core::array::from_fn(|robot| {
        let seen = world.team(team).get(RobotId::from_index(robot));
        state.robots[robot].facing.or(seen.map(|robot| robot.angle)).unwrap_or_default()
    });
    let previous_roles: [Option<Role>; MAX_ROBOTS] = core::array::from_fn(|robot| state.robots[robot].role);
    let ball = world.ball.unwrap_or_default();
    state.ball_moving = know::intercept::ball_moving(
        &cfg.know.intercept,
        state.ball_moving,
        ball.velocity.truncate().length(),
    );

    let ctx = Ctx {
        now,
        team,
        cfg,
        world: &world,
        field: &world.field,
        game: Game::from_referee(&world.referee.game, team),
        game_since: world.referee.since,
        ball,
        feedback: input.feedback,
        commanded: &commanded,
        facing: &facing,
        roles: &previous_roles,
        ball_moving: state.ball_moving,
        restart_kicker: state.restart_kicker,
        placement_pass: state.team.placement.passing(),
    };
    // The kicker of a restart is free again once another robot is at the ball. There is no
    // time limit: the rule has none, and the kicker that stays out costs little, because
    // another robot goes for the ball in its place, or nobody can and it defends.
    let our_restart = matches!(ctx.game, Game::Kickoff { ours: true, .. } | Game::FreeKick { ours: true });
    let in_play = ctx.game == Game::Running;
    if !(our_restart || in_play)
        || (in_play && ctx.restart_kicker.is_some_and(|kicker| touched_by_another(&ctx, kicker)))
    {
        state.restart_kicker = None;
    }
    let ctx = Ctx { restart_kicker: state.restart_kicker, ..ctx };

    let owner =
        |id: RobotId| if input.manual.team == team { input.manual.owner(id) } else { CommandOwner::Ai };
    let mut ai_robots = 0_u16;
    for id in ctx.own().ids() {
        if input.play && owner(id) == CommandOwner::Ai {
            ai_robots |= 1 << id.index();
        }
    }

    let keeper_plays = ctx.our_keeper().is_some_and(|keeper| ai_robots & (1 << keeper.index()) != 0);
    let know = know::update(&mut state.know, &ctx, ai_robots.count_ones() as usize, keeper_plays);
    script::update(&ctx, &know, ai_robots, &mut state.script);
    let formation = plays::formation(&ctx, &know, &state.script);
    let assignment = assign::solve(&ctx, &know, &formation, ai_robots);
    // Which roles nobody could take, folded into one number.
    let unfilled = assignment.unfilled.iter().fold(0_u32, |all, role| {
        let key = role.key();
        all.wrapping_mul(31).wrapping_add(1 + key.kind as u32 * 256 + u32::from(key.slot))
    });
    if unfilled != state.unfilled {
        for role in assignment.unfilled.iter() {
            record::log::warn!("no robot for the required role {:?}", role.key());
        }
        state.unfilled = unfilled;
    }
    // Whoever takes our kickoff or free kick is remembered into open play, from when it is
    // at the ball: a robot that was only on its way there when play began has touched
    // nothing. Here a robot that may have touched it counts.
    if our_restart {
        /// More than vision is off by, mm: between two frames the robot and the ball move.
        const ROOM: f32 = 30.0;
        let kicks = |role: &Option<Role>| matches!(role, Some(Role::CircleBall { .. }));
        let kicker = assignment.roles.iter().position(kicks).map(RobotId::from_index);
        let kicker =
            kicker.filter(|id| ctx.own().get(*id).is_some_and(|robot| at_ball(&ctx, robot.position, ROOM)));
        state.restart_kicker = kicker.or(state.restart_kicker);
    }
    out.roles = assignment.roles;
    // From here on "who plays what" is this tick's answer.
    let ctx = Ctx { roles: &assignment.roles, ..ctx };
    tactics::update(&ctx, &know, &mut state.team);

    let mut orders: [Option<(Me, Order)>; MAX_ROBOTS] = [None; MAX_ROBOTS];
    let mut requests: RobotArray<Request> = RobotArray::new();
    for (robot, memory) in state.robots.iter_mut().enumerate() {
        let id = RobotId::from_index(robot);
        let Some(me) = ctx.me(id) else {
            // Not on the field: nothing about it is worth remembering.
            *memory = RobotMemory::default();
            continue;
        };
        let mut order = Order::new(&me);
        match (owner(id), input.manual.orders.get(id)) {
            // The driver sends the bench command itself.
            (CommandOwner::Bench, _) => {
                *memory = RobotMemory::default();
                continue;
            }
            (CommandOwner::Manual, Some(manual)) => {
                memory.role = None;
                memory.tactic = Tactic::None;
                manual::execute(&ctx, &me, manual, &mut memory.manual, &mut order);
            }
            _ if !input.play => {
                *memory = RobotMemory::default();
                skills::halt(&me, ctx.cfg.profiles.normal, &mut order);
            }
            _ => {
                memory.manual = manual::Memory::default();
                play(&ctx, &know, &mut state.team, &me, assignment.roles[robot], memory, &mut order);
                let_the_ball_go(&ctx, &me, &mut memory.carry, &mut order);
                if !ctx.game.may_touch_ball() {
                    order.kick = Kick::None;
                }
            }
        }
        memory.facing = Some(order.face);
        if !order.halt {
            requests.insert(id, order.drive);
        }
        orders[robot] = Some((me, order));
    }

    let mut motions = nav::Output::default();
    let nav_input = nav::Input { tick: input.tick, world: &world, team, requests: &requests };
    nav::tick(&mut state.nav, &nav_input, &cfg.nav, jobs, &mut motions);

    for (robot, slot) in orders.iter().enumerate() {
        let id = RobotId::from_index(robot);
        let Some((me, order)) = slot else {
            state.sent[robot].clear();
            continue;
        };
        let velocity = motions.robots.get(id).map_or(Vec2::ZERO, |motion| motion.velocity);
        predict::remember(&mut state.sent[robot], input.world.time, now, velocity);
        out.commands.robots.insert(id, command(me, order, velocity));
        show(me, out.roles[robot], order);
    }
    show_ball(&ctx);
}

/// The ball is no more than `room` mm away from the hull of a robot at `position`.
fn at_ball(ctx: &Ctx<'_>, position: Vec2, room: f32) -> bool {
    position.distance(ctx.ball_pos()) < ctx.robot_radius() + ctx.ball_radius() + room
}

/// A robot other than `kicker` has most likely touched the ball. In doubt it has not: a ball
/// that only passes by another robot, or over it, does not free the kicker.
fn touched_by_another(ctx: &Ctx<'_>, kicker: RobotId) -> bool {
    /// What vision is off by, mm.
    const ROOM: f32 = 10.0;
    /// The rules allow no higher robot, mm.
    const ROBOT_HEIGHT: f32 = 150.0;
    if ctx.ball.position.z > ROBOT_HEIGHT {
        return false;
    }
    let ours = ctx.own().iter().any(|(id, robot)| id != kicker && at_ball(ctx, robot.position, ROOM));
    ours || ctx.opp().iter().any(|(_, robot)| at_ball(ctx, robot.position, ROOM))
}

/// One tick of a robot the AI drives: its role's tactic, or standing still without one.
fn play(
    ctx: &Ctx<'_>,
    know: &know::Know,
    team: &mut tactics::Team,
    me: &Me,
    role: Option<Role>,
    memory: &mut RobotMemory,
    order: &mut Order,
) {
    let Some(role) = role else {
        memory.role = None;
        memory.tactic = Tactic::None;
        if matches!(ctx.game, Game::Halt | Game::Timeout { .. }) {
            skills::halt(me, ctx.cfg.profiles.normal, order);
        } else {
            // A robot the play has no use for still has to obey the rules, and standing
            // where it is does not: navigation moves it out of whatever the game state
            // closes.
            order.look_at(me, ctx.ball_pos());
            let drive = skills::go_to_point(me.position, ctx.cfg.profiles.calm, order);
            stay_in_own_half(ctx, drive);
            leave_room_at_the_ball(ctx, drive);
        }
        return;
    };
    // The tactic starts over when the robot gets another role, and only then: the role's
    // parameters change every tick and are handed in fresh.
    if memory.role.map(|previous| previous.key()) != Some(role.key()) {
        record::log::debug!(
            "robot {}: {:?} -> {:?}",
            me.id,
            memory.role.map(|previous| previous.key()),
            role.key()
        );
        memory.tactic = Tactic::start(&role);
    }
    memory.role = Some(role);
    tactics::tick(ctx, know, team, me, &role, &mut memory.tactic, order);

    if !matches!(role, Role::CircleBall { .. } | Role::BallPlacer { .. })
        && let Request::Move(drive) = &mut order.drive
    {
        stay_in_own_half(ctx, drive);
        leave_room_at_the_ball(ctx, drive);
    }
}

/// At our restart or ball placement navigation lets every robot near the ball, as one or two
/// have to play it. The others go round it, and round those that play it. At a kickoff only the
/// kicker may be in the centre circle, which has the ball in its middle.
fn leave_room_at_the_ball(ctx: &Ctx<'_>, drive: &mut nav::Move) {
    /// From the ball to the hull of another robot, mm: the kicker's circle and its own hull.
    const ROOM: f32 = 230.0;
    let radius = match ctx.game {
        Game::Kickoff { ours: true, .. } => ctx.field.center_circle_radius.max(ROOM),
        Game::FreeKick { ours: true } => ROOM,
        Game::Placement { ours: true, .. } => {
            drive.avoid_placement_line = true;
            ROOM
        }
        _ => return,
    };
    if drive.ball == BallKeepOut::Rules {
        drive.ball = BallKeepOut::AtLeast { radius };
    }
}

/// At a kickoff everyone but the kicker stays in our half until the ball is in play.
fn stay_in_own_half(ctx: &Ctx<'_>, drive: &mut nav::Move) {
    if matches!(ctx.game, Game::Kickoff { .. }) {
        tactics::keep_in_own_half(ctx, drive);
    }
}

/// The rules let a robot dribble the ball for 1 m. Shortly before that it backs off, whatever it
/// was up to, and the ball rolls away from it. A kick that it was about to make gets rid of the
/// ball too, so that stays.
fn let_the_ball_go(ctx: &Ctx<'_>, me: &Me, carry: &mut Option<Carry>, order: &mut Order) {
    /// The rest is for the way it takes until the ball is free, mm.
    const FAR_ENOUGH: f32 = 600.0;
    /// What vision is off by, mm, and how far the ball is behind while it is pushed.
    const ROOM: f32 = 30.0;
    /// Where to back off to, from where the robot is, mm.
    const BACK: f32 = 200.0;
    /// A robot that is still at the ball after this long cannot get away from it. It goes on with
    /// what it does, rather than stand there for good.
    const GIVE_UP: Duration = Duration::from_secs(1);
    // At a ball placement the robots carry the ball as far as they have to.
    if ctx.game != Game::Running || !at_ball(ctx, me.position, ROOM) {
        *carry = None;
        return;
    }
    let ball = ctx.ball_pos();
    let Carry { from, let_go_since } = carry.get_or_insert(Carry { from: ball, let_go_since: None });
    if let_go_since.is_none() && from.distance(ball) <= FAR_ENOUGH {
        return;
    }
    if ctx.now - *let_go_since.get_or_insert(ctx.now) > GIVE_UP {
        *carry = None;
        return;
    }
    let own_area = matches!(order.drive, Request::Move(drive) if drive.enter_own_penalty_area);
    let away = (me.position - ball).normalize_or(-me.angle.to_vec());
    let drive = order.go(me.position + away * BACK, ctx.cfg.profiles.normal);
    drive.ball = BallKeepOut::Never;
    drive.enter_own_penalty_area = own_area;
    order.dribbler = None;
}

/// The command for one robot, with what the robot cannot do left out.
fn command(me: &Me, order: &Order, velocity: Vec2) -> RobotCommand {
    if order.halt {
        return RobotCommand { angle: me.angle, target_angle: me.angle, ..RobotCommand::HALT };
    }
    let kick = match order.kick {
        Kick::Flat { speed } if me.caps.flat_kick && speed > 0.0 => Kick::Flat { speed },
        Kick::Chip { distance } if me.caps.chip_kick && distance > 0.0 => Kick::Chip { distance },
        _ => Kick::None,
    };
    RobotCommand {
        halt: false,
        // Only the shell empties a kicker.
        discharge: false,
        velocity,
        angle: me.angle,
        target_angle: order.face,
        kick,
        dribbler: order.dribbler.filter(|_| me.caps.dribbler),
    }
}

fn show(me: &Me, role: Option<Role>, order: &Order) {
    if let Some(role) = role {
        let above = me.position + Vec2::new(0.0, 100.0);
        draw::text(
            above,
            100.0,
            Align::BottomCenter,
            Color::LIGHT_GRAY.with_alpha(0.8),
            format_args!("{:?}", role.key().kind),
        );
    }
    if order.kick != Kick::None {
        draw::circle(me.position, 120.0, Style::outline(Color::ORANGE, 15.0));
    }
}

/// Where the ball goes in the next seconds.
fn show_ball(ctx: &Ctx<'_>) {
    record::layer("ball path", || {
        const STEPS: i64 = 50;
        let step = base::Duration::from_millis(100);
        draw::polyline((0..STEPS).map(|i| ctx.ball_in(step * i).position.truncate()), Color::RED);
        if let Some(touchdown) = base::ball::next_touchdown(&ctx.ball, &ctx.world.ball_model) {
            draw::point(touchdown.position, Color::BLACK);
        }
    });
}
