//! Who commands each robot, and when a robot has to stand still.
//!
//! Pure functions over messages. The rule behind all of them: a robot moves only while
//! everything that has to agree does agree, and in every other case it is told to halt. It
//! is never told nothing, because a robot that hears nothing may go on with its last command.
//! (Commands that are not finite numbers are turned into halts by the encoders in `proto`.)
//!
//! There are two places in the driver for this:
//!
//! 1. [`arbitrate`] picks one source for each robot. Call it with the same [`Manual`] that
//!    the AI's tick used, right after the tick, or without commands when the tick panicked.
//! 2. [`check_at_link`] runs just before the commands leave, on the thread that sends them.
//!    It repeats the two rules that must hold even when the AI's thread hangs.
//!
//! One [`SharedLatch`] serves the whole process, both teams included.

use std::sync::{Mutex, MutexGuard, PoisonError};

use base::Record;
use base::containers::FixedVec;
use base::ids::{MAX_ROBOTS, RobotId, TeamColor};
use base::msg::{CommandOwner, Commands, GameState, Manual, ManualOrder, RobotCommand, WorldFrame};
use base::time::{Duration, Timestamp};

use crate::shell_cfg::SafetyCfg;

/// What the emergency stop is at one moment, for a tick and for the recording. While it is set
/// every robot halts, whoever commands it. Only [`SharedLatch`] can change it.
#[derive(Record, Clone, Copy, Debug, Default, PartialEq)]
#[repr(C)]
pub struct StopLatch {
    pub stop: Option<Stop>,
}

#[derive(Record, Clone, Copy, Debug, Default, PartialEq)]
#[repr(C)]
pub struct Stop {
    pub reason: StopReason,
    pub time: Timestamp,
}

#[derive(Record, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum StopReason {
    /// A person pressed the button.
    #[default]
    Operator,
    /// Ticks kept panicking.
    Panics,
}

impl StopLatch {
    pub fn is_set(&self) -> bool {
        self.stop.is_some()
    }

    fn trip(&mut self, reason: StopReason, now: Timestamp) {
        self.stop.get_or_insert(Stop { reason, time: now });
    }
}

/// The emergency stop of the process, which any thread can set.
///
/// Every change happens under the lock, so none can undo a stop that another thread sets at
/// the same time. A thread that panics does not take the emergency stop with it.
///
/// It is only in memory: a process that is started again starts with the stop clear, also
/// after a crash. The driver decides what to do about that, for example set it again when the
/// previous recording ended with it set.
#[derive(Debug, Default)]
pub struct SharedLatch(Mutex<StopLatch>);

impl SharedLatch {
    fn lock(&self) -> MutexGuard<'_, StopLatch> {
        // Every change is one assignment, so a poisoned lock still guards a whole value.
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn get(&self) -> StopLatch {
        *self.lock()
    }

    /// Stops everything. When it is stopped already the first reason and time stay, since
    /// they say what went wrong.
    pub fn trip(&self, reason: StopReason, now: Timestamp) {
        self.lock().trip(reason, now);
    }

    /// Lets the robots move again. Only for a person's explicit request.
    pub fn rearm(&self) {
        *self.lock() = StopLatch::default();
    }

    /// Counts a tick that panicked, and stops everything when that makes `panic_limit` of them
    /// within `panic_window`.
    ///
    /// Only counting ticks in a row would miss a module that fails on every second tick, once
    /// its fresh state has filled up, and the robots would twitch for ever.
    pub fn tick_panicked(&self, panics: &mut PanicCount, now: Timestamp, cfg: &SafetyCfg) {
        panics.total = panics.total.saturating_add(1);
        panics.recent.retain(|&time| !is_stale(time, now, cfg.panic_window));
        // Without room for it there are too many already.
        let _ = panics.recent.push(now);
        if panics.recent.len() >= (cfg.panic_limit as usize).min(MAX_PANIC_LIMIT) {
            self.trip(StopReason::Panics, now);
        }
    }
}

/// The highest [`SafetyCfg::panic_limit`].
pub const MAX_PANIC_LIMIT: usize = 16;

/// How often the ticks of one module have panicked.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PanicCount {
    pub total: u32,
    /// The times of those within the last `panic_window`.
    recent: FixedVec<Timestamp, MAX_PANIC_LIMIT>,
}

