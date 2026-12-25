//! What a session holds: the names under which the drivers write and replay reads.
//!
//! | Stream | Key | Time | Content |
//! |---|---|---|---|
//! | input, source [`Source::Vision`] | input number | arrival | datagram as received |
//! | input, source [`Source::Referee`] | input number | arrival | datagram as received |
//! | message `(Vision, no team, WorldFrame)` | [`WorldFrame::id`] | tick time | what perception published |
//! | message `(Shell, team, Operator)` | counts up | tick time | what people told the stack, as one team's tick saw it |
//! | message `(Shell, team, Feedback)` | counts up | tick time | what the robots reported, as one team's tick saw it |
//! | message `(Soccer, team, Commands)` | tick index | tick time | what the AI said, in the world frame |
//! | message `(Soccer, team, Roles)` | tick index | tick time | what the AI had each robot do, in the world frame |
//! | message `(Shell, team, Arbitrated)` | tick index | tick time | what goes to the link, in the world frame |
//! | message `(Shell, no team, Sites)` | counts up | when the threads were told | every debug site that is switched |
//! | tick `(Vision, no team)` | tick index | start | perception, with vision's debug items |
//! | tick `(Referee, no team)` | tick index | start | the same tick, with the referee's debug items |
//! | tick `(Soccer, team)` | tick index | start | one team's tick |
//! | message `(Vision, no team, vision::State)` | tick index | tick time | snapshot: what vision remembers after that tick |
//! | message `(Referee, no team, referee::State)` | tick index | tick time | the same of the referee |
//! | message `(Shell, no team, PerceptionMemory)` | tick index | tick time | the same of the shell; the last part |
//! | message `(Soccer, team, soccer::State)` | tick index | tick time | snapshot: what one team's AI remembers after that tick |
//! | message `(Shell, team, TeamMemory)` | tick index | tick time | the same of the shell; the last part |
//! | config schema, values, change | config version | when it took effect | see [`crate::session`] |
//!
//! - **Input numbers** come from one counter over both sources, in the order perception took the
//!   packets in. So the inputs of a tick are one range of numbers, and replay knows their order. A
//!   packet that does not decode is an input like any other.
//! - **[`Operator`] and [`Feedback`]** are recorded when they differ from the last one recorded for
//!   that team. The ranges `manual` and `feedback` of a tick record hold one number, that of the
//!   value the tick used, also when it was recorded long before.
//! - **The `world` of a perception tick** is the frame it published, and `None` when vision or the
//!   referee panicked.
//!   Of a team's tick it is the frame it used, and `None` before the first one.
//! - **A tick that panicked** says so in its record, for vision and the referee each in its own.
//! - **`Commands`** are missing for a tick in which the AI had no world, panicked, or was switched
//!   off with no order of a person to carry out. `Arbitrated` is there for every tick.
//! - **[`Roles`]** are there for the same ticks as `Commands`, unless the AI was a stand-in. No other
//!   crate needs the type: like every message it is described in the recording, with the names of the
//!   roles and of what is in them.
//! - **[`Sites`]** is recorded whenever the set changes, each time in full. So the newest record at a
//!   time says all, and none means that nothing is switched. A thread goes by it from its next tick
//!   on. Outputs do not depend on it, so replay neither reads nor copies it: in a session that replay
//!   records, every site is as declared.
//! - **Snapshots** are there so that replay can start in the middle. Perception and each team write
//!   one every [`SNAPSHOT_PERIOD`], at ticks of their own. A session that replay made from the middle of
//!   another begins with the ones that it started from, and with the worlds that were made before and are
//!   still needed. A team can have started before perception, and then its ticks and those worlds are older
//!   than the session. A
//!   module that is about to start afresh has no state, which the [`PerceptionMemory`] or [`TeamMemory`]
//!   says. The type of a state is that of the module that ran, so the stand-ins have others, and so may
//!   an AI that was loaded.
//! - **The configuration values** are recorded in full under every version, so replay needs no
//!   list of changes to know what a tick ran with. The changes are there for people.

