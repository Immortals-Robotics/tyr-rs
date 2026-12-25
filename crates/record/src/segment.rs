//! One mapped segment file: the only place that maps memory and shares it with another
//! process. The layout is described in [`crate::store`].
//!
//! Both sides keep the unsafety behind one rule: a row and its payload are written before
//! the committed row count that covers them, and never touched again after it.
#![allow(unsafe_code)]

use std::fs::{File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering, fence};

use memmap2::{MmapOptions, MmapRaw};

use crate::store::Error;

pub(crate) const MAGIC: [u8; 8] = *b"TYRREC\r\n";
pub(crate) const VERSION: u32 = 1;
pub(crate) const HEADER_BYTES: usize = 64;
pub(crate) const ROW_BYTES: usize = 32;

const AT_ROWS: usize = 40;
const AT_STATE: usize = 48;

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
fn u32_at(bytes: &[u8], at: usize) -> u32 {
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

/// Where payloads start: after the header and the whole row table.
pub(crate) fn payload_start(row_cap: u32) -> usize {
    HEADER_BYTES + row_cap as usize * ROW_BYTES
}

/// The shared word at `at`, which must be 8-aligned and inside the header.
fn word(map: &MmapRaw, at: usize) -> &AtomicU64 {
    assert!(at.is_multiple_of(8) && at + 8 <= HEADER_BYTES && map.len() >= HEADER_BYTES);
    // SAFETY: in bounds by the assertion, aligned because a mapping starts on a page, and
    // the state and row-count words are only ever accessed atomically once the segment is
    // shared. A read-only mapping is only loaded from, see `load`.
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
        let map = reserve(&file, header.bytes as u64).and_then(|()| MmapOptions::new().map_raw(&file));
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

/// Sets the file size and reserves the disk blocks. Writing through a mapping to a block
/// that cannot be allocated kills the process, so a full disk has to show up here.
fn reserve(file: &File, bytes: u64) -> io::Result<()> {
    file.set_len(bytes)?;
    #[cfg(all(target_os = "linux", target_pointer_width = "64"))]
    {
        use std::os::fd::AsRawFd as _;
        unsafe extern "C" {
            fn posix_fallocate(fd: i32, offset: i64, len: i64) -> i32;
        }
        const EINTR: i32 = 4;
        const EINVAL: i32 = 22;
        const EOPNOTSUPP: i32 = 95;
        loop {
            // SAFETY: the declaration matches the C prototype on 64-bit Linux, where `off_t`
            // is 64 bits, and the descriptor is open for the duration of the call.
            match unsafe { posix_fallocate(file.as_raw_fd(), 0, bytes as i64) } {
                // The last two mean the file system cannot reserve.
                0 | EINVAL | EOPNOTSUPP => break,
                EINTR => {}
                code => return Err(io::Error::from_raw_os_error(code)),
            }
        }
    }
    Ok(())
}

/// A segment mapped read-only.
pub(crate) struct SegmentReader {
    map: MmapRaw,
    pub(crate) header: Header,
    /// Rows known to be committed.
    rows: u32,
}

impl SegmentReader {
    pub(crate) fn open(dir: &Path, segment: u32) -> Result<Self, Error> {
        let file = File::open(path(dir, segment))?;
        // A file shorter than its header says is still mapped: what is there stays readable.
        if file.metadata()?.len() < HEADER_BYTES as u64 {
            return Err(Error::NotASession);
        }
        let map = MmapOptions::new().map_raw_read_only(&file)?;
        if map.len() < HEADER_BYTES || load(&map, 0).to_le_bytes() != MAGIC {
            return Err(Error::NotASession);
        }
        let mut bytes = [0; 40];
        // SAFETY: the length was checked, and the header was complete before the magic that
        // was just loaded with acquire ordering.
        unsafe { std::ptr::copy_nonoverlapping(map.as_ptr(), bytes.as_mut_ptr(), bytes.len()) };
        let header = Header::decode(&bytes).ok_or(Error::NotASession)?;
        if header.version != VERSION {
            return Err(Error::Version(header.version));
        }
        if header.segment != segment || payload_start(header.row_cap) > header.bytes as usize {
            return Err(Error::Corrupt("segment header"));
        }
        if payload_start(header.row_cap) > map.len() {
            return Err(Error::Corrupt("segment file is shorter than its row table"));
        }
        Ok(Self { map, header, rows: 0 })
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

    /// The payload a row points to; `None` when the row points outside the payload area.
    pub(crate) fn payload(&self, row: &Row) -> Option<&[u8]> {
        if (row.offset as usize) < payload_start(self.header.row_cap) {
            return None;
        }
        self.bytes(row.offset as usize, row.len as usize)
    }
}
