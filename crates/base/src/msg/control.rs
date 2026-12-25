//! What the GUI and other tools say to the running stack over the control socket, and what
//! it answers. Everything else the GUI knows comes from the recording, which it reads
//! itself: the socket carries only orders and the few facts an order needs an answer to.
//!
//! The socket is local TCP. A connection starts with [`MAGIC`] and [`VERSION`] from both
//! sides and then carries frames of fixed size, each one [`Request`] or [`Reply`] in its
//! [`Record`] encoding. `io::control` has the framing for both ends.

use crate::Record;
use crate::containers::FixedStr;
use crate::ids::TeamColor;
use crate::time::Timestamp;

use super::Manual;

/// Starts every connection, followed by [`VERSION`] as four little-endian bytes.
pub const MAGIC: [u8; 4] = *b"TYRC";

/// Changes whenever a frame's layout or meaning does. A side that reads another number
/// closes the connection.
pub const VERSION: u32 = 3;

/// Where the stack listens unless its config says otherwise. Loopback only.
pub const PORT: u16 = 5680;

/// Longest config path, such as `soccer.attacker.kick_speed`.
pub const PATH: usize = 120;

/// Longest config value, as TOML text.
pub const VALUE: usize = 360;

/// An order to the stack. Each is answered by one [`Reply`].
// A frame has one fixed size whatever it carries, so boxing the large variant gains nothing.
#[allow(clippy::large_enum_variant)]
#[derive(Record, Clone, Copy, Debug, Default, PartialEq)]
#[repr(u8)]
pub enum Request {
    /// Asks for a [`Reply::Status`] and changes nothing.
    #[default]
    Status,
    /// Stops every robot of every team until [`Request::Rearm`]. Wins over everything.
    Stop,
    /// Lifts the stop that was set at `stop`, whoever set it: the one in [`Status::stop`] that the
    /// person has seen. It is refused when another one is set by now, or none, so that it cannot undo
    /// a stop that came after the person decided. It is also refused when it waited in the stack's
    /// socket for longer than the manual timeout, because the stack hung: give it again.
    Rearm { stop: Timestamp },
    /// Which robots of one team a person holds, and what they are told to do. The stack
    /// stamps `manual.time` itself, with the earliest time at which it can have arrived. Send it at
    /// 20 Hz or more while any robot is held: when it stops coming, those robots halt.
    ///
    /// One connection at a time holds robots. While it does, and is heard, a `Manual` from another
    /// one is refused, whatever team it is for. The holder lets go with one that has no orders.
    ///
    /// A holder that falls silent makes room, but its robots stay halted: they go back to the AI only
    /// when somebody decides it. From then on another connection has to take over all of them, with a
    /// `Manual` for the same team that has an order for each and may have more, or to free all of them
    /// with [`Request::Release`]. Any other is refused, also one without orders. [`Status::held`] says
    /// which they are. The silent holder itself may go on with fewer, as before.
    ///
    /// One that would free a robot, and waited in the stack's socket for longer than the manual timeout
    /// because the stack hung, is refused like a late [`Request::Rearm`]: give it again.
    Manual { manual: Manual },
    /// Gives every robot that is held back to the AI, whoever held it. Refused while another connection
    /// holds them and is heard, and when it waited in the stack's socket like a late [`Request::Rearm`].
    Release,
    /// Starts or stops the AI of one team. A stopped team's robots halt, except those that a person
    /// holds: orders by hand are carried out either way. A start that waited in the stack's socket
    /// for longer than the manual timeout is refused, like a [`Request::Rearm`]; a stop never is.
    Team { team: TeamColor, run: bool },
    /// Applies a config value live, without saving it. `value` is TOML text.
    ConfigSet { path: FixedStr<PATH>, value: FixedStr<VALUE> },
    /// Takes the values at or below `path` back: with `to_default` to their defaults,
    /// otherwise to what the project file says. An empty path means every value. Live at
    /// once; a save then removes the keys from the files.
    ConfigReset { path: FixedStr<PATH>, to_default: bool },
    /// Drops the edits at or below `path` that were not saved. An empty path means all.
    ConfigRevert { path: FixedStr<PATH> },
    /// Writes the pending edits at or below `path`; an empty path means all. With
    /// `per_machine` every one goes to the user file, otherwise each goes to the file its
    /// value lives in.
    ConfigSave { path: FixedStr<PATH>, per_machine: bool },
    /// Switches one debug site (a log, plot or draw call) on or off, for every thread.
    /// `None` gives it back to the default its emitter declared.
    Site { id: u32, on: Option<bool> },
}

