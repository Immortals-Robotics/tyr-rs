//! Packed segments: full ones, written once more without their empty space and with the payloads
//! compressed. The layout is described in [`crate::store`].
//!
//! The recorder never waits for this. A thread of its own packs a segment once the writer is done
//! with it, under another name, and then deletes the plain file. Until then the plain one is
//! complete, so a crash at any point loses nothing.

use std::collections::VecDeque;
use std::fs::{self, File};
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread::{self, JoinHandle};

use crate::segment::{self, SegmentReader};
use crate::store::Error;

/// A block is full once it has this many payload bytes, so the last record can take it further.
/// Reading one record unpacks its block, which takes some 0.1 ms; larger ones hardly pack better.
const BLOCK: usize = 256 << 10;
/// Bytes of a block in the block table.
pub(crate) const ENTRY_BYTES: usize = 16;

/// Unpacked bytes that a reader keeps between two calls of [`crate::reader::Reader::trim`].
const KEEP: usize = 64 << 20;

/// A run of payloads that are packed together. No payload is in two of them.
pub(crate) struct Block {
    /// Where the first payload was in the plain segment, which is what rows go by.
    start: u32,
    /// Bytes in the plain segment.
    len: u32,
    /// Where it is in the packed file, and its size there, which is `len` if packing did not help.
    at: u32,
    packed: u32,
    /// Unpacked on first use. `None` when the file is damaged there.
    bytes: OnceLock<Option<Box<[u8]>>>,
    /// [`Cache::turn`] of the last use.
    used: AtomicU64,
}

/// What a reader has unpacked, over all segments.
#[derive(Default)]
pub(crate) struct Cache {
    turn: AtomicU64,
    bytes: AtomicUsize,
}

impl Cache {
    #[cfg(test)]
    pub(crate) fn unpacked(&self) -> usize {
        self.bytes.load(Ordering::Relaxed)
    }
}

impl Block {
    pub(crate) fn decode(entry: &[u8; ENTRY_BYTES]) -> Self {
        let word = |i: usize| segment::u32_at(entry, i * 4);
        Self {
            start: word(0),
            len: word(1),
            at: word(2),
            packed: word(3),
            bytes: OnceLock::new(),
            used: AtomicU64::new(0),
        }
    }

    fn encode(&self) -> [u8; ENTRY_BYTES] {
        let mut out = [0; ENTRY_BYTES];
        for (i, word) in [self.start, self.len, self.at, self.packed].into_iter().enumerate() {
            out[i * 4..i * 4 + 4].copy_from_slice(&word.to_le_bytes());
        }
        out
    }

    /// The bytes from `offset` to `offset + len` of the plain segment. `file` is the packed one.
    pub(crate) fn payload<'a>(
        &'a self,
        file: &'a [u8],
        offset: u32,
        len: u32,
        cache: &Cache,
    ) -> Option<&'a [u8]> {
        let at = self.position(offset, len)?;
        let packed = file.get(self.at as usize..)?.get(..self.packed as usize)?;
        if self.packed == self.len {
            return packed.get(at..at + len as usize);
        }
        self.used.store(cache.turn.load(Ordering::Relaxed), Ordering::Relaxed);
        let unpack = || {
            // LZ4 cannot do better than this. A damaged length must not ask for gigabytes.
            if self.len as usize / 256 > packed.len() {
                return None;
            }
            let bytes = lz4_flex::block::decompress(packed, self.len as usize).ok()?;
            if bytes.len() != self.len as usize {
                return None;
            }
            cache.bytes.fetch_add(bytes.len(), Ordering::Relaxed);
            Some(bytes.into_boxed_slice())
        };
        self.bytes.get_or_init(unpack).as_ref()?.get(at..at + len as usize)
    }

    /// Where in the unpacked block that range is, if it is in there.
    fn position(&self, offset: u32, len: u32) -> Option<usize> {
        let at = offset.checked_sub(self.start)?;
        (u64::from(at) + u64::from(len) <= u64::from(self.len)).then_some(at as usize)
    }
}

/// The block with the payload at `offset`.
pub(crate) fn find(blocks: &[Block], offset: u32, len: u32) -> Option<&Block> {
    let block = &blocks[blocks.partition_point(|block| block.start <= offset).checked_sub(1)?];
    block.position(offset, len).map(|_| block)
}

