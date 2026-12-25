//! Runs a play of the playbook at our free kick: chooses it, says where each runner has to be,
//! and when the ball is kicked. What a play is, is in the crate `playbook`.
//!
//! The play is chosen as soon as the free kick is known to come, so that the runners line up
//! while the game is still stopped. Everything after that is timed from its end: the moment at
//! which the ball is at its target. A runner sets off when what is left of its run takes as long
//! as what is left until then, and the ball is kicked when that is as long as the ball takes.

use base::ball::closest_point_on_path;
use base::geom::Rect;
use base::msg::Kick;
use base::msg::raw::Command;
use base::rng::Rng;
use base::{Angle, Duration, FixedVec, MAX_ROBOTS, Record, RobotId, Timestamp, Vec2};
use config::Config as ConfigDerive;
use nav::traj::{Path, bang_bang};
use nav::{BallKeepOut, Move};
use playbook::{After, MAX_RUNNERS, Pass, Play, Runner, choose, pass};
use record::item::Align;
use record::{Color, draw};

use crate::ctx::{Ctx, Game, Me};
use crate::know::Know;
use crate::order::Order;
use crate::role::Role;
use crate::skills;
use crate::tactics::attacker::{CHALLENGE, opponent_has_ball};

#[derive(ConfigDerive, Clone, Copy, PartialEq, Debug)]
pub struct Cfg {
    /// How long the kicker takes from being told to kick, when it waits behind the ball, until the
    /// ball leaves
    #[config(default = Duration::from_millis(250), range = Duration::ZERO..=Duration::from_secs(3))]
    pub kicker_delay: Duration,
    /// The kicker is told to kick at the latest when this much of our time is left
    #[config(default = Duration::from_millis(1800), range = Duration::ZERO..=Duration::from_secs(5))]
    pub latest_kick: Duration,
    /// A runner this close to where it lines up is ready
    #[config(default = 200.0, unit = "mm", range = 20.0..=1000.0, step = 10.0)]
    pub ready_distance: f32,
    /// A runner this close to a point in the middle of its run goes on to the next one
    #[config(default = 350.0, unit = "mm", range = 20.0..=1000.0, step = 10.0)]
    pub pass_distance: f32,
    /// How far runners stay from the ball and the robot that kicks it
    #[config(default = 400.0, unit = "mm", range = 0.0..=1000.0, step = 10.0)]
    pub ball_distance: f32,
    /// How long after the ball should have arrived a runner still waits for it
    #[config(default = Duration::from_secs(1), range = Duration::ZERO..=Duration::from_secs(5))]
    pub receive_time: Duration,
    /// How long after the ball should have arrived a runner that is to stay does so
    #[config(default = Duration::from_secs(3), range = Duration::ZERO..=Duration::from_secs(10))]
    pub stay_time: Duration,
}

/// When the referee does not say how much time is left, this is how long a free kick may take:
/// what the rules give in division A.
const TIME_WITHOUT_COUNTDOWN: Duration = Duration::from_secs(5);
/// The play is chosen anew when the ball lies this far from where it was chosen for, mm.
const MOVED_BALL: f32 = 300.0;
/// Without a play so far, one is only begun this early in the free kick.
const LATE_START: Duration = Duration::from_millis(500);
/// A runner goes for the ball only when it would be there this much sooner than anybody who is free.
/// While the ball is fast, who is the soonest changes from tick to tick.
const SOONER: f32 = 0.3;
/// For this long after a kick the ball can still be next to an opponent that did nothing.
const KICK_TIME: Duration = Duration::from_millis(300);
/// A ball that comes no closer than this to its target, mm, is no pass any more but a loose ball.
const OFF_TARGET: f32 = 700.0;
/// A runner that waits for the ball may play it on from this long before it is due: enough for the
/// attacker to line up a one-touch.
const LEAD: Duration = Duration::from_millis(300);
/// The kicker is behind the ball when it is this close to it, mm, and to the kick's line, and
/// faces along the line.
const KICKER_DISTANCE: f32 = 200.0;
const KICKER_ANGLE_DEG: f32 = 15.0;
const KICKER_FACING_DEG: f32 = 5.0;

