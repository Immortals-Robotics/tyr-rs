//! One mapped segment file: the only place that maps memory and shares it with another
//! process. The layout is described in [`crate::store`].
//!
//! Both sides keep the unsafety behind one rule: a row and its payload are written before
//! the committed row count that covers them, and never touched again after it.
#![allow(unsafe_code)]

use std::fs::{File, OpenOptions};
use std::io::{self, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering, fence};

use memmap2::{MmapOptions, MmapRaw};

use crate::pack::{self, Block, Cache};
use crate::store::{Error, can_read};

pub(crate) const MAGIC: [u8; 8] = *b"TYRREC\r\n";
pub(crate) const HEADER_BYTES: usize = 64;
pub(crate) const ROW_BYTES: usize = 32;

const AT_ROWS: usize = 40;
const AT_STATE: usize = 48;
const AT_PACKING: usize = 56;
const AT_BLOCKS: usize = 60;

/// The payloads are LZ4 blocks with a table in front. 0 is a plain segment.
const PACKED_LZ4: u32 = 1;

/// Values of the state word, which is 0 while the segment is being appended to.
///
/// Full, and the next segment exists.
pub(crate) const SEALED: u64 = 1;
/// The session was closed in this segment.
pub(crate) const CLOSED: u64 = 2;

/// The part of the segment header that never changes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Header {
    pub(crate) version: u32,
    pub(crate) segment: u32,
    pub(crate) created: u64,
    pub(crate) bytes: u32,
    pub(crate) row_cap: u32,
    pub(crate) first: u64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Row {
    pub(crate) time: i64,
    pub(crate) key: u64,
    pub(crate) offset: u32,
    pub(crate) len: u32,
    pub(crate) kind: u8,
    pub(crate) source: u8,
    pub(crate) team: u8,
    pub(crate) flags: u8,
    pub(crate) ty: u32,
}

impl Header {
    fn encode(&self) -> [u8; 40] {
        let mut out = [0; 40];
        out[0..8].copy_from_slice(&MAGIC);
        out[8..12].copy_from_slice(&self.version.to_le_bytes());
        out[12..16].copy_from_slice(&self.segment.to_le_bytes());
        out[16..24].copy_from_slice(&self.created.to_le_bytes());
        out[24..28].copy_from_slice(&self.bytes.to_le_bytes());
        out[28..32].copy_from_slice(&self.row_cap.to_le_bytes());
        out[32..40].copy_from_slice(&self.first.to_le_bytes());
        out
    }

    /// `None` when the magic is missing. The version is not checked: listing and retention
    /// work on sessions of every version.
    pub(crate) fn decode(bytes: &[u8; 40]) -> Option<Self> {
        (bytes[..8] == MAGIC).then(|| Self {
            version: u32_at(bytes, 8),
            segment: u32_at(bytes, 12),
            created: u64_at(bytes, 16),
            bytes: u32_at(bytes, 24),
            row_cap: u32_at(bytes, 28),
            first: u64_at(bytes, 32),
        })
    }
}

impl Row {
    fn encode(&self) -> [u8; ROW_BYTES] {
        let mut out = [0; ROW_BYTES];
        out[0..8].copy_from_slice(&self.time.to_le_bytes());
        out[8..16].copy_from_slice(&self.key.to_le_bytes());
        out[16..20].copy_from_slice(&self.offset.to_le_bytes());
        out[20..24].copy_from_slice(&self.len.to_le_bytes());
        out[24..28].copy_from_slice(&[self.kind, self.source, self.team, self.flags]);
        out[28..32].copy_from_slice(&self.ty.to_le_bytes());
        out
    }

    fn decode(bytes: &[u8]) -> Self {
        Self {
            time: u64_at(bytes, 0) as i64,
            key: u64_at(bytes, 8),
            offset: u32_at(bytes, 16),
            len: u32_at(bytes, 20),
            kind: bytes[24],
            source: bytes[25],
            team: bytes[26],
            flags: bytes[27],
            ty: u32_at(bytes, 28),
        }
    }
}

/// These two panic past the end; callers pass slices of a known size.
pub(crate) fn u32_at(bytes: &[u8], at: usize) -> u32 {
    let mut word = [0; 4];
    word.copy_from_slice(&bytes[at..at + 4]);
    u32::from_le_bytes(word)
}
fn u64_at(bytes: &[u8], at: usize) -> u64 {
    let mut word = [0; 8];
    word.copy_from_slice(&bytes[at..at + 8]);
    u64::from_le_bytes(word)
}

