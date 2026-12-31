//! The thread that writes the session, and the handles real-time threads feed it through.
//!
//! Every producer has three rings of preallocated slots: one for records that replay needs
//! (inputs, messages, tick records, config), one for ticks with their debug items and one for
//! snapshots of the state, which are large and rare. It copies its data into a free slot and
//! queues a ticket for the recorder. When the recorder falls behind, the ring of a producer
//! fills up and what does not fit is dropped and counted. The debug ring holds large slots and
//! fills first, and when it is full the tick record itself still goes through the other ring,
//! so replay stays possible. Descriptions of call sites go through the ring for records and
//! wait in their buffer until there is a slot.
//! A snapshot that finds no slot is not lost either: the producer tries again at its next tick.
//!
//! A producer never waits: it only tries its slot's lock, and the lock is contended only
//! while the recorder is writing that very slot, which means the ring is full. It never
//! allocates either, because the slots are allocated and touched before the threads start.
//!
//! The exception is a producer that asks for it with [`Producer::wait_for_room`]: a replay or
//! a simulation, which runs faster than the recorder writes and has no robots waiting.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TryRecvError, sync_channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle, Thread};
use std::time::Duration as StdDuration;

use base::ids::TeamColor;
use base::schema::{Record, TypeDesc};
use base::time::Timestamp;

use crate::buffer::{Buffer, Dropped, leading_items};
use crate::item::raw_items;
use crate::store::{
    ConfigPart, Error, FLAG_DEBUG_CUT, FLAG_DEBUG_LOST, Head, Kind, TICK_BYTES, TickRecord, Writer,
};

/// The room one producer gets, all of it allocated up front.
///
/// It has to last while the recorder starts a new segment, which it does every few seconds.
/// With the default [`crate::store::SegmentSize`] that was measured to take 26 to 70 ms on a
/// busy machine, so allow for some hundred milliseconds.
#[derive(Clone, Copy, Debug)]
pub struct Room {
    /// Slots for inputs, messages, config, call sites and ticks without debug bytes.
    pub records: usize,
    /// The largest of these that can be recorded.
    pub record_bytes: usize,
    /// Slots for ticks with debug bytes.
    pub debug: usize,
    /// The most debug bytes one tick can have.
    pub debug_bytes: usize,
    /// Slots for the parts of a snapshot.
    pub states: usize,
    /// The largest of these.
    pub state_bytes: usize,
}

struct Slot {
    /// Set by the producer, cleared by the recorder.
    filled: bool,
    head: Head,
    /// For messages.
    desc: Option<&'static TypeDesc>,
    bytes: Vec<u8>,
}

type Ring = Box<[Mutex<Slot>]>;

/// Which ring of a producer: the index in its [`Rings`].
#[derive(Clone, Copy)]
enum Use {
    Records,
    Debug,
    States,
}

type Rings = [Ring; 3];

struct Shared {
    rings: Vec<Rings>,
    session: u32,
    stop: AtomicBool,
    failed: AtomicBool,
    records_written: AtomicU64,
    bytes_written: AtomicU64,
    records_dropped: AtomicU64,
    records_too_large: AtomicU64,
    debug_dropped: AtomicU64,
    debug_bytes_dropped: AtomicU64,
    segments_unpacked: AtomicU64,
}

impl Shared {
    fn stats(&self) -> Stats {
        Stats {
            records_written: self.records_written.load(Ordering::Relaxed),
            bytes_written: self.bytes_written.load(Ordering::Relaxed),
            records_dropped: self.records_dropped.load(Ordering::Relaxed),
            records_too_large: self.records_too_large.load(Ordering::Relaxed),
            debug_dropped: self.debug_dropped.load(Ordering::Relaxed),
            debug_bytes_dropped: self.debug_bytes_dropped.load(Ordering::Relaxed),
            segments_unpacked: self.segments_unpacked.load(Ordering::Relaxed),
            failed: self.failed.load(Ordering::Relaxed),
        }
    }
}

