//! The referee module: what the game controller says, plus the ball, gives the game state
//! we play by.
//!
//! The game controller repeats its current command about forty times a second. A command
//! says most of what is allowed, but not when a kickoff or a free kick is over: the game
//! goes on once the ball has moved 0.05 m or the time for the kick has run out (rules 5.4),
//! and no packet says so. Nor does one say when the ball of a penalty is in play. That is
//! what [`tick`] adds, and why it needs the ball.
//!
//! ```
//! use base::msg::raw::{Command, Referee};
//! use base::msg::{GameState, TickInfo};
//! use base::{TeamColor, Timestamp};
//! use referee::{Input, Output, RefereeCfg, State, tick};
//!
//! let (mut state, cfg, mut out) = (State::default(), RefereeCfg::default(), Output::default());
//! let now = Timestamp::from_nanos(1_000_000);
//! let packet =
//!     Referee { arrival: now, command: Command::FreeKick { team: TeamColor::Blue }, ..Default::default() };
//! let input = Input { tick: TickInfo { time: now, ..Default::default() }, packets: &[packet], ball: None };
//! tick(&mut state, &input, &cfg, &mut out);
//! assert_eq!(out.game, GameState::FreeKick { team: TeamColor::Blue });
//! ```

#![forbid(unsafe_code)]
#![forbid(clippy::disallowed_macros, clippy::disallowed_methods, clippy::disallowed_types)]

use base::msg::raw::{Command, Referee, SourceTime, Stage};
use base::msg::{BallState, GameState, PenaltyPhase, RefereeState, TickInfo};
use base::{Duration, Record, TeamColor, Timestamp, Vec2};
use config::Config;
use record::{Color, draw, log};

#[derive(Config, Clone, Copy, Debug, PartialEq)]
pub struct RefereeCfg {
    /// A kickoff, free kick or penalty is taken once the ball is this far from where it lay.
    /// The rules say 50 mm; keep it well above the noise of the ball's position
    #[config(default = 50.0, unit = "mm", range = 20.0..=500.0, step = 5.0)]
    pub ball_moved_distance: f32,
    /// The ball has to be seen that far away for this long, so that a bad vision frame does
    /// not start the game
    #[config(default = Duration::from_millis(50), range = Duration::ZERO..=Duration::from_secs(1))]
    pub ball_moved_hold: Duration,
    /// How long a kickoff or free kick may take when the game controller sends no countdown
    #[config(default = Duration::from_secs(10), range = Duration::from_secs(1)..=Duration::from_secs(60))]
    pub kick_timeout: Duration,
    /// With nothing heard from the game controller for this long the referee is lost, and
    /// the robots halt. It sends every 25 ms
    #[config(default = Duration::from_millis(500), range = Duration::from_millis(100)..=Duration::from_secs(2))]
    pub silence_timeout: Duration,
}

pub struct Input<'a> {
    pub tick: TickInfo,
    /// The packets that arrived since the last tick, oldest first.
    pub packets: &'a [Referee],
    /// The filtered ball. `None` until it has been seen.
    pub ball: Option<BallState>,
}

/// The state in force at the end of the tick, to go into the world frame.
pub type Output = RefereeState;

#[derive(Record, Clone, Copy, Debug, Default, PartialEq)]
pub struct State {
    /// What the last tick put out.
    out: RefereeState,
    /// The game state by the commands so far. It outlives a silence: the game controller
    /// is usually at the same command when it is heard again, and then nothing was missed.
    game: GameState,
    /// The newest packet. `None` before the first.
    heard: Option<Heard>,
    /// The command in force. A goal is not one, see [`apply`].
    command: Option<Command>,
    /// Set while a kickoff, free kick or penalty may be taken.
    kick: Option<Kick>,
    /// When a late packet was last logged.
    late_logged: Option<Timestamp>,
}

#[derive(Record, Clone, Copy, Debug, Default, PartialEq)]
struct Heard {
    arrival: Timestamp,
    sent: SourceTime,
    /// The game controller changes the counter and the time of the command with every
    /// command it gives.
    counter: u32,
    command_time: SourceTime,
    time_left: Option<Duration>,
}

