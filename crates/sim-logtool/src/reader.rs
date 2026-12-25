//! Decodes the messages of a game log.

use std::path::Path;

use anyhow::{Context, Result};
use io::gamelog::{self, LogFile, MessageType};
use proto::Message;
use proto::referee::Referee;
use proto::tracker::TrackerWrapperPacket;
use proto::vision::WrapperPacket;

/// One decoded message.
#[derive(Debug, Clone)]
pub(crate) enum Record {
    /// Detection and/or geometry.
    Vision(WrapperPacket),
    Referee(Referee),
    /// From an autoref or a team's ball tracker.
    Tracker(TrackerWrapperPacket),
    /// The pre-2014 vision protocol, an unknown type, or a message that did not decode.
    Other,
}

#[derive(Debug, Clone)]
pub(crate) struct Entry {
    /// Receive time [ns] as written by the logger (wall clock).
    pub(crate) time_ns: i64,
    pub(crate) record: Record,
}

/// Reads one log file, keeping only the current message in memory.
pub(crate) struct LogReader {
    input: gamelog::Reader<LogFile>,
    /// Messages read so far. Blank messages and the index are not among them.
    pub(crate) count: u64,
    pub(crate) decode_errors: u64,
}

impl LogReader {
    pub(crate) fn open(path: &Path) -> Result<Self> {
        let input = gamelog::open(path).with_context(|| format!("open {}", path.display()))?;
        Ok(Self { input, count: 0, decode_errors: 0 })
    }

    /// Read the next message; `Ok(None)` at end of file.
    pub(crate) fn next_entry(&mut self) -> Result<Option<Entry>> {
        let Some(message) =
            self.input.next().with_context(|| format!("read the message after {}", self.count))?
        else {
            return Ok(None);
        };
        self.count += 1;
        let record = match message.kind {
            MessageType::Vision => proto::vision::decode(message.bytes).ok().map(Record::Vision),
            MessageType::Referee => proto::referee::decode(message.bytes).ok().map(Record::Referee),
            // `proto` has no decoder that checks the required fields of tracker packets, so one
            // that lacks some reads as zeros.
            MessageType::Tracker => TrackerWrapperPacket::decode(message.bytes).ok().map(Record::Tracker),
            MessageType::Vision2010 | MessageType::Other(_) => Some(Record::Other),
        };
        let record = record.unwrap_or_else(|| {
            self.decode_errors += 1;
            Record::Other
        });
        Ok(Some(Entry { time_ns: message.time.as_nanos(), record }))
    }
}
