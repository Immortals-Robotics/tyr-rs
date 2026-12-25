//! The game states against the rules (edition 2026-09-19) and against what the game
//! controller sends. Tests that name TyrSharp fail with its behaviour; see
//! `docs/divergences/referee.md`.

mod common;

use base::msg::GameState;
use base::msg::raw::{Command, Referee, SourceTime};
use base::{RobotId, TeamColor, Vec2};
use common::{BLUE, Match, PACKET_PERIOD, YELLOW, ms};

const KICKOFF: GameState = GameState::Kickoff { team: BLUE, ready: true };
const FREE_KICK: GameState = GameState::FreeKick { team: YELLOW };

/// A match in which blue may take its kickoff.
fn kickoff() -> Match {
    let mut game = Match::new();
    game.command(Command::Stop);
    game.command(Command::PrepareKickoff { team: BLUE });
    assert_eq!(game.command(Command::NormalStart), KICKOFF);
    game
}

/// A match in which yellow may take a free kick.
fn free_kick() -> Match {
    let mut game = Match::new();
    game.command(Command::Stop);
    assert_eq!(game.command(Command::FreeKick { team: YELLOW }), FREE_KICK);
    game
}

#[test]
fn every_command_leads_to_its_state() {
    let mut game = Match::new();
    game.step();
    assert_eq!(game.game(), GameState::Unknown, "before the first packet");

    assert_eq!(game.command(Command::Halt), GameState::Halt);
    assert_eq!(game.command(Command::Stop), GameState::Stop);
    assert_eq!(game.command(Command::ForceStart), GameState::Running);
    for team in TeamColor::BOTH {
        assert_eq!(game.command(Command::Timeout { team }), GameState::Timeout { team });
        assert_eq!(game.command(Command::FreeKick { team }), GameState::FreeKick { team });
        let prepared = game.command(Command::PrepareKickoff { team });
        assert_eq!(prepared, GameState::Kickoff { team, ready: false });
        assert_eq!(game.command(Command::NormalStart), GameState::Kickoff { team, ready: true });
        let prepared = game.command(Command::PreparePenalty { team });
        assert_eq!(prepared, GameState::Penalty { team, ready: false });
        assert_eq!(game.command(Command::NormalStart), GameState::Penalty { team, ready: true });
    }
}

/// A freshly started game controller counts from 0.
#[test]
fn the_first_command_counts_when_its_counter_is_zero() {
    let mut game = Match::new();
    assert_eq!(game.command(Command::Halt), GameState::Halt);
    assert_eq!(game.packet.unwrap().command_counter, 0);
}

/// TyrSharp knows a command by its counter alone. A game controller that was started again
/// can be at the counter we saw last, and then its command is not heard.
#[test]
fn a_restarted_game_controller_is_heard() {
    let mut game = Match::new();
    game.command(Command::Halt);
    assert_eq!(game.command(Command::Stop), GameState::Stop);
    let stop = game.packet.unwrap();
    let given = SourceTime::from_nanos(stop.command_time.as_nanos() + 60_000_000_000);
    game.packet = Some(Referee { command: Command::Halt, command_time: given, ..stop });
    game.run(ms(100));
    assert_eq!(game.game(), GameState::Halt);
}

#[test]
fn a_kick_is_taken_when_the_ball_has_moved() {
    for mut game in [kickoff(), free_kick()] {
        game.run(ms(1000));
        game.move_ball(Vec2::new(30.0, 39.0));
        game.run(ms(1000));
        assert!(game.game().is_restart(), "49 mm is less than the rules' 0.05 m");

        game.move_ball(Vec2::new(0.0, 2.0));
        let waited = game.run_until(GameState::Running, ms(1000)).expect("the ball is in play");
        let hold = game.cfg.ball_moved_hold;
        assert!((hold..=hold + game.tick_period).contains(&waited), "{waited}");
        assert_eq!(game.out.since, game.now - game.tick_period);
    }
}

/// A rolling ball leaves the circle and does not come back. A single bad frame does.
#[test]
fn the_ball_has_to_stay_away() {
    let mut game = free_kick();
    for _ in 0..50 {
        game.move_ball(Vec2::new(900.0, 0.0));
        game.run(ms(40));
        game.move_ball(Vec2::new(-900.0, 0.0));
        game.run(ms(10));
    }
    assert_eq!(game.game(), FREE_KICK, "two seconds away in all, never 50 ms in a row");
}

/// TyrSharp counts five of its own ticks, and starts again at every packet whose countdown
/// has moved, which is every packet of the game controller during a kick: 25 ms apart. At
/// 100 Hz there are at most four ticks between two packets, so a kick is only noticed when
/// a packet is late.
#[test]
fn the_hold_is_time_and_packets_do_not_restart_it() {
    for tick in [1, 10, 20] {
        let mut game = free_kick();
        game.tick_period = ms(tick);
        game.run(ms(1000));
        game.move_ball(Vec2::new(0.0, 300.0));
        let waited = game.run_until(GameState::Running, ms(1000)).expect("the ball is in play");
        let hold = game.cfg.ball_moved_hold;
        assert!((hold..=hold + ms(tick)).contains(&waited), "{waited} at {tick} ms per tick");
    }
}