#[derive(Record, Clone, Copy, PartialEq, Debug)]
#[repr(C)]
pub struct Script {
    rng: Rng,
    phase: Phase,
    since: Timestamp,
    /// As it is played on the side of the field that the ball is on. Means nothing while the
    /// phase is `Idle`.
    play: Play,
    /// Where the ball lies, or will be placed.
    ball: Vec2,
    /// From the kick to the target.
    ball_time: Duration,
    /// What the kicker does when it is time.
    kick: Kick,
    /// The ball is on its way to a runner that waits for it, and nobody else goes for it.
    passing: bool,
    /// Which robots run, once they have set off. Nobody takes over from them.
    holders: [Option<RobotId>; MAX_RUNNERS],
    /// How many points of its run each runner has left behind. The start is the first, and one that
    /// has got to the end has left all of them behind.
    passed: [u8; MAX_RUNNERS],
}

#[derive(Record, Clone, Copy, PartialEq, Eq, Debug, Default)]
#[repr(u8)]
pub enum Phase {
    /// No play.
    #[default]
    Idle,
    /// Everybody to their starts, the kicker behind the ball.
    LineUp,
    /// The runners are on their way.
    Run,
    /// The kicker kicks.
    Kick,
    /// The ball is in play.
    PlayOn,
}

impl Script {
    pub fn new(seed: u64) -> Self {
        Self {
            // Not the stream of any planner job.
            rng: Rng::stream(seed, u64::MAX),
            phase: Phase::Idle,
            since: Timestamp::ZERO,
            play: Play::default(),
            ball: Vec2::ZERO,
            ball_time: Duration::ZERO,
            kick: Kick::None,
            passing: false,
            holders: [None; MAX_RUNNERS],
            passed: [0; MAX_RUNNERS],
        }
    }

    pub fn phase(&self) -> Phase {
        self.phase
    }

    /// The play that is on.
    pub fn play(&self) -> Option<&Play> {
        (self.phase != Phase::Idle).then_some(&self.play)
    }

    /// Where the kicker aims, and the kick when it is time for it. `None` without a play.
    pub fn kick(&self) -> Option<(Vec2, Kick)> {
        let kick = if self.phase == Phase::Kick { self.kick } else { Kick::None };
        self.play().map(|play| (play.ball.target, kick))
    }

    /// Nobody but the runners goes for the ball. Two that go to meet the same pass get into each
    /// other's way.
    pub fn is_passing(&self) -> bool {
        self.passing
    }

    /// The roles of the runners, those the play needs first.
    pub fn roles(&self) -> FixedVec<Role, MAX_RUNNERS> {
        let mut roles = FixedVec::new();
        let Some(play) = self.play() else { return roles };
        let receiver = play.receiver();
        for optional in [false, true] {
            for (slot, runner) in play.runners.iter().enumerate().filter(|(_, r)| r.optional == optional) {
                let holder = self.holders[slot];
                if self.phase != Phase::LineUp && holder.is_none() {
                    continue;
                }
                let passed = usize::from(self.passed[slot]);
                let waits_for_ball = self.phase == Phase::PlayOn && receiver == Some(slot);
                let _ = roles.push(Role::Runner {
                    slot: slot as u8,
                    target: runner.point(passed),
                    holder,
                    receive: waits_for_ball && passed > runner.run.len(),
                });
            }
        }
        roles
    }

    /// A supporter in `zone` would be where a runner is or will be, or where the ball goes.
    pub fn uses(&self, zone: Rect) -> bool {
        let runners =
            |play: &Play| play.runners.iter().any(|r| zone.contains(r.start) || zone.contains(r.end()));
        self.play().is_some_and(|play| zone.contains(play.ball.target) || runners(play))
    }

    fn enter(&mut self, phase: Phase, now: Timestamp) {
        (self.phase, self.since) = (phase, now);
    }

    fn stop(&mut self) {
        // All but the random numbers, so that equal states compare equal.
        *self = Self { rng: self.rng, ..Self::new(0) };
    }
}

/// Goes on with the play, or chooses or ends one. `robots` are the ones the AI commands, a mask by
/// id. The roles in `ctx` are last tick's.
pub fn update(ctx: &Ctx<'_>, know: &Know, robots: u16, script: &mut Script) {
    match ctx.game {
        Game::Running => play_on(ctx, know, robots, script),
        _ => match coming(ctx) {
            Some(ball) => prepare(ctx, know, robots, ball, script),
            None => script.stop(),
        },
    }
    show(script);
}

