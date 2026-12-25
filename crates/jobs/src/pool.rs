#![allow(unsafe_code)]

use std::any::Any;
use std::mem::forget;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;

type Payload = Box<dyn Any + Send>;

/// The index of a job that panicked, and what it panicked with.
type Panic = (usize, Payload);

/// Planner jobs may keep large structs on the stack, and std's default is only 2 MiB. A job
/// that fits on the main thread (8 MiB on Linux and macOS) must not overflow on a worker.
const WORKER_STACK: usize = 8 << 20;

/// One `for_each` call with its types erased. `call` runs item `index` with the scratch of
/// `worker` and returns the payload if it panicked.
#[derive(Clone, Copy)]
struct Batch {
    call: unsafe fn(*const (), worker: usize, index: usize) -> Option<Payload>,
    drop_payload: fn(Payload),
    data: *const (),
    count: usize,
}

// SAFETY: `data` points to a `Data<S, T, F>` with `S: Send`, `T: Send` and `F: Sync` (the
// bounds of `for_each_with`), which stays alive until every worker has let go of the batch.
unsafe impl Send for Batch {}

struct Data<'a, S, T, F> {
    scratch: *mut S,
    items: *mut T,
    f: &'a F,
}

struct State {
    /// The batch workers may join. `None` once all its indices are handed out.
    batch: Option<Batch>,
    /// Workers inside the current batch.
    busy: usize,
    /// The panic with the lowest index in the current batch.
    panic: Option<Panic>,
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
/// A call borrows the pool mutably, so a job cannot use the pool that runs it. Two threads
/// that both need workers create a pool each.
///
/// ```compile_fail,E0499
/// let mut jobs = jobs::Jobs::inline();
/// jobs.for_each(&mut [0; 4], |_, _| jobs.for_each(&mut [0; 4], |_, _| ()));
/// ```
///
/// A call wakes every worker, which costs about 10 µs with 3 workers against 0.1 µs for an
/// inline call. That is nothing for jobs of 0.4 ms and too much for a cheap loop.
///
/// With hot reload the host creates the pool, and the reloaded library runs its own copy of
/// this code on it. Host and library must be built from the same `jobs` source.
pub struct Jobs {
    shared: Arc<Shared>,
    threads: Vec<JoinHandle<()>>,
}

impl Jobs {
    /// Spawns `workers` threads with 8 MiB of stack, named `name` plus their index. Each runs `init(index)` once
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
        // On Apple platforms std allocates these at first use, which would be in a `for_each`.
        drop(shared.lock());
        shared.start.notify_all();
        shared.done.notify_one();
        let mut jobs = Self { shared, threads: Vec::with_capacity(workers) };
        for index in 0..workers {
            let shared = Arc::clone(&jobs.shared);
            let thread = std::thread::Builder::new()
                .name(format!("{name}{index}"))
                .stack_size(WORKER_STACK)
                .spawn(move || {
                    if let Some(init) = init {
                        init(index);
                    }
                    // The caller of `for_each` is worker 0.
                    work(&shared, index + 1);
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
    pub fn for_each<T: Send>(&mut self, items: &mut [T], f: impl Fn(usize, &mut T) + Sync) {
        // Takes no memory, and is long enough for any number of workers.
        let mut no_scratch = [(); usize::MAX];
        self.for_each_with(&mut no_scratch, items, |(), index, item| f(index, item));
    }

    /// [`for_each`](Self::for_each) with scratch memory per thread: runs
    /// `f(&mut scratch[worker], index, &mut items[index])`, where the calling thread is
    /// worker 0 and the pool's threads are 1 and up.
    ///
    /// Which worker runs an item, and what it ran before, depends on scheduling. So a job
    /// must reset what it reads from the scratch, or results differ from run to run.
    ///
    /// ```
    /// let mut jobs = jobs::Jobs::new(2, "planner-", None);
    /// let mut scratch = [const { Vec::new() }; 3];
    /// let mut sums = [0; 16];
    /// jobs.for_each_with(&mut scratch, &mut sums, |path, robot, sum| {
    ///     path.clear();
    ///     path.extend(0..=robot);
    ///     *sum = path.iter().sum();
    /// });
    /// assert_eq!(sums[4], 10);
    /// ```
    ///
    /// # Panics
    /// If `scratch` has fewer elements than the pool has workers plus one.
    pub fn for_each_with<S: Send, T: Send, F>(&mut self, scratch: &mut [S], items: &mut [T], f: F)
    where
        F: Fn(&mut S, usize, &mut T) + Sync,
    {
        assert!(scratch.len() > self.threads.len(), "one scratch element per worker and one for the caller");
        let data = Data { scratch: scratch.as_mut_ptr(), items: items.as_mut_ptr(), f: &f };
        let batch = Batch {
            call: call::<S, T, F>,
            drop_payload: drop_payload::<F>,
            data: (&raw const data).cast(),
            count: items.len(),
        };

        // One item gains nothing from a worker, so it is not worth a wake-up.
        let panic = if self.threads.is_empty() || batch.count <= 1 {
            // SAFETY: `data` outlives this call, `next` starts at 0, and only this thread runs
            // the batch.
            unsafe { run(batch, 0, &AtomicUsize::new(0)) }
        } else {
            self.run_shared(batch)
        };
        if let Some((_, payload)) = panic {
            resume_unwind(payload);
        }
    }

    /// Runs `batch` on the workers and the caller. Nothing in here may unwind: `batch.data`
    /// points into the caller's stack, and the workers use it until `busy` is back to 0.
    fn run_shared(&mut self, batch: Batch) -> Option<Panic> {
        let shared = &*self.shared;
        // No worker is in a batch here, so nobody else touches `next`. The lock publishes it.
        shared.next.store(0, Ordering::Relaxed);
        shared.lock().batch = Some(batch);
        shared.start.notify_all();

        // SAFETY: `data` is alive, because `for_each` is still running, and all threads in
        // this batch draw from `shared.next`, which started at 0. The pool's threads are
        // workers 1 and up.
        let panic = unsafe { run(batch, 0, &shared.next) };

        let mut state = shared.lock();
        // A worker that wakes up late must not join: the batch dies when this call returns.
        state.batch = None;
        while state.busy > 0 {
            state = shared.done.wait(state).unwrap_or_else(PoisonError::into_inner);
        }
        let others = state.panic.take();
        drop(state);
        first_panic(&batch, others, panic)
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
fn work(shared: &Shared, worker: usize) {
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
        // Each thread of the pool has its own `worker`, and there is scratch for all of them.
        let panic = unsafe { run(batch, worker, &shared.next) };

        state = shared.lock();
        // All indices are handed out. This is still the same batch, because `busy` held it.
        state.batch = None;
        let other;
        (state.panic, other) = order(state.panic.take(), panic);
        if let Some((_, payload)) = other {
            // Not under the lock, because this runs user code. `busy` still holds the batch.
            drop(state);
            (batch.drop_payload)(payload);
            state = shared.lock();
        }
        state.busy -= 1;
        if state.busy == 0 {
            shared.done.notify_one();
        }
    }
}

/// Runs jobs until `next` runs past the end, and returns the panic with the lowest index.
///
/// # Safety
/// `batch.data` must be alive, every thread in the batch must draw its indices from the same
/// `next`, which started at 0, and `worker` must be in range of the scratch and different for
/// each of those threads.
unsafe fn run(batch: Batch, worker: usize, next: &AtomicUsize) -> Option<Panic> {
    let mut panic = None;
    loop {
        // Relaxed is enough: items and results are handed over under the lock.
        let index = next.fetch_add(1, Ordering::Relaxed);
        if index >= batch.count {
            return panic;
        }
        // SAFETY: by this function's contract `data` is alive and `worker` is this thread's
        // own. `index` is in range, and `fetch_add` hands out each index once.
        if let Some(payload) = unsafe { (batch.call)(batch.data, worker, index) } {
            panic = first_panic(&batch, panic, Some((index, payload)));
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
/// `data` must point to a live `Data<S, T, F>`, and `worker` and `index` must be in range and
/// not in use by any other call.
unsafe fn call<S, T, F>(data: *const (), worker: usize, index: usize) -> Option<Payload>
where
    F: Fn(&mut S, usize, &mut T),
{
    // SAFETY: by contract `data` is a live `Data<S, T, F>`, which nobody writes to.
    let data = unsafe { &*data.cast::<Data<'_, S, T, F>>() };
    // SAFETY: `worker` is in range of the slice `scratch` came from, which `for_each_with`
    // borrows mutably, and no other call has this worker at the same time.
    let scratch = unsafe { &mut *data.scratch.add(worker) };
    // SAFETY: `index` is in range of the slice `items` came from, which `for_each_with`
    // borrows mutably, and no other call has this index.
    let item = unsafe { &mut *data.items.add(index) };
    catch_unwind(AssertUnwindSafe(|| (data.f)(scratch, index, item))).err()
}

/// Drops the payload of a panic that is not reported. If that panics too, the second payload
/// is leaked: an unwind here would leave workers with a dangling batch.
///
/// Generic for the same reason as `call`: the panic must be caught in the reloaded library.
#[allow(clippy::extra_unused_type_parameters)]
fn drop_payload<F>(payload: Payload) {
    if let Err(second) = catch_unwind(AssertUnwindSafe(|| drop(payload))) {
        forget(second);
    }
}

/// Puts the panic with the lowest index first. The second is `None` unless both are panics.
fn order(a: Option<Panic>, b: Option<Panic>) -> (Option<Panic>, Option<Panic>) {
    match (&a, &b) {
        (None, _) => (b, a),
        (Some(x), Some(y)) if y.0 < x.0 => (b, a),
        _ => (a, b),
    }
}

/// Keeps the panic with the lowest index, so the reported one does not depend on scheduling,
/// and drops the other.
fn first_panic(batch: &Batch, a: Option<Panic>, b: Option<Panic>) -> Option<Panic> {
    let (first, other) = order(a, b);
    if let Some((_, payload)) = other {
        (batch.drop_payload)(payload);
    }
    first
}
