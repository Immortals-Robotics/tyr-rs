//! The plumbing between threads: a latest-value slot and a bounded queue.
//!
//! `cargo bench -p tyr` measures both.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver as ChannelReceiver, SyncSender, TryRecvError, sync_channel};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, TryLockError};

pub use std::sync::mpsc::RecvTimeoutError;

use base::time::Duration;

fn std_duration(time: Duration) -> std::time::Duration {
    std::time::Duration::from_nanos(time.as_nanos().max(0) as u64)
}

/// The newest value of something, such as the world: one thread publishes, any number of
/// others copy it out. What a reader was too slow for is gone.
///
/// Both sides take a lock for the length of one copy. [`read`](Self::read) never waits for it,
/// but [`publish`](Self::publish) and [`wait`](Self::wait) do, so a thread of low priority that
/// is interrupted in the middle of its copy holds them up until it runs again.
pub struct Slot<T> {
    value: Mutex<T>,
    /// Counts the published values. Written with the lock held.
    version: AtomicU64,
    published: Condvar,
}

impl<T: Copy> Slot<T> {
    /// No reader ever sees `initial`; it only fills the room until the first publish.
    pub fn new(initial: T) -> Self {
        let slot = Self { value: Mutex::new(initial), version: AtomicU64::new(0), published: Condvar::new() };
        // On macOS a std mutex or condition variable allocates at its first use. Do that
        // here, not on a real-time thread.
        drop(slot.value.lock());
        slot.published.notify_all();
        slot
    }

    fn lock(&self) -> MutexGuard<'_, T> {
        // A copy cannot panic half-way, so a poisoned lock still guards a whole value.
        self.value.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn publish(&self, value: &T) {
        let mut slot = self.lock();
        *slot = *value;
        self.version.fetch_add(1, Ordering::Release);
        drop(slot);
        self.published.notify_all();
    }

    /// Copies the newest value to `out` if it is newer than the one this reader saw last, and
    /// returns whether it did. `seen` belongs to the reader and starts at 0.
    ///
    /// Never waits: when another thread has the lock, the reader keeps the value it has, for
    /// one tick, and the next call takes the newest.
    pub fn read(&self, seen: &mut u64, out: &mut T) -> bool {
        if self.version.load(Ordering::Acquire) == *seen {
            return false;
        }
        let slot = match self.value.try_lock() {
            Ok(slot) => slot,
            Err(TryLockError::Poisoned(slot)) => slot.into_inner(),
            Err(TryLockError::WouldBlock) => return false,
        };
        self.take(&slot, seen, out)
    }

    /// Like [`read`](Self::read), but waits up to `timeout` for a newer value.
    pub fn wait(&self, seen: &mut u64, out: &mut T, timeout: Duration) -> bool {
        let unchanged = |_: &mut T| self.version.load(Ordering::Relaxed) == *seen;
        let waited = self.published.wait_timeout_while(self.lock(), std_duration(timeout), unchanged);
        let (slot, _) = waited.unwrap_or_else(PoisonError::into_inner);
        self.take(&slot, seen, out)
    }

    fn take(&self, slot: &T, seen: &mut u64, out: &mut T) -> bool {
        let version = self.version.load(Ordering::Relaxed);
        if version == *seen {
            return false;
        }
        *out = *slot;
        *seen = version;
        true
    }
}

/// A queue for things that must not be skipped silently, such as packets. All of its room is
/// allocated here. When it is full, new items are refused and counted; the old ones stay.
pub fn queue<T>(capacity: usize) -> (Sender<T>, Receiver<T>) {
    assert!(capacity > 0, "a queue without room could never accept an item");
    let (items, receiver) = sync_channel(capacity);
    let dropped = Arc::new(AtomicU64::new(0));
    (Sender { items, dropped: dropped.clone() }, Receiver { items: receiver, dropped })
}

/// One per sending thread; clone it for more.
pub struct Sender<T> {
    items: SyncSender<T>,
    dropped: Arc<AtomicU64>,
}

impl<T> Clone for Sender<T> {
    fn clone(&self) -> Self {
        Self { items: self.items.clone(), dropped: self.dropped.clone() }
    }
}

impl<T> Sender<T> {
    /// Never waits. Returns false when the item was lost, because the queue is full or its
    /// receiver is gone.
    pub fn push(&self, item: T) -> bool {
        let accepted = self.items.try_send(item).is_ok();
        if !accepted {
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
        accepted
    }
}

pub struct Receiver<T> {
    items: ChannelReceiver<T>,
    dropped: Arc<AtomicU64>,
}

impl<T> Receiver<T> {
    /// The oldest item. Waits up to `timeout` for one; with a timeout of zero it never waits.
    ///
    /// `Disconnected` means that the queue is empty and every sender is gone. It comes at
    /// once, so a loop has to end on it, or it would spin.
    pub fn pop(&self, timeout: Duration) -> Result<T, RecvTimeoutError> {
        match self.items.try_recv() {
            Ok(item) => Ok(item),
            Err(TryRecvError::Disconnected) => Err(RecvTimeoutError::Disconnected),
            Err(TryRecvError::Empty) if timeout <= Duration::ZERO => Err(RecvTimeoutError::Timeout),
            Err(TryRecvError::Empty) => self.items.recv_timeout(std_duration(timeout)),
        }
    }

