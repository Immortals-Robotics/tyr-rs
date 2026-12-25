use base::msg::raw::{Command, Referee, SourceTime, Stage};
use base::{Duration, RobotId, TeamColor, Timestamp};
use proto::{Error, referee as wire};

use super::position;

/// Converts a packet of the game controller. `arrival` is when it was received.
///
/// The command matters most, so only a packet whose command or times are not usable is an
/// error. An unknown stage is `None`. A ball placement can come out without a place, as it can on the wire.
pub fn referee(packet: &wire::Referee, arrival: Timestamp) -> Result<Referee, Error> {
    let teams = [&packet.yellow, &packet.blue];
    Ok(Referee {
        arrival,
        sent: micros(packet.packet_timestamp).ok_or(Error::Value("Referee.packet_timestamp"))?,
        stage: stage(packet.stage),
        command: command(packet.command).ok_or(Error::Value("Referee.command"))?,
        command_counter: packet.command_counter,
        command_time: micros(packet.command_timestamp).ok_or(Error::Value("Referee.command_timestamp"))?,
        // Not `next_command()`, which says HALT when there is none.
        next_command: packet.next_command.and_then(command),
        designated_position: packet.designated_position.as_ref().and_then(|p| position(p.x, p.y)),
        positive_half: packet
            .blue_team_on_positive_half
            .map(|blue| if blue { TeamColor::Blue } else { TeamColor::Yellow }),
        action_time_left: packet
            .current_action_time_remaining
            .and_then(|us| us.checked_mul(1000))
            .map(Duration::from_nanos),
        goalkeepers: teams.map(|team| RobotId::new(team.goalkeeper)),
        max_robots: teams.map(|team| team.max_allowed_bots.and_then(|n| u8::try_from(n).ok())),
    })
}

/// Unix time in microseconds.
fn micros(us: u64) -> Option<SourceTime> {
    i64::try_from(us).ok()?.checked_mul(1000).map(SourceTime::from_nanos)
}

fn command(number: i32) -> Option<Command> {
    use TeamColor::{Blue, Yellow};
    use wire::Command as Wire;
    // The two free kicks and the goals are marked as deprecated. Old logs have them.
    #[allow(deprecated)]
    Some(match Wire::try_from(number).ok()? {
        Wire::Halt => Command::Halt,
        Wire::Stop => Command::Stop,
        Wire::NormalStart => Command::NormalStart,
        Wire::ForceStart => Command::ForceStart,
        Wire::PrepareKickoffYellow => Command::PrepareKickoff { team: Yellow },
        Wire::PrepareKickoffBlue => Command::PrepareKickoff { team: Blue },
        Wire::PreparePenaltyYellow => Command::PreparePenalty { team: Yellow },
        Wire::PreparePenaltyBlue => Command::PreparePenalty { team: Blue },
        Wire::DirectFreeYellow | Wire::IndirectFreeYellow => Command::FreeKick { team: Yellow },
        Wire::DirectFreeBlue | Wire::IndirectFreeBlue => Command::FreeKick { team: Blue },
        Wire::TimeoutYellow => Command::Timeout { team: Yellow },
        Wire::TimeoutBlue => Command::Timeout { team: Blue },
        Wire::GoalYellow => Command::Goal { team: Yellow },
        Wire::GoalBlue => Command::Goal { team: Blue },
        Wire::BallPlacementYellow => Command::BallPlacement { team: Yellow },
        Wire::BallPlacementBlue => Command::BallPlacement { team: Blue },
    })
}

fn stage(number: i32) -> Option<Stage> {
    use wire::Stage as Wire;
    Some(match Wire::try_from(number).ok()? {
        Wire::NormalFirstHalfPre => Stage::FirstHalfPre,
        Wire::NormalFirstHalf => Stage::FirstHalf,
        Wire::NormalHalfTime => Stage::HalfTime,
        Wire::NormalSecondHalfPre => Stage::SecondHalfPre,
        Wire::NormalSecondHalf => Stage::SecondHalf,
        Wire::ExtraTimeBreak => Stage::ExtraTimeBreak,
        Wire::ExtraFirstHalfPre => Stage::ExtraFirstHalfPre,
        Wire::ExtraFirstHalf => Stage::ExtraFirstHalf,
        Wire::ExtraHalfTime => Stage::ExtraHalfTime,
        Wire::ExtraSecondHalfPre => Stage::ExtraSecondHalfPre,
        Wire::ExtraSecondHalf => Stage::ExtraSecondHalf,
        Wire::PenaltyShootoutBreak => Stage::PenaltyShootoutBreak,
        Wire::PenaltyShootout => Stage::PenaltyShootout,
        Wire::PostGame => Stage::PostGame,
    })
}

#[cfg(test)]
mod tests {
    use base::Vec2;
    use proto::referee::{Point, TeamInfo};

    use super::*;

    const ARRIVAL: Timestamp = Timestamp::from_nanos(77);