/// What [`arbitrate`] decides from, for one team.
#[derive(Clone, Copy)]
pub struct Sources<'a> {
    pub team: TeamColor,
    pub now: Timestamp,
    pub latch: StopLatch,
    /// The AI's newest commands, which also carry out the orders of manually controlled
    /// robots. `None` when its tick panicked or has not run yet.
    pub ai: Option<&'a Commands>,
    pub manual: &'a Manual,
    /// The newest world and the referee state in it. `None` before the first one.
    pub world: Option<&'a WorldFrame>,
}

/// The commands for the link, and why they are what they are.
#[derive(Record, Clone, Copy, Debug, Default, PartialEq)]
#[repr(C)]
pub struct Arbitrated {
    /// Has every robot id, so that a robot nobody thought of is told to halt.
    pub commands: Commands,
    /// By robot id.
    pub owners: [CommandOwner; MAX_ROBOTS],
    /// By robot id: why the robot halts although its owner did not ask for that.
    pub overruled: [Option<HaltCause>; MAX_ROBOTS],
}

#[derive(Record, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum HaltCause {
    /// The emergency stop is set.
    #[default]
    Stopped,
    /// The person who holds the robot has not been heard from.
    ManualTimeout,
    /// The referee says halt, or the AI has no referee.
    Referee,
    /// Vision has nothing new.
    StaleWorld,
    /// The AI has not finished a tick.
    StaleCommands,
    /// The AI said nothing about this robot.
    NoCommand,
}

/// Gives each robot the command of its one owner, or a halt.
///
/// A robot whose owner may not move it halts. It never falls through to another source.
pub fn arbitrate(from: &Sources<'_>, cfg: &SafetyCfg) -> Arbitrated {
    let mut out = Arbitrated { commands: halt_all(from.team, from.now), ..Default::default() };
    for id in RobotId::all() {
        let order = from.manual.orders.get(id).filter(|_| from.manual.team == from.team);
        let i = id.index();
        out.owners[i] = if order.is_some() { from.manual.owner(id) } else { CommandOwner::Ai };
        match command_for(from, cfg, id, order) {
            Ok(command) => _ = out.commands.robots.insert(id, command),
            Err(cause) => out.overruled[i] = Some(cause),
        }
    }
    out
}

fn command_for(
    from: &Sources<'_>,
    cfg: &SafetyCfg,
    id: RobotId,
    order: Option<&ManualOrder>,
) -> Result<RobotCommand, HaltCause> {
    if from.latch.is_set() {
        return Err(HaltCause::Stopped);
    }
    if order.is_some() && is_stale(from.manual.time, from.now, cfg.manual_timeout) {
        return Err(HaltCause::ManualTimeout);
    }
    let may_move = match from.world.map(|world| world.referee.game).unwrap_or_default() {
        // A referee that went silent counts as its halt: losing the cable must not lift one.
        GameState::Halt | GameState::Lost => order.is_some() && cfg.manual_ignores_halt,
        // Nobody referees: a lab, where a person may drive but the AI may not play.
        GameState::Unknown => order.is_some(),
        _ => true,
    };
    if !may_move {
        return Err(HaltCause::Referee);
    }
    if let Some(ManualOrder::Bench { command }) = order {
        return Ok(*command);
    }

    // The AI's code drives from here on, for itself or to carry out an order, and it needs to
    // see the field.
    if from.world.is_none_or(|world| is_stale(world.time, from.now, cfg.world_timeout)) {
        return Err(HaltCause::StaleWorld);
    }
    let ai = from.ai.filter(|ai| ai.team == from.team && !is_stale(ai.time, from.now, cfg.commands_timeout));
    ai.ok_or(HaltCause::StaleCommands)?.robots.get(id).copied().ok_or(HaltCause::NoCommand)
}

/// The last look at arbitrated commands before they are sent: they pass when the stop is not
/// set and they are not too old, and otherwise everything halts. This is what stops the
/// robots when the thread that makes the commands hangs.
pub fn check_at_link(commands: &Commands, latch: StopLatch, now: Timestamp, cfg: &SafetyCfg) -> Commands {
    if latch.is_set() || is_stale(commands.time, now, cfg.commands_timeout) {
        return halt_all(commands.team, now);
    }
    *commands
}

/// A halt for every robot id, whether or not vision or the AI knows of the robot. On shutdown
/// the driver sends it for `final_halt` as the last thing the robots hear.
pub fn halt_all(team: TeamColor, now: Timestamp) -> Commands {
    let mut commands = Commands { team, time: now, ..Default::default() };
    for id in RobotId::all() {
        commands.robots.insert(id, RobotCommand::HALT);
    }
    commands
}