/// Where the ball lies for our free kick, when that is on or comes next.
fn coming(ctx: &Ctx<'_>) -> Option<Vec2> {
    let next = ctx.world.referee.next_command == Some(Command::FreeKick { team: ctx.team });
    match ctx.game {
        Game::FreeKick { ours: true } => Some(ctx.ball_pos()),
        Game::Stop if next => Some(ctx.ball_pos()),
        Game::Placement { target, .. } if next => Some(target),
        _ => None,
    }
}

fn prepare(ctx: &Ctx<'_>, know: &Know, robots: u16, ball: Vec2, script: &mut Script) {
    let is_on = matches!(ctx.game, Game::FreeKick { .. });
    // What is left of the last free kick's play is over when the next one comes.
    if script.phase == Phase::PlayOn || (!is_on && script.phase != Phase::LineUp) {
        script.stop();
    }
    let early = !is_on || ctx.game_elapsed() < LATE_START;
    let chosen_elsewhere = script.phase == Phase::LineUp && ball.distance(script.ball) > MOVED_BALL;
    if early && (script.phase == Phase::Idle || chosen_elsewhere) {
        script.stop();
        let count = know.team_size();
        let Some(index) = choose(&ctx.cfg.plays, ctx.field, ball, count, &mut script.rng) else { return };
        script.play = ctx.cfg.plays.list[index].facing(ball);
        script.ball = ball;
        script.enter(Phase::LineUp, ctx.now);
        record::log::info!("free kick play: {}", script.play.name);
    }
    if script.phase == Phase::Idle || !is_on {
        return;
    }

    let cfg = &ctx.cfg.script;
    let now = ctx.now;
    let Pass { kick, time: ball_time, .. } = pass(&ctx.world.ball_model, ball, &script.play.ball);
    (script.kick, script.ball_time) = (kick, ball_time);
    // From telling the kicker to kick until the ball is at the target.
    let kick_time = cfg.kicker_delay + ball_time;
    let left = time_left(ctx);

    if script.phase == Phase::LineUp {
        let play = script.play;
        let runners = runners(ctx, robots, |slot| {
            RobotId::all().find(|id| {
                matches!(ctx.roles[id.index()], Some(Role::Runner { slot: other, .. }) if usize::from(other) == slot)
            })
        });
        // The roles are last tick's: a play that has just begun has none yet.
        let ready = now > script.since
            && play.runners.iter().zip(&runners).all(|(runner, me)| {
                runner.optional || me.is_none_or(|me| me.position.distance(runner.start) < cfg.ready_distance)
            });
        // The runs may have to begin well before the kick.
        let runs = play.runners.iter().zip(&runners).filter(|(runner, _)| !runner.optional);
        let longest = runs
            .filter_map(|(runner, me)| Some(run_time(ctx, me.as_ref()?, runner, 1) + runner.early))
            .fold(Duration::ZERO, Duration::max);
        let before_kick = (longest - kick_time).max(Duration::ZERO);
        if (ready && kicker_ready(ctx, script.play.ball.target)) || left <= cfg.latest_kick + before_kick {
            script.holders = runners.map(|me| me.map(|me| me.id));
            script.enter(Phase::Run, now);
        }
    }
    if script.phase == Phase::Run {
        let play = script.play;
        let runners = held(ctx, robots, script);
        // How long it is until the ball can be there, for the slowest runner to be there too.
        let needed = (0..play.runners.len()).filter(|&slot| !play.runners[slot].optional);
        let slowest = needed.filter_map(|slot| time_needed(ctx, &runners, script, slot)).max();
        let until_arrival = slowest.unwrap_or(kick_time).max(kick_time);
        run(ctx, &runners, until_arrival, script);
        if until_arrival <= kick_time || left <= cfg.latest_kick {
            script.enter(Phase::Kick, now);
        }
    } else if script.phase == Phase::Kick {
        let runners = held(ctx, robots, script);
        run(ctx, &runners, script.since + kick_time - now, script);
    }
}