pub(crate) fn path(dir: &Path, segment: u32) -> PathBuf {
    dir.join(format!("{segment:06}.seg"))
}

pub(crate) fn packed_path(dir: &Path, segment: u32) -> PathBuf {
    dir.join(format!("{segment:06}.pack"))
}

/// Opens the packed file of a segment, or the plain one while there is no packed one.
pub(crate) fn open_file(dir: &Path, segment: u32) -> io::Result<File> {
    let packed = || File::open(packed_path(dir, segment));
    match packed() {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        result => return result,
    }
    // The plain file goes only when the packed one is there, which can be since the first look.
    // Any error can mean that: on Windows access is denied while a deleted file is still mapped.
    File::open(path(dir, segment)).or_else(|error| packed().map_err(|_| error))
}

/// Whether the process that was creating a session died before the magic of its first segment
/// was in place: the file is missing, or shorter than a magic, or starts with zeros.
pub(crate) fn is_unfinished(session: &Path) -> bool {
    let mut magic = [0; MAGIC.len()];
    match open_file(session, 0).and_then(|mut file| file.read_exact(&mut magic)) {
        Ok(()) => magic == [0; MAGIC.len()],
        Err(error) => matches!(error.kind(), io::ErrorKind::NotFound | io::ErrorKind::UnexpectedEof),
    }
}

/// Where payloads start: after the header and the whole row table.
pub(crate) fn payload_start(row_cap: u32) -> usize {
    HEADER_BYTES + row_cap as usize * ROW_BYTES
}

/// The shared word at `at`, which must be 8-aligned and inside the header.
fn word(map: &MmapRaw, at: usize) -> &AtomicU64 {
    assert!(at.is_multiple_of(8) && at + 8 <= HEADER_BYTES && map.len() >= HEADER_BYTES);
    // SAFETY: in bounds by the assertion, aligned because a mapping starts on a page, and
    // the state and row-count words are only ever accessed atomically once the segment is
    // shared. A read-only mapping is only loaded from, see `load`. (On a 32-bit target even a
    // relaxed 64-bit load may be implemented with a write; we have no such target.)
    unsafe { AtomicU64::from_ptr(map.as_mut_ptr().add(at).cast()) }
}

/// A relaxed load and a fence instead of an acquire load: on memory mapped read-only, only
/// the relaxed load is guaranteed not to be implemented with a write.
fn load(map: &MmapRaw, at: usize) -> u64 {
    let value = word(map, at).load(Ordering::Relaxed);
    fence(Ordering::Acquire);
    u64::from_le(value)
}

/// The mapped segment being appended to.
pub(crate) struct SegmentWriter {
    map: MmapRaw,
    row_cap: u32,
    rows: u32,
    cursor: usize,
}

impl SegmentWriter {
    pub(crate) fn create(dir: &Path, header: &Header) -> io::Result<Self> {
        let path = path(dir, header.segment);
        let file = OpenOptions::new().read(true).write(true).create_new(true).open(&path)?;
        let map =
            reserve(&file, header.bytes as u64, preallocate).and_then(|()| MmapOptions::new().map_raw(&file));
        let map = match map {
            Ok(map) => map,
            Err(error) => {
                // Best effort: the error that matters is the first one.
                let _ = std::fs::remove_file(&path);
                return Err(error);
            }
        };
        let mut segment =
            Self { map, row_cap: header.row_cap, rows: 0, cursor: payload_start(header.row_cap) };
        let header = header.encode();
        // The magic goes last, so a reader that opens the file early sees no session yet.
        segment.write(8, &header[8..]);
        word(&segment.map, 0).store(u64::from_ne_bytes(MAGIC), Ordering::Release);
        Ok(segment)
    }

