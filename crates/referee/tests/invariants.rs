//! What must hold in any match, checked on random ones.

mod common;

use base::msg::raw::{Command, Referee};
use base::msg::{BallState, GameState, PenaltyPhase, RefereeState, TickInfo};
use base::rng::Rng;
use base::{Duration, TeamColor, Timestamp, Vec2};
use common::ms;
use referee::{Input, RefereeCfg, State, tick};

/// A match of 2000 ticks from `seed`: commands in any order, some taken back, lost packets,
/// silences, a ball that jumps about and is not always seen, uneven ticks. Calls `check` after
/// every tick with the newest packet that got through, if the game controller has not been
/// silent too long since.
fn play(seed: u64, mut check: impl FnMut(Option<&Referee>, &RefereeState, &RefereeState, Timestamp)) {
    let mut rng = Rng::new(seed);
    let cfg = RefereeCfg::default();
    let (mut state, mut out) = (State::default(), RefereeState::default());
    let mut now = Timestamp::from_nanos(1_000_000_000);
    let mut sending = Referee::default();
    let mut heard: Option<Referee> = None;
    let mut ball = None;
    let mut ball_seen = now;
    let mut silent = false;
    // The command the game controller goes back to after the one packet of a goal.
    let mut after_goal = None;

    for index in 0..2000 {
        let dt = ms(1 + i64::from(rng.below(30)));
        now += dt;
        if rng.below(40) == 0 {
            let before = sending.command;
            let team = TeamColor::BOTH[rng.below(2) as usize];
            sending.command = [
                Command::Halt,
                Command::Stop,
                Command::NormalStart,
                Command::ForceStart,
                Command::PrepareKickoff { team },
                Command::PreparePenalty { team },
                Command::FreeKick { team },
                Command::Timeout { team },
                Command::Goal { team },
                Command::BallPlacement { team },
            ][rng.below(10) as usize];
            sending.command_counter += 1;
            if matches!(sending.command, Command::Goal { .. }) {
                after_goal = Some(before);
            }
            sending.designated_position = (rng.below(4) > 0).then(|| Vec2::new(rng.range(-4e3, 4e3), 0.0));
            sending.action_time_left = match rng.below(3) {
                0 => None,
                _ => Some(Duration::from_secs_f32(rng.range(0.1, 10.0))),
            };
        }
        if let Some(left) = &mut sending.action_time_left {
            *left -= dt;
        }
        // The operator takes a command back: halt, under the counter there was.
        if rng.below(300) == 0 {
            sending.command = Command::Halt;
        }
        if rng.below(100) == 0 {
            silent = !silent;
        }
        match rng.below(10) {
            0 => ball = Some(Vec2::new(rng.range(-6e3, 6e3), rng.range(-4e3, 4e3))),
            1 => ball = ball.map(|ball: Vec2| ball + Vec2::new(rng.range(-60.0, 60.0), 0.0)),
            _ => {}
        }

        let lost = silent || rng.below(5) == 0;
        let packet = Referee { arrival: now, ..sending };
        sending.command = after_goal.take().unwrap_or(sending.command);
        let packets: &[Referee] = if lost { &[] } else { core::slice::from_ref(&packet) };
        if !lost {
            heard = Some(packet);
        }
        let before = out;
        let info = TickInfo { index, time: now, dt };
        if rng.below(4) > 0 {
            ball_seen = now;
        }
        let ball =
            ball.map(|at| BallState { position: at.extend(0.0), last_seen: ball_seen, ..Default::default() });
        tick(&mut state, &Input { tick: info, packets, ball }, &cfg, &mut out);

        let in_touch = heard.as_ref().filter(|heard| now - heard.arrival <= cfg.silence_timeout);
        check(in_touch, &before, &out, now);
    }
}

/// The states in which no robot may play the ball, or only one team may, are the game
/// controller's to end.
#[test]
fn only_a_kick_ends_without_a_command() {
    testkit::for_seeds(300, |seed| {
        let (mut counter, mut command) = (None, None);
        let mut silent = true;
        play(seed, |heard, before, now_state, now| {
            let Some(heard) = heard else {
                let nothing = if counter.is_some() { GameState::Lost } else { GameState::Unknown };
                assert_eq!(now_state.game, nothing, "silence");
                silent = true;
                return;
            };
            // New by its counter, or by what it says: the packets after a goal that was
            // not heard can bring a command that was not heard either.
            let goal = matches!(heard.command, Command::Goal { .. });
            let mut command_is_new = counter.replace(heard.command_counter) != Some(heard.command_counter);
            if !goal {
                command_is_new |= command.replace(heard.command) != Some(heard.command);
            }
            let back = std::mem::take(&mut silent);
            let (was, is) = (before.game, now_state.game);

            let guess = heard.command == Command::NormalStart && was == GameState::Stop;
            match heard.command {
                Command::Halt => assert_eq!(is, GameState::Halt),
                Command::Stop => assert_eq!(is, GameState::Stop),
                Command::Timeout { team } => assert_eq!(is, GameState::Timeout { team }),
                Command::PrepareKickoff { team } => assert_eq!(is, GameState::Kickoff { team, ready: false }),
                Command::PreparePenalty { team } => {
                    assert_eq!(is, GameState::Penalty { team, phase: PenaltyPhase::Prepare });
                }
                Command::BallPlacement { team } => match heard.designated_position {
                    Some(target) => assert_eq!(is, GameState::BallPlacement { team, target }),
                    None => assert_eq!(is, GameState::Stop),
                },
                Command::ForceStart => assert_eq!(is, GameState::Running),
                Command::FreeKick { team } => {
                    assert!(is == GameState::FreeKick { team } || is == GameState::Running, "{is:?}");
                }
                Command::NormalStart => assert!(
                    matches!(
                        is,
                        GameState::Kickoff { ready: true, .. }
                            | GameState::Penalty { phase: PenaltyPhase::Ready | PenaltyPhase::InPlay, .. }
                            | GameState::Stop
                            | GameState::Running
                    ),
                    "{is:?}"
                ),
                // It keeps what there was, also when that is nothing.
                Command::Goal { .. } => {}
            }
            // After a silence the state from before it comes back, and the place of a ball
            // placement can move at any time; the match above has checked both.
            let placement = matches!(heard.command, Command::BallPlacement { .. });
            if !command_is_new && !back && !placement && was != is {
                let kick = matches!(was, GameState::Kickoff { ready: true, .. } | GameState::FreeKick { .. });
                let allowed = match (was, is) {
                    (_, GameState::Running) => kick || guess,
                    // The ball of a penalty is in play; the penalty goes on.
                    (
                        GameState::Penalty { team, phase: PenaltyPhase::Ready },
                        GameState::Penalty { team: still, phase: PenaltyPhase::InPlay },
                    ) => team == still,
                    _ => false,
                };
                assert!(allowed, "{was:?} -> {is:?} without a command");
            }
            assert_eq!(was != is, before.since != now_state.since);
            assert!(now_state.since <= now);
        });
    });
}

#[test]
fn the_same_inputs_give_the_same_outputs() {
    testkit::for_seeds(20, |seed| {
        let mut runs = [Vec::new(), Vec::new()];
        for run in &mut runs {
            play(seed, |_, _, state, _| run.push(*state));
        }
        assert!(runs[0] == runs[1]);
        let changes = runs[0].windows(2).filter(|pair| pair[0].game != pair[1].game).count();
        assert!(changes > 10, "only {changes} changes: the match tests nothing");
    });
}
