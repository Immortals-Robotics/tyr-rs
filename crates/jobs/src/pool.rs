#![allow(unsafe_code)]

use std::any::Any;
use std::cell::Cell;
use std::mem::forget;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;

type Payload = Box<dyn Any + Send>;

/// One `for_each` call with its types erased. `call` runs item `index` and returns the
/// payload if it panicked.
#[derive(Clone, Copy)]
struct Batch {
    call: unsafe fn(*const (), usize) -> Option<Payload>,
    data: *const (),
    count: usize,
}

// SAFETY: `data` points to a `Data<T, F>` with `T: Send` and `F: Sync` (the bounds of
// `for_each`), which stays alive until every worker has let go of the batch.
unsafe impl Send for Batch {}

struct Data<'a, T, F> {
    items: *mut T,
    f: &'a F,
}

struct State {
    /// The batch workers may join. `None` once all its indices are handed out.
    batch: Option<Batch>,
    /// Workers inside the current batch.
    busy: usize,
    /// The panic with the lowest index in the current batch.
    panic: Option<(usize, Payload)>,
    quit: bool,
}

struct Shared {
    state: Mutex<State>,
    start: Condvar,
    done: Condvar,
    /// The next index to hand out in the current batch.
    next: AtomicUsize,
}

impl Shared {
    /// Ignores poisoning: no user code runs under the lock, and unwinding out of `for_each`
    /// here would free data that workers still use.
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// A fixed set of worker threads that run the items of a slice in parallel.
///
/// Not `Sync`: only one thread uses a pool, and a job cannot capture the pool that runs it.
/// Two threads that both need workers create a pool each.
///
/// ```compile_fail,E0277
/// let jobs = jobs::Jobs::inline();
/// jobs.for_each(&mut [0; 4], |_, _| jobs.for_each(&mut [0; 4], |_, _| ()));
/// ```
pub struct Jobs {
    shared: Arc<Shared>,
    threads: Vec<JoinHandle<()>>,
    /// Set during `for_each`. A job on the calling thread can still reach the pool through
    /// a thread-local; it then runs its batch inline.
    in_use: Cell<bool>,
}

impl Jobs {
    /// Spawns `workers` threads named `name` plus their index. Each runs `init(index)` once
    /// before it takes jobs. The calling thread takes jobs too, so for N cores pass N - 1.
    ///
    /// In the live stack `init` should raise the worker's priority above normal. Otherwise
    /// Linux sometimes wakes a worker on the caller's core, where it waits for milliseconds.
    /// The batch still completes, but with one thread less.
    ///
    /// Linux shows only the first 15 bytes of a thread name.
    ///
    /// # Panics
    /// If the OS refuses to create a thread.
    pub fn new(workers: usize, name: &str, init: Option<fn(usize)>) -> Self {
        let state = State { batch: None, busy: 0, panic: None, quit: false };
        let shared = Arc::new(Shared {
            state: Mutex::new(state),
            start: Condvar::new(),
            done: Condvar::new(),
            next: AtomicUsize::new(0),
        });
        let mut jobs = Self { shared, threads: Vec::with_capacity(workers), in_use: Cell::new(false) };
        for index in 0..workers {
            let shared = Arc::clone(&jobs.shared);
            let thread = std::thread::Builder::new()
                .name(format!("{name}{index}"))
                .spawn(move || {
                    if let Some(init) = init {
                        init(index);
                    }
                    work(&shared);
                })
                .expect("the OS can create the worker threads at start-up");
            jobs.threads.push(thread);
        }
        jobs
    }

    /// A pool without threads: every job runs on the caller, in order.
    pub fn inline() -> Self {
        Self::new(0, "", None)
    }

    /// Runs `f(index, &mut items[index])` for every item and returns when all are done.
    ///
    /// If jobs panic, the others still run, and the panic with the lowest index is then
    /// resumed on the caller. Does not allocate.
    pub fn for_each<T: Send, F: Fn(usize, &mut T) + Sync>(&self, items: &mut [T], f: F) {
        let data = Data { items: items.as_mut_ptr(), f: &f };
        let batch = Batch { call: call::<T, F>, data: (&raw const data).cast(), count: items.len() };

        // One item gains nothing from a worker, so it is not worth a wake-up.
        let panic = if self.threads.is_empty() || batch.count <= 1 || self.in_use.get() {
            // SAFETY: `data` outlives this call, and `next` starts at 0 and is used only here.
            unsafe { run(batch, &AtomicUsize::new(0)) }
        } else {
            self.in_use.set(true);
            let panic = self.run_shared(batch);
            self.in_use.set(false);
            panic
        };
        if let Some((_, payload)) = panic {
            resume_unwind(payload);
        }
    }

