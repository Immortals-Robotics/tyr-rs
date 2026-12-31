//! The session format and its writer.
//!
//! A session is a directory on a local disk:
//!
//! ```text
//! 000000.pack  000001.pack  000002.seg   the records, in order
//! lock                                   empty; the writer holds an exclusive file lock on it
//! ```
//!
//! Each segment is created as a plain `.seg` at its full size, mapped once by the writer and only
//! ever written through that mapping. Once it is full a thread writes it again as a packed
//! `.pack` and then deletes the plain one, see [`Writer::pack`]. While both are there they hold
//! the same. All numbers are little-endian.
//!
//! ```text
//! segment header, 64 bytes
//!    0  [u8; 8]  "TYRREC\r\n"
//!    8  u32      format version
//!   12  u32      number of this segment, from 0
//!   16  u64      when the session was created, Unix ns; the same in every segment
//!   24  u32      size of the segment in bytes
//!   28  u32      R, capacity of the row table
//!   32  u64      number of this segment's first record within the session
//!   40  u64      rows committed so far          (atomic)
//!   48  u64      0 appending, 1 sealed: the next segment exists, 2 closed   (atomic)
//!   56  u32      0 plain, 1 packed with LZ4
//!   60  u32      B, number of blocks of a packed segment
//!
//! row table, R rows of 32 bytes, one per record
//!    0  i64      timestamp, ns
//!    8  u64      key, see below
//!   16  u32      offset of the payload from the start of the segment, a multiple of 8
//!   20  u32      length of the payload in bytes
//!   24  u8       kind
//!   25  u8       source: the module, or the socket of an input
//!   26  u8       team: 0 yellow, 1 blue, 255 none
//!   27  u8       flags of a tick: bit 0, its debug bytes were dropped; bit 1, some of its
//!                debug items did not fit in the buffer they were emitted into; bit 2, it
//!                panicked
//!   28  u32      type number of a message
//!
//! payloads, back to back, padded to 8 bytes
//! ```
//!
//! A packed segment has the same header, with R the number of rows there are, and the same rows.
//! Their offsets still count from the start of the plain segment. After the rows comes, instead
//! of the payloads:
//!
//! ```text
//! block table, B entries of 16 bytes, in the order of the payloads
//!    0  u32      offset of the block's first payload in the plain segment
//!    4  u32      length of the block in the plain segment
//!    8  u32      offset of the packed block from the start of this file
//!   12  u32      its length; the same as at 4 when the block is stored as it is
//!
//! blocks, in the LZ4 block format
//! ```
//!
//! A payload is never in two blocks, and a block ends with the first one that brings it to 256 KB,
//! so one record costs the unpacking of that much. The first payload has a block of its own.
//! Lookups go by the rows and unpack nothing.
//!
//! ```text
//! kind             key                      payload
//! 1 session        0                        which build wrote it, UTF-8; always record 0
//! 2 type           layout hash              the type's schema, see `schema`
//! 3 config schema  config version           bytes defined by the config side
//! 4 config values  config version           TOML text
//! 5 config change  version it leads to      bytes defined by the config side
//! 6 input          sequence number          the packet as received
//! 7 message        sequence number          `Record` encoding of the row's type
//! 8 tick           tick index               `TickRecord`, then the debug items, see `item`
//! 9 sites          tick index               descriptions of call sites, see `item`
//! ```
//!
//! The `TickRecord` of a tick, 125 bytes. An option is a byte, 0 or 1, and then the value,
//! which is zero when there is none. A range is its start and its end, which is not in it.
//!
//! ```text
//!    0  i64          end, ns
//!    8  i64          time the module was given, ns
//!   16  i64          step the module was given, ns
//!   24  option i64   arrival of the newest packet in its world, ns
//!   33  option i64   arrival of the newest camera frame in its world, ns
//!   42  option i64   when that world was published, ns
//!   51  option i64   when its commands were sent, ns
//!   60  option u64   sequence number of its world
//!   69  range of u64 sequence numbers of the inputs, over all sockets
//!   85  range of u64 sequence numbers of the feedback
//!  101  range of u64 sequence numbers of the manual input
//!  117  u64          config version
//! ```
//!
//! The rows are the record headers. Keeping them together instead of in front of each
//! payload makes them the index as well: a reader finds any record from 32 bytes per
//! record, without touching the payloads.
//!
//! **Commit.** The writer stores payload and row, then the row count with release ordering.
//! A reader loads the count and never looks past it, so it cannot see half a record, and a
//! writer that dies leaves everything up to its last commit.
//!
//! **Streams.** Records with the same kind, source, team and type form a stream. The writer
//! must give the records of one stream rising timestamps and keys; the reader finds
//! records by binary search on them. Between streams, timestamps are only roughly in order,
//! because a tick is written when it ends and carries the time it started.
//!
//! **Sites.** Debug items refer to call sites that the sites records describe. There is no
//! order between the two; a reader collects all descriptions first.
//!
//! **Open or closed.** State 2 in the last segment says the session was closed. If it is not
//! there and the lock is held, the session is live; if the lock is free, its writer died.
//! The operating system releases the lock with the process, so a crash cannot leave a
//! session looking live.
//!
//! The magic, the version and the creation time keep their place in every future version,
//! so sessions of any version can be listed and pruned.

