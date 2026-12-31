//! The session the viewer has open, and the worker thread that indexes it.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use base::Timestamp;
use record::reader::{Reader, State};
use record::store::Error;

use crate::index::{Index, Ingest};

/// Records per batch: small enough that the index is never locked for long, and that a
/// session being opened shows its first data at once.
const BATCH: u64 = 2048;
/// How often the worker looks for new records once it has caught up with a live session.
const IDLE: Duration = Duration::from_millis(4);
/// The least time between two repaints that the worker asks for.
const REPAINT: Duration = Duration::from_millis(15);

/// The serial number of the next session to be opened.
static OPENED: AtomicU64 = AtomicU64::new(1);

pub struct Source {
    /// Another number for every session that is opened, also when it is the same directory
    /// again. What was worked out from one session is thrown away when this changes.
    pub serial: u64,
    pub dir: PathBuf,
    /// The name of the session directory.
    pub name: String,
    /// See [`crate::panes::Session::zero`].
    pub zero: Timestamp,
    /// The reader of the UI thread. The worker has its own, so neither waits for the other.
    pub reader: Reader,
    /// As of the last [`Self::poll`].
    pub state: State,
    /// What the last poll failed with, for a damaged session.
    pub problem: Option<String>,
    index: Arc<Mutex<Index>>,
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl Source {
    /// Opens the session in `dir` and starts indexing it. `repaint` is called, from the
    /// worker thread, when the index has grown.
    pub fn open(dir: &Path, repaint: impl Fn() + Send + 'static) -> Result<Self, Error> {
        let reader = Reader::open(dir)?;
        let for_worker = Reader::open(dir)?;
        let index = Arc::new(Mutex::new(Index::default()));
        let stop = Arc::new(AtomicBool::new(false));
        let worker = {
            let (index, stop) = (Arc::clone(&index), Arc::clone(&stop));
            std::thread::Builder::new()
                .name("index".into())
                .spawn(move || ingest(for_worker, &index, &stop, repaint))?
        };
        let name =
            dir.file_name().map_or_else(|| dir.display().to_string(), |name| name.display().to_string());
        let state = reader.state();
        Ok(Self {
            serial: OPENED.fetch_add(1, Ordering::Relaxed),
            dir: dir.to_path_buf(),
            name,
            zero: reader.time_range().0,
            reader,
            state,
            problem: None,
            index,
            stop,
            worker: Some(worker),
        })
    }

    /// Takes in what was recorded since the last call. Once per frame.
    pub fn poll(&mut self) {
        if self.state != State::Live {
            self.reader.trim();
            self.reader.adopt_packed();
            return;
        }
        self.problem = self.reader.poll().err().map(|error| error.to_string());
        self.state = self.reader.state();
    }

    pub fn is_live(&self) -> bool {
        self.state == State::Live
    }

    /// The first and the newest timestamp.
    pub fn range(&self) -> (Timestamp, Timestamp) {
        self.reader.time_range()
    }

    /// The index as it is now. Hold it for one frame at most: the worker waits for it.
    pub fn index(&self) -> MutexGuard<'_, Index> {
        // The worker only appends, so what a panic left behind is still consistent.
        self.index.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Drop for Source {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(worker) = self.worker.take() {
            // A worker that panicked has nothing left to clean up.
            let _ = worker.join();
        }
    }
}

fn ingest(mut reader: Reader, index: &Mutex<Index>, stop: &AtomicBool, repaint: impl Fn()) {
    let mut ingest = Ingest::default();
    let mut last_repaint = Instant::now();
    let mut applied = None;
    while !stop.load(Ordering::Relaxed) {
        // A damaged session keeps what was read before the damage; the UI thread reports it.
        let _ = reader.poll();
        // Any state but live is final, so the records counted below are then all there are.
        let ended = reader.state() != State::Live;
        let before = reader.records();
        let batch = ingest.run(&reader, BATCH, ended);
        let (done, complete) = (batch.records_done, batch.complete);
        let caught_up = done == before;
        // A quiet live session brings nothing, and then nothing is told to redraw.
        let progress = Some((done, batch.records_seen, complete));
        if progress != applied {
            applied = progress;
            index.lock().unwrap_or_else(PoisonError::into_inner).apply(batch);
            if complete || caught_up || last_repaint.elapsed() >= REPAINT {
                repaint();
                last_repaint = Instant::now();
            }
        }
        if complete {
            return;
        }
        if caught_up {
            std::thread::sleep(IDLE);
        }
    }
}