/// The ball is in play: the runners finish what they are at, until each is let go.
fn play_on(ctx: &Ctx<'_>, know: &Know, robots: u16, script: &mut Script) {
    match script.phase {
        Phase::Idle => return,
        // It went into play before anybody set off: not by our kick.
        Phase::LineUp => return script.stop(),
        Phase::Run | Phase::Kick => script.enter(Phase::PlayOn, ctx.now),
        Phase::PlayOn => {}
    }
    let since_arrival = ctx.now - script.since - script.ball_time;
    // Once they have the ball everybody is needed. Right at the kick it is still slow.
    if ctx.now - script.since > KICK_TIME && opponent_has_ball(ctx, CHALLENGE) {
        return script.stop();
    }
    let runners = held(ctx, robots, script);
    run(ctx, &runners, -since_arrival, script);
    let cfg = &ctx.cfg.script;
    // Once the ball is about to come, whoever goes for it is no runner any more, and nobody takes its place.
    let due = since_arrival >= -LEAD;
    let attacker = attacker(ctx, know, robots, script).filter(|_| due);
    for (slot, runner) in script.play.runners.iter().enumerate() {
        let done = match runner.after {
            After::Free => due,
            After::Receive => since_arrival > cfg.receive_time,
            After::Stay => since_arrival > cfg.stay_time,
        };
        let gone = runners[slot].is_none_or(|me| Some(me.id) == attacker);
        if done || gone {
            script.holders[slot] = None;
        }
    }
    if script.holders.iter().all(Option::is_none) {
        return script.stop();
    }
    let receiver = script.play.receiver().and_then(|slot| script.holders[slot]);
    let is_coming = ctx.now - script.since <= KICK_TIME || {
        let target = script.play.ball.target;
        let there = closest_point_on_path(&ctx.ball, &ctx.world.ball_model, target, f32::INFINITY);
        there.position.distance(target) < OFF_TARGET
    };
    script.passing = !due && receiver.is_some() && is_coming;
}

/// The runner that is to be the attacker: the one that is soonest at the ball, unless somebody who is
/// free is there about as soon.
fn attacker(ctx: &Ctx<'_>, know: &Know, robots: u16, script: &Script) -> Option<RobotId> {
    let may = |id: &RobotId| {
        robots & (1 << id.index()) != 0 && Some(*id) != ctx.our_keeper() && Some(*id) != ctx.restart_kicker
    };
    let soonest = |runs: bool| {
        let robots = RobotId::all().filter(may).filter(|id| script.holders.contains(&Some(*id)) == runs);
        let costs = robots.filter_map(|id| Some((id, know.attack.cost(id)?)));
        costs.min_by(|a, b| a.1.total_cmp(&b.1))
    };
    let (runner, cost) = soonest(true)?;
    soonest(false).is_none_or(|(_, free)| cost + SOONER < free).then_some(runner)
}

/// How long our free kick may still take.
fn time_left(ctx: &Ctx<'_>) -> Duration {
    ctx.world.referee.action_time_left.unwrap_or(TIME_WITHOUT_COUNTDOWN - ctx.game_elapsed())
}

/// The robot on the ball only waits for the word.
fn kicker_ready(ctx: &Ctx<'_>, target: Vec2) -> bool {
    let kicker = ctx.robot_with_role(|role| matches!(role, Role::CircleBall { .. }));
    kicker.and_then(|id| ctx.me(id)).is_some_and(|me| {
        let to_ball = ctx.ball_pos() - me.position;
        let line = Angle::from_vec(target - ctx.ball_pos());
        let on_line = |angle: Angle, degrees| line.distance(angle) < Angle::from_deg(degrees).rad();
        to_ball.length() < KICKER_DISTANCE
            && on_line(Angle::from_vec(to_ball), KICKER_ANGLE_DEG)
            && on_line(me.angle, KICKER_FACING_DEG)
    })
}

/// The robots that `holder` gives for each slot, if the AI commands them.
fn runners(
    ctx: &Ctx<'_>,
    robots: u16,
    holder: impl Fn(usize) -> Option<RobotId>,
) -> [Option<Me>; MAX_RUNNERS] {
    core::array::from_fn(|slot| {
        let id = holder(slot).filter(|id| robots & (1 << id.index()) != 0)?;
        ctx.me(id)
    })
}