use std::fs::{self, File};
use std::io;
use std::ops::Range;
use std::path::{Path, PathBuf};

use base::ids::TeamColor;
use base::schema::{Record, TypeDesc, layout_hash};
use base::time::{Duration, Timestamp};

use crate::pack::Packer;
use crate::schema;
use crate::segment::{self, Header, Row, SegmentWriter};

/// The version of the session format that this build writes. [`can_read`] says which it reads.
///
/// It goes up when a build that knows only the old number would misread a session: the layout of
/// segments, rows or records changes, or what a field means. A message type that changes needs
/// none, because a session describes its types. Compare it with [`crate::sessions::Session::version`].
pub const FORMAT_VERSION: u32 = 3;

/// Version 2 had no packed segments, and its plain ones are the same.
const OLDEST_VERSION: u32 = 2;

/// Whether this build reads sessions of that format version.
pub fn can_read(version: u32) -> bool {
    (OLDEST_VERSION..=FORMAT_VERSION).contains(&version)
}

#[derive(Debug)]
pub enum Error {
    Io(io::Error),
    /// No segment with our header.
    NotASession,
    /// Written in this format version, which this build does not read.
    Version(u32),
    /// The part that does not make sense.
    Corrupt(&'static str),
    /// A payload of this many bytes does not fit in a segment.
    TooLarge(usize),
    /// The recorded type has another layout than the Rust type asked for.
    Layout,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(error) => write!(f, "{error}"),
            Self::NotASession => write!(f, "not a recorded session"),
            Self::Version(version) => {
                write!(
                    f,
                    "session format version {version}, this build reads {OLDEST_VERSION} to {FORMAT_VERSION}"
                )
            }
            Self::Corrupt(what) => write!(f, "corrupt session: {what}"),
            Self::TooLarge(bytes) => write!(f, "a record of {bytes} bytes does not fit in a segment"),
            Self::Layout => write!(f, "the recorded type has a different layout"),
        }
    }
}

impl std::error::Error for Error {}

impl From<io::Error> for Error {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// What a record is. The values are those in the file.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum Kind {
    Session = 1,
    Type = 2,
    ConfigSchema = 3,
    ConfigValues = 4,
    ConfigChange = 5,
    Input = 6,
    Message = 7,
    Tick = 8,
    Sites = 9,
}

impl Kind {
    pub(crate) fn from_u8(value: u8) -> Option<Self> {
        Some(match value {
            1 => Self::Session,
            2 => Self::Type,
            3 => Self::ConfigSchema,
            4 => Self::ConfigValues,
            5 => Self::ConfigChange,
            6 => Self::Input,
            7 => Self::Message,
            8 => Self::Tick,
            9 => Self::Sites,
            _ => return None,
        })
    }
}

