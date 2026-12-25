//! Game controller referee messages.

pub use crate::generated::referee::*;
use crate::{Error, check};
pub use game_event::Event;
pub use referee::{Command, Point, Stage, TeamInfo};

/// Decodes a referee datagram.
///
/// An unknown command or stage is an error, so `command()` and `stage()` on the result are what was
/// sent. An unknown value in an optional field becomes `None`, as the protobuf specification asks.
/// Read `next_command` through the field: the `next_command()` accessor says HALT when there is
/// none. The contents of game events are not checked; an event type this code does not know leaves
/// `event` empty.
pub fn decode(buf: &[u8]) -> Result<Referee, Error> {
    let mut packet: Referee = check::decode(buf, &check::REFEREE)?;
    if !Command::is_valid(packet.command) {
        return Err(Error::Value("Referee.command"));
    }
    if !Stage::is_valid(packet.stage) {
        return Err(Error::Value("Referee.stage"));
    }
    packet.next_command = packet.next_command.filter(|&c| Command::is_valid(c));
    packet.match_type = packet.match_type.filter(|&m| MatchType::is_valid(m));
    for team in [&mut packet.yellow, &mut packet.blue] {
        team.hull_color = team.hull_color.filter(|&h| HullColor::is_valid(h));
    }
    Ok(packet)
}