    /// Runs `batch` on the workers and the caller. Nothing in here may unwind: `batch.data`
    /// points into the caller's stack, and the workers use it until `busy` is back to 0.
    fn run_shared(&self, batch: Batch) -> Option<(usize, Payload)> {
        let shared = &*self.shared;
        // No worker is in a batch here, so nobody else touches `next`. The lock publishes it.
        shared.next.store(0, Ordering::Relaxed);
        shared.lock().batch = Some(batch);
        shared.start.notify_all();

        // SAFETY: `data` is alive, because `for_each` is still running, and all threads in
        // this batch draw from `shared.next`, which started at 0.
        let panic = unsafe { run(batch, &shared.next) };

        let mut state = shared.lock();
        // A worker that wakes up late must not join: the batch dies when this call returns.
        state.batch = None;
        while state.busy > 0 {
            state = shared.done.wait(state).unwrap_or_else(PoisonError::into_inner);
        }
        first_panic(state.panic.take(), panic)
    }
}

impl Drop for Jobs {
    /// Stops the workers and waits for them to exit.
    fn drop(&mut self) {
        self.shared.lock().quit = true;
        self.shared.start.notify_all();
        for thread in self.threads.drain(..) {
            // An error means `init` panicked, which the panic hook has already reported.
            let _ = thread.join();
        }
    }
}

/// The worker thread: join batches until the pool is dropped.
fn work(shared: &Shared) {
    let mut state = shared.lock();
    while !state.quit {
        let Some(batch) = state.batch else {
            state = shared.start.wait(state).unwrap_or_else(PoisonError::into_inner);
            continue;
        };
        state.busy += 1;
        drop(state);

        // SAFETY: the batch was still published when `busy` went up under the same lock, so
        // `for_each` cannot return, and `data` stays alive, until `busy` goes down below.
        let panic = unsafe { run(batch, &shared.next) };

        state = shared.lock();
        // All indices are handed out. This is still the same batch, because `busy` held it.
        state.batch = None;
        state.panic = first_panic(state.panic.take(), panic);
        state.busy -= 1;
        if state.busy == 0 {
            shared.done.notify_one();
        }
    }
}

/// Runs jobs until `next` runs past the end, and returns the panic with the lowest index.
///
/// # Safety
/// `batch.data` must be alive, and every thread in the batch must draw its indices from the
/// same `next`, which started at 0.
unsafe fn run(batch: Batch, next: &AtomicUsize) -> Option<(usize, Payload)> {
    let mut panic = None;
    loop {
        // Relaxed is enough: items and results are handed over under the lock.
        let index = next.fetch_add(1, Ordering::Relaxed);
        if index >= batch.count {
            return panic;
        }
        // SAFETY: `data` is alive by this function's contract, `index` is in range, and
        // `fetch_add` hands out each index once.
        if let Some(payload) = unsafe { (batch.call)(batch.data, index) } {
            panic = first_panic(panic, Some((index, payload)));
        }
    }
}

/// The monomorphised half of a batch: restores the types and runs one job.
///
/// The panic is caught here and not in `run`, because with hot reload this function is
/// compiled into the reloaded library. That library has its own copy of std, and std aborts
/// when a panic reaches the `catch_unwind` of another copy.
///
/// # Safety
/// `data` must point to a live `Data<T, F>`, and `index` must be in range and not in use by
/// any other call.
unsafe fn call<T, F: Fn(usize, &mut T)>(data: *const (), index: usize) -> Option<Payload> {
    // SAFETY: by contract `data` is a live `Data<T, F>`, which nobody writes to.
    let data = unsafe { &*data.cast::<Data<'_, T, F>>() };
    // SAFETY: `index` is in range of the slice `items` came from, which `for_each` borrows
    // mutably, and no other call has this index.
    let item = unsafe { &mut *data.items.add(index) };
    catch_unwind(AssertUnwindSafe(|| (data.f)(index, item))).err()
}

/// Keeps the panic with the lowest index, so the reported one does not depend on scheduling.
fn first_panic(a: Option<(usize, Payload)>, b: Option<(usize, Payload)>) -> Option<(usize, Payload)> {
    match (a, b) {
        (Some(a), Some(b)) => {
            let (first, other) = if a.0 < b.0 { (a, b) } else { (b, a) };
            // Leaked, because dropping a payload can itself panic, and an unwind here would
            // leave workers with a dangling batch.
            forget(other);
            Some(first)
        }
        (a, b) => a.or(b),
    }
}