/// Which of the three config records.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ConfigPart {
    Schema,
    Values,
    Change,
}

impl ConfigPart {
    pub(crate) fn kind(self) -> Kind {
        match self {
            Self::Schema => Kind::ConfigSchema,
            Self::Values => Kind::ConfigValues,
            Self::Change => Kind::ConfigChange,
        }
    }
}

/// One tick of one module: when it ran and exactly what it consumed, so that replay can run
/// it again. The sequence numbers are the keys the consumed records were written with.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct TickRecord {
    pub module: u8,
    pub team: Option<TeamColor>,
    pub index: u64,
    /// When the tick started on the stack's clock. The record is filed under this time.
    pub start: Timestamp,
    pub end: Timestamp,
    /// The time and step the module was given.
    pub time: Timestamp,
    pub dt: Duration,
    /// Arrival of the newest packet in the world this tick used.
    pub packet_arrival: Option<Timestamp>,
    /// The same of the newest camera frame: a packet can also be the game controller's, or have
    /// no detections.
    pub frame_arrival: Option<Timestamp>,
    pub world_published: Option<Timestamp>,
    pub commands_sent: Option<Timestamp>,
    /// Sequence number of the world frame, `None` when the tick ran without one.
    pub world: Option<u64>,
    /// The packets a perception tick consumed. Empty for other ticks.
    pub inputs: Range<u64>,
    pub feedback: Range<u64>,
    pub manual: Range<u64>,
    pub config_version: u64,
    /// The module panicked in this tick, so what it would have made is not there.
    pub panicked: bool,
}

/// Bytes of a [`TickRecord`] in a payload. Module, team, index, start and `panicked` are in the
/// row.
pub(crate) const TICK_BYTES: usize = 3 * 8 + 5 * 9 + 7 * 8;

impl TickRecord {
    pub(crate) fn encode(&self) -> [u8; TICK_BYTES] {
        fn put<T: Record>(rest: &mut &mut [u8], value: T) {
            let (field, tail) = std::mem::take(rest).split_at_mut(T::SIZE);
            value.write(field);
            *rest = tail;
        }
        let mut out = [0; TICK_BYTES];
        let rest = &mut &mut out[..];
        put(rest, self.end);
        put(rest, self.time);
        put(rest, self.dt);
        put(rest, self.packet_arrival);
        put(rest, self.frame_arrival);
        put(rest, self.world_published);
        put(rest, self.commands_sent);
        put(rest, self.world);
        put(rest, self.inputs.start);
        put(rest, self.inputs.end);
        put(rest, self.feedback.start);
        put(rest, self.feedback.end);
        put(rest, self.manual.start);
        put(rest, self.manual.end);
        put(rest, self.config_version);
        out
    }

    /// `bytes` is the payload up to the debug bytes.
    pub(crate) fn decode(row: &Row, team: Option<TeamColor>, mut bytes: &[u8]) -> Option<Self> {
        fn take<T: Record>(rest: &mut &[u8]) -> Option<T> {
            let (field, tail) = rest.split_at_checked(T::SIZE)?;
            *rest = tail;
            T::read(field)
        }
        let rest = &mut bytes;
        // Fields are evaluated in the order written, which is the order in the file.
        Some(Self {
            module: row.source,
            team,
            index: row.key,
            start: Timestamp::from_nanos(row.time),
            end: take(rest)?,
            time: take(rest)?,
            dt: take(rest)?,
            packet_arrival: take(rest)?,
            frame_arrival: take(rest)?,
            world_published: take(rest)?,
            commands_sent: take(rest)?,
            world: take(rest)?,
            inputs: take(rest)?..take(rest)?,
            feedback: take(rest)?..take(rest)?,
            manual: take(rest)?..take(rest)?,
            config_version: take(rest)?,
            panicked: row.flags & FLAG_PANICKED != 0,
        })
    }
}

