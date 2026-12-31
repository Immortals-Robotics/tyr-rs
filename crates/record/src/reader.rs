//! Reading a session, finished or still being written, from any process.
//!
//! [`Reader::poll`] picks up what was committed since the last call; between two calls the
//! session a reader shows does not change, so a GUI polls once per frame.
//!
//! Records are numbered from 0 in the order they were written. A reader keeps, in memory,
//! the record numbers of each stream (8 bytes per record) and the highest timestamp seen
//! before every 64th record. Opening costs one pass over the row tables, 32 bytes per
//! record, and the payloads of the few that describe types and call sites. After that every
//! lookup is a binary search in memory plus a few rows: nothing reads the payloads it passes
//! over.
//!
//! A payload in a packed segment is unpacked when it is asked for, together with its neighbours,
//! and stays in memory until [`Reader::poll`] or [`Reader::trim`]. So whoever goes through a long
//! session calls one of the two now and then.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use base::ids::TeamColor;
use base::schema::{Record, layout_hash};
use base::time::Timestamp;

use crate::item::Sites;
use crate::pack::{self, Cache};
use crate::schema::{Schema, Value};
use crate::segment::{self, Row, SegmentReader};
use crate::store::{
    ConfigPart, Error, FLAG_DEBUG_CUT, FLAG_DEBUG_LOST, Kind, NO_TEAM, TICK_BYTES, TickRecord, has_writer,
};

/// Records between two entries of the time index.
const TIME_STEP: u64 = 64;

pub struct Reader {
    dir: PathBuf,
    segments: Vec<SegmentReader>,
    /// The first segment that may still be mapped as its plain file.
    plain: usize,
    cache: Cache,
    /// Records seen by the last poll.
    records: u64,
    build: String,
    started: Timestamp,
    types: Vec<RecordedType>,
    sites: Sites,
    streams: Vec<Stream>,
    /// Entry `i` is the highest timestamp among the first `i * TIME_STEP` records.
    times: Vec<Timestamp>,
    newest: Timestamp,
    corrupt: u64,
    broken: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum State {
    /// The writer is running, or there are records left to poll.
    Live,
    /// Ended normally.
    Closed,
    /// The writer died. Everything it committed is here.
    Crashed,
    /// A later segment is missing or corrupt; [`Reader::poll`] says how. The records before
    /// it are readable.
    Damaged,
}

/// A message type of the session.
pub struct RecordedType {
    /// The number rows refer to it by.
    pub number: u32,
    pub layout_hash: u64,
    pub schema: Schema,
    /// Address of the last Rust type description found to have this layout. Hashing one walks
    /// all of it, 4 us for a world frame, so it is not done for every message.
    known: AtomicUsize,
}

impl RecordedType {
    fn is_known<T: Record>(&self) -> bool {
        self.known.load(Ordering::Relaxed) == std::ptr::from_ref(T::DESC).addr()
    }

    /// Whether `T`, whose layout hash is `hash`, has this layout.
    fn has_layout<T: Record>(&self, hash: u64) -> bool {
        let same = self.layout_hash == hash;
        if same {
            self.known.store(std::ptr::from_ref(T::DESC).addr(), Ordering::Relaxed);
        }
        same
    }
}

/// What makes up one stream: records of which times and keys rise.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct StreamId {
    pub kind: Kind,
    /// The module, or the socket of an input.
    pub source: u8,
    pub team: Option<TeamColor>,
    /// [`RecordedType::number`] of a message, 0 for the rest.
    pub ty: u32,
}

impl StreamId {
    pub fn tick(module: u8, team: Option<TeamColor>) -> Self {
        Self { kind: Kind::Tick, source: module, team, ty: 0 }
    }
    pub fn input(source: u8) -> Self {
        Self { kind: Kind::Input, source, team: None, ty: 0 }
    }
    pub fn message(module: u8, team: Option<TeamColor>, ty: u32) -> Self {
        Self { kind: Kind::Message, source: module, team, ty }
    }
    pub fn config(part: ConfigPart) -> Self {
        Self { kind: part.kind(), source: 0, team: None, ty: 0 }
    }
}