/// Where a filled slot is.
struct Ticket {
    producer: usize,
    ring: Use,
    slot: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct Stats {
    pub records_written: u64,
    pub bytes_written: u64,
    /// Inputs, messages, config and whole ticks that were lost. Anything but zero means that
    /// replay has a gap.
    pub records_dropped: u64,
    /// The same for what is larger than [`Room::record_bytes`], or [`Room::state_bytes`] for a part of a
    /// snapshot, and so can never be recorded.
    /// These are not in `records_dropped`.
    pub records_too_large: u64,
    /// Ticks that were recorded without their debug bytes, and how many bytes that was.
    pub debug_dropped: u64,
    pub debug_bytes_dropped: u64,
    /// Segments that could not be packed, known once the recording has stopped. Nothing is missing
    /// in them, but they take their full size.
    pub segments_unpacked: u64,
    /// The disk failed or the recorder thread panicked. Nothing is written any more;
    /// [`Recorder::stop`] returns the reason.
    pub failed: bool,
}

/// One thread's way into the recording.
pub struct Producer {
    shared: Arc<Shared>,
    index: usize,
    record_bytes: usize,
    state_bytes: usize,
    /// The next slot of each ring.
    next: [usize; 3],
    tickets: SyncSender<Ticket>,
    recorder: Thread,
}

/// Handle to the recorder thread. Call [`Self::stop`] at shutdown, after the producing
/// threads: without it the process ends with the session still open.
pub struct Recorder {
    shared: Arc<Shared>,
    thread: JoinHandle<Result<(), Error>>,
}

/// Starts the recorder thread with one producer per entry of `rooms`, and the thread that packs
/// what it has written. `setup` runs first on both: the place to lower their priority.
pub fn start<const N: usize>(
    mut writer: Writer,
    rooms: [Room; N],
    setup: fn(),
) -> Result<(Recorder, [Producer; N]), Error> {
    for room in &rooms {
        let largest = room.record_bytes.max(room.debug_bytes + TICK_BYTES).max(room.state_bytes);
        if largest > writer.max_payload() {
            return Err(Error::TooLarge(largest));
        }
    }
    writer.pack(setup)?;
    // A tick record must fit in a record slot.
    let record_bytes = |room: &Room| room.record_bytes.max(TICK_BYTES);
    let ring = |slots: usize, bytes: usize| -> Ring {
        let slot = || {
            // Filled with ones, so that the pages are there before a real-time thread
            // writes to them. Zeros would come from the allocator untouched.
            let mut buffer = vec![1; bytes];
            buffer.clear();
            let head = Head::new(Kind::Session, Timestamp::ZERO, 0);
            Mutex::new(Slot { filled: false, head, desc: None, bytes: buffer })
        };
        let ring: Ring = (0..slots).map(|_| slot()).collect();
        // On macOS a std mutex allocates when it is first locked. Do that here, not on a
        // real-time thread.
        for slot in &ring {
            drop(slot.lock());
        }
        ring
    };
    // In the order of `Use`.
    let rings = rooms.iter().map(|room| {
        [
            ring(room.records, record_bytes(room)),
            ring(room.debug, room.debug_bytes + TICK_BYTES),
            ring(room.states, room.state_bytes),
        ]
    });
    let shared = Arc::new(Shared {
        rings: rings.collect(),
        session: NEXT_SESSION.fetch_add(1, Ordering::Relaxed),
        stop: AtomicBool::new(false),
        failed: AtomicBool::new(false),
        records_written: AtomicU64::new(0),
        bytes_written: AtomicU64::new(0),
        records_dropped: AtomicU64::new(0),
        records_too_large: AtomicU64::new(0),
        debug_dropped: AtomicU64::new(0),
        debug_bytes_dropped: AtomicU64::new(0),
        segments_unpacked: AtomicU64::new(0),
    });
    // A slot has at most one ticket, so with room for all slots the queue is never full.
    let slots: usize = rooms.iter().map(|room| room.records + room.debug + room.states).sum();
    let (tickets, queue) = sync_channel(slots.max(1));
    let thread = thread::Builder::new().name("recorder".into()).spawn({
        let shared = shared.clone();
        move || {
            let _guard = FailOnPanic(&shared);
            setup();
            run(writer, &shared, &queue)
        }
    })?;
    let producers = std::array::from_fn(|index| Producer {
        shared: shared.clone(),
        index,
        record_bytes: record_bytes(&rooms[index]),
        state_bytes: rooms[index].state_bytes,
        next: [0; 3],
        tickets: tickets.clone(),
        recorder: thread.thread().clone(),
    });
    Ok((Recorder { shared, thread }, producers))
}

/// Starts at 1, so that 0 can stand for no recording.
static NEXT_SESSION: AtomicU32 = AtomicU32::new(1);

struct FailOnPanic<'a>(&'a Shared);

impl Drop for FailOnPanic<'_> {
    fn drop(&mut self) {
        if thread::panicking() {
            self.0.failed.store(true, Ordering::Relaxed);
        }
    }
}