/// Everything in a row but the location of the payload.
#[derive(Clone, Copy)]
pub(crate) struct Head {
    pub(crate) kind: Kind,
    pub(crate) source: u8,
    pub(crate) team: Option<TeamColor>,
    pub(crate) time: Timestamp,
    pub(crate) key: u64,
    pub(crate) flags: u8,
}

/// A tick whose debug bytes were dropped.
pub(crate) const FLAG_DEBUG_LOST: u8 = 1;
/// A tick that emitted more than its buffer holds.
pub(crate) const FLAG_DEBUG_CUT: u8 = 2;
/// [`TickRecord::panicked`].
pub(crate) const FLAG_PANICKED: u8 = 4;
pub(crate) const NO_TEAM: u8 = 255;

impl Head {
    pub(crate) fn new(kind: Kind, time: Timestamp, key: u64) -> Self {
        Self { kind, source: 0, team: None, time, key, flags: 0 }
    }

    /// For the record of a tick. `flags` are those that `tick` does not say.
    pub(crate) fn of_tick(tick: &TickRecord, flags: u8) -> Self {
        let flags = if tick.panicked { flags | FLAG_PANICKED } else { flags };
        Self { kind: Kind::Tick, flags, ..Self::of_sites(tick) }
    }

    /// For the sites that a tick described.
    pub(crate) fn of_sites(tick: &TickRecord) -> Self {
        Self { source: tick.module, team: tick.team, ..Self::new(Kind::Sites, tick.start, tick.index) }
    }
}

/// The fixed size of every segment of a session.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SegmentSize {
    pub bytes: u32,
    /// Records per segment, at 32 bytes each out of `bytes`.
    pub rows: u32,
}

/// About six seconds of a match with full debug drawing.
impl Default for SegmentSize {
    fn default() -> Self {
        Self { bytes: 64 << 20, rows: 32 << 10 }
    }
}

struct KnownType {
    /// Address of the description. Hashing one walks all of it, so a type is recognised by
    /// address first. It can have several: after a hot reload, for one.
    desc: usize,
    hash: u64,
    number: u32,
}

/// The one writer of a session. Real-time threads use a [`crate::recorder::Producer`].
///
/// Dropping it without [`Self::close`] leaves the session looking like its writer crashed.
pub struct Writer {
    dir: PathBuf,
    size: SegmentSize,
    created: u64,
    segment: SegmentWriter,
    segment_number: u32,
    records: u64,
    types: Vec<KnownType>,
    /// Before the lock, so that it is done when the lock goes.
    packer: Option<Packer>,
    /// Held for as long as the session is live.
    _lock: File,
}

impl Writer {
    /// Starts a session in the new directory `dir`, which must not exist yet. `created` is the
    /// Unix time now, by which sessions are listed and pruned; `started` is the first timestamp
    /// on the stack's clock, which in a replay or a simulation is another one. `build` says
    /// which build writes it.
    pub fn create(
        dir: &Path,
        created: Timestamp,
        started: Timestamp,
        build: &str,
        size: SegmentSize,
    ) -> Result<Self, Error> {
        if segment::payload_start(size.rows) + build.len() > size.bytes as usize || size.rows == 0 {
            return Err(Error::TooLarge(build.len()));
        }
        if let Some(parent) = dir.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::create_dir(dir)?;
        match Self::create_in(dir, created.as_nanos() as u64, size) {
            Ok(mut writer) => {
                writer.append(Head::new(Kind::Session, started, 0), 0, &[build.as_bytes()])?;
                Ok(writer)
            }
            Err(error) => {
                // Do not leave an empty session behind; the first error is the one to report.
                let _ = fs::remove_file(dir.join(LOCK_FILE));
                let _ = fs::remove_dir(dir);
                Err(error)
            }
        }
    }

