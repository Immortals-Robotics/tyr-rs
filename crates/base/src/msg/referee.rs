//! The state of the game as the referee module understands it.

use crate::Record;
use glam::Vec2;

use crate::ids::{RobotId, TeamColor};
use crate::time::{Duration, Timestamp};

#[derive(Record, Clone, Copy, Debug, Default, PartialEq)]
#[repr(C)]
pub struct RefereeState {
    pub game: GameState,
    /// When `game` last changed. Set through [`Self::set_game`].
    pub since: Timestamp,
    /// Time left for the current action (free kick, kickoff, penalty, placement), as of the
    /// last referee packet. Negative once it has run out, `None` when nothing is being timed.
    pub action_time_left: Option<Duration>,
    /// The team whose goal is on the +x side.
    pub positive_half: TeamColor,
    /// Indexed by [`TeamColor::index`]. `None` until the game controller names a valid id.
    pub goalkeepers: [Option<RobotId>; 2],
    /// How many robots each team may have on the field right now (cards lower it). Indexed
    /// by [`TeamColor::index`]. `None` when the game controller does not say.
    pub max_robots: [Option<u8>; 2],
}

/// The game states of the SSL rules, each with what it needs to be acted on.
#[derive(Record, Clone, Copy, Debug, Default, PartialEq)]
#[repr(u8)]
pub enum GameState {
    /// No referee heard yet, or none for too long. Robots stay still, except under manual
    /// control, which must work in a lab without a game controller.
    #[default]
    Unknown,
    /// Every robot stops.
    Halt,
    /// Robots keep away from the ball and drive slowly.
    Stop,
    Running,
    Timeout {
        team: TeamColor,
    },
    /// `ready` once the referee has given the normal start.
    Kickoff {
        team: TeamColor,
        ready: bool,
    },
    /// `ready` once the referee has given the normal start.
    Penalty {
        team: TeamColor,
        ready: bool,
    },
    FreeKick {
        team: TeamColor,
    },
    /// `team` brings the ball to `target` (mm).
    BallPlacement {
        team: TeamColor,
        target: Vec2,
    },
}

impl GameState {
    /// The team the state belongs to, for the states that have one.
    pub fn team(&self) -> Option<TeamColor> {
        match *self {
            Self::Unknown | Self::Halt | Self::Stop | Self::Running => None,
            Self::Timeout { team }
            | Self::Kickoff { team, .. }
            | Self::Penalty { team, .. }
            | Self::FreeKick { team }
            | Self::BallPlacement { team, .. } => Some(team),
        }
    }

    /// Kickoff, penalty or free kick: the game resumes when `team` moves the ball.
    pub fn is_restart(&self) -> bool {
        matches!(self, Self::Kickoff { .. } | Self::Penalty { .. } | Self::FreeKick { .. })
    }
}

impl RefereeState {
    /// Sets the game state, and `since` only when the state is a different one. Returns
    /// whether it was.
    pub fn set_game(&mut self, game: GameState, now: Timestamp) -> bool {
        if game == self.game {
            return false;
        }
        self.game = game;
        self.since = now;
        true
    }

    pub fn goalkeeper(&self, team: TeamColor) -> Option<RobotId> {
        self.goalkeepers[team.index()]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIDED: [GameState; 5] = [
        GameState::Timeout { team: TeamColor::Blue },
        GameState::Kickoff { team: TeamColor::Blue, ready: false },
        GameState::Penalty { team: TeamColor::Blue, ready: true },
        GameState::FreeKick { team: TeamColor::Blue },
        GameState::BallPlacement { team: TeamColor::Blue, target: Vec2::ZERO },
    ];

    #[test]
    fn teams_and_restarts() {
        for game in SIDED {
            assert_eq!(game.team(), Some(TeamColor::Blue));
        }
        for game in [GameState::Unknown, GameState::Halt, GameState::Stop, GameState::Running] {
            assert_eq!(game.team(), None);
            assert!(!game.is_restart());
        }
        assert_eq!(SIDED.map(|game| game.is_restart()), [false, true, true, true, false]);
    }

    #[test]
    fn since_ignores_the_countdown() {
        let at = |ms| Timestamp::ZERO + Duration::from_millis(ms);
        let free_kick = GameState::FreeKick { team: TeamColor::Yellow };
        let mut state = RefereeState::default();
        assert!(state.set_game(free_kick, at(1000)));
        // TyrSharp restarted its clock on every packet in which the countdown had moved.
        for packet in 1..20 {
            state.action_time_left = Some(Duration::from_millis(5000 - 100 * packet));
            assert!(!state.set_game(free_kick, at(1000 + 100 * packet)));
        }
        assert_eq!(state.since, at(1000));

        let kickoff = |ready| GameState::Kickoff { team: TeamColor::Yellow, ready };
        assert!(state.set_game(kickoff(false), at(4000)));
        assert!(state.set_game(kickoff(true), at(5000)));
        assert_eq!(state.since, at(5000));
    }

    #[test]
    fn default_claims_nothing() {
        let state = RefereeState::default();
        assert_eq!(state.game, GameState::Unknown);
        assert_eq!(state.action_time_left, None);
        assert_eq!(state.goalkeeper(TeamColor::Yellow), None);
    }
}
