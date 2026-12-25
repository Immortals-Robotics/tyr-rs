//! Replays game logs through the module: one built here, and any published one:
//!
//! `TYR_GAMELOG=/path/to/match.log.gz cargo test -p referee a_published_log -- --nocapture`

use std::fmt;
use std::io::Read;
use std::path::PathBuf;

use base::msg::raw::{Command, Referee};
use base::msg::{BallState, GameState, PenaltyPhase, RefereeState, TickInfo};
use base::{Duration, TeamColor, Timestamp, Vec2, Vec3};
use io::gamelog::{self, MessageType, Reader};
use proto::Message as _;
use proto::common::Vector3;
use proto::referee::{self as wire, Command as Wire};
use proto::tracker::{TrackedBall, TrackedFrame, TrackerWrapperPacket};
use referee::{Input, RefereeCfg, State, tick};

#[derive(Clone, Copy, Debug, PartialEq)]
enum End {
    BallMoved,
    TimeRanOut,
    NextCommand,
    LogEnded,
}

/// A kickoff, free kick or penalty.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Kick {
    /// The state in which the kick may be taken, with the team that takes it.
    game: GameState,
    allowed: Timestamp,
    /// How long after `allowed` it ended.
    after: Duration,
    end: End,
}

#[derive(Default)]
struct Summary {
    referee_packets: usize,
    /// Referee and tracker packets that could not be read.
    bad_packets: usize,
    /// Referee packets that were sent before one that came earlier.
    late_packets: usize,
    tracker_frames: usize,
    without_countdown: usize,
    /// Between good referee packets, shortest first.
    intervals: Vec<Duration>,
    /// Each command with how often it was given, not how often it was sent.
    commands: Vec<(Command, usize)>,
    kicks: Vec<Kick>,
    /// Every game state the module went through, without the one it starts in.
    games: Vec<GameState>,
    /// The log ends inside a message.
    cut: bool,
}

impl fmt::Display for Summary {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(
            f,
            "referee packets: {} ({} without countdown)",
            self.referee_packets, self.without_countdown
        )?;
        writeln!(f, "tracker frames: {}", self.tracker_frames)?;
        writeln!(f, "bad packets: {}, late packets: {}", self.bad_packets, self.late_packets)?;
        if let (Some(median), Some(max)) =
            (self.intervals.get(self.intervals.len() / 2), self.intervals.last())
        {
            writeln!(f, "between referee packets: median {median}, at most {max}")?;
        }
        writeln!(f, "game states: {}", self.games.len())?;
        writeln!(f, "commands:")?;
        for (command, count) in &self.commands {
            writeln!(f, "  {count:4} {command:?}")?;
        }
        writeln!(f, "kicks:")?;
        for kick in &self.kicks {
            writeln!(f, "  {} {:?}: {:?} after {}", kick.allowed, kick.game, kick.end, kick.after)?;
        }
        if self.cut {
            writeln!(f, "the log ends inside a message")?;
        }
        Ok(())
    }
}