/// Whether something from `time` is too old to act on. A time that is as far in the future is
/// no better: whatever set it uses another clock, and it would seem fresh for ever.
fn is_stale(time: Timestamp, now: Timestamp, limit: Duration) -> bool {
    now.as_nanos().abs_diff(time.as_nanos()) > limit.as_nanos().max(0) as u64
}

#[cfg(test)]
mod tests {
    use super::*;
    use base::Vec2;
    use base::msg::{PenaltyPhase, RefereeState};
    use base::rng::Rng;

    const TEAM: TeamColor = TeamColor::Blue;
    const NOW: Timestamp = Timestamp::from_nanos(1_700_000_000_000_000_000);

    fn moving(speed: f32) -> RobotCommand {
        RobotCommand { halt: false, velocity: Vec2::new(speed, 0.0), ..RobotCommand::HALT }
    }

    fn id(index: usize) -> RobotId {
        RobotId::from_index(index)
    }

    /// A game in full swing: robots 0 to 7 are the AI's, 1 is manual and 2 is on the bench.
    struct Scene {
        latch: StopLatch,
        ai: Commands,
        manual: Manual,
        world: WorldFrame,
        cfg: SafetyCfg,
    }

    const AI: RobotId = RobotId::from_index(0);
    const MANUAL: RobotId = RobotId::from_index(1);
    const BENCH: RobotId = RobotId::from_index(2);
    const ALL_KINDS: [RobotId; 3] = [AI, MANUAL, BENCH];
    const AI_SPEED: f32 = 1000.0;
    const BENCH_SPEED: f32 = 50.0;

    fn scene(game: GameState) -> Scene {
        let mut ai = Commands { team: TEAM, time: NOW, ..Default::default() };
        for i in 0..8 {
            ai.robots.insert(id(i), moving(AI_SPEED));
        }
        let mut manual = Manual { team: TEAM, time: NOW, ..Default::default() };
        manual.orders.insert(MANUAL, ManualOrder::Intercept);
        manual.orders.insert(BENCH, ManualOrder::Bench { command: moving(BENCH_SPEED) });
        let referee = RefereeState { game, ..Default::default() };
        let world = WorldFrame { time: NOW, referee, ..Default::default() };
        Scene { latch: StopLatch::default(), ai, manual, world, cfg: SafetyCfg::default() }
    }

    impl Scene {
        fn sources(&self) -> Sources<'_> {
            Sources {
                team: TEAM,
                now: NOW,
                latch: self.latch,
                ai: Some(&self.ai),
                manual: &self.manual,
                world: Some(&self.world),
            }
        }

        fn run(&self) -> Arbitrated {
            checked(&self.sources(), &self.cfg)
        }