/// TyrSharp remembers the ball at the prepare command. A ball that is then put right, or
/// rolls a little, counts as kicked the moment the normal start comes.
#[test]
fn a_kickoff_measures_from_the_normal_start() {
    let mut game = Match::new();
    game.command(Command::Stop);
    game.command(Command::PrepareKickoff { team: BLUE });
    game.run(ms(500));
    game.move_ball(Vec2::new(80.0, 0.0));
    game.run(ms(500));
    game.command(Command::NormalStart);
    game.run(ms(2000));
    assert_eq!(game.game(), KICKOFF);
    game.move_ball(Vec2::new(-60.0, 0.0));
    assert!(game.run_until(GameState::Running, ms(200)).is_some());
}

#[test]
fn a_ball_first_seen_during_the_kick_is_the_reference() {
    let mut game = Match::new();
    game.ball = None;
    game.command(Command::Stop);
    game.command(Command::FreeKick { team: YELLOW });
    game.run(ms(300));
    game.ball = Some(Vec2::new(3000.0, 2000.0));
    game.run(ms(300));
    assert_eq!(game.game(), FREE_KICK, "seeing the ball is not moving it");
    game.move_ball(Vec2::new(100.0, 0.0));
    assert!(game.run_until(GameState::Running, ms(200)).is_some());
}

/// TyrSharp keeps the place of the first of two kicks given without a stop between them, and
/// takes (0, 0) for a ball it has not seen yet.
#[test]
fn every_kick_measures_from_where_the_ball_is_then() {
    let mut game = free_kick();
    game.move_ball(Vec2::new(1000.0, 0.0));
    assert_eq!(game.command(Command::FreeKick { team: BLUE }), GameState::FreeKick { team: BLUE });
    game.run(ms(1000));
    assert_eq!(game.game(), GameState::FreeKick { team: BLUE });
}

/// Rules 5.4: 10 s after a kickoff, 5 or 10 s after a free kick. The game controller counts.
#[test]
fn a_kick_is_over_when_its_time_has_run_out() {
    for (mut game, time) in [(kickoff(), ms(10_000)), (free_kick(), ms(5_000))] {
        let waited = game.run_until(GameState::Running, ms(20_000)).expect("the time runs out");
        assert!((time - PACKET_PERIOD..=time + PACKET_PERIOD).contains(&waited), "{waited}");
    }
    // Without a ball too.
    let mut game = free_kick();
    game.ball = None;
    assert!(game.run_until(GameState::Running, ms(6_000)).is_some());
}

/// TyrSharp reads a countdown that was not sent as 0, and 0 as "time is up": the game is on
/// at the normal start, and at the free kick command.
#[test]
fn no_countdown_is_not_time_up() {
    let mut game = Match::new();
    game.countdown = false;
    game.command(Command::Stop);
    assert_eq!(game.command(Command::FreeKick { team: YELLOW }), FREE_KICK);
    assert_eq!(game.out.action_time_left, None);
    game.run(game.cfg.kick_timeout - ms(100));
    assert_eq!(game.game(), FREE_KICK);
    // Our own limit stands in, so the game goes on at some point.
    assert!(game.run_until(GameState::Running, ms(200)).is_some());
}

/// Rules 5.3.5: every robot but the kicker and the keeper stays 1 m behind the ball
/// "throughout the procedure", and the game controller ends it with a stop. TyrSharp turns
/// it into normal play once the ball has moved or the countdown is at 0.
#[test]
fn a_penalty_ends_with_the_next_command() {
    let mut game = Match::new();
    game.command(Command::Stop);
    game.command(Command::PreparePenalty { team: YELLOW });
    let penalty = GameState::Penalty { team: YELLOW, ready: true };
    let begin = game.now;
    assert_eq!(game.command(Command::NormalStart), penalty);
    game.run(ms(500));
    game.move_ball(Vec2::new(4000.0, 0.0));
    game.run(ms(12_000));
    assert!(game.out.action_time_left.unwrap() < ms(0));
    assert_eq!(game.game(), penalty);
    assert_eq!(game.out.since, begin);
    assert_eq!(game.command(Command::Stop), GameState::Stop);
}

/// The game controller sends one packet with the goal as its command and a new counter, and
/// the next ones repeat the command it had with that counter.
#[test]
fn a_goal_changes_nothing() {
    let mut game = free_kick();
    game.move_ball(Vec2::new(500.0, 0.0));
    game.run(ms(200));
    assert_eq!(game.game(), GameState::Running);

    let free_kick = game.packet.unwrap();
    assert_eq!(game.command(Command::Goal { team: YELLOW }), GameState::Running);
    let goal = game.packet.unwrap();
    game.packet = Some(Referee { command: free_kick.command, ..goal });
    game.run(ms(200));
    assert_eq!(game.game(), GameState::Running, "the free kick is not given again");
}