/// Ticks the module at every referee packet and every frame of the first tracker in the log,
/// and checks after each tick what must hold in any match.
fn replay<R: Read>(mut log: Reader<R>) -> Summary {
    let cfg = RefereeCfg::default();
    let (mut state, mut out) = (State::default(), RefereeState::default());
    let mut summary = Summary::default();
    let mut tracker: Option<String> = None;
    let mut ball = None;
    // The newest packet the module took in, and the newest command that is not a goal.
    let mut heard: Option<Referee> = None;
    let mut command = None;
    let mut last_packet = None;
    let mut open: Option<Kick> = None;
    let mut index = 0;
    let mut last = None;

    loop {
        let message = match log.next() {
            Ok(Some(message)) => message,
            Ok(None) => break,
            Err(gamelog::Error::Truncated) => {
                summary.cut = true;
                break;
            }
            Err(e) => panic!("after {index} ticks: {e}"),
        };
        let now = message.time;
        let packet = match message.kind {
            MessageType::Referee => {
                let packet = proto::referee::decode(message.bytes);
                let Ok(packet) = packet.and_then(|packet| io::convert::referee(&packet, now)) else {
                    summary.bad_packets += 1;
                    continue;
                };
                summary.referee_packets += 1;
                summary.without_countdown += usize::from(packet.action_time_left.is_none());
                summary.intervals.extend(last_packet.replace(now).map(|last| now - last));
                Some(packet)
            }
            MessageType::Tracker => {
                let Ok(packet) = TrackerWrapperPacket::decode(message.bytes) else {
                    summary.bad_packets += 1;
                    continue;
                };
                // Two trackers do not agree on the ball, which would make it jump.
                if *tracker.get_or_insert_with(|| packet.uuid.clone()) != packet.uuid {
                    continue;
                }
                summary.tracker_frames += 1;
                let first = packet.tracked_frame.as_ref().and_then(|frame| frame.balls.first());
                let seen = first.map(|ball| Vec3::new(ball.pos.x, ball.pos.y, 0.0) * 1000.0);
                let seen = seen.filter(|at| at.is_finite());
                ball = seen
                    .map(|position| BallState { position, last_seen: now, ..Default::default() })
                    .or(ball);
                None
            }
            _ => continue,
        };

        let before = out;
        let info = TickInfo { index, time: now, dt: last.map_or(Duration::ZERO, |last| now - last) };
        tick(&mut state, &Input { tick: info, packets: packet.as_slice(), ball }, &cfg, &mut out);
        index += 1;
        last = Some(now);

        // As much of what the module does with a packet as it takes to say which command is
        // a new one: a late packet is left out, and a goal is no command.
        let late = packet.zip(heard).is_some_and(|(packet, heard)| {
            packet.sent < heard.sent && now - heard.arrival <= cfg.silence_timeout
        });
        summary.late_packets += usize::from(late);
        let id = |packet: Referee| (packet.command_counter, packet.command_time);
        let taken_in = packet.filter(|_| !late);
        let says = taken_in.filter(|packet| !matches!(packet.command, Command::Goal { .. }));
        let new = says.filter(|says| heard.map(id) != Some(id(*says)) || command != Some(says.command));
        heard = taken_in.or(heard);
        command = says.map(|says| says.command).or(command);
        let silent = heard.is_some_and(|heard| now - heard.arrival > cfg.silence_timeout);

        let (was, is) = (before.game, out.game);
        if let Some(says) = says {
            assert!(fits(&says, is), "{now}: {is:?} with {:?}", says.command);
        }
        check(&before, &out, command, new.is_some(), silent, now);

        if was != is {
            summary.games.push(is);
        }
        if let Some(packet) = new {
            match summary.commands.iter_mut().find(|(seen, _)| *seen == packet.command) {
                Some((_, count)) => *count += 1,
                None => summary.commands.push((packet.command, 1)),
            }
            summary.kicks.extend(open.take().map(|kick| ended(kick, End::NextCommand, now)));
            let kick = matches!(
                is,
                GameState::Kickoff { ready: true, .. }
                    | GameState::FreeKick { .. }
                    | GameState::Penalty { phase: PenaltyPhase::Ready, .. }
            );
            open = kick.then_some(Kick { game: is, allowed: now, after: Duration::ZERO, end: End::LogEnded });
        }
        // The module watches the ball through a silence, and says so when it is over.
        if let Some(kick) = open.filter(|kick| is != kick.game && !silent) {
            open = None;
            // The module does not say why. It is the ball as long as there is time, and
            // time does not put the ball of a penalty in play.
            let time_is_up = match out.action_time_left {
                Some(left) => left <= Duration::ZERO,
                None => now - kick.allowed >= cfg.kick_timeout,
            };
            let penalty = matches!(is, GameState::Penalty { .. });
            let end = if time_is_up && !penalty { End::TimeRanOut } else { End::BallMoved };
            summary.kicks.push(ended(kick, end, now));
        }
    }
    if let (Some(kick), Some(last)) = (open, last) {
        summary.kicks.push(ended(kick, End::LogEnded, last));
    }
    summary.intervals.sort();
    summary
}