fn run(mut writer: Writer, shared: &Shared, queue: &Receiver<Ticket>) -> Result<(), Error> {
    let mut result = Ok(());
    loop {
        // Read before draining, so that what was queued before the stop is still written.
        let stopping = shared.stop.load(Ordering::Acquire);
        let connected = loop {
            match queue.try_recv() {
                Ok(ticket) => {
                    let ring = &shared.rings[ticket.producer][ticket.ring as usize];
                    let mut slot = ring[ticket.slot].lock().unwrap_or_else(PoisonError::into_inner);
                    if result.is_ok() {
                        result = write(&mut writer, &slot);
                    }
                    if result.is_ok() {
                        shared.records_written.fetch_add(1, Ordering::Relaxed);
                        shared.bytes_written.fetch_add(slot.bytes.len() as u64, Ordering::Relaxed);
                    } else {
                        shared.failed.store(true, Ordering::Relaxed);
                        shared.records_dropped.fetch_add(1, Ordering::Relaxed);
                    }
                    slot.filled = false;
                }
                Err(TryRecvError::Empty) => break true,
                Err(TryRecvError::Disconnected) => break false,
            }
        };
        if stopping || !connected {
            shared.segments_unpacked.store(writer.close() as u64, Ordering::Relaxed);
            return result;
        }
        // Woken by every push. Blocking on the queue instead would make producers take the
        // lock that wakes a blocked receiver, and this thread could be preempted holding it.
        // The timeout notices producers that are gone without a stop.
        thread::park_timeout(StdDuration::from_millis(200));
    }
}

fn write(writer: &mut Writer, slot: &Slot) -> Result<(), Error> {
    match slot.desc {
        Some(desc) => writer.encoded(slot.head, desc, &slot.bytes),
        None => writer.append(slot.head, 0, &[&slot.bytes]),
    }
}

impl Producer {
    /// Fills the next slot of a ring with `len` bytes; false when it is taken or too small.
    fn push(
        &mut self,
        ring: Use,
        head: Head,
        desc: Option<&'static TypeDesc>,
        len: usize,
        fill: impl FnOnce(&mut Vec<u8>),
    ) -> bool {
        let next = &mut self.next[ring as usize];
        let slots = &self.shared.rings[self.index][ring as usize];
        // The recorder empties slots in the order they were filled, so if this one is taken
        // they all are.
        let Some(slot) = slots.get(*next) else { return false };
        {
            let Ok(mut slot) = slot.try_lock() else { return false };
            if slot.filled || slot.bytes.capacity() < len {
                return false;
            }
            slot.filled = true;
            slot.head = head;
            slot.desc = desc;
            slot.bytes.clear();
            fill(&mut slot.bytes);
        }
        let ticket = Ticket { producer: self.index, ring, slot: *next };
        *next = (*next + 1) % slots.len();
        // Fails only when the recorder has stopped; the slot then stays filled for good.
        let sent = self.tickets.try_send(ticket).is_ok();
        self.recorder.unpark();
        sent
    }

    fn record(
        &mut self,
        head: Head,
        desc: Option<&'static TypeDesc>,
        len: usize,
        fill: impl FnOnce(&mut Vec<u8>),
    ) -> bool {
        let counter = if len > self.record_bytes {
            &self.shared.records_too_large
        } else if self.push(Use::Records, head, desc, len, fill) {
            return true;
        } else {
            &self.shared.records_dropped
        };
        counter.fetch_add(1, Ordering::Relaxed);
        false
    }

    /// The number of this recording, from 1, which no other in this process has: the value for
    /// [`Buffer::session`] of every buffer that is handed to this producer.
    pub fn session(&self) -> u32 {
        self.shared.session
    }

    /// Waits until at least half of each ring is free, so that nothing is dropped. For drivers
    /// that run faster than real time; never call it on a thread that robots wait for. Returns
    /// at once when the recording has failed or was stopped.
    pub fn wait_for_room(&self) {
        let rings = &self.shared.rings[self.index];
        for (ring, next) in rings.iter().zip(self.next) {
            if ring.is_empty() {
                continue;
            }
            // Slots are emptied in the order they were filled, and the oldest is the next one
            // to fill. So when this one is empty, those before it are too.
            let half = &ring[(next + ring.len() / 2) % ring.len()];
            while half.lock().unwrap_or_else(PoisonError::into_inner).filled {
                if self.shared.failed.load(Ordering::Relaxed) || self.shared.stop.load(Ordering::Relaxed) {
                    return;
                }
                self.recorder.unpark();
                thread::sleep(StdDuration::from_micros(100));
            }
        }
    }