/// After a start in the middle of a game, or a gap in the network, the first thing heard can
/// be a normal start. TyrSharp logs a warning and keeps its state: no play at all after a
/// start, the stop play for the rest of the action after a gap.
#[test]
fn a_normal_start_out_of_nowhere_is_a_running_game() {
    let mut game = Match::new();
    assert_eq!(game.command(Command::NormalStart), GameState::Running);

    let mut game = Match::new();
    game.command(Command::Stop);
    assert_eq!(game.command(Command::NormalStart), GameState::Running);
}

#[test]
fn a_silent_game_controller_is_no_referee() {
    let mut game = Match::new();
    game.command(Command::Stop);
    game.command(Command::ForceStart);
    let packet = game.packet.take();
    let silence = game.cfg.silence_timeout;
    let waited = game.run_until(GameState::Unknown, ms(5_000)).expect("the silence is noticed");
    // The last packet came up to one period before the silence began.
    assert!((silence - PACKET_PERIOD..=silence + game.tick_period).contains(&waited), "{waited}");
    assert_eq!(game.out.action_time_left, None);

    // The same command, heard again, counts.
    game.packet = packet;
    game.run(PACKET_PERIOD);
    assert_eq!(game.game(), GameState::Running);
}

/// A missed packet or two is no silence.
#[test]
fn a_gap_shorter_than_the_limit_changes_nothing() {
    let mut game = free_kick();
    let packet = game.packet.take();
    game.run(game.cfg.silence_timeout - PACKET_PERIOD);
    game.packet = packet;
    game.run(ms(200));
    assert_eq!(game.game(), FREE_KICK);
}

#[test]
fn ball_placement_carries_the_place() {
    let mut game = Match::new();
    game.command(Command::Stop);
    let target = Vec2::new(-1500.0, 800.0);
    game.packet.as_mut().unwrap().designated_position = Some(target);
    let placement = game.command(Command::BallPlacement { team: BLUE });
    assert_eq!(placement, GameState::BallPlacement { team: BLUE, target });
    // Carrying the ball there is not a kick.
    game.move_ball(Vec2::new(900.0, 0.0));
    game.run(ms(40_000));
    assert_eq!(game.game(), placement);
}

/// TyrSharp places the ball at the field centre when the packet has no position.
#[test]
fn ball_placement_without_a_place_is_a_stop() {
    let mut game = Match::new();
    game.command(Command::ForceStart);
    assert_eq!(game.command(Command::BallPlacement { team: BLUE }), GameState::Stop);
}

/// TyrSharp publishes only when the game state or the countdown changes, so a new keeper or
/// a change of ends during a halt reaches the AI with the next command.
#[test]
fn keepers_sides_and_limits_follow_every_packet() {
    let mut game = Match::new();
    game.command(Command::Halt);
    assert_eq!(game.out.goalkeepers, [None, None]);
    assert_eq!(game.out.positive_half, YELLOW, "as the game controller has it until told");

    let packet = game.packet.as_mut().unwrap();
    packet.goalkeepers = [RobotId::new(3), RobotId::new(11)];
    packet.positive_half = Some(BLUE);
    packet.max_robots = [Some(11), Some(9)];
    game.run(PACKET_PERIOD);
    assert_eq!(game.out.goalkeepers, [RobotId::new(3), RobotId::new(11)]);
    assert_eq!(game.out.goalkeeper(BLUE), RobotId::new(11));
    assert_eq!(game.out.positive_half, BLUE);
    assert_eq!(game.out.max_robots, [Some(11), Some(9)]);
    assert_eq!(game.game(), GameState::Halt);

    // An operator's typo (keeper 16) and a packet without the side leave both as they were.
    let packet = game.packet.as_mut().unwrap();
    packet.goalkeepers = [None, RobotId::new(5)];
    packet.positive_half = None;
    packet.max_robots = [None, Some(8)];
    game.run(PACKET_PERIOD);
    assert_eq!(game.out.goalkeepers, [RobotId::new(3), RobotId::new(5)]);
    assert_eq!(game.out.positive_half, BLUE);
    assert_eq!(game.out.max_robots, [None, Some(8)]);
}

/// TyrSharp restarts the state's clock at every packet of a timed action, and takes it from
/// the game controller's clock.
#[test]
fn since_is_when_the_state_began_on_our_clock() {
    let mut game = Match::new();
    game.command(Command::Stop);
    let begin = game.now;
    game.command(Command::FreeKick { team: BLUE });
    game.run(ms(3000));
    assert_eq!(game.out.since, begin);
    assert!(game.out.action_time_left.unwrap() < ms(2100), "the countdown did move");
}
