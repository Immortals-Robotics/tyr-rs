//! The game states against the rules (edition 2026-09-19) and against what the game
//! controller sends. Tests that name TyrSharp fail with its behaviour; see
//! `docs/divergences/referee.md`.

mod common;

use base::msg::raw::{Command, Referee, SourceTime, Stage};
use base::msg::{GameState, PenaltyPhase};
use base::{RobotId, TeamColor, Vec2};
use common::{BLUE, Match, PACKET_PERIOD, YELLOW, ms};

const KICKOFF: GameState = GameState::Kickoff { team: BLUE, ready: true };
const FREE_KICK: GameState = GameState::FreeKick { team: YELLOW };

fn penalty(phase: PenaltyPhase) -> GameState {
    GameState::Penalty { team: YELLOW, phase }
}

/// A match in which yellow may take a penalty.
fn penalty_kick() -> Match {
    let mut game = Match::new();
    game.command(Command::Stop);
    assert_eq!(game.command(Command::PreparePenalty { team: YELLOW }), penalty(PenaltyPhase::Prepare));
    assert_eq!(game.command(Command::NormalStart), penalty(PenaltyPhase::Ready));
    game
}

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
        assert_eq!(prepared, GameState::Penalty { team, phase: PenaltyPhase::Prepare });
        let ready = GameState::Penalty { team, phase: PenaltyPhase::Ready };
        assert_eq!(game.command(Command::NormalStart), ready);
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
    let mut game = penalty_kick();
    game.run(ms(500));
    assert_eq!(game.game(), penalty(PenaltyPhase::Ready));
    game.move_ball(Vec2::new(4000.0, 0.0));
    let kicked = game.now;
    game.run(ms(12_000));
    assert!(game.out.action_time_left.unwrap() < ms(0));
    assert_eq!(game.game(), penalty(PenaltyPhase::InPlay));
    assert_eq!(game.out.since, kicked + game.cfg.ball_moved_hold);
    assert_eq!(game.command(Command::Stop), GameState::Stop);
}

/// Rules 5.3.5 and 5.4: the keeper may leave its line once the ball has moved 0.05 m. The
/// ball is measured from the normal start, as for a kickoff.
#[test]
fn the_ball_of_a_penalty_is_in_play_when_it_has_moved() {
    for (moved, phase) in [(49.0, PenaltyPhase::Ready), (51.0, PenaltyPhase::InPlay)] {
        let mut game = Match::new();
        game.command(Command::PreparePenalty { team: YELLOW });
        game.move_ball(Vec2::new(500.0, 0.0));
        game.run(ms(500));
        assert_eq!(game.game(), penalty(PenaltyPhase::Prepare), "the ball is put on its mark");
        game.command(Command::NormalStart);
        game.move_ball(Vec2::new(0.0, moved));
        game.run(ms(500));
        assert_eq!(game.game(), penalty(phase), "{moved} mm");
    }
}

/// A kicker that does not shoot leaves the keeper on its line: the time puts no ball in
/// play, with a countdown or without one. The game controller stops the penalty.
#[test]
fn time_does_not_put_the_ball_of_a_penalty_in_play() {
    for countdown in [true, false] {
        let mut game = Match::new();
        game.countdown = countdown;
        game.command(Command::PreparePenalty { team: YELLOW });
        let begin = game.now;
        game.command(Command::NormalStart);
        game.run(ms(12_000));
        assert_eq!((game.game(), game.out.since), (penalty(PenaltyPhase::Ready), begin));
    }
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
    assert!(goal.action_time_left.unwrap() > ms(4000), "a free kick given again would not time out");
    game.run(ms(200));
    assert_eq!(game.game(), GameState::Running, "the free kick is not given again");
}

/// The one packet of the goal can be lost. Then the normal start that was in force comes
/// under the next counter, and it starts nothing.
#[test]
fn a_normal_start_said_again_starts_nothing() {
    let mut in_play = kickoff();
    let mut shot = penalty_kick();
    for game in [&mut in_play, &mut shot] {
        game.move_ball(Vec2::new(500.0, 0.0));
        game.run(ms(200));
    }
    assert_eq!(in_play.game(), GameState::Running);
    assert_eq!(shot.game(), penalty(PenaltyPhase::InPlay));

    for mut game in [in_play, shot] {
        let (before, now) = (game.out, game.gc_time(game.now));
        let packet = game.packet.as_mut().unwrap();
        packet.command_counter += 1;
        packet.command_time = now;
        assert!(packet.action_time_left.unwrap() > ms(9000), "a kick started again would not time out");
        game.move_ball(Vec2::new(500.0, 0.0));
        game.run(ms(200));
        assert_eq!((game.game(), game.out.since), (before.game, before.since));
    }
}

