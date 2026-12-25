//! The referee module: what the game controller says, plus the ball, gives the game state
//! we play by.
//!
//! The game controller repeats its current command about forty times a second. A command
//! says most of what is allowed, but not when a kickoff or a free kick is over: the game
//! goes on once the ball has moved 0.05 m or the time for the kick has run out (rules 5.4),
//! and no packet says so. That is what [`tick`] adds, and why it needs the ball.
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

use base::msg::raw::{Command, Referee, SourceTime};
use base::msg::{GameState, RefereeState, TickInfo};
use base::{Duration, Timestamp, Vec2};
use config::Config;
use record::{Color, draw, log};

#[derive(Config, Clone, Debug, PartialEq)]
pub struct RefereeCfg {
    /// A kickoff or free kick is taken once the ball is this far from where it lay
    #[config(default = 50.0, unit = "mm", range = 0.0..=500.0, step = 5.0)]
    pub ball_moved_distance: f32,
    /// The ball has to stay that far away for this long, so that a bad vision frame does not
    /// start the game
    #[config(default = Duration::from_millis(50), range = Duration::ZERO..=Duration::from_secs(1))]
    pub ball_moved_hold: Duration,
    /// How long a kickoff or free kick may take when the game controller sends no countdown
    #[config(default = Duration::from_secs(10), range = Duration::from_secs(1)..=Duration::from_secs(60))]
    pub kick_timeout: Duration,
    /// With nothing heard from the game controller for this long the game state is unknown,
    /// and the robots halt. It sends every 25 ms
    #[config(default = Duration::from_millis(500), range = Duration::from_millis(100)..=Duration::from_secs(10))]
    pub silence_timeout: Duration,
}

pub struct Input<'a> {
    pub tick: TickInfo,
    /// The packets that arrived since the last tick, oldest first.
    pub packets: &'a [Referee],
    /// Where the filtered ball is on the ground, mm. `None` until it has been seen.
    pub ball: Option<Vec2>,
}

/// The state in force at the end of the tick, to go into the world frame.
pub type Output = RefereeState;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct State {
    referee: RefereeState,
    /// The command in force. `None` before the first packet and after a silence, so that
    /// the next packet counts as new.
    command: Option<CommandId>,
    /// Arrival of the newest packet.
    heard: Timestamp,
    /// Set while a kickoff or free kick may be taken.
    kick: Option<Kick>,
}

/// The counter alone would do for one run of the game controller. A restarted one counts
/// from zero again, with a new time.
#[derive(Clone, Copy, Debug, PartialEq)]
struct CommandId {
    counter: u32,
    given: SourceTime,
}

/// A kick that is allowed and not yet taken.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Kick {
    allowed_since: Timestamp,
    /// Where the ball lay when the kick was allowed, or where it was first seen after that.
    ball: Option<Vec2>,
    /// Since when the ball has been away from there without a break.
    away_since: Option<Timestamp>,
}

/// One step: takes in the new packets, then decides whether a kick has been taken.
pub fn tick(state: &mut State, input: &Input<'_>, cfg: &RefereeCfg, out: &mut Output) {
    let now = input.tick.time;
    for packet in input.packets {
        apply(state, packet, input.ball);
    }

    if state.command.is_some() && now - state.heard > cfg.silence_timeout {
        log::warn!("nothing from the game controller for {}", now - state.heard);
        state.command = None;
        state.kick = None;
        state.referee.action_time_left = None;
        change(&mut state.referee, GameState::Unknown, now);
    }

    if let Some(kick) = &mut state.kick
        && let Some(why) = taken(kick, input.ball, state.referee.action_time_left, now, cfg)
    {
        log::info!("ball in play: {why}");
        state.kick = None;
        change(&mut state.referee, GameState::Running, now);
    }
    *out = state.referee;
}

fn apply(state: &mut State, packet: &Referee, ball: Option<Vec2>) {
    state.heard = packet.arrival;
    let referee = &mut state.referee;
    referee.action_time_left = packet.action_time_left;
    referee.max_robots = packet.max_robots;
    // A packet that leaves these out, or names a keeper no robot can be, changes nothing.
    referee.positive_half = packet.positive_half.unwrap_or(referee.positive_half);
    for (ours, theirs) in referee.goalkeepers.iter_mut().zip(packet.goalkeepers) {
        *ours = theirs.or(*ours);
    }

    let id = CommandId { counter: packet.command_counter, given: packet.command_time };
    if state.command == Some(id) {
        return;
    }
    state.command = Some(id);
    log::info!("command {}: {:?}", id.counter, packet.command);
    let game = after(referee.game, packet);
    change(referee, game, packet.arrival);
    // Also when the same command comes again: the game controller starts its countdown anew.
    let kick_allowed = matches!(game, GameState::Kickoff { ready: true, .. } | GameState::FreeKick { .. });
    state.kick = kick_allowed.then_some(Kick { allowed_since: packet.arrival, ball, away_since: None });
}

/// The game state that a new command leads to from `game`.
fn after(game: GameState, packet: &Referee) -> GameState {
    match packet.command {
        Command::Halt => GameState::Halt,
        Command::Stop => GameState::Stop,
        Command::ForceStart => GameState::Running,
        Command::NormalStart => match game {
            GameState::Kickoff { team, .. } => GameState::Kickoff { team, ready: true },
            GameState::Penalty { team, .. } => GameState::Penalty { team, ready: true },
            // We missed what it starts: we began to listen in the middle of the game, or
            // the network was down during the preparation. The game is on either way.
            _ => {
                log::warn!("normal start without a kickoff or penalty before it");
                GameState::Running
            }
        },
        Command::PrepareKickoff { team } => GameState::Kickoff { team, ready: false },
        Command::PreparePenalty { team } => GameState::Penalty { team, ready: false },
        Command::FreeKick { team } => GameState::FreeKick { team },
        Command::Timeout { team } => GameState::Timeout { team },
        Command::BallPlacement { team } => match packet.designated_position {
            Some(target) => GameState::BallPlacement { team, target },
            // Without the place we can neither bring the ball there nor keep off the way.
            None => {
                log::warn!("ball placement without a place");
                GameState::Stop
            }
        },
        // The game controller sends one such packet per goal, for old software, and goes on
        // with the command it had under the new counter. The stop that follows is a command
        // of its own.
        Command::Goal { .. } => game,
    }
}

/// Why the ball is in play, if it is (rules 5.4).
fn taken(
    kick: &mut Kick,
    ball: Option<Vec2>,
    time_left: Option<Duration>,
    now: Timestamp,
    cfg: &RefereeCfg,
) -> Option<&'static str> {
    if let Some(ball) = ball {
        let from = *kick.ball.get_or_insert(ball);
        draw::circle(from, cfg.ball_moved_distance, Color::ORANGE);
        let away = ball.distance(from) >= cfg.ball_moved_distance;
        kick.away_since = if away { kick.away_since.or(Some(now)) } else { None };
    }
    if kick.away_since.is_some_and(|since| now - since >= cfg.ball_moved_hold) {
        return Some("it moved");
    }
    let time_is_up = match time_left {
        Some(left) => left <= Duration::ZERO,
        None => now - kick.allowed_since >= cfg.kick_timeout,
    };
    time_is_up.then_some("the time for the kick ran out")
}

fn change(referee: &mut RefereeState, game: GameState, now: Timestamp) {
    let before = referee.game;
    if referee.set_game(game, now) {
        log::info!("{before:?} -> {game:?}");
    }
}