/// A kick that is allowed and not yet taken.
#[derive(Record, Clone, Copy, Debug, Default, PartialEq)]
struct Kick {
    allowed_since: Timestamp,
    /// Where the ball was first seen after the kick was allowed.
    from: Option<Vec2>,
    /// When the ball was first seen away from there, with no sighting back there since.
    away_since: Option<Timestamp>,
}

/// One step: takes in the new packets, then decides whether a kick has been taken.
pub fn tick(state: &mut State, input: &Input<'_>, cfg: &RefereeCfg, out: &mut Output) {
    let now = input.tick.time;
    let mut changed_at = now;
    for packet in input.packets {
        if apply(state, packet, cfg) {
            changed_at = packet.arrival.min(now);
        }
    }

    if let Some(kick) = &mut state.kick {
        let moved = moved(kick, input.ball, cfg);
        let next = match state.game {
            // The keeper may leave its line now. Everything else stays as it is until the
            // referee's next command, which also comes when the kick takes too long (rules
            // 5.3.5).
            GameState::Penalty { team, .. } => {
                moved.then_some(GameState::Penalty { team, phase: PenaltyPhase::InPlay })
            }
            _ => {
                let time_left = state.heard.and_then(|heard| heard.time_left);
                (moved || time_is_up(kick, time_left, now, cfg)).then_some(GameState::Running)
            }
        };
        if let Some(next) = next {
            log::info!("ball in play, moved: {moved}");
            state.kick = None;
            state.game = next;
            changed_at = now;
        }
    }

    // Without the game controller we would not hear a stop.
    let silence =
        state.heard.map(|heard| now - heard.arrival).filter(|&silence| silence > cfg.silence_timeout);
    let game = if silence.is_some() { GameState::Lost } else { state.game };
    let before = state.out.game;
    // The referee is lost from this tick on, whatever the packets of the tick say.
    if state.out.set_game(game, if silence.is_some() { now } else { changed_at }) {
        match silence {
            Some(silence) => log::warn!("nothing from the game controller for {silence}"),
            None => log::info!("{before:?} -> {game:?}"),
        }
    }
    if silence.is_some() {
        state.out.action_time_left = None;
    }
    *out = state.out;
}

/// Takes in one packet. Returns whether it changed the game state.
fn apply(state: &mut State, packet: &Referee, cfg: &RefereeCfg) -> bool {
    let (mut id_is_new, mut follows) = (true, false);
    if let Some(heard) = state.heard {
        // An older packet that took a longer way must not bring its command back. After a
        // silence anything goes, so a game controller whose clock was set back is heard
        // again.
        if packet.sent < heard.sent && packet.arrival - heard.arrival <= cfg.silence_timeout {
            // A second game controller on the network looks like this too, so say it, but
            // not forty times a second.
            let logged = state.late_logged.is_some_and(|at| packet.arrival - at < Duration::from_secs(1));
            if !logged {
                log::warn!("left out a referee packet that was sent before the newest one");
                state.late_logged = Some(packet.arrival);
            }
            return false;
        }
        id_is_new = (packet.command_counter, packet.command_time) != (heard.counter, heard.command_time);
        follows = packet.command_counter == heard.counter.wrapping_add(1);
    }
    state.heard = Some(Heard {
        arrival: packet.arrival,
        sent: packet.sent,
        counter: packet.command_counter,
        command_time: packet.command_time,
        time_left: packet.action_time_left,
    });

    let out = &mut state.out;
    out.action_time_left = packet.action_time_left;
    out.max_robots = packet.max_robots;
    out.next_command = packet.next_command;
    // A packet that leaves these out, or names a keeper no robot can be, changes nothing.
    out.positive_half = packet.positive_half.unwrap_or(out.positive_half);
    for (ours, theirs) in out.goalkeepers.iter_mut().zip(packet.goalkeepers) {
        *ours = theirs.or(*ours);
    }

    // The game controller sends one packet with the goal as its command, for old software,
    // and takes a new id for it. Then it repeats the command it had, under that id. So the
    // goal uses up the id and is otherwise not there.
    if matches!(packet.command, Command::Goal { .. }) {
        return false;
    }
    // The id alone is not enough: when the operator takes back a command, or resets the
    // match, the packets say halt under the id of the command before.
    let is_new = id_is_new || state.command != Some(packet.command);
    state.command = Some(packet.command);

    let before = state.game;
    if is_new {
        log::info!("command {}: {:?}", packet.command_counter, packet.command);
        state.game = after(before, packet, follows);
        // Also when the same command is given again: the game controller starts its
        // countdown anew.
        let kick_allowed = match (packet.command, state.game) {
            (_, GameState::Kickoff { ready: true, .. } | GameState::FreeKick { .. }) => true,
            (_, GameState::Penalty { phase: PenaltyPhase::Ready, .. }) => true,
            // The cautious stop of `after`. In a shootout it stands for a penalty, which
            // only a command ends.
            (Command::NormalStart, GameState::Stop) => packet.stage != Some(Stage::PenaltyShootout),
            _ => false,
        };
        state.kick = kick_allowed.then_some(Kick { allowed_since: packet.arrival, ..Default::default() });
    } else if let Command::BallPlacement { team } = packet.command {
        // The game controller can move the place while the command stands.
        state.game = placement(team, packet.designated_position);
    }
    state.game != before
}