struct Stream {
    id: StreamId,
    records: Vec<u64>,
}

/// One record.
pub struct Entry<'a> {
    pub number: u64,
    pub time: Timestamp,
    /// The sequence number, tick index or config version.
    pub key: u64,
    pub source: u8,
    pub team: Option<TeamColor>,
    pub body: Body<'a>,
}

pub enum Body<'a> {
    /// Which build wrote the session.
    Session(&'a str),
    /// The schema of a message type; see [`Reader::types`].
    Type(&'a [u8]),
    Config(ConfigPart, &'a [u8]),
    Input(&'a [u8]),
    Message(Message<'a>),
    Tick(Tick<'a>),
    /// Descriptions of call sites; [`Reader::sites`] has them all.
    Sites(&'a [u8]),
}

pub struct Message<'a> {
    pub ty: &'a RecordedType,
    pub bytes: &'a [u8],
}

pub struct Tick<'a> {
    pub record: TickRecord,
    /// Its debug items, for [`crate::item::decode`].
    pub debug: &'a [u8],
    /// The recorder fell behind and dropped this tick's debug bytes.
    pub debug_lost: bool,
    /// Some of what the tick emitted did not fit in its buffer.
    pub debug_cut: bool,
}

impl<'a> Message<'a> {
    /// The message as its Rust type, when that still has the recorded layout.
    pub fn read<T: Record>(&self) -> Result<T, Error> {
        let same_layout = self.ty.is_known::<T>() || self.ty.has_layout::<T>(layout_hash(T::DESC));
        if !same_layout || self.bytes.len() != T::SIZE {
            return Err(Error::Layout);
        }
        T::read(self.bytes).ok_or(Error::Corrupt("message"))
    }

    /// The message by its recorded schema.
    pub fn decode(&self) -> Result<Value<'a>, Error> {
        self.ty.schema.decode(self.bytes).ok_or(Error::Corrupt("message"))
    }
}

impl Reader {
    /// Opens a session and reads its index. Fails when there is no readable start; damage
    /// further on shows as [`State::Damaged`].
    pub fn open(dir: &Path) -> Result<Self, Error> {
        let mut first = SegmentReader::open(dir, 0)?;
        // The writer commits the session record right after the header, so an empty segment
        // is a session that is still being created.
        if first.refresh()? == 0 {
            return Err(Error::NotASession);
        }
        if first.header.first != 0 {
            return Err(Error::Corrupt("first segment does not start at record 0"));
        }
        let session = first.row(0).ok_or(Error::Corrupt("session record"))?;
        let cache = Cache::default();
        let build = first.payload(&session, &cache).and_then(|bytes| std::str::from_utf8(bytes).ok());
        let build = match build {
            Some(build) if session.kind == Kind::Session as u8 => build.to_owned(),
            _ => return Err(Error::Corrupt("session record")),
        };
        let mut reader = Self {
            dir: dir.to_path_buf(),
            segments: vec![first],
            plain: 0,
            cache,
            records: 0,
            build,
            started: Timestamp::from_nanos(session.time),
            types: Vec::new(),
            sites: Sites::default(),
            streams: Vec::new(),
            times: Vec::new(),
            newest: Timestamp::from_nanos(i64::MIN),
            corrupt: 0,
            broken: false,
        };
        // The error is not lost: it marks the reader as damaged, and the next poll meets it
        // again.
        let _ = reader.poll();
        Ok(reader)
    }

    /// Takes in what was committed since the last call and returns how many records that
    /// was. After an error the records taken in so far stay readable. Does what [`Self::trim`]
    /// does as well.
    pub fn poll(&mut self) -> Result<u64, Error> {
        self.trim();
        let before = self.records;
        let result = self.advance();
        self.adopt_packed();
        self.broken = result.is_err();
        result.map(|()| self.records - before)
    }

    /// Lets go of payloads that were unpacked and not asked for lately, when there are many.
    pub fn trim(&mut self) {
        let blocks = self.segments.iter_mut().flat_map(SegmentReader::blocks_mut);
        pack::trim(&mut self.cache, blocks);
    }

    /// Goes over to the packed files of segments that were packed since they were opened. The
    /// disk space of a plain one is free only when no reader maps it any more. [`Self::poll`]
    /// does it as well, but the last segment is packed after a session has ended, when there is
    /// no other reason to poll it.
    pub fn adopt_packed(&mut self) {
        while self.plain < self.segments.len() && self.segments[self.plain].adopt_packed(&self.dir) {
            self.plain += 1;
        }
    }

    fn advance(&mut self) -> Result<(), Error> {
        loop {
            let Some(segment) = self.segments.last_mut() else { return Ok(()) };
            // The state goes first: once it says sealed, the row count that follows is final.
            let state = segment.state();
            let rows = segment.refresh()?;
            let first = segment.header.first;
            for row in (self.records - first) as u32..rows {
                self.take_in(row);
            }
            if state != segment::SEALED {
                return Ok(());
            }
            let number = self.segments.len() as u32;
            let next = SegmentReader::open(&self.dir, number)?;
            if next.header.first != self.records || next.header.created != self.segments[0].header.created {
                return Err(Error::Corrupt("segment does not follow the one before it"));
            }
            self.segments.push(next);
        }
    }

    /// Indexes row `index` of the last segment, which is record `self.records`.
    fn take_in(&mut self, index: u32) {
        if self.records.is_multiple_of(TIME_STEP) {
            self.times.push(self.newest);
        }
        let number = self.records;
        self.records += 1;
        let Some(segment) = self.segments.last() else { return };
        let Some((row, id)) = segment.row(index).and_then(|row| Some((row, stream_id(&row)?))) else {
            self.corrupt += 1;
            return;
        };
        // Most payloads are not looked at, so they are not unpacked.
        let payload = || segment.payload(&row, &self.cache);
        let known = self.types.iter().any(|ty| ty.number == row.ty);
        let valid = match id.kind {
            Kind::Type if !known => match payload().and_then(Schema::parse) {
                Some(schema) => {
                    self.types.push(RecordedType {
                        number: row.ty,
                        layout_hash: row.key,
                        schema,
                        known: AtomicUsize::new(0),
                    });
                    true
                }
                None => false,
            },
            Kind::Type => false,
            Kind::Message => known && segment.has_payload(&row),
            Kind::Sites => payload().map(|bytes| self.sites.add(bytes)).is_some(),
            _ => segment.has_payload(&row),
        };
        if !valid {
            self.corrupt += 1;
            return;
        }
        self.newest = self.newest.max(Timestamp::from_nanos(row.time));
        match self.streams.iter_mut().find(|stream| stream.id == id) {
            Some(stream) => stream.records.push(number),
            None => self.streams.push(Stream { id, records: vec![number] }),
        }
    }

    /// Anything but [`State::Live`] is final: every record there will ever be is taken in.
    ///
    /// While live this looks at the file system, so ask once per poll and not per record.
    pub fn state(&self) -> State {
        if self.broken {
            return State::Damaged;
        }
        let Some(segment) = self.segments.last() else { return State::Damaged };
        // The lock goes first: once it is free, the state and the row count are final.
        let live = segment.state() != segment::CLOSED && has_writer(&self.dir);
        let state = segment.state();
        if live || state == segment::SEALED || segment.has_news() {
            State::Live
        } else if state == segment::CLOSED {
            State::Closed
        } else {
            State::Crashed
        }
    }

    /// Records seen by the last [`Self::poll`]; valid numbers are below it.
    pub fn records(&self) -> u64 {
        self.records
    }

    /// Records whose row makes no sense. [`Self::get`] returns an error for them.
    pub fn corrupt(&self) -> u64 {
        self.corrupt
    }

    pub fn build(&self) -> &str {
        &self.build
    }

    /// The first and the newest timestamp of the session.
    pub fn time_range(&self) -> (Timestamp, Timestamp) {
        (self.started, self.newest.max(self.started))
    }

    /// The message types recorded so far.
    pub fn types(&self) -> &[RecordedType] {
        &self.types
    }

    /// The call sites that debug items refer to, as far as they are described yet.
    pub fn sites(&self) -> &Sites {
        &self.sites
    }

    /// The recorded type with the layout of `T`.
    pub fn type_of<T: Record>(&self) -> Option<&RecordedType> {
        self.types.iter().find(|ty| ty.is_known::<T>()).or_else(|| {
            let hash = layout_hash(T::DESC);
            self.types.iter().find(|ty| ty.has_layout::<T>(hash))
        })
    }

    pub fn streams(&self) -> impl Iterator<Item = StreamId> {
        self.streams.iter().map(|stream| stream.id)
    }

    /// The numbers of the records of one stream, oldest first. Empty for an unknown stream.
    pub fn stream(&self, id: StreamId) -> &[u64] {
        self.streams.iter().find(|stream| stream.id == id).map_or(&[], |stream| &stream.records)
    }

    fn locate(&self, number: u64) -> Option<(&SegmentReader, Row)> {
        if number >= self.records {
            return None;
        }
        let index = self.segments.partition_point(|segment| segment.header.first <= number) - 1;
        let segment = &self.segments[index];
        Some((segment, segment.row((number - segment.header.first) as u32)?))
    }

    /// Record `number`. For replay, count from any number up to [`Self::records`].
    pub fn get(&self, number: u64) -> Result<Entry<'_>, Error> {
        let (segment, row) = self.locate(number).ok_or(Error::Corrupt("no such record"))?;
        let id = stream_id(&row).ok_or(Error::Corrupt("row"))?;
        let payload = segment.payload(&row, &self.cache).ok_or(Error::Corrupt("payload"))?;
        let body = match id.kind {
            Kind::Session => {
                Body::Session(std::str::from_utf8(payload).map_err(|_| Error::Corrupt("session record"))?)
            }
            Kind::Type => Body::Type(payload),
            Kind::ConfigSchema => Body::Config(ConfigPart::Schema, payload),
            Kind::ConfigValues => Body::Config(ConfigPart::Values, payload),
            Kind::ConfigChange => Body::Config(ConfigPart::Change, payload),
            Kind::Input => Body::Input(payload),
            Kind::Sites => Body::Sites(payload),
            Kind::Message => {
                let ty = self.types.iter().find(|ty| ty.number == row.ty);
                Body::Message(Message { ty: ty.ok_or(Error::Corrupt("message type"))?, bytes: payload })
            }
            Kind::Tick => {
                let (record, debug) =
                    payload.split_at_checked(TICK_BYTES).ok_or(Error::Corrupt("tick record"))?;
                let record =
                    TickRecord::decode(&row, id.team, record).ok_or(Error::Corrupt("tick record"))?;
                Body::Tick(Tick {
                    record,
                    debug,
                    debug_lost: row.flags & FLAG_DEBUG_LOST != 0,
                    debug_cut: row.flags & FLAG_DEBUG_CUT != 0,
                })
            }
        };
        Ok(Entry {
            number,
            time: Timestamp::from_nanos(row.time),
            key: row.key,
            source: row.source,
            team: id.team,
            body,
        })
    }

    /// The first record, in the order written, at or after `time`; [`Self::records`] when
    /// there is none. Every record before it is older than `time`.
    ///
    /// Later records can be older too, by up to the length of a tick. For everything one
    /// stream has in a time window use [`Self::window`].
    pub fn seek(&self, time: Timestamp) -> u64 {
        let step = self.times.partition_point(|newest| *newest < time).saturating_sub(1);
        let mut number = step as u64 * TIME_STEP;
        // Ends within one step, because the next entry of the index is not older than `time`.
        while let Some((_, row)) = self.locate(number) {
            if row.time >= time.as_nanos() && stream_id(&row).is_some() {
                break;
            }
            number += 1;
        }
        number
    }

    /// The first position in a stream for which `before` is false.
    fn search(&self, records: &[u64], before: impl Fn(&Row) -> bool) -> usize {
        records.partition_point(|number| self.locate(*number).is_some_and(|(_, row)| before(&row)))
    }

    /// The last record of a stream at or before `time`: what was current at that moment.
    pub fn at(&self, id: StreamId, time: Timestamp) -> Option<u64> {
        let records = self.stream(id);
        let end = self.search(records, |row| row.time <= time.as_nanos());
        end.checked_sub(1).map(|last| records[last])
    }

    /// The records of a stream from `from` to `to`, both included.
    pub fn window(&self, id: StreamId, from: Timestamp, to: Timestamp) -> &[u64] {
        let records = self.stream(id);
        let start = self.search(records, |row| row.time < from.as_nanos());
        let end = self.search(records, |row| row.time <= to.as_nanos());
        records.get(start..end).unwrap_or(&[])
    }

    /// The record of a stream with this tick index, sequence number or config version.
    /// `None` when it was never written or was dropped.
    pub fn with_key(&self, id: StreamId, key: u64) -> Option<u64> {
        let records = self.stream(id);
        let number = *records.get(self.search(records, |row| row.key < key))?;
        self.locate(number).is_some_and(|(_, row)| row.key == key).then_some(number)
    }

    /// The records of a stream from `key` on.
    pub fn from_key(&self, id: StreamId, key: u64) -> &[u64] {
        let records = self.stream(id);
        &records[self.search(records, |row| row.key < key)..]
    }
}

/// `None` when the row has an unknown kind or team.
fn stream_id(row: &Row) -> Option<StreamId> {
    let kind = Kind::from_u8(row.kind)?;
    let team = match row.team {
        0 => Some(TeamColor::Yellow),
        1 => Some(TeamColor::Blue),
        NO_TEAM => None,
        _ => return None,
    };
    // A type row carries the number of the type it defines, which does not split its stream.
    let ty = if kind == Kind::Message { row.ty } else { 0 };
    Some(StreamId { kind, source: row.source, team, ty })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{SegmentSize, Writer};

    /// Prevents: going through a match, live or finished, ends with all of it in memory.
    #[test]
    fn a_poll_forgets_what_was_unpacked() {
        const RECORDS: u64 = 150;
        let dir = std::env::temp_dir().join(format!("tyr-record-{}-trim", std::process::id()));
        let size = SegmentSize { bytes: 8 << 20, rows: 64 };
        let mut writer = Writer::create(&dir, Timestamp::ZERO, Timestamp::ZERO, "test", size).unwrap();
        writer.pack(|| {}).unwrap();
        for i in 0..RECORDS {
            writer.input(0, i, Timestamp::ZERO, &vec![i as u8; 1 << 20]).unwrap();
        }
        assert_eq!(writer.close(), 0);
        let mut reader = Reader::open(&dir).unwrap();
        let mut most = 0;
        for number in 1..=RECORDS {
            assert!(
                matches!(reader.get(number).unwrap().body, Body::Input(bytes) if bytes[0] == number as u8 - 1)
            );
            most = most.max(reader.cache.unpacked());
            reader.poll().unwrap();
        }
        assert!(most > 50 << 20, "{most}: this test is about more than what is kept");
        assert!(most < 70 << 20, "{most}");
        drop(reader);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
