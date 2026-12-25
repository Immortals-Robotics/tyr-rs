//! Game controller referee messages.

pub use crate::generated::referee::*;
use crate::{Error, check};
pub use game_event::Event;
pub use referee::{Command, Point, Stage, TeamInfo};

/// Decodes a referee datagram.
///
/// The caller must treat "referee packets arrive but do not decode" as a reason to halt. A rejected
/// packet may have been a HALT, and until one decodes the robots would follow the last command.
///
/// An unknown command is an error, so `command()` on the result is what was sent. An unknown stage
/// is not, because the command is still good: read it with `Stage::try_from(packet.stage)` and take
/// a failure as "unknown stage". The `stage()` accessor says `NormalFirstHalfPre` then. An unknown
/// value in an optional field becomes `None`, as the protobuf specification asks. Read
/// `next_command` through the field: the `next_command()` accessor says HALT when there is none.
///
/// Game events are not checked for missing fields or unknown values; an event type this code does
/// not know leaves `event` empty. Malformed bytes still reject the packet wherever they are, also a
/// string in a game event or a team name that is not UTF-8.
pub fn decode(buf: &[u8]) -> Result<Referee, Error> {
    let mut packet: Referee = check::decode(buf, &check::REFEREE)?;
    if !Command::is_valid(packet.command) {
        return Err(Error::Value("Referee.command"));
    }
    packet.next_command = packet.next_command.filter(|&c| Command::is_valid(c));
    packet.match_type = packet.match_type.filter(|&m| MatchType::is_valid(m));
    for team in [&mut packet.yellow, &mut packet.blue] {
        team.hull_color = team.hull_color.filter(|&h| HullColor::is_valid(h));
    }
    Ok(packet)
}