use base::Record;
use base::msg::shell::{Arbitrated, Operator, Sites};
use base::msg::{Commands, Feedback, WorldFrame};
use base::time::Duration;
use record::recorder::Room;

use crate::modules::Roles;
use crate::pipeline::{PerceptionMemory, TeamMemory};

/// Which socket a packet came from. The numbers are in the recording.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum Source {
    Vision = 0,
    Referee = 1,
}

impl Source {
    pub const ALL: [Self; 2] = [Self::Vision, Self::Referee];
}

/// The most debug bytes of one tick of vision, and of the referee.
pub const PERCEPTION_DEBUG: usize = 32 << 10;
/// The most debug bytes of one tick of a team.
pub const TEAM_DEBUG: usize = 256 << 10;

/// How often the state goes into the recording, and so about the most that a replay from a moment has to
/// run before it gets there. A snapshot of everything is 215 kB, most of it vision's.
pub const SNAPSHOT_PERIOD: Duration = Duration::from_secs(2);

/// For the thread that perceives, 25 MB.
///
/// A step writes its packets, a world and two ticks. With a step per packet at 700 packets a
/// second (8 cameras at 80 Hz and the game controller), a stalled recorder costs debug items
/// after 180 ms, and from then on the ticks need this ring too, which is full after another
/// 250 ms or so. The slots hold any league packet in practice; UDP would allow four times as much,
/// and such a packet is played but counted as too large to record.
pub const PERCEPTION_ROOM: Room = Room {
    records: 1024,
    record_bytes: 16 << 10,
    debug: 256,
    debug_bytes: PERCEPTION_DEBUG,
    // Two snapshots.
    states: 6,
    state_bytes: largest([vision::State::SIZE, referee::State::SIZE, PerceptionMemory::SIZE]),
};

/// For the thread of one team, 17 MB.
///
/// A tick writes at most an operator, a feedback, two sets of commands, the roles and itself. At 100 Hz the
/// recorder may stall for 640 ms, both for the records and for the debug items; at 1000 Hz it is
/// a tenth of that.
pub const TEAM_ROOM: Room = Room {
    records: 320,
    record_bytes: TEAM_RECORD,
    debug: 64,
    debug_bytes: TEAM_DEBUG,
    states: 4,
    state_bytes: TEAM_STATE,
};

/// For the thread that owns the configuration. It must hold all values as text.
pub const CONFIG_ROOM: Room =
    Room { records: 8, record_bytes: 512 << 10, debug: 0, debug_bytes: 0, states: 0, state_bytes: 0 };

/// For the thread that owns the switched debug sites, 330 kB. It records them at most once per turn of
/// 5 ms, so the recorder may stall for 80 ms while somebody switches sites as fast as they can. After
/// that the newest set waits for the recorder.
pub const SITES_ROOM: Room =
    Room { records: 16, record_bytes: Sites::SIZE, debug: 0, debug_bytes: 0, states: 0, state_bytes: 0 };

/// For a driver that does everything on one thread and waits for the recorder, 28 MB. Half of it
/// has room for the packet, the steps and the configuration between two waits.
pub const HEADLESS_ROOM: Room = Room {
    records: 32,
    record_bytes: 512 << 10,
    debug: 32,
    debug_bytes: TEAM_DEBUG,
    states: 16,
    state_bytes: largest([PERCEPTION_ROOM.state_bytes, TEAM_STATE]),
};

const TEAM_RECORD: usize = largest([
    Operator::SIZE,
    Feedback::SIZE,
    Commands::SIZE,
    Roles::SIZE,
    Arbitrated::SIZE,
    // Descriptions of call sites go through the same slots.
    4096,
]);

/// Twice what the AI has now, for one that is loaded into the running stack and remembers more.
const TEAM_STATE: usize = largest([2 * soccer::State::SIZE, TeamMemory::SIZE]);

const _: () = assert!(WorldFrame::SIZE <= PERCEPTION_ROOM.record_bytes);

const fn largest<const N: usize>(sizes: [usize; N]) -> usize {
    let mut most = 0;
    let mut index = 0;
    while index < N {
        if sizes[index] > most {
            most = sizes[index];
        }
        index += 1;
    }
    most
}