    /// A packet as received from socket `source`, with its arrival time.
    pub fn input(&mut self, source: u8, sequence: u64, time: Timestamp, packet: &[u8]) {
        let head = Head { source, ..Head::new(Kind::Input, time, sequence) };
        self.record(head, None, packet.len(), |out| out.extend_from_slice(packet));
    }

    /// `sequence` rises by one per message of this module, team and type. Returns whether there
    /// was room, for a caller that can offer the message again.
    pub fn message<T: Record>(
        &mut self,
        module: u8,
        team: Option<TeamColor>,
        sequence: u64,
        time: Timestamp,
        value: &T,
    ) -> bool {
        let head = Head { source: module, team, ..Head::new(Kind::Message, time, sequence) };
        self.record(head, Some(T::DESC), T::SIZE, |out| {
            out.resize(T::SIZE, 0);
            value.write(out);
        })
    }

    /// A part of a snapshot of the state after a tick: a message of type `desc`, which `write` encodes
    /// into the bytes it is given. `key` rises with every snapshot of this module, team and type.
    ///
    /// Returns whether to go on. When there is no room now, a later tick can try again, so that is
    /// not counted. What can never be recorded is.
    pub fn state(
        &mut self,
        module: u8,
        team: Option<TeamColor>,
        key: u64,
        time: Timestamp,
        desc: &'static TypeDesc,
        write: impl FnOnce(&mut [u8]),
    ) -> bool {
        if desc.size > self.state_bytes {
            self.shared.records_too_large.fetch_add(1, Ordering::Relaxed);
            return true;
        }
        let head = Head { source: module, team, ..Head::new(Kind::Message, time, key) };
        self.push(Use::States, head, Some(desc), desc.size, |out| {
            out.resize(desc.size, 0);
            write(out);
        })
    }

    pub fn config(&mut self, part: ConfigPart, version: u64, time: Timestamp, bytes: &[u8]) {
        let head = Head::new(part.kind(), time, version);
        self.record(head, None, bytes.len(), |out| out.extend_from_slice(bytes));
    }

    /// A finished tick with what it emitted. Takes the descriptions of call sites out of
    /// `debug`; if there is no slot for them now, they stay there for the next tick. The items
    /// stay until [`Buffer::clear`].
    pub fn tick(&mut self, tick: &TickRecord, debug: &mut Buffer) {
        let record = tick.encode();
        let items = debug.as_bytes();
        let mut flags = if debug.dropped() == Dropped::default() { 0 } else { FLAG_DEBUG_CUT };
        let pushed = !items.is_empty()
            && self.push(Use::Debug, Head::of_tick(tick, flags), None, TICK_BYTES + items.len(), |out| {
                out.extend_from_slice(&record);
                out.extend_from_slice(items);
            });
        if !pushed {
            if !items.is_empty() {
                flags |= FLAG_DEBUG_LOST;
                self.shared.debug_dropped.fetch_add(1, Ordering::Relaxed);
                self.shared.debug_bytes_dropped.fetch_add(items.len() as u64, Ordering::Relaxed);
            }
            self.record(Head::of_tick(tick, flags), None, TICK_BYTES, |out| {
                out.extend_from_slice(&record);
            });
        }
        self.sites(tick, debug);
    }

    /// Uses at most one slot per tick, so that the many sites of a first tick do not take the
    /// room of records that replay needs.
    fn sites(&mut self, tick: &TickRecord, debug: &mut Buffer) {
        let sites = debug.sites();
        let Some(first) = raw_items(sites).next() else { return };
        let mut len = leading_items(sites, self.record_bytes);
        if len == 0 {
            // It would block the others for good.
            self.shared.records_too_large.fetch_add(1, Ordering::Relaxed);
            len = first.bytes.len();
        } else if !self.push(Use::Records, Head::of_sites(tick), None, len, |out| {
            out.extend_from_slice(&sites[..len]);
        }) {
            return;
        }
        debug.remove_sites(len);
    }
}

impl Recorder {
    pub fn stats(&self) -> Stats {
        self.shared.stats()
    }

    /// Writes what is queued, closes and packs the session and returns the final counters and the
    /// error that ended the recording early, if one did.
    pub fn stop(self) -> (Stats, Result<(), Error>) {
        self.shared.stop.store(true, Ordering::Release);
        self.thread.thread().unpark();
        let shared = self.shared.clone();
        let result = self
            .thread
            .join()
            .unwrap_or_else(|_| Err(Error::Io(std::io::Error::other("the recorder thread panicked"))));
        (shared.stats(), result)
    }
}