/// Starts a new turn and, when more than [`KEEP`] is unpacked, forgets the blocks that were not
/// used for the longest until half of that is left.
pub(crate) fn trim<'a>(cache: &mut Cache, blocks: impl Iterator<Item = &'a mut Block>) {
    *cache.turn.get_mut() += 1;
    let bytes = cache.bytes.get_mut();
    if *bytes <= KEEP {
        return;
    }
    let mut unpacked: Vec<_> = blocks.filter(|block| matches!(block.bytes.get(), Some(Some(_)))).collect();
    unpacked.sort_unstable_by_key(|block| block.used.load(Ordering::Relaxed));
    for block in unpacked {
        if *bytes <= KEEP / 2 {
            break;
        }
        block.bytes = OnceLock::new();
        *bytes -= block.len as usize;
    }
}

/// The thread that packs the segments of one session.
pub(crate) struct Packer {
    dir: PathBuf,
    /// `None` once there is nothing more to come.
    queue: Option<Sender<u32>>,
    thread: Option<JoinHandle<()>>,
}

impl Packer {
    /// `setup` runs first on the new thread.
    pub(crate) fn start(dir: &Path, setup: fn()) -> io::Result<Self> {
        let (queue, segments) = channel();
        let dir = dir.to_path_buf();
        let of_thread = dir.clone();
        let thread = thread::Builder::new().name("packer".into()).spawn(move || {
            setup();
            run(&of_thread, &segments);
        })?;
        Ok(Self { dir, queue: Some(queue), thread: Some(thread) })
    }

    /// The writer is done with this segment and has unmapped it.
    pub(crate) fn push(&self, segment: u32) {
        if let Some(queue) = &self.queue {
            // Fails only when the thread has panicked, and then the segment stays plain.
            let _ = queue.send(segment);
        }
    }

    /// Waits until everything is packed and returns how many of the `segments` could not be.
    pub(crate) fn finish(mut self, segments: u32) -> usize {
        self.join();
        // Those of which only the plain file could not be deleted do not count: they go when the
        // sessions are pruned.
        (0..segments).filter(|segment| !segment::packed_path(&self.dir, *segment).exists()).count()
    }

    fn join(&mut self) {
        self.queue = None;
        if let Some(thread) = self.thread.take() {
            // A panic only leaves segments plain.
            let _ = thread.join();
        }
    }
}

impl Drop for Packer {
    fn drop(&mut self) {
        self.join();
    }
}

fn run(dir: &Path, segments: &Receiver<u32>) {
    let delete = |segment: u32| fs::remove_file(segment::path(dir, segment));
    // Tried again, one with each segment that follows and all at the end: the disk can have room
    // again.
    let mut failed = VecDeque::new();
    // Packed, but the plain file is still there. On Windows it stays as long as a reader maps it.
    let mut doubled = Vec::new();
    for segment in segments {
        for segment in [failed.pop_front(), Some(segment)].into_iter().flatten() {
            match pack(dir, segment) {
                Ok(()) => doubled.push(segment),
                Err(_) => failed.push_back(segment),
            }
        }
        doubled.retain(|segment| delete(*segment).is_err());
    }
    // What fails now stays. `Packer::finish` counts the plain ones, and `tidy` deletes the others.
    doubled.extend(failed.into_iter().filter(|segment| pack(dir, *segment).is_ok()));
    doubled.retain(|segment| delete(*segment).is_err());
}

/// Writes the packed file of a segment that nobody writes to any more. The plain one can go then.
fn pack(dir: &Path, segment: u32) -> Result<(), Error> {
    let bytes = packed(&SegmentReader::open_plain(dir, segment)?)?;
    let half = half_path(dir, segment);
    let written = File::create(&half).and_then(|mut file| {
        file.write_all(&bytes)?;
        // The plain file is about to go, so this one has to be on the disk before.
        file.sync_all()?;
        fs::rename(&half, segment::packed_path(dir, segment))
    });
    if written.is_err() {
        // Best effort: the error that matters is the first one.
        let _ = fs::remove_file(&half);
    }
    Ok(written?)
}

/// The name of a packed segment while it is being written.
fn half_path(dir: &Path, segment: u32) -> PathBuf {
    segment::packed_path(dir, segment).with_extension("tmp")
}