    fn create_in(dir: &Path, created: u64, size: SegmentSize) -> Result<Self, Error> {
        // Locked before the first segment exists, so nobody sees a session without a writer.
        let lock = File::create_new(dir.join(LOCK_FILE))?;
        lock.lock()?;
        let segment = SegmentWriter::create(dir, &header(size, created, 0, 0))?;
        Ok(Self {
            dir: dir.to_path_buf(),
            size,
            created,
            segment,
            segment_number: 0,
            records: 0,
            types: Vec::new(),
            packer: None,
            _lock: lock,
        })
    }

    /// From now on, segments are packed when they are done, on a thread that first runs `setup`:
    /// the place to lower its priority. Without this call they all stay plain.
    pub fn pack(&mut self, setup: fn()) -> Result<(), Error> {
        self.packer = Some(Packer::start(&self.dir, setup)?);
        Ok(())
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The largest payload a record can have.
    pub fn max_payload(&self) -> usize {
        self.size.bytes as usize - segment::payload_start(self.size.rows)
    }

    pub fn config(
        &mut self,
        part: ConfigPart,
        version: u64,
        time: Timestamp,
        bytes: &[u8],
    ) -> Result<(), Error> {
        self.append(Head::new(part.kind(), time, version), 0, &[bytes])
    }

    /// A packet as received from socket `source`.
    pub fn input(&mut self, source: u8, sequence: u64, time: Timestamp, packet: &[u8]) -> Result<(), Error> {
        self.append(Head { source, ..Head::new(Kind::Input, time, sequence) }, 0, &[packet])
    }

    pub fn message<T: Record>(
        &mut self,
        module: u8,
        team: Option<TeamColor>,
        sequence: u64,
        time: Timestamp,
        value: &T,
    ) -> Result<(), Error> {
        let head = Head { source: module, team, ..Head::new(Kind::Message, time, sequence) };
        self.encoded(head, T::DESC, &base::schema::to_bytes(value))
    }

    /// `debug` is the tick's items, [`crate::buffer::Buffer::as_bytes`]. What describes their
    /// call sites goes to [`Self::sites`].
    pub fn tick(&mut self, tick: &TickRecord, debug: &[u8]) -> Result<(), Error> {
        self.append(Head::of_tick(tick, 0), 0, &[&tick.encode(), debug])
    }

    /// The call sites described during `tick`, [`crate::buffer::Buffer::sites`].
    pub fn sites(&mut self, tick: &TickRecord, sites: &[u8]) -> Result<(), Error> {
        self.append(Head::of_sites(tick), 0, &[sites])
    }

    /// A message that is already encoded. The first one of a type writes the type before it.
    pub(crate) fn encoded(&mut self, head: Head, desc: &'static TypeDesc, bytes: &[u8]) -> Result<(), Error> {
        let address = std::ptr::from_ref(desc) as usize;
        let number = match self.types.iter().find(|known| known.desc == address) {
            Some(known) => known.number,
            None => {
                let hash = layout_hash(desc);
                let number = match self.types.iter().find(|known| known.hash == hash) {
                    Some(known) => known.number,
                    None => {
                        let number = self.types.iter().map(|known| known.number + 1).max().unwrap_or(0);
                        self.append(
                            Head::new(Kind::Type, head.time, hash),
                            number,
                            &[&schema::describe(desc)],
                        )?;
                        number
                    }
                };
                self.types.push(KnownType { desc: address, hash, number });
                number
            }
        };
        self.append(head, number, &[bytes])
    }

    pub(crate) fn append(&mut self, head: Head, ty: u32, parts: &[&[u8]]) -> Result<(), Error> {
        let len = parts.iter().map(|part| part.len()).sum();
        if !self.segment.fits(len) {
            if len > self.max_payload() {
                return Err(Error::TooLarge(len));
            }
            let number = self.segment_number + 1;
            let next =
                SegmentWriter::create(&self.dir, &header(self.size, self.created, number, self.records))?;
            // Sealed only now that the next one is there for a reader to open.
            self.segment.finish(segment::SEALED);
            self.segment = next;
            if let Some(packer) = &self.packer {
                packer.push(self.segment_number);
            }
            self.segment_number = number;
        }
        let row = Row {
            time: head.time.as_nanos(),
            key: head.key,
            offset: 0,
            len: 0,
            kind: head.kind as u8,
            source: head.source,
            team: head.team.map_or(NO_TEAM, |team| team as u8),
            flags: head.flags,
            ty,
        };
        self.segment.push(row, parts);
        self.records += 1;
        Ok(())
    }

    /// Marks the session as ended, and waits until its segments are packed if they are to be.
    /// Returns how many could not be and stay plain, which costs only space.
    pub fn close(self) -> usize {
        let Self { mut segment, segment_number, packer, _lock, .. } = self;
        segment.finish(segment::CLOSED);
        drop(segment);
        packer.map_or(0, |packer| {
            packer.push(segment_number);
            packer.finish(segment_number + 1)
        })
    }
}

fn header(size: SegmentSize, created: u64, segment: u32, first: u64) -> Header {
    Header { version: FORMAT_VERSION, segment, created, bytes: size.bytes, row_cap: size.rows, first }
}

pub(crate) const LOCK_FILE: &str = "lock";

/// Whether a writer is alive. A session copied without its lock file has none.
pub(crate) fn has_writer(dir: &Path) -> bool {
    match File::open(dir.join(LOCK_FILE)) {
        // Any other failure, here or to take the lock, counts as held: wrong only in the safe
        // direction.
        Err(error) => error.kind() != io::ErrorKind::NotFound,
        Ok(lock) => lock.try_lock_shared().is_err(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tick_has_the_documented_layout() {
        let tick = TickRecord { inputs: 17..20, feedback: 5..9, config_version: 6, ..TickRecord::default() };
        let bytes = tick.encode();
        assert_eq!(bytes.len(), 125);
        assert_eq!((bytes[69], bytes[77], bytes[85], bytes[93], bytes[117]), (17, 20, 5, 9, 6));
    }

    #[test]
    fn tick_record_round_trips() {
        let tick = TickRecord {
            module: 3,
            team: Some(TeamColor::Blue),
            index: 77,
            start: Timestamp::from_nanos(1_000),
            end: Timestamp::from_nanos(2_000),
            time: Timestamp::from_nanos(900),
            dt: Duration::from_millis(10),
            packet_arrival: Some(Timestamp::from_nanos(500)),
            frame_arrival: Some(Timestamp::from_nanos(400)),
            world_published: None,
            commands_sent: Some(Timestamp::from_nanos(1_900)),
            world: Some(41),
            inputs: 17..20,
            feedback: 5..9,
            manual: 2..2,
            config_version: 6,
            panicked: true,
        };
        let flags = Head::of_tick(&tick, FLAG_DEBUG_CUT).flags;
        assert_eq!(flags, 0b110, "as documented");
        assert_eq!(Head::of_sites(&tick).flags, 0, "they are flags of a tick");
        let row = Row { time: 1_000, key: 77, offset: 0, len: 0, kind: 8, source: 3, team: 1, flags, ty: 0 };
        let bytes = tick.encode();
        let fine = Row { flags: flags & !FLAG_PANICKED, ..row };
        assert_eq!(
            TickRecord::decode(&fine, tick.team, &bytes),
            Some(TickRecord { panicked: false, ..tick.clone() })
        );
        assert_eq!(TickRecord::decode(&row, tick.team, &bytes), Some(tick));
        assert_eq!(TickRecord::decode(&row, None, &bytes[..TICK_BYTES - 1]), None);
        let mut bad = bytes;
        bad[24] = 2;
        assert_eq!(TickRecord::decode(&row, None, &bad), None, "an Option tag of 2");
    }
}