/// Whether `game` is a state that the command of `packet` can lead to.
fn fits(packet: &Referee, game: GameState) -> bool {
    match packet.command {
        Command::Halt => game == GameState::Halt,
        Command::Stop => game == GameState::Stop,
        Command::ForceStart => game == GameState::Running,
        Command::Timeout { team } => game == GameState::Timeout { team },
        Command::PrepareKickoff { team } => game == GameState::Kickoff { team, ready: false },
        Command::PreparePenalty { team } => game == GameState::Penalty { team, phase: PenaltyPhase::Prepare },
        Command::FreeKick { team } => game == GameState::FreeKick { team } || game == GameState::Running,
        Command::BallPlacement { team } => match packet.designated_position {
            Some(target) => game == GameState::BallPlacement { team, target },
            None => game == GameState::Stop,
        },
        // The stop is for a normal start with no kickoff or penalty before it.
        Command::NormalStart => matches!(
            game,
            GameState::Kickoff { ready: true, .. }
                | GameState::Penalty { phase: PenaltyPhase::Ready | PenaltyPhase::InPlay, .. }
                | GameState::Stop
                | GameState::Running
        ),
        Command::Goal { .. } => true,
    }
}

/// `command` is the one in force, `command_is_new` whether this tick brought it.
fn check(
    before: &RefereeState,
    after: &RefereeState,
    command: Option<Command>,
    command_is_new: bool,
    silent: bool,
    now: Timestamp,
) {
    use GameState::{BallPlacement, FreeKick, Kickoff, Lost, Penalty, Running, Stop, Unknown};
    let (was, is) = (before.game, after.game);
    assert_eq!(is == Lost, silent, "{now}: {is:?}");
    // A goal is no command: when it is all that was heard, there is no state yet.
    assert_eq!(is == Unknown, command.is_none() && !silent, "{now}: {is:?}");
    if was != is && !command_is_new && !silent {
        let allowed = match (was, is) {
            // Back to the state from before the silence; `fits` has checked it.
            (Lost, _) => true,
            (Kickoff { ready: true, .. } | FreeKick { .. }, Running) => true,
            (Stop, Running) => command == Some(Command::NormalStart),
            (
                Penalty { team, phase: PenaltyPhase::Ready },
                Penalty { team: still, phase: PenaltyPhase::InPlay },
            ) => team == still,
            // The game controller can move the place while the command stands.
            (BallPlacement { .. } | Stop, BallPlacement { .. } | Stop) => {
                matches!(command, Some(Command::BallPlacement { .. }))
            }
            _ => false,
        };
        assert!(allowed, "{now}: {was:?} -> {is:?} without a command");
    }
    let since = if was == is { before.since } else { now };
    assert_eq!(after.since, since, "{now}: {was:?} -> {is:?}");
}

fn ended(kick: Kick, end: End, now: Timestamp) -> Kick {
    Kick { after: now - kick.allowed, end, ..kick }
}

/// When the log built here starts, Unix time in ms.
const START: i64 = 1_750_000_000_000;
const REFEREE: i32 = 3;
const VISION: i32 = 4;
const TRACKER: i32 = 5;

/// A command and what happens until the next one. Times are in ms after the command.
struct Step {
    command: Wire,
    lasts: i64,
    countdown: i64,
    kicked: Option<i64>,
    /// The command before is taken back: the packets say halt under its counter and time.
    takes_back: bool,
}

fn step(command: Wire, lasts: i64, countdown: i64, kicked: Option<i64>) -> Step {
    Step { command, lasts, countdown, kicked, takes_back: false }
}