/// Deletes what a packer that died left behind in a session without a writer: half a packed
/// segment, and plain segments that have been packed.
pub(crate) fn tidy(dir: &Path) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        let number = path.file_stem().and_then(|stem| stem.to_str()?.parse().ok());
        let Some(number) = number else { continue };
        let packed = path == segment::path(dir, number) && segment::packed_path(dir, number).exists();
        if packed || path == half_path(dir, number) {
            fs::remove_file(path)?;
        }
    }
    Ok(())
}

/// The packed file of a plain segment.
fn packed(segment: &SegmentReader) -> Result<Vec<u8>, Error> {
    // Payloads are in the order of the rows, with a little padding between them.
    let mut ranges: Vec<(u32, u32)> = vec![];
    for row in (0..segment.rows()).filter_map(|index| segment.row(index)).filter(|row| row.len > 0) {
        let end = row.offset + row.len;
        // The first one stays alone. In segment 0 it says what the session is, and damage to a
        // neighbour must not make all of it unreadable.
        let alone = ranges.len() == 1;
        match ranges.last_mut() {
            Some((start, last)) if !alone && ((*last - *start) as usize) < BLOCK => *last = end,
            _ => ranges.push((row.offset, end)),
        }
    }
    let mut out = segment.packed_head(ranges.len() as u32);
    let table = out.len();
    out.resize(table + ranges.len() * ENTRY_BYTES, 0);
    for (i, (start, end)) in ranges.into_iter().enumerate() {
        let plain = segment.plain(start, end).ok_or(Error::Corrupt("payload outside the segment"))?;
        let packed = lz4_flex::block::compress(plain);
        let best = if packed.len() < plain.len() { &packed[..] } else { plain };
        let at = u32::try_from(out.len()).map_err(|_| Error::TooLarge(out.len()))?;
        let entry = Block {
            start,
            len: plain.len() as u32,
            at,
            packed: best.len() as u32,
            bytes: OnceLock::new(),
            used: AtomicU64::new(0),
        };
        out[table + i * ENTRY_BYTES..][..ENTRY_BYTES].copy_from_slice(&entry.encode());
        out.extend_from_slice(best);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Blocks of 1 MB that all pack to the same bytes at the start of the file.
    fn blocks(count: u32) -> (Vec<u8>, Vec<Block>) {
        const LEN: u32 = 1 << 20;
        let file = lz4_flex::block::compress(&vec![7; LEN as usize]);
        let block = |i| Block {
            start: i * LEN,
            len: LEN,
            at: 0,
            packed: file.len() as u32,
            bytes: OnceLock::new(),
            used: AtomicU64::new(0),
        };
        let blocks = (0..count).map(block).collect();
        (file, blocks)
    }

    /// Prevents: a viewer or a replay that goes through a match ends up with all of it in memory.
    #[test]
    fn what_was_not_used_for_the_longest_is_forgotten() {
        let (file, mut blocks) = blocks(200);
        let mut cache = Cache::default();
        for i in 0..200_u32 {
            for offset in [i << 20, 3 << 20] {
                let block = find(&blocks, offset, 5).unwrap();
                assert_eq!(block.payload(&file, offset, 5, &cache), Some(&[7; 5][..]));
            }
            trim(&mut cache, blocks.iter_mut());
            let unpacked = blocks.iter().filter(|block| block.bytes.get().is_some()).count();
            assert_eq!(unpacked << 20, *cache.bytes.get_mut());
            assert!(unpacked << 20 <= KEEP);
            assert!(blocks[i as usize].bytes.get().is_some(), "{i} was just used");
            assert!(i < 3 || blocks[3].bytes.get().is_some(), "used in every turn");
        }
    }

    /// Prevents: a damaged length makes the viewer ask for gigabytes, or read another record.
    #[test]
    fn a_block_with_a_wrong_length_has_no_payloads() {
        let (file, blocks) = blocks(1);
        let good = blocks[0].encode();
        for (word, value) in
            [(1, u32::MAX), (1, (1 << 20) + 1), (2, 1), (2, u32::MAX), (3, 40), (3, u32::MAX)]
        {
            let mut entry = good;
            entry[word * 4..word * 4 + 4].copy_from_slice(&value.to_le_bytes());
            let block = Block::decode(&entry);
            assert_eq!(block.payload(&file, 0, 5, &Cache::default()), None, "word {word} = {value}");
        }
        assert!(find(&blocks, (1 << 20) - 5, 5).is_some());
        assert!(find(&blocks, (1 << 20) - 5, 6).is_none(), "it would end in the next block");
    }
}