        /// Why each of [`ALL_KINDS`] halts; `None` for one that moves.
        fn causes(&self) -> [Option<HaltCause>; 3] {
            ALL_KINDS.map(|id| self.run().overruled[id.index()])
        }
    }

    /// Arbitrates and checks what has to be true of every result.
    fn checked(from: &Sources<'_>, cfg: &SafetyCfg) -> Arbitrated {
        let out = arbitrate(from, cfg);
        assert_eq!((out.commands.team, out.commands.time), (from.team, from.now));
        assert_eq!(out.commands.robots.len(), MAX_ROBOTS, "no robot is met with silence");
        for (id, command) in out.commands.robots.iter() {
            if out.overruled[id.index()].is_some() {
                assert_eq!(*command, RobotCommand::HALT);
            }
        }
        out
    }

    fn after(limit: Duration) -> Timestamp {
        NOW - limit - Duration::from_nanos(1)
    }

    #[test]
    fn each_robot_gets_the_command_of_its_owner() {
        let out = scene(GameState::Running).run();
        let speed = |id: RobotId| out.commands.robots.get(id).unwrap().velocity.x;
        assert_eq!(ALL_KINDS.map(speed), [AI_SPEED, AI_SPEED, BENCH_SPEED]);
        assert_eq!(
            ALL_KINDS.map(|id| out.owners[id.index()]),
            [CommandOwner::Ai, CommandOwner::Manual, CommandOwner::Bench]
        );
        assert_eq!(out.overruled[..8], [None; 8]);
    }

    /// TyrSharp: the bench window and the AI both sent to the same robot, so whichever came
    /// last won, and a halt from one lasted until the other's next command.
    #[test]
    fn the_bench_and_the_ai_never_mix() {
        let mut scene = scene(GameState::Running);
        scene.manual.orders.insert(BENCH, ManualOrder::Bench { command: RobotCommand::HALT });
        let out = scene.run();
        assert_eq!(out.commands.robots.get(BENCH), Some(&RobotCommand::HALT), "although the AI moves it");
        assert_eq!(out.owners[BENCH.index()], CommandOwner::Bench);
        assert_eq!(out.overruled[BENCH.index()], None, "the halt is what the owner asked for");
    }

    /// TyrSharp: a gamepad halt and the EMERGENCY STOP button were undone by the next stick
    /// input, and the AI did not know of them at all.
    #[test]
    fn a_stop_outlasts_every_input() {
        let mut scene = scene(GameState::Running);
        scene.cfg.manual_ignores_halt = true;
        scene.latch.trip(StopReason::Operator, NOW);
        for _ in 0..3 {
            assert_eq!(scene.causes(), [Some(HaltCause::Stopped); 3]);
            // Fresh input keeps coming, and says "move".
            let command = moving(BENCH_SPEED + 1.0);
            scene.manual.orders.insert(BENCH, ManualOrder::Bench { command });
        }
        assert!(checked(&scene.sources(), &scene.cfg).commands.robots.iter().all(|(_, c)| c.halt));

        scene.latch = StopLatch::default();
        assert_eq!(scene.causes(), [None; 3]);
    }

    #[test]
    fn the_latch_keeps_its_first_reason() {
        let later = NOW + Duration::from_secs(1);
        let latch = SharedLatch::default();
        assert!(!latch.get().is_set());
        latch.trip(StopReason::Panics, NOW);
        latch.trip(StopReason::Operator, later);
        assert_eq!(latch.get().stop, Some(Stop { reason: StopReason::Panics, time: NOW }));
        latch.rearm();
        assert!(!latch.get().is_set());
        latch.trip(StopReason::Operator, later);
        assert_eq!(latch.get().stop, Some(Stop { reason: StopReason::Operator, time: later }));
    }

    /// Prevents: the operator presses stop while a tick panics, the panicking thread writes
    /// back the latch as it was before, and the robots drive on.
    #[test]
    fn a_panic_at_the_same_time_does_not_undo_a_stop() {
        let cfg = SafetyCfg::default();
        let latch = SharedLatch::default();
        let start = std::sync::Barrier::new(2);
        for round in 0..2000 {
            latch.rearm();
            std::thread::scope(|scope| {
                scope.spawn(|| {
                    start.wait();
                    latch.tick_panicked(&mut PanicCount::default(), NOW, &cfg);
                });
                start.wait();
                latch.trip(StopReason::Operator, NOW);
            });
            assert!(latch.get().is_set(), "round {round}");
        }
    }

    /// Prevents: after a panic under the lock, every thread that asks for the stop panics too,
    /// the one that feeds the robots included.
    #[test]
    fn the_latch_works_after_a_panic_under_its_lock() {
        let latch = SharedLatch::default();
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = latch.0.lock();
            panic!("expected by this test");
        }));
        assert!(panicked.is_err() && latch.0.is_poisoned());
        latch.trip(StopReason::Operator, NOW);
        assert!(latch.get().is_set());
        latch.rearm();
        assert!(!latch.get().is_set());
    }

    /// TyrSharp: manual mode returned before the plays ran, and the halt is a play. The bench
    /// window never looked at the referee either.
    #[test]
    fn manual_and_bench_obey_a_referee_halt() {
        let mut scene = scene(GameState::Halt);
        assert_eq!(scene.causes(), [Some(HaltCause::Referee); 3]);
        scene.cfg.manual_ignores_halt = true;
        assert_eq!(scene.causes(), [Some(HaltCause::Referee), None, None], "the override is not for the AI");
    }

    #[test]
    fn a_lab_without_a_referee_allows_manual_control_only() {
        let scene = scene(GameState::Unknown);
        assert_eq!(scene.causes(), [Some(HaltCause::Referee), None, None]);
    }

    #[test]
    fn every_other_game_state_lets_robots_move() {
        let team = TeamColor::Yellow;
        for game in [
            GameState::Stop,
            GameState::Running,
            GameState::Timeout { team },
            GameState::Kickoff { team, ready: false },
            GameState::Penalty { team, phase: PenaltyPhase::Ready },
            GameState::FreeKick { team },
            GameState::BallPlacement { team, target: Vec2::ZERO },
        ] {
            assert_eq!(scene(game).causes(), [None; 3], "{game:?}");
        }
    }

    /// TyrSharp: manual state had no age, so the robot went on when the window hung.
    #[test]
    fn a_silent_operator_halts_the_robots_they_hold() {
        let mut scene = scene(GameState::Running);
        scene.manual.time = NOW - scene.cfg.manual_timeout;
        assert_eq!(scene.causes(), [None; 3], "at the limit");
        scene.manual.time = after(scene.cfg.manual_timeout);
        let timeout = Some(HaltCause::ManualTimeout);
        assert_eq!(scene.causes(), [None, timeout, timeout], "and they do not go back to the AI");
        assert_eq!(scene.run().owners[BENCH.index()], CommandOwner::Bench);

        // Only leaving a robot out gives it back.
        scene.manual.orders.clear();
        assert_eq!(scene.causes(), [None; 3]);
        assert_eq!(scene.run().commands.robots.get(BENCH).unwrap().velocity.x, AI_SPEED);
    }

    /// TyrSharp: the AI's thread did nothing until the next vision frame, so with vision gone
    /// the robots heard nothing more.
    #[test]
    fn robots_that_need_vision_halt_without_it() {
        let mut scene = scene(GameState::Running);
        scene.world.time = NOW - scene.cfg.world_timeout;
        assert_eq!(scene.causes(), [None; 3], "at the limit");
        let stale = Some(HaltCause::StaleWorld);
        scene.world.time = after(scene.cfg.world_timeout);
        assert_eq!(scene.causes(), [stale, stale, None], "the bench works blind");
        scene.world.time = NOW + scene.cfg.world_timeout * 2;
        assert_eq!(scene.causes(), [stale, stale, None], "a time from another clock is not fresh");

        let from = Sources { world: None, ..scene.sources() };
        let out = checked(&from, &scene.cfg);
        let referee = Some(HaltCause::Referee);
        assert_eq!([0, 1, 2].map(|i| out.overruled[i]), [referee, stale, None]);
    }

    /// TyrSharp: the sender forwarded what it got, however old, and sent nothing when the AI
    /// had stopped.
    #[test]
    fn robots_halt_when_the_ai_stops_ticking() {
        let mut scene = scene(GameState::Running);
        scene.ai.time = NOW - scene.cfg.commands_timeout;
        assert_eq!(scene.causes(), [None; 3], "at the limit");
        let stale = Some(HaltCause::StaleCommands);
        scene.ai.time = after(scene.cfg.commands_timeout);
        assert_eq!(scene.causes(), [stale, stale, None]);

        let from = Sources { ai: None, ..scene.sources() };
        let out = checked(&from, &scene.cfg);
        assert_eq!([0, 1, 2].map(|i| out.overruled[i]), [stale, stale, None], "after a panic");
    }

    /// TyrSharp: a robot that vision did not see was left out of the commands, and went on
    /// with its last one.
    #[test]
    fn a_robot_the_ai_left_out_is_told_to_halt() {
        let mut scene = scene(GameState::Running);
        scene.ai.robots.remove(AI);
        scene.ai.robots.remove(MANUAL);
        scene.ai.robots.remove(BENCH);
        let none = Some(HaltCause::NoCommand);
        assert_eq!(scene.causes(), [none, none, None]);
        assert_eq!(scene.run().overruled[8..], [none; 8]);
    }

    #[test]
    fn input_for_the_other_team_is_not_ours() {
        let mut scene = scene(GameState::Running);
        scene.manual.team = TEAM.opposite();
        let out = scene.run();
        assert_eq!(out.owners, [CommandOwner::Ai; MAX_ROBOTS]);
        assert_eq!(out.commands.robots.get(BENCH).unwrap().velocity.x, AI_SPEED);
        scene.ai.team = TEAM.opposite();
        assert!(scene.run().commands.robots.iter().all(|(_, command)| command.halt));
    }

    #[test]
    fn a_robot_moves_only_when_every_rule_agrees() {
        testkit::for_seeds(3000, |seed| {
            let mut rng = Rng::new(seed);
            let games = [GameState::Unknown, GameState::Halt, GameState::Stop, GameState::Running];
            let mut scene = scene(games[rng.below(4) as usize]);
            let mut coin = || rng.below(3) == 0;
            let (stopped, override_halt) = (coin(), coin());
            let (old_manual, old_world, old_ai) = (coin(), coin(), coin());
            scene.cfg.manual_ignores_halt = override_halt;
            if stopped {
                scene.latch.trip(StopReason::Operator, NOW);
            }
            if old_manual {
                scene.manual.time = after(scene.cfg.manual_timeout);
            }
            if old_world {
                scene.world.time = after(scene.cfg.world_timeout);
            }
            if old_ai {
                scene.ai.time = after(scene.cfg.commands_timeout);
            }
            let game = scene.world.referee.game;
            let playing = matches!(game, GameState::Stop | GameState::Running);
            let hand = !stopped && !old_manual && (game != GameState::Halt || override_halt);
            let expected =
                [!stopped && playing && !old_world && !old_ai, hand && !old_world && !old_ai, hand];
            let out = scene.run();
            assert_eq!(ALL_KINDS.map(|id| !out.commands.robots.get(id).unwrap().halt), expected);
        });
    }

    /// TyrSharp: a hung AI thread left the robots with their last command.
    #[test]
    fn the_link_halts_on_a_stop_or_on_silence() {
        let scene = scene(GameState::Running);
        let cfg = &scene.cfg;
        let commands = scene.run().commands;
        let latch = StopLatch::default();
        let limit = NOW + cfg.commands_timeout;
        assert_eq!(check_at_link(&commands, latch, limit, cfg), commands);
        let late = limit + Duration::from_nanos(1);
        assert_eq!(check_at_link(&commands, latch, late, cfg), halt_all(TEAM, late));
        let mut stopped = latch;
        stopped.trip(StopReason::Operator, NOW);
        assert_eq!(check_at_link(&commands, stopped, NOW, cfg), halt_all(TEAM, NOW));
    }

    /// TyrSharp: closing the window ended the threads and sent nothing.
    #[test]
    fn the_final_halt_reaches_every_robot() {
        let commands = halt_all(TEAM, NOW);
        assert_eq!((commands.team, commands.time), (TEAM, NOW));
        assert_eq!(commands.robots.len(), MAX_ROBOTS);
        assert!(commands.robots.iter().all(|(_, command)| *command == RobotCommand::HALT));
    }

    /// TyrSharp: one exception in a tick ended the process, without a halt.
    #[test]
    fn repeated_panics_trip_the_latch() {
        let cfg = SafetyCfg::default();
        let limit = cfg.panic_limit as i64;
        let tick = Duration::from_millis(10);
        // Every tick, every second tick, and one now and then for as long as a match lasts, when
        // each panic costs the module its state.
        for spacing in [tick, tick * 2, Duration::from_millis(2010), Duration::from_secs(14)] {
            let latch = SharedLatch::default();
            let mut panics = PanicCount::default();
            for n in 1..limit {
                latch.tick_panicked(&mut panics, NOW + spacing * n, &cfg);
                assert!(!latch.get().is_set(), "{n} at {spacing}");
            }
            let last = NOW + spacing * limit;
            latch.tick_panicked(&mut panics, last, &cfg);
            assert_eq!(latch.get().stop, Some(Stop { reason: StopReason::Panics, time: last }), "{spacing}");
            latch.rearm();
            latch.tick_panicked(&mut panics, last + tick, &cfg);
            assert!(latch.get().is_set(), "re-armed, not repaired");
        }
        // Fewer than that only halt for their tick.
        let (latch, mut panics) = (SharedLatch::default(), PanicCount::default());
        for n in 1..100 {
            latch.tick_panicked(&mut panics, NOW + (cfg.panic_window + tick) * n, &cfg);
            assert!(!latch.get().is_set());
        }
        assert_eq!(panics.total, 99);
    }

    /// Prevents: a limit larger than what can be counted never stops anything.
    #[test]
    fn every_panic_limit_can_be_reached() {
        for limit in [0, 1, MAX_PANIC_LIMIT as u32, u32::MAX] {
            let cfg = SafetyCfg { panic_limit: limit, ..SafetyCfg::default() };
            let (latch, mut panics) = (SharedLatch::default(), PanicCount::default());
            for n in 1..=MAX_PANIC_LIMIT {
                assert_eq!(latch.get().is_set(), n > limit.max(1) as usize, "{limit} after {}", n - 1);
                latch.tick_panicked(&mut panics, NOW, &cfg);
            }
            assert!(latch.get().is_set(), "{limit}");
        }
    }
}
