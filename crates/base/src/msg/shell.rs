//! What the shell records about its own part: what people told the stack, what went to the robots and
//! why, and which debug sites were switched.
//!
//! Only the data is here, for whoever reads a recording. How it is decided is up to `tyr`, whose
//! `streams` module says under which names it is recorded.

use crate::Record;
use crate::containers::FixedVec;
use crate::ids::{MAX_ROBOTS, TeamColor};
use crate::time::Timestamp;

use super::{CommandOwner, Commands, Manual};

/// What the emergency stop is at one moment, for a tick and for the recording. While it is set
/// every robot halts, whoever commands it.
#[derive(Record, Clone, Copy, Debug, Default, PartialEq)]
#[repr(C)]
pub struct StopLatch {
    pub stop: Option<Stop>,
}

#[derive(Record, Clone, Copy, Debug, Default, PartialEq)]
#[repr(C)]
pub struct Stop {
    /// The first one, since that says what went wrong.
    pub reason: StopReason,
    /// When it was set, or when a person last asked for it again. A re-arm names this time.
    pub time: Timestamp,
}

#[derive(Record, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum StopReason {
    /// A person pressed the button.
    #[default]
    Operator,
    /// Ticks kept panicking.
    Panics,
}

impl StopLatch {
    pub fn is_set(&self) -> bool {
        self.stop.is_some()
    }
}

/// What people have told the stack, as one tick of one team sees it.
#[derive(Record, Clone, Copy, Debug, Default, PartialEq)]
#[repr(C)]
pub struct Operator {
    pub manual: Manual,
    pub latch: StopLatch,
    /// The AI of this team is switched on. When it is not, it still carries out manual orders.
    pub run: bool,
}

impl Operator {
    /// Nobody interferes and the AI plays.
    pub fn playing(team: TeamColor) -> Self {
        Self { manual: Manual { team, ..Manual::default() }, latch: StopLatch::default(), run: true }
    }
}

/// The commands for the link, and why they are what they are.
///
/// This is what the arbiter decided and what is recorded. The check just before the commands are sent
/// (`check_at_link` and `hold_still` in `tyr::safety`) can still turn them into halts, and that is not
/// in here: replay has to get the same result from the recorded inputs. The recording shows such a halt
/// by its reason: a stop in the operator's input of the next tick, or a line in the debug log of the
/// tick when the housekeeping thread hangs.
#[derive(Record, Clone, Copy, Debug, Default, PartialEq)]
#[repr(C)]
pub struct Arbitrated {
    /// Has every robot id, so that a robot nobody thought of is told to halt. When a command
    /// of the AI is among them, the time is that of the AI's tick, so that the link counts
    /// their age from there.
    pub commands: Commands,
    /// By robot id.
    pub owners: [CommandOwner; MAX_ROBOTS],
    /// By robot id: why the robot halts although its owner did not ask for that.
    pub overruled: [Option<HaltCause>; MAX_ROBOTS],
}

#[derive(Record, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum HaltCause {
    /// The emergency stop is set.
    #[default]
    Stopped,
    /// The person who holds the robot has not been heard from.
    ManualTimeout,
    /// The referee says halt or went silent, or the AI has no referee. A robot on the bench
    /// also gets this when the world is stale, since the referee's state in it is too.
    Referee,
    /// Vision has nothing new.
    StaleWorld,
    /// The AI has not finished a tick.
    StaleCommands,
    /// The AI said nothing about this robot.
    NoCommand,
    /// The robot changed hands since the AI's tick, whose command was for the other owner.
    OwnerChanged,
    /// The person's order has a number that is not finite or far beyond what a robot can do.
    InvalidOrder,
    /// The team's AI is switched off and nobody holds the robot.
    Off,
}

/// The most debug sites that differ from how they are declared. More than the whole stack has; the
/// numbers come from outside, and each stays until it is taken back.
pub const MAX_SITES: usize = 4096;

/// One debug site (a log, plot or draw call) switched on or off against the default its code declares.
#[derive(Record, Clone, Copy, PartialEq, Eq, Debug, Default)]
#[repr(C)]
pub struct Override {
    /// The number that `record` gives the site.
    pub site: u32,
    pub enabled: bool,
}

/// All switched debug sites, from the time of the record until the next one. Any other site is as its
/// code declares it, and so is every site before the first record.
#[derive(Record, Clone, Copy, Debug, Default, PartialEq)]
#[repr(C)]
pub struct Sites {
    /// Each site once, in no particular order.
    pub switched: FixedVec<Override, MAX_SITES>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema::{layout_hash, to_bytes};

    /// Prevents: a harmless edit here makes the recordings of last week unreadable. Change a number
    /// only when that is meant.
    #[test]
    fn the_layouts_are_those_of_older_recordings() {
        fn check<T: Record>(hash: u64) {
            let now = layout_hash(T::DESC);
            assert_eq!(now, hash, "{}: {now:#018x}", T::DESC.name);
        }
        check::<StopLatch>(0x9059_a737_2867_1e98);
        check::<Stop>(0x23a9_7dfb_830d_0577);
        check::<StopReason>(0x3839_c1b9_6fe8_d58d);
        check::<Arbitrated>(0x7f90_f75c_4cd6_5862);
        check::<HaltCause>(0x247d_209d_e50a_ac9c);
        check::<Operator>(0x691c_aba9_4776_bc97);
        check::<Override>(0x1a9d_8074_ac86_37c3);
        check::<Sites>(0xc2a1_6613_5af4_477a);
    }

    #[test]
    fn a_full_set_of_sites_round_trips() {
        let site = |i| Override { site: u32::MAX - i, enabled: i % 2 == 0 };
        let sites = Sites { switched: (0..MAX_SITES as u32).map(site).collect() };
        assert!(sites.switched.is_full());
        assert_eq!(Sites::read(&to_bytes(&sites)), Some(sites));
        assert_eq!(Sites::SIZE, 4 + 5 * MAX_SITES);
    }
}