/// When the goal is the first thing we hear, the command after it still counts.
#[test]
fn a_goal_heard_first_does_not_hide_the_command() {
    let mut game = Match::new();
    assert_eq!(game.command(Command::Goal { team: BLUE }), GameState::Unknown);
    let goal = game.packet.unwrap();
    game.packet = Some(Referee { command: Command::Halt, ..goal });
    game.run(PACKET_PERIOD);
    assert_eq!(game.game(), GameState::Halt);
}

/// When the operator takes back a command, or resets the match, the game controller's
/// packets say halt under the counter and time of the command before. TyrSharp looks at the
/// counter only and keeps playing.
#[test]
fn a_halt_under_an_old_counter_is_heard() {
    for command in [Command::Stop, Command::ForceStart, Command::FreeKick { team: BLUE }] {
        let mut game = Match::new();
        game.command(Command::Halt);
        game.command(command);
        game.run(ms(300));
        game.packet.as_mut().unwrap().command = Command::Halt;
        game.run(PACKET_PERIOD);
        assert_eq!(game.game(), GameState::Halt, "after {command:?}");
    }
}

/// A normal start starts a kickoff or a penalty (rules 5.3.1). When we did not hear which,
/// because we started in the middle of a game or the network was down, TyrSharp logs a
/// warning and keeps its state: no play at all after a start, the stop play for the rest of
/// the action after a gap.
#[test]
fn a_normal_start_out_of_nowhere_waits_for_its_kick() {
    // The kick can still be on: keep off the ball until it is taken, by the ball
    let mut game = Match::new();
    assert_eq!(game.command(Command::NormalStart), GameState::Stop);
    game.run(ms(2000));
    assert_eq!(game.game(), GameState::Stop);
    game.move_ball(Vec2::new(300.0, 0.0));
    assert!(game.run_until(GameState::Running, ms(200)).is_some());

    // or by the clock.
    let mut game = Match::new();
    game.command(Command::Stop);
    game.packet.as_mut().unwrap().command_counter += 1;
    assert_eq!(game.command(Command::NormalStart), GameState::Stop);
    let waited = game.run_until(GameState::Running, ms(11_000)).expect("the time runs out");
    assert!(waited >= ms(9_900), "{waited}");

    // Its time is long over: the game is on.
    let mut game = Match::new();
    let late = Referee { arrival: game.now, command: Command::NormalStart, ..Default::default() };
    game.tick_with(&[Referee { action_time_left: Some(-ms(180_000)), ..late }]);
    assert_eq!(game.game(), GameState::Running);

    // A game controller that does not count: our own limit.
    let mut game = Match::new();
    game.countdown = false;
    assert_eq!(game.command(Command::NormalStart), GameState::Stop);
    let waited = game.run_until(GameState::Running, ms(11_000)).expect("the time runs out");
    assert!(waited >= game.cfg.kick_timeout - ms(100), "{waited}");

    // In a shootout it is a penalty, and only a command ends that.
    let mut game = Match::new();
    game.packet = Some(Referee { stage: Some(Stage::PenaltyShootout), ..Default::default() });
    assert_eq!(game.command(Command::NormalStart), GameState::Stop);
    game.move_ball(Vec2::new(3000.0, 0.0));
    game.run(ms(12_000));
    assert_eq!(game.game(), GameState::Stop);
}

#[test]
fn a_silent_game_controller_is_no_referee() {
    let mut game = Match::new();
    game.command(Command::Stop);
    game.command(Command::ForceStart);
    let packet = game.packet.take();
    let silence = game.cfg.silence_timeout;
    let waited = game.run_until(GameState::Lost, ms(5_000)).expect("the silence is noticed");
    // The last packet came up to one period before the silence began.
    assert!((silence - PACKET_PERIOD..=silence + game.tick_period).contains(&waited), "{waited}");
    assert_eq!(game.out.action_time_left, None);

    // The game controller is where it was: so are we.
    let back = game.now;
    game.packet = packet;
    game.run(PACKET_PERIOD);
    assert_eq!(game.game(), GameState::Running);
    assert!(game.out.since >= back);
}

