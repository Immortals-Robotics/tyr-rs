//! Handing a config from the thread that edits it to the threads that tick.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError, TryLockError};

/// The newest value, written by one thread and copied out by any number of others.
///
/// A module's config is plain data, so taking a copy neither allocates nor frees. A type
/// with heap data works too, but then a reader allocates whenever the value has changed.
pub struct Shared<T> {
    /// Counts the published values. Written with the lock held.
    version: AtomicU64,
    value: Mutex<T>,
}

/// A reader's own copy. It changes only in [`Shared::refresh`], so a tick sees one
/// consistent config.
#[derive(Clone, Debug)]
pub struct Snapshot<T> {
    pub value: T,
    /// Starts at 1 and goes up by one with each published value.
    pub version: u64,
}

impl<T: Clone> Shared<T> {
    pub fn new(value: T) -> Self {
        Self { version: AtomicU64::new(1), value: Mutex::new(value) }
    }

    /// Replaces the value and returns its version.
    pub fn publish(&self, value: T) -> u64 {
        let mut slot = self.value.lock().unwrap_or_else(PoisonError::into_inner);
        let old = std::mem::replace(&mut *slot, value);
        let version = self.version.load(Ordering::Relaxed) + 1;
        self.version.store(version, Ordering::Release);
        drop(slot);
        // Outside the lock, in case the type frees memory.
        drop(old);
        version
    }

    /// A first copy for a new reader. Waits for the lock.
    pub fn snapshot(&self) -> Snapshot<T> {
        let slot = self.value.lock().unwrap_or_else(PoisonError::into_inner);
        Snapshot { value: slot.clone(), version: self.version.load(Ordering::Relaxed) }
    }

    /// Brings `snapshot` up to date and returns whether it changed.
    ///
    /// Never waits, so a writer that is preempted in the middle of a publish cannot hold up a
    /// real-time thread: when another thread has the lock, the snapshot stays as it is and
    /// the next call takes the new value.
    pub fn refresh(&self, snapshot: &mut Snapshot<T>) -> bool {
        if self.version.load(Ordering::Acquire) == snapshot.version {
            return false;
        }
        let slot = match self.value.try_lock() {
            Ok(slot) => slot,
            Err(TryLockError::Poisoned(slot)) => slot.into_inner(),
            Err(TryLockError::WouldBlock) => return false,
        };
        snapshot.value.clone_from(&slot);
        snapshot.version = self.version.load(Ordering::Relaxed);
        true
    }
}