    fn write(&mut self, at: usize, bytes: &[u8]) {
        assert!(at <= self.map.len() && bytes.len() <= self.map.len() - at);
        // SAFETY: in bounds by the assertion. `&mut self` and the session lock make this the
        // only writer, `bytes` cannot overlap the mapping because no reference into it is
        // ever handed out, and no reader looks at bytes that are not committed.
        unsafe {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), self.map.as_mut_ptr().add(at), bytes.len());
        }
    }

    pub(crate) fn fits(&self, len: usize) -> bool {
        self.rows < self.row_cap && len <= self.map.len() - self.cursor
    }

    /// Appends and commits one record whose payload is `parts` back to back. The offset and
    /// length of `row` are filled in here. The caller has checked [`Self::fits`].
    pub(crate) fn push(&mut self, mut row: Row, parts: &[&[u8]]) {
        assert!(self.fits(parts.iter().map(|part| part.len()).sum()));
        row.offset = self.cursor as u32;
        for part in parts {
            self.write(self.cursor, part);
            self.cursor += part.len();
        }
        row.len = self.cursor as u32 - row.offset;
        self.cursor = self.cursor.next_multiple_of(8).min(self.map.len());
        self.write(HEADER_BYTES + self.rows as usize * ROW_BYTES, &row.encode());
        self.rows += 1;
        word(&self.map, AT_ROWS).store((self.rows as u64).to_le(), Ordering::Release);
    }

    pub(crate) fn finish(&mut self, state: u64) {
        word(&self.map, AT_STATE).store(state.to_le(), Ordering::Release);
    }
}

/// Gives the new, empty `file` its size with every block allocated. Writing through a mapping
/// to a block that cannot be allocated kills the process, so a full disk has to show up here.
///
/// `preallocate` asks the file system and says whether it could; if not, zeros are written.
/// That is before the file is mapped, so nothing is ever written both ways at once.
fn reserve(file: &File, bytes: u64, preallocate: fn(&File, u64) -> io::Result<bool>) -> io::Result<()> {
    if preallocate(file, bytes)? {
        return file.set_len(bytes);
    }
    let zeros = [0; 64 << 10];
    let mut file = file;
    let mut left = bytes;
    while left > 0 {
        let len = left.min(zeros.len() as u64);
        file.write_all(&zeros[..len as usize])?;
        left -= len;
    }
    Ok(())
}

/// Only a full disk is an error here. After any other refusal writing zeros either works or
/// meets the real problem.
#[cfg(target_os = "linux")]
fn preallocate(file: &File, bytes: u64) -> io::Result<bool> {
    use std::os::fd::AsRawFd as _;
    let Ok(len) = libc::off_t::try_from(bytes) else { return Ok(false) };
    loop {
        // SAFETY: the descriptor is open for the duration of the call.
        match unsafe { libc::posix_fallocate(file.as_raw_fd(), 0, len) } {
            0 => return Ok(true),
            libc::EINTR => {}
            libc::ENOSPC => return Err(io::Error::from_raw_os_error(libc::ENOSPC)),
            _ => return Ok(false),
        }
    }
}

/// See the Linux version. The blocks are reserved beyond the end of the file, and `set_len`
/// then moves the end over them.
#[cfg(target_os = "macos")]
fn preallocate(file: &File, bytes: u64) -> io::Result<bool> {
    use std::os::fd::AsRawFd as _;
    let Ok(len) = libc::off_t::try_from(bytes) else { return Ok(false) };
    let mut store = libc::fstore_t {
        fst_flags: libc::F_ALLOCATEALL,
        fst_posmode: libc::F_PEOFPOSMODE,
        fst_offset: 0,
        fst_length: len,
        fst_bytesalloc: 0,
    };
    loop {
        // SAFETY: the descriptor is open for the duration of the call, and `F_PREALLOCATE`
        // takes a pointer to an `fstore_t`, which outlives it.
        if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_PREALLOCATE, &raw mut store) } != -1 {
            return Ok(true);
        }
        let error = io::Error::last_os_error();
        match error.raw_os_error() {
            Some(libc::EINTR) => {}
            Some(libc::ENOSPC) => return Err(error),
            _ => return Ok(false),
        }
    }
}