/// What a gap must not do: lose a penalty or a kickoff that is still on, or give a kick
/// that was taken a second time.
#[test]
fn a_gap_loses_nothing_when_the_command_is_the_same_after_it() {
    let mut shot = penalty_kick();
    shot.move_ball(Vec2::new(500.0, 0.0));
    shot.run(ms(200));
    assert_eq!(shot.game(), penalty(PenaltyPhase::InPlay));
    let mut taken = free_kick();
    taken.move_ball(Vec2::new(500.0, 0.0));
    taken.run(ms(200));
    assert_eq!(taken.game(), GameState::Running);

    for mut game in [penalty_kick(), shot, kickoff(), free_kick(), taken] {
        let before = game.game();
        let packet = game.packet.take();
        game.run(game.cfg.silence_timeout + ms(100));
        assert_eq!(game.game(), GameState::Lost);
        game.packet = packet;
        game.run(PACKET_PERIOD);
        assert_eq!(game.game(), before);
    }
}

/// A kick that is taken during the gap is taken.
#[test]
fn the_ball_is_watched_through_a_gap() {
    let mut game = kickoff();
    let packet = game.packet.take();
    game.run(game.cfg.silence_timeout + ms(100));
    game.move_ball(Vec2::new(700.0, 0.0));
    game.run(ms(200));
    assert_eq!(game.game(), GameState::Lost);
    game.packet = packet;
    game.run(PACKET_PERIOD);
    assert_eq!(game.game(), GameState::Running);
}