    fn packet() -> wire::Referee {
        wire::Referee {
            packet_timestamp: 1_750_000_000_000_001,
            stage: wire::Stage::NormalSecondHalf.into(),
            command: wire::Command::BallPlacementBlue.into(),
            command_counter: 12,
            command_timestamp: 1_749_999_990_000_000,
            yellow: TeamInfo { goalkeeper: 3, max_allowed_bots: Some(10), ..Default::default() },
            blue: TeamInfo { goalkeeper: 16, ..Default::default() },
            designated_position: Some(Point { x: -1500.0, y: 250.5 }),
            blue_team_on_positive_half: Some(true),
            next_command: Some(wire::Command::DirectFreeYellow.into()),
            current_action_time_remaining: Some(-1_500_000),
            ..Default::default()
        }
    }

    #[test]
    fn a_packet() {
        let expected = Referee {
            arrival: ARRIVAL,
            sent: SourceTime::from_nanos(1_750_000_000_000_001_000),
            stage: Some(Stage::SecondHalf),
            command: Command::BallPlacement { team: TeamColor::Blue },
            command_counter: 12,
            command_time: SourceTime::from_nanos(1_749_999_990_000_000_000),
            next_command: Some(Command::FreeKick { team: TeamColor::Yellow }),
            designated_position: Some(Vec2::new(-1500.0, 250.5)),
            positive_half: Some(TeamColor::Blue),
            action_time_left: Some(-Duration::from_millis(1500)),
            goalkeepers: [RobotId::new(3), None],
            max_robots: [Some(10), None],
        };
        assert_eq!(referee(&packet(), ARRIVAL), Ok(expected));
    }

    #[test]
    fn what_is_not_sent_is_none() {
        let empty = wire::Referee {
            designated_position: None,
            blue_team_on_positive_half: None,
            next_command: None,
            current_action_time_remaining: None,
            ..packet()
        };
        let result = referee(&empty, ARRIVAL).unwrap();
        assert_eq!(result.next_command, None);
        assert_eq!(result.designated_position, None);
        assert_eq!(result.positive_half, None);
        assert_eq!(result.action_time_left, None);
        let yellow = wire::Referee { blue_team_on_positive_half: Some(false), ..empty };
        assert_eq!(referee(&yellow, ARRIVAL).unwrap().positive_half, Some(TeamColor::Yellow));
    }

    #[test]
    fn bad_optional_values_keep_the_command() {
        for bad in [f32::NAN, f32::INFINITY, 1e8] {
            let bad = wire::Referee {
                designated_position: Some(Point { x: 0.0, y: bad }),
                next_command: Some(99),
                current_action_time_remaining: Some(i64::MIN),
                yellow: TeamInfo { max_allowed_bots: Some(256), ..Default::default() },
                ..packet()
            };
            let result = referee(&bad, ARRIVAL).unwrap();
            assert_eq!(result.command, Command::BallPlacement { team: TeamColor::Blue });
            assert_eq!((result.designated_position, result.next_command), (None, None));
            assert_eq!((result.action_time_left, result.max_robots[0]), (None, None));
        }
    }

    #[test]
    fn bad_required_values_are_errors() {
        for bad in [
            wire::Referee { command: 18, ..packet() },
            wire::Referee { command: -1, ..packet() },
            wire::Referee { packet_timestamp: u64::MAX, ..packet() },
            wire::Referee { command_timestamp: i64::MAX as u64, ..packet() },
        ] {
            assert!(matches!(referee(&bad, ARRIVAL), Err(Error::Value(_))));
        }
    }

    #[test]
    fn an_unknown_stage_keeps_the_command() {
        let result = referee(&wire::Referee { stage: 14, ..packet() }, ARRIVAL).unwrap();
        assert_eq!((result.stage, result.command), (None, referee(&packet(), ARRIVAL).unwrap().command));
    }

    /// Our variants have the wire's names without the colour, so a mix-up shows in the text.
    #[test]
    fn every_command_and_stage() {
        for number in 0..18 {
            let name = wire::Command::try_from(number).unwrap().as_str_name().replace('_', "");
            let (name, team) = match (name.strip_suffix("YELLOW"), name.strip_suffix("BLUE")) {
                (Some(name), _) => (name, Some("Yellow")),
                (_, Some(name)) => (name, Some("Blue")),
                _ => (&name[..], None),
            };
            let name = name.trim_start_matches("IN").trim_start_matches("DIRECT").replace("FREE", "FREEKICK");
            let ours = format!("{:?}", command(number).unwrap());
            let expected = match team {
                Some(team) => format!("{name} {{ TEAM: {} }}", team.to_uppercase()),
                None => name,
            };
            assert_eq!(ours.to_uppercase(), expected);
        }
        for number in 0..14 {
            let name = wire::Stage::try_from(number).unwrap().as_str_name().replace('_', "");
            let ours = format!("{:?}", stage(number).unwrap()).to_uppercase();
            assert_eq!(ours, name.trim_start_matches("NORMAL"));
        }
    }
}