/// NTFS allocates the blocks when the size is set.
#[cfg(windows)]
fn preallocate(_: &File, _: u64) -> io::Result<bool> {
    Ok(true)
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn preallocate(_: &File, _: u64) -> io::Result<bool> {
    Ok(false)
}

/// A segment mapped read-only, plain or packed.
pub(crate) struct SegmentReader {
    map: MmapRaw,
    pub(crate) header: Header,
    /// Rows known to be committed.
    rows: u32,
    /// `None` when it is plain.
    blocks: Option<Vec<Block>>,
}

impl SegmentReader {
    pub(crate) fn open(dir: &Path, segment: u32) -> Result<Self, Error> {
        Self::map(&open_file(dir, segment)?, segment)
    }

    pub(crate) fn open_plain(dir: &Path, segment: u32) -> Result<Self, Error> {
        let mut reader = Self::map(&File::open(path(dir, segment))?, segment)?;
        reader.refresh()?;
        Ok(reader)
    }

    /// Goes over to the packed file if there is one by now, which lets go of the plain one.
    /// Returns whether this segment is a packed one. Not while the plain one has rows that
    /// [`Self::refresh`] has not picked up.
    pub(crate) fn adopt_packed(&mut self, dir: &Path) -> bool {
        if self.blocks.is_some() {
            return true;
        }
        let number = self.header.segment;
        // Looked at every time a live session is polled, so the usual answer has to be cheap.
        let Ok(file) = File::open(packed_path(dir, number)) else { return false };
        let Ok(mut packed) = Self::map(&file, number) else { return false };
        let same = (packed.header.created, packed.header.first) == (self.header.created, self.header.first)
            && packed.refresh().is_ok_and(|rows| rows == self.rows);
        if same {
            *self = packed;
        }
        same
    }

    fn map(file: &File, segment: u32) -> Result<Self, Error> {
        // A file shorter than its header says is still mapped: what is there stays readable.
        if file.metadata()?.len() < HEADER_BYTES as u64 {
            return Err(Error::NotASession);
        }
        let map = MmapOptions::new().map_raw_read_only(file)?;
        if map.len() < HEADER_BYTES || load(&map, 0).to_le_bytes() != MAGIC {
            return Err(Error::NotASession);
        }
        let mut bytes = [0; 40];
        // SAFETY: the length was checked, and the header was complete before the magic that
        // was just loaded with acquire ordering.
        unsafe { std::ptr::copy_nonoverlapping(map.as_ptr(), bytes.as_mut_ptr(), bytes.len()) };
        let header = Header::decode(&bytes).ok_or(Error::NotASession)?;
        if !can_read(header.version) {
            return Err(Error::Version(header.version));
        }
        if header.segment != segment || payload_start(header.row_cap) > header.bytes as usize {
            return Err(Error::Corrupt("segment header"));
        }
        if payload_start(header.row_cap) > map.len() {
            return Err(Error::Corrupt("segment file is shorter than its row table"));
        }
        let mut reader = Self { map, header, rows: 0, blocks: None };
        reader.blocks = reader.read_blocks()?;
        Ok(reader)
    }

    /// `None` in a plain segment.
    fn read_blocks(&self) -> Result<Option<Vec<Block>>, Error> {
        // In both kinds of segment these words are complete before the magic and never change.
        let words = self.bytes(AT_PACKING, HEADER_BYTES - AT_PACKING).ok_or(Error::NotASession)?;
        match u32_at(words, 0) {
            0 => return Ok(None),
            PACKED_LZ4 => {}
            _ => return Err(Error::Corrupt("segment header")),
        }
        let count = u32_at(words, AT_BLOCKS - AT_PACKING) as usize;
        let table = self
            .bytes(payload_start(self.header.row_cap), count * pack::ENTRY_BYTES)
            .ok_or(Error::Corrupt("block table"))?;
        Ok(Some(table.as_chunks().0.iter().map(Block::decode).collect()))
    }

    /// The packed file of this segment up to its block table: the header and the rows there are.
    pub(crate) fn packed_head(&self, blocks: u32) -> Vec<u8> {
        let mut out = Header { row_cap: self.rows, ..self.header }.encode().to_vec();
        out.extend_from_slice(&u64::from(self.rows).to_le_bytes());
        out.extend_from_slice(&self.state().to_le_bytes());
        out.extend_from_slice(&PACKED_LZ4.to_le_bytes());
        out.extend_from_slice(&blocks.to_le_bytes());
        debug_assert_eq!(out.len(), HEADER_BYTES);
        out.extend_from_slice(self.bytes(HEADER_BYTES, self.rows as usize * ROW_BYTES).unwrap_or_default());
        out
    }

    /// Bytes `start` to `end` of a plain segment, all of them in committed payloads or between two.
    pub(crate) fn plain(&self, start: u32, end: u32) -> Option<&[u8]> {
        self.bytes(start as usize, end.checked_sub(start)? as usize)
    }

    /// What is unpacked of it can be forgotten.
    pub(crate) fn blocks_mut(&mut self) -> impl Iterator<Item = &mut Block> {
        self.blocks.iter_mut().flatten()
    }

    pub(crate) fn rows(&self) -> u32 {
        self.rows
    }

    pub(crate) fn state(&self) -> u64 {
        load(&self.map, AT_STATE)
    }

    /// Whether there are rows that [`Self::refresh`] has not picked up.
    pub(crate) fn has_news(&self) -> bool {
        load(&self.map, AT_ROWS) > self.rows as u64
    }

    /// Picks up what the writer committed since the last call and returns the row count.
    pub(crate) fn refresh(&mut self) -> Result<u32, Error> {
        let rows = load(&self.map, AT_ROWS);
        if rows > self.header.row_cap as u64 {
            return Err(Error::Corrupt("row count"));
        }
        self.rows = self.rows.max(rows as u32);
        Ok(self.rows)
    }

    /// Bytes of a committed row or payload; `None` when out of the file.
    fn bytes(&self, at: usize, len: usize) -> Option<&[u8]> {
        if at > self.map.len() || len > self.map.len() - at {
            return None;
        }
        // SAFETY: in bounds by the check. The range belongs to a committed record, which the
        // writer never touches again. This trusts that nobody edits or truncates a segment
        // file in place while it is mapped; a session directory is written by its writer
        // only. All bit patterns are valid `u8`.
        Some(unsafe { std::slice::from_raw_parts(self.map.as_ptr().add(at), len) })
    }

    pub(crate) fn row(&self, index: u32) -> Option<Row> {
        if index >= self.rows {
            return None;
        }
        self.bytes(HEADER_BYTES + index as usize * ROW_BYTES, ROW_BYTES).map(Row::decode)
    }

    /// The payload a row points to; `None` when the row points outside the payload area, or into
    /// a block that cannot be unpacked. It stays unpacked until [`pack::trim`].
    pub(crate) fn payload(&self, row: &Row, cache: &Cache) -> Option<&[u8]> {
        match &self.blocks {
            None => self.plain_payload(row),
            Some(_) if row.len == 0 => Some(&[]),
            Some(blocks) => {
                let file = self.bytes(0, self.map.len())?;
                pack::find(blocks, row.offset, row.len)?.payload(file, row.offset, row.len, cache)
            }
        }
    }

    /// Whether the row points to a payload. Unpacks nothing.
    pub(crate) fn has_payload(&self, row: &Row) -> bool {
        match &self.blocks {
            None => self.plain_payload(row).is_some(),
            Some(blocks) => row.len == 0 || pack::find(blocks, row.offset, row.len).is_some(),
        }
    }

    fn plain_payload(&self, row: &Row) -> Option<&[u8]> {
        if (row.offset as usize) < payload_start(self.header.row_cap) {
            return None;
        }
        self.bytes(row.offset as usize, row.len as usize)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn new_file(dir: &Path, name: &str) -> (PathBuf, File) {
        let path = dir.join(format!("tyr-record-{}-{name}", std::process::id()));
        let file = OpenOptions::new().read(true).write(true).create(true).truncate(true).open(&path);
        (path, file.unwrap())
    }

    /// With and without a file system that can reserve.
    #[test]
    fn a_reserved_file_has_its_size_and_its_blocks() {
        // Not a multiple of what is written at once.
        const BYTES: u64 = (200 << 10) + 24;
        let ways: [fn(&File, u64) -> io::Result<bool>; 2] = [preallocate, |_, _| Ok(false)];
        for (index, way) in ways.into_iter().enumerate() {
            let (path, file) = new_file(&std::env::temp_dir(), &format!("reserve-{index}"));
            reserve(&file, BYTES, way).unwrap();
            assert_eq!(file.metadata().unwrap().len(), BYTES);
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt as _;
                assert!(file.metadata().unwrap().blocks() * 512 >= BYTES, "way {index} left a sparse file");
            }
            assert!(std::fs::read(&path).unwrap().iter().all(|byte| *byte == 0));
            std::fs::remove_file(path).unwrap();
        }
    }

    /// See `a_full_disk_is_an_error` in `tests/session.rs` for how to run it.
    #[test]
    #[ignore = "needs a small file system in TYR_SMALL_DISK"]
    fn a_full_disk_is_an_error_without_preallocation() {
        let dir = PathBuf::from(std::env::var_os("TYR_SMALL_DISK").unwrap());
        let (path, file) = new_file(&dir, "full");
        let error = reserve(&file, 1 << 30, |_, _| Ok(false)).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::StorageFull);
        std::fs::remove_file(path).unwrap();
    }
}
