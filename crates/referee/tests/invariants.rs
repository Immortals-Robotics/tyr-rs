//! What must hold in any match, checked on random ones.

mod common;

use base::msg::raw::{Command, Referee};
use base::msg::{GameState, RefereeState, TickInfo};
use base::rng::Rng;
use base::{Duration, TeamColor, Timestamp, Vec2};
use common::ms;
use referee::{Input, RefereeCfg, State, tick};

/// A match of 2000 ticks from `seed`: commands in any order, lost packets, silences, a ball
/// that jumps about, uneven ticks. Calls `check` after every tick with the newest packet
/// that got through, if the game controller has not been silent too long since.
fn play(seed: u64, mut check: impl FnMut(Option<&Referee>, &RefereeState, &RefereeState, Timestamp)) {
    let mut rng = Rng::new(seed);
    let cfg = RefereeCfg::default();
    let (mut state, mut out) = (State::default(), RefereeState::default());
    let mut now = Timestamp::from_nanos(1_000_000_000);
    let mut sending = Referee::default();
    let mut heard: Option<Referee> = None;
    let mut ball = None;
    let mut silent = false;

    for index in 0..2000 {
        let dt = ms(1 + i64::from(rng.below(30)));
        now += dt;
        if rng.below(40) == 0 {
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
            sending.designated_position = (rng.below(4) > 0).then(|| Vec2::new(rng.range(-4e3, 4e3), 0.0));
            sending.action_time_left = match rng.below(3) {
                0 => None,
                _ => Some(Duration::from_secs_f32(rng.range(0.1, 10.0))),
            };
        }
        if let Some(left) = &mut sending.action_time_left {
            *left -= dt;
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
        let packets: &[Referee] = if lost { &[] } else { core::slice::from_ref(&packet) };
        if !lost {
            heard = Some(packet);
        }
        let before = out;
        let info = TickInfo { index, time: now, dt };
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
        let mut counter = None;
        play(seed, |heard, before, now_state, now| {
            let Some(heard) = heard else {
                assert_eq!(now_state.game, GameState::Unknown, "silence");
                counter = None;
                return;
            };
            let command_is_new = counter.replace(heard.command_counter) != Some(heard.command_counter);
            let (was, is) = (before.game, now_state.game);

            match heard.command {
                Command::Halt => assert_eq!(is, GameState::Halt),
                Command::Stop => assert_eq!(is, GameState::Stop),
                Command::Timeout { team } => assert_eq!(is, GameState::Timeout { team }),
                Command::PrepareKickoff { team } => assert_eq!(is, GameState::Kickoff { team, ready: false }),
                Command::PreparePenalty { team } => assert_eq!(is, GameState::Penalty { team, ready: false }),
                Command::BallPlacement { team } => match heard.designated_position {
                    Some(target) => assert_eq!(is, GameState::BallPlacement { team, target }),
                    None => assert_eq!(is, GameState::Stop),
                },
                Command::ForceStart => assert_eq!(is, GameState::Running),
                Command::FreeKick { team } => {
                    assert!(is == GameState::FreeKick { team } || is == GameState::Running, "{is:?}");
                }
                Command::NormalStart => assert_ne!(is, GameState::Unknown),
                // It keeps what there was, also when that is nothing.
                Command::Goal { .. } => {}
            }
            if !command_is_new && was != is {
                let kick = matches!(was, GameState::Kickoff { ready: true, .. } | GameState::FreeKick { .. });
                assert!(kick && is == GameState::Running, "{was:?} -> {is:?} without a command");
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