/// The stack's answer to one [`Request`].
#[derive(Record, Clone, Copy, Debug, Default, PartialEq)]
#[repr(u8)]
pub enum Reply {
    #[default]
    Done,
    Status {
        status: Status,
    },
    /// The request was not carried out, and why, for a person to read.
    Refused {
        why: FixedStr<REASON>,
    },
}

/// Longest reason in a [`Reply::Refused`].
pub const REASON: usize = 240;

/// Longest path of a session directory in [`Status`].
pub const SESSION: usize = 256;

/// The facts a tool needs before it can read the rest from the recording.
#[derive(Record, Clone, Copy, Debug, Default, PartialEq)]
#[repr(C)]
pub struct Status {
    pub time: Timestamp,
    /// The directory of the recording being written. Empty when the run is not recorded.
    pub session: FixedStr<SESSION>,
    /// When the stop that is set was set, or last asked for again by a person. `None` when none is
    /// set. [`Request::Rearm`] names it.
    pub stop: Option<Timestamp>,
    /// Whether each team's AI runs. Indexed by [`TeamColor::index`].
    pub teams: [bool; 2],
    /// The team of the robots in `held`. Means nothing when there are none.
    pub held_team: TeamColor,
    /// The robots that the last accepted [`Request::Manual`] has orders for, one bit for each id. They
    /// stay in it, halted, when their holder is gone, until a [`Request::Release`].
    pub held: u16,
    pub holder: Holder,
    /// Counts up with every change of the config the modules see.
    pub config_version: u64,
    /// How many edits wait for a save.
    pub config_pending: u32,
}

/// Who holds the robots in [`Status::held`], as seen by the connection that asks.
#[derive(Record, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum Holder {
    /// No robot is held.
    #[default]
    Nobody,
    /// The connection that asks.
    You,
    /// Another connection, which is still heard.
    Other,
    /// Nothing was heard from the holder for longer than the manual timeout, so the robots halt. The
    /// connection that asks can be that holder itself.
    Gone,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema::to_bytes;

    #[test]
    fn frames_round_trip() {
        let mut path = FixedStr::<PATH>::new();
        assert!(path.push_str("shell.safety.world_timeout"));
        let mut value = FixedStr::<VALUE>::new();
        assert!(value.push_str("\"150ms\""));
        for request in [
            Request::Status,
            Request::Stop,
            Request::Rearm { stop: Timestamp::from_nanos(5) },
            Request::Manual { manual: Manual { team: TeamColor::Blue, ..Manual::default() } },
            Request::Release,
            Request::Team { team: TeamColor::Yellow, run: true },
            Request::ConfigSet { path, value },
            Request::ConfigReset { path, to_default: true },
            Request::ConfigRevert { path: FixedStr::new() },
            Request::ConfigSave { path, per_machine: true },
            Request::Site { id: 7, on: Some(false) },
            Request::Site { id: 7, on: None },
        ] {
            assert_eq!(Request::read(&to_bytes(&request)), Some(request));
        }
        let stop = Some(Timestamp::from_nanos(7));
        let status = Status { stop, teams: [true, false], config_version: 9, ..Status::default() };
        for reply in [Reply::Done, Reply::Status { status }, Reply::Refused { why: FixedStr::new() }] {
            assert_eq!(Reply::read(&to_bytes(&reply)), Some(reply));
        }
        for holder in [Holder::Nobody, Holder::You, Holder::Other, Holder::Gone] {
            let status = Status { held_team: TeamColor::Blue, held: 0x8024, holder, ..status };
            let reply = Reply::Status { status };
            assert_eq!(Reply::read(&to_bytes(&reply)), Some(reply));
        }
    }

    /// The size of a frame is part of the protocol: whoever changes it has to raise [`VERSION`].
    #[test]
    fn a_change_of_the_frames_is_noticed() {
        assert_eq!((VERSION, Request::SIZE, Reply::SIZE), (3, 540, 294));
    }
}