/// The runners that are still there. The others are given up, and so is one that had to take the kick:
/// it may not touch the ball again.
fn held(ctx: &Ctx<'_>, robots: u16, script: &mut Script) -> [Option<Me>; MAX_RUNNERS] {
    let kicks = |id: RobotId| {
        ctx.restart_kicker == Some(id) || matches!(ctx.roles[id.index()], Some(Role::CircleBall { .. }))
    };
    let runners = runners(ctx, robots, |slot| script.holders[slot].filter(|id| !kicks(*id)));
    script.holders = runners.map(|me| me.map(|me| me.id));
    runners
}

/// How long before the ball's arrival the runner in `slot` has to go on, from where it is.
fn time_needed(
    ctx: &Ctx<'_>,
    runners: &[Option<Me>; MAX_RUNNERS],
    script: &Script,
    slot: usize,
) -> Option<Duration> {
    let (runner, me) = (&script.play.runners[slot], runners[slot].as_ref()?);
    Some(run_time(ctx, me, runner, script.passed[slot].max(1).into()) + runner.early)
}

/// The runs, with `until_arrival` left until the ball is at its target. One with a shorter way sets off
/// later, so that they arrive together.
fn run(ctx: &Ctx<'_>, runners: &[Option<Me>; MAX_RUNNERS], until_arrival: Duration, script: &mut Script) {
    for slot in 0..script.play.runners.len() {
        let is_time =
            || time_needed(ctx, runners, script, slot).is_some_and(|needed| needed >= until_arrival);
        // Without a run it only has to be there, which `advance` finds out.
        let waits = script.passed[slot] == 0 && !script.play.runners[slot].run.is_empty();
        if waits && is_time() {
            script.passed[slot] = 1;
        }
    }
    advance(ctx, runners, script);
}

/// Sends each runner on that is about to arrive at a point of its run.
fn advance(ctx: &Ctx<'_>, runners: &[Option<Me>; MAX_RUNNERS], script: &mut Script) {
    for ((runner, me), passed) in script.play.runners.iter().zip(runners).zip(&mut script.passed) {
        let Some(me) = me else { continue };
        let at = runner.point((*passed).into());
        // `passed` counts the start, so it is also the number of the point that it goes to.
        let has_set_off = *passed > 0 || runner.run.is_empty();
        let on_its_way = has_set_off && usize::from(*passed) <= runner.run.len();
        if on_its_way && me.position.distance(at) < ctx.cfg.script.pass_distance {
            *passed += 1;
        }
    }
}

/// How long `me` takes to the end of the run when it goes to point `next` first. It stops at every
/// point here, which it does not in play, so a run with corners is a little faster than this.
fn run_time(ctx: &Ctx<'_>, me: &Me, runner: &Runner, next: usize) -> Duration {
    let profile = ctx.cfg.profiles.normal;
    let mut at = runner.point(next);
    let mut seconds = me.reach_time(at, profile);
    for point in next + 1..=runner.run.len() {
        let to = runner.point(point);
        seconds += bang_bang(at, Vec2::ZERO, to, profile).duration();
        at = to;
    }
    Duration::from_secs_f32(seconds)
}

/// One tick of a runner.
pub fn tick(ctx: &Ctx<'_>, me: &Me, target: Vec2, receive: bool, order: &mut Order) {
    order.look_at(me, ctx.ball_pos());
    if receive {
        return skills::receive::wait_for_ball(ctx, me, target, order);
    }
    let drive: &mut Move = skills::go_to_point(target, ctx.cfg.profiles.normal, order);
    if matches!(ctx.game, Game::FreeKick { .. }) {
        // Not through the kicker. A play that puts a runner next to the ball means it.
        let radius = ctx.cfg.script.ball_distance.min(target.distance(ctx.ball_pos()));
        drive.ball = BallKeepOut::AtLeast { radius };
    }
}

fn show(script: &Script) {
    let Some(play) = script.play() else { return };
    record::layer("play", || {
        for runner in play.runners.iter() {
            draw::polyline(runner.points(), Color::CYAN);
        }
        draw::arrow(script.ball, play.ball.target, Color::ORANGE);
        let above = script.ball + Vec2::new(0.0, 500.0);
        draw::text(
            above,
            150.0,
            Align::BottomCenter,
            Color::CYAN,
            format_args!("{}: {:?}", play.name, script.phase),
        );
    });
}

const _: () = assert!(MAX_RUNNERS < MAX_ROBOTS);