fn take_back(lasts: i64) -> Step {
    Step { takes_back: true, ..step(Wire::Halt, lasts, 0, None) }
}

fn append(log: &mut Vec<u8>, ms: i64, kind: i32, payload: &[u8]) {
    log.extend((ms * 1_000_000).to_be_bytes());
    log.extend(kind.to_be_bytes());
    log.extend((payload.len() as i32).to_be_bytes());
    log.extend(payload);
}

fn tracker_packet(uuid: &str, number: i64, ms: i64, x: f32) -> Vec<u8> {
    let ball = TrackedBall { pos: Vector3 { x, y: -0.5, z: 0.0 }, vel: None, visibility: Some(1.0) };
    let frame = TrackedFrame {
        frame_number: number as u32,
        timestamp: ms as f64 / 1e3,
        balls: vec![ball],
        ..Default::default()
    };
    TrackerWrapperPacket { uuid: uuid.into(), source_name: None, tracked_frame: Some(frame) }.encode_to_vec()
}

/// A referee packet every 25 ms and a frame of each of two trackers every 10 ms. A kicked ball
/// rolls at 3 m/s until the next command. The place of a ball placement moves 500 mm half
/// way through it.
fn build(steps: &[Step]) -> Vec<u8> {
    let mut log = [&b"SSL_LOG_FILE"[..], &1_i32.to_be_bytes()].concat();
    let mut start = START;
    let mut x = 0.0;
    let mut id = (0, START);
    for (counter, step) in steps.iter().enumerate() {
        if !step.takes_back {
            id = (counter as u32, start);
        }
        let counts = matches!(
            step.command,
            Wire::NormalStart | Wire::ForceStart | Wire::DirectFreeYellow | Wire::BallPlacementBlue
        );
        let placement = step.command == Wire::BallPlacementBlue;
        let team = |name: &str, goalkeeper| wire::TeamInfo {
            name: name.into(),
            goalkeeper,
            max_allowed_bots: Some(11),
            ..Default::default()
        };
        for at in 0..step.lasts {
            let now = start + at;
            if at % 25 == 0 {
                let left = step.countdown - if counts { at } else { 0 };
                let packet = wire::Referee {
                    packet_timestamp: now as u64 * 1000,
                    stage: wire::Stage::NormalFirstHalf.into(),
                    command: step.command.into(),
                    command_counter: id.0,
                    command_timestamp: id.1 as u64 * 1000,
                    yellow: team("yellow", 1),
                    blue: team("blue", 2),
                    designated_position: placement.then_some(wire::Point {
                        x: if 2 * at < step.lasts { 1000.0 } else { 1500.0 },
                        y: -2000.0,
                    }),
                    blue_team_on_positive_half: Some(true),
                    current_action_time_remaining: Some(left * 1000),
                    ..Default::default()
                };
                append(&mut log, now, REFEREE, &packet.encode_to_vec());
            }
            if at % 10 == 0 {
                let number = (now - START) / 10;
                append(&mut log, now, TRACKER, &tracker_packet("first", number, now, x));
                append(&mut log, now, TRACKER, &tracker_packet("second", number, now, x + number as f32));
                if step.kicked.is_some_and(|kicked| at >= kicked) {
                    x += 0.03;
                }
            }
        }
        start += step.lasts;
    }
    log
}