    /// How many items were lost since the start.
    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;

    /// Long enough that only a hang reaches it.
    const HANG: Duration = Duration::from_secs(20);

    #[test]
    fn a_slot_tells_new_from_seen() {
        let slot = Slot::new(-1);
        let (mut seen, mut out) = (0, 7);
        assert!(!slot.read(&mut seen, &mut out), "nothing is published yet");
        assert!(!slot.wait(&mut seen, &mut out, Duration::ZERO));
        assert_eq!(out, 7, "the initial value is never handed out");

        slot.publish(&1);
        slot.publish(&2);
        assert!(slot.read(&mut seen, &mut out));
        assert_eq!(out, 2, "only the newest");
        assert!(!slot.read(&mut seen, &mut out));
        assert!(!slot.wait(&mut seen, &mut out, Duration::from_millis(1)));

        slot.publish(&2);
        assert!(slot.wait(&mut seen, &mut out, Duration::ZERO), "the same value again is still news");

        let (mut other, mut out) = (0, 0);
        assert!(slot.read(&mut other, &mut out), "every reader has its own `seen`");
    }

    #[test]
    fn a_read_does_not_wait_for_an_interrupted_writer() {
        let slot = Slot::new(0);
        slot.publish(&1);
        let (mut seen, mut out) = (0, 7);
        let writing = slot.lock();
        assert!(!slot.read(&mut seen, &mut out));
        assert_eq!((seen, out), (0, 7), "keeps what it has");
        drop(writing);
        assert!(slot.read(&mut seen, &mut out));
        assert_eq!(out, 1);
    }

    #[test]
    fn a_publish_wakes_every_waiting_reader() {
        let slot = Arc::new(Slot::new(0));
        let readers = [(); 3].map(|()| {
            let slot = slot.clone();
            thread::spawn(move || {
                let (mut seen, mut out) = (0, 0);
                assert!(slot.wait(&mut seen, &mut out, HANG));
                out
            })
        });
        slot.publish(&5);
        for reader in readers {
            assert_eq!(reader.join().unwrap(), 5);
        }
    }

    #[test]
    fn a_reader_never_sees_half_a_value() {
        const LAST: u64 = 20_000;
        let slot = Arc::new(Slot::new([0_u64; 512]));
        let writer = {
            let slot = slot.clone();
            thread::spawn(move || (1..=LAST).for_each(|i| slot.publish(&[i; 512])))
        };
        let (mut seen, mut out, mut last) = (0, [0; 512], 0);
        while last < LAST {
            assert!(slot.wait(&mut seen, &mut out, HANG));
            assert!(out.iter().all(|&x| x == out[0]));
            assert!(out[0] > last);
            last = out[0];
        }
        writer.join().unwrap();
    }

    #[test]
    fn a_full_queue_refuses_and_counts() {
        let (sender, receiver) = queue(2);
        let other = sender.clone();
        assert!(sender.push(1) && other.push(2));
        assert!(!sender.push(3) && !other.push(4));
        assert_eq!(receiver.dropped(), 2);
        assert_eq!(receiver.pop(Duration::ZERO), Ok(1));
        assert!(sender.push(5));
        assert_eq!(receiver.pop(HANG), Ok(2));
        assert_eq!(receiver.pop(Duration::ZERO), Ok(5));
        assert_eq!(receiver.pop(Duration::ZERO), Err(RecvTimeoutError::Timeout));
        assert_eq!(receiver.pop(Duration::from_millis(1)), Err(RecvTimeoutError::Timeout));
    }

    #[test]
    fn a_queue_outlives_either_end() {
        let (sender, receiver) = queue(2);
        sender.push(1);
        drop(sender);
        assert_eq!(receiver.pop(HANG), Ok(1), "what was sent still arrives");
        assert_eq!(receiver.pop(HANG), Err(RecvTimeoutError::Disconnected));

        let (sender, receiver) = queue(2);
        drop(receiver);
        assert!(!sender.push(1));
    }

    #[test]
    fn a_push_wakes_a_waiting_receiver() {
        let (sender, receiver) = queue(1);
        let waiting = thread::spawn(move || receiver.pop(HANG));
        assert!(sender.push(9));
        assert_eq!(waiting.join().unwrap(), Ok(9));
    }
}