/// The normal start right after the prepare command we heard starts that kickoff, gap or
/// not. One with commands missed between them starts we do not know what.
#[test]
fn a_normal_start_after_a_gap_starts_what_was_prepared_if_nothing_was_missed() {
    let mut game = Match::new();
    game.command(Command::PrepareKickoff { team: BLUE });
    game.packet.take();
    game.run(ms(3000));
    game.packet = Some(Referee { command_counter: 0, ..Default::default() });
    assert_eq!(game.command(Command::NormalStart), KICKOFF);

    let mut game = Match::new();
    game.command(Command::PrepareKickoff { team: BLUE });
    game.packet.take();
    game.run(ms(3000));
    game.packet = Some(Referee { command_counter: 3, ..Default::default() });
    assert_eq!(game.command(Command::NormalStart), GameState::Stop);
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

/// The game controller can set the place anew while the command stands.
#[test]
fn ball_placement_follows_the_place() {
    let mut game = Match::new();
    game.command(Command::Stop);
    assert_eq!(game.command(Command::BallPlacement { team: BLUE }), GameState::Stop);
    for target in [Vec2::new(100.0, 200.0), Vec2::new(-300.0, 0.0)] {
        game.packet.as_mut().unwrap().designated_position = Some(target);
        game.run(PACKET_PERIOD);
        assert_eq!(game.game(), GameState::BallPlacement { team: BLUE, target });
    }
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

/// The AI lines up for a free kick while the game is still stopped, so it has to know what comes.
#[test]
fn the_announced_command_follows_every_packet() {
    let mut game = Match::new();
    game.command(Command::Stop);
    assert_eq!(game.out.next_command, None);
    let next = Command::FreeKick { team: BLUE };
    game.packet.as_mut().unwrap().next_command = Some(next);
    game.run(PACKET_PERIOD);
    assert_eq!((game.out.next_command, game.game()), (Some(next), GameState::Stop));
    game.packet.as_mut().unwrap().next_command = None;
    game.command(next);
    assert_eq!(game.out.next_command, None);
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

/// Vision keeps a ball it has lost where it last saw it. If that was a bad frame, the ball
/// is away for as long as it is lost, and that is not a kick.
#[test]
fn a_lost_ball_is_not_a_kicked_ball() {
    let mut game = free_kick();
    game.move_ball(Vec2::new(900.0, 0.0));
    game.step();
    game.ball_seen = false;
    game.run(ms(2000));
    assert_eq!(game.game(), FREE_KICK);
    // Seen there again, it is.
    game.ball_seen = true;
    assert!(game.run_until(GameState::Running, ms(200)).is_some());
}

/// A ball that a robot or a person covers while it is placed is held where vision last saw
/// it. Where it shows up again is where the kick starts from, not how far it was kicked.
#[test]
fn a_kick_is_measured_between_places_the_ball_was_seen_at() {
    let mut game = Match::new();
    game.command(Command::Stop);
    game.ball_seen = false;
    game.run(ms(300));
    game.command(Command::FreeKick { team: YELLOW });
    game.run(ms(300));
    game.move_ball(Vec2::new(300.0, 0.0));
    game.ball_seen = true;
    game.run(ms(1000));
    assert_eq!(game.game(), FREE_KICK, "it shows up 300 mm from where it was lost");
    game.move_ball(Vec2::new(60.0, 0.0));
    assert!(game.run_until(GameState::Running, ms(200)).is_some());
}

/// The game controller sends on every network interface it has, so an old packet can come
/// by a longer way after a newer one.
#[test]
fn a_late_packet_does_not_bring_its_command_back() {
    let mut game = Match::new();
    game.command(Command::Stop);
    let stop = Referee { sent: game.gc_time(game.now), ..game.packet.unwrap() };
    game.command(Command::PrepareKickoff { team: BLUE });
    assert_eq!(game.command(Command::NormalStart), KICKOFF);
    game.run(ms(100));
    game.tick_with(&[Referee { arrival: game.now, ..stop }]);
    assert_eq!(game.game(), KICKOFF);
}

/// A game controller whose clock was set back, or another one, is late with every packet.
/// It is heard once the one before it has been silent for long enough.
#[test]
fn an_older_clock_is_heard_after_a_silence() {
    let mut game = Match::new();
    game.command(Command::ForceStart);
    let packet = game.packet.take().unwrap();
    let mut states = Vec::new();
    for sent in 0..40 {
        let sent = SourceTime::from_nanos(sent);
        let halt = Referee { command: Command::Halt, command_counter: 0, arrival: game.now, sent, ..packet };
        game.tick_with(&[halt]);
        game.run(PACKET_PERIOD - game.tick_period);
        states.push(game.game());
    }
    let ignored = states.iter().filter(|&&game| game == GameState::Running).count();
    assert_eq!(ignored as i64, game.cfg.silence_timeout.as_nanos() / PACKET_PERIOD.as_nanos());
    assert!(states[ignored..].iter().all(|&game| game == GameState::Halt));
}

#[test]
fn every_packet_of_a_tick_counts_in_order() {
    let mut game = Match::new();
    let packet = |game: &Match, counter, command| Referee {
        arrival: game.now,
        command_counter: counter,
        command,
        ..Default::default()
    };
    let kickoff = [
        packet(&game, 1, Command::Stop),
        packet(&game, 2, Command::PrepareKickoff { team: BLUE }),
        packet(&game, 3, Command::NormalStart),
    ];
    game.tick_with(&kickoff);
    assert_eq!(game.game(), KICKOFF);
    let stop = [packet(&game, 4, Command::FreeKick { team: YELLOW }), packet(&game, 5, Command::Stop)];
    game.tick_with(&stop);
    assert_eq!(game.game(), GameState::Stop);
}

/// The game controller starts its countdown anew when a command is given again, and we
/// measure the ball anew.
#[test]
fn a_command_given_again_starts_its_kick_again() {
    let mut game = free_kick();
    game.move_ball(Vec2::new(40.0, 0.0));
    game.run(ms(200));
    assert_eq!(game.command(Command::FreeKick { team: YELLOW }), FREE_KICK);
    game.move_ball(Vec2::new(40.0, 0.0));
    game.run(ms(200));
    assert_eq!(game.game(), FREE_KICK, "80 mm from the first place, 40 from the second");
}

/// A state that a command brings began when its packet came, which is before the tick.
#[test]
fn since_is_when_the_packet_came() {
    let mut game = Match::new();
    game.command(Command::Stop);
    let arrival = game.now - ms(3);
    let halt = Referee { command: Command::Halt, command_counter: 1, ..game.packet.unwrap() };
    game.tick_with(&[Referee { arrival, sent: game.gc_time(arrival), ..halt }]);
    assert_eq!((game.game(), game.out.since), (GameState::Halt, arrival));
}

/// The shell stamps a packet on its receive thread, which can be a moment after the tick
/// took its own time.
#[test]
fn since_is_never_after_the_tick() {
    let mut game = Match::new();
    let now = game.now;
    game.tick_with(&[Referee { arrival: now + ms(3), ..Default::default() }]);
    assert_eq!((game.game(), game.out.since), (GameState::Halt, now));
}

/// A tick that comes late can find packets older than the silence limit. They count, but
/// the referee is lost, and that began now.
#[test]
fn the_referee_is_lost_from_the_tick_that_finds_it_so() {
    let mut game = Match::new();
    game.command(Command::Stop);
    let arrival = game.now;
    let halt = Referee { command: Command::Halt, command_counter: 1, ..game.packet.unwrap() };
    game.now += ms(2000);
    let now = game.now;
    game.tick_with(&[Referee { arrival, sent: game.gc_time(arrival), ..halt }]);
    assert_eq!((game.game(), game.out.since), (GameState::Lost, now));
    let back = game.now;
    game.tick_with(&[Referee { arrival: back, sent: game.gc_time(back), ..halt }]);
    assert_eq!((game.game(), game.out.since), (GameState::Halt, back));
}