#[test]
fn a_log_we_wrote_ourselves() {
    use TeamColor::{Blue, Yellow};
    let steps = [
        step(Wire::Halt, 500, 0, None),
        step(Wire::Stop, 1000, 0, None),
        step(Wire::PrepareKickoffBlue, 1000, 10_000, None),
        step(Wire::NormalStart, 3000, 10_000, Some(1000)),
        step(Wire::Stop, 1000, 0, None),
        step(Wire::DirectFreeYellow, 5500, 5000, None),
        step(Wire::Stop, 1000, 0, None),
        step(Wire::BallPlacementBlue, 2000, 30_000, None),
        step(Wire::PreparePenaltyYellow, 1000, 10_000, None),
        step(Wire::NormalStart, 2000, 10_000, Some(500)),
        step(Wire::Stop, 500, 0, None),
        take_back(500),
    ];
    let length: i64 = steps.iter().map(|step| step.lasts).sum();
    let mut log = build(&steps);
    append(&mut log, START + length, REFEREE, b"garbage");
    append(&mut log, START + length, VISION, b"not for us");
    append(&mut log, START + length, REFEREE, b"cut off");
    log.pop();

    let summary = replay(Reader::new(&log[..]).unwrap());
    let kickoff = GameState::Kickoff { team: Blue, ready: true };
    let free_kick = GameState::FreeKick { team: Yellow };
    let penalty = |phase| GameState::Penalty { team: Yellow, phase };
    let expected = [
        GameState::Halt,
        GameState::Stop,
        GameState::Kickoff { team: Blue, ready: false },
        kickoff,
        GameState::Running,
        GameState::Stop,
        free_kick,
        GameState::Running,
        GameState::Stop,
        GameState::BallPlacement { team: Blue, target: Vec2::new(1000.0, -2000.0) },
        GameState::BallPlacement { team: Blue, target: Vec2::new(1500.0, -2000.0) },
        penalty(PenaltyPhase::Prepare),
        penalty(PenaltyPhase::Ready),
        penalty(PenaltyPhase::InPlay),
        GameState::Stop,
        GameState::Halt,
    ];
    assert_eq!(summary.games, expected);

    // The kicked ball is 60 mm away in the second frame, and counts as gone 50 ms later.
    let expected = [
        (kickoff, End::BallMoved, Duration::from_millis(1000 + 20 + 50)),
        (free_kick, End::TimeRanOut, Duration::from_millis(5000)),
        (penalty(PenaltyPhase::Ready), End::BallMoved, Duration::from_millis(500 + 20 + 50)),
    ];
    let kicks: Vec<_> = summary.kicks.iter().map(|k| (k.game, k.end, k.after)).collect();
    assert_eq!(kicks, expected);

    assert_eq!(summary.referee_packets as i64, length / 25);
    assert_eq!(summary.tracker_frames as i64, length / 10);
    assert_eq!((summary.bad_packets, summary.without_countdown, summary.cut), (1, 0, true));
    assert_eq!(summary.late_packets, 0);
    assert!(summary.intervals.iter().all(|&interval| interval == Duration::from_millis(25)));
    let count =
        |command| summary.commands.iter().find(|(given, _)| *given == command).map(|(_, count)| *count);
    assert_eq!(summary.commands.len(), 7);
    assert_eq!((count(Command::Stop), count(Command::Halt)), (Some(4), Some(2)));
}

/// A log that starts in the middle of a game: the normal start has no kickoff before it.
#[test]
fn a_log_that_starts_after_the_kickoff_was_prepared() {
    let steps = [step(Wire::NormalStart, 2000, 8000, Some(1000)), step(Wire::Stop, 500, 0, None)];
    let summary = replay(Reader::new(&build(&steps)[..]).unwrap());
    assert_eq!(summary.games, [GameState::Stop, GameState::Running, GameState::Stop]);
    assert_eq!(summary.kicks, []);
}

#[allow(clippy::disallowed_methods)] // Only the person running the test knows where a log is.
fn published_log() -> Option<PathBuf> {
    std::env::var("TYR_GAMELOG").ok().map(PathBuf::from)
}

#[test]
fn a_published_log() {
    let Some(path) = published_log() else {
        println!("skipped: set TYR_GAMELOG to the path of a game log, .gz or not, to replay it");
        return;
    };
    let summary = replay(gamelog::open(&path).unwrap());
    println!("{}\n{summary}", path.display());
    assert!(summary.referee_packets > 0, "no referee packet in the log");
}