/// The game state that a new command leads to from `game`. `follows` says that the command
/// is the next one after the command that led to `game`, with none missed in a silence.
fn after(game: GameState, packet: &Referee, follows: bool) -> GameState {
    match packet.command {
        Command::Halt => GameState::Halt,
        Command::Stop => GameState::Stop,
        Command::ForceStart => GameState::Running,
        Command::NormalStart => match game {
            GameState::Kickoff { team, .. } if follows => GameState::Kickoff { team, ready: true },
            GameState::Penalty { team, phase: PenaltyPhase::Prepare } if follows => {
                GameState::Penalty { team, phase: PenaltyPhase::Ready }
            }
            // Said again under the next counter, after a goal whose own packet was lost.
            GameState::Penalty { .. } | GameState::Running if follows => game,
            // It starts a kickoff or a penalty (rules 5.3.1) and we missed which, and for
            // whom: we began to listen in the middle of the game, or the network was down
            // through the preparation. While that kick can still be on, keep off the ball.
            _ => {
                log::warn!("normal start without a kickoff or penalty before it");
                let shootout = packet.stage == Some(Stage::PenaltyShootout);
                let time_is_up = packet.action_time_left.is_some_and(|left| left <= Duration::ZERO);
                if shootout || !time_is_up { GameState::Stop } else { GameState::Running }
            }
        },
        Command::PrepareKickoff { team } => GameState::Kickoff { team, ready: false },
        Command::PreparePenalty { team } => GameState::Penalty { team, phase: PenaltyPhase::Prepare },
        Command::FreeKick { team } => GameState::FreeKick { team },
        Command::Timeout { team } => GameState::Timeout { team },
        Command::BallPlacement { team } => {
            if packet.designated_position.is_none() {
                log::warn!("ball placement without a place");
            }
            placement(team, packet.designated_position)
        }
        Command::Goal { .. } => game,
    }
}

/// Without the place we can neither bring the ball there nor keep off the way.
fn placement(team: TeamColor, place: Option<Vec2>) -> GameState {
    match place {
        Some(target) => GameState::BallPlacement { team, target },
        None => GameState::Stop,
    }
}

/// Whether the ball has moved since the kick was allowed (rules 5.4).
fn moved(kick: &mut Kick, ball: Option<BallState>, cfg: &RefereeCfg) -> bool {
    // A ball that vision lost before the kick was allowed is held where it was last seen,
    // and can be anywhere by now: a kick is measured between places the ball was seen at.
    let Some(ball) = ball.filter(|ball| ball.last_seen >= kick.allowed_since) else {
        return false;
    };
    let at = ball.position.truncate();
    let from = *kick.from.get_or_insert(at);
    draw::circle(from, cfg.ball_moved_distance, Color::ORANGE);
    if at.distance(from) < cfg.ball_moved_distance {
        kick.away_since = None;
        return false;
    }
    // The hold runs on the times the ball was seen, so a ball that vision has lost and keeps
    // where a bad frame put it never completes it.
    let since = *kick.away_since.get_or_insert(ball.last_seen);
    ball.last_seen - since >= cfg.ball_moved_hold
}

/// Whether the time for a kickoff or free kick has run out (rules 5.4).
fn time_is_up(kick: &Kick, time_left: Option<Duration>, now: Timestamp, cfg: &RefereeCfg) -> bool {
    match time_left {
        Some(left) => left <= Duration::ZERO,
        None => now - kick.allowed_since >= cfg.kick_timeout,
    }
}
