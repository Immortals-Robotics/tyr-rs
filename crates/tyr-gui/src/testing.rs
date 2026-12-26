//! What tests share: a recorded session in a directory that is gone when the test is over, and
//! the texts that a frame drew.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use base::{Duration, Timestamp};
use record::reader::{Reader, State};

use crate::demo;
use crate::index::{Index, Ingest};
use crate::panes::Session;

/// When every session made here starts.
pub(crate) const START: Timestamp = Timestamp::from_nanos(1_000_000_000_000);

/// A context that looks as the window does. What has a place or is cut depends on the fonts.
pub(crate) fn context() -> egui::Context {
    let ctx = egui::Context::default();
    crate::theme::apply(&ctx);
    ctx
}

/// The moment `seconds` into such a session.
pub(crate) fn at(seconds: f64) -> Timestamp {
    START + Duration::from_secs_f64(seconds)
}

/// A path in the temp directory that no other test has. Nothing is there yet, and what a test
/// puts there is removed with this, also when the test fails.
pub(crate) struct TempDir(PathBuf);

impl TempDir {
    pub(crate) fn new(label: &str) -> Self {
        static MADE: AtomicU64 = AtomicU64::new(0);
        let number = MADE.fetch_add(1, Ordering::Relaxed);
        let name = format!("tyr-gui-test-{}-{number}-{label}", std::process::id());
        Self(std::env::temp_dir().join(name))
    }

    pub(crate) fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        // A test may have removed it already, or never made it.
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Every text that was drawn, and where.
pub(crate) fn texts(output: &egui::FullOutput) -> Vec<(String, egui::Rect)> {
    fn note(shape: &egui::Shape, out: &mut Vec<(String, egui::Rect)>) {
        match shape {
            egui::Shape::Text(text) => {
                let rect = text.galley.rect.translate(text.pos.to_vec2());
                out.push((text.galley.text().to_string(), rect));
            }
            egui::Shape::Vec(shapes) => shapes.iter().for_each(|shape| note(shape, out)),
            _ => {}
        }
    }
    let mut out = Vec::new();
    output.shapes.iter().for_each(|clipped| note(&clipped.shape, &mut out));
    out
}

/// A recorded session, opened.
pub(crate) struct Recording {
    // Dropped in this order: Windows does not remove files that are still mapped.
    pub(crate) reader: Reader,
    pub(crate) dir: TempDir,
}

impl Recording {
    /// A finished demo session of `seconds` seconds.
    pub(crate) fn demo(label: &str, seconds: f64) -> Self {
        let dir = TempDir::new(label);
        demo::write(dir.path(), START, seconds).unwrap();
        Self::open(dir)
    }

    /// The session that was written into `dir`.
    pub(crate) fn open(dir: TempDir) -> Self {
        Self { reader: Reader::open(dir.path()).unwrap(), dir }
    }

    /// The index of all of it.
    pub(crate) fn index(&self) -> Index {
        self.index_in_batches(4096)
    }

    pub(crate) fn index_in_batches(&self, records: u64) -> Index {
        let (mut ingest, mut index) = (Ingest::default(), Index::default());
        while !index.complete {
            index.apply(ingest.run(&self.reader, records, true));
        }
        index
    }

    /// The session as a pane sees it.
    pub(crate) fn session<'a>(&'a self, index: &'a Index) -> Session<'a> {
        Session {
            serial: 1,
            reader: &self.reader,
            index,
            name: "test",
            dir: self.dir.path(),
            state: State::Closed,
            range: self.reader.time_range(),
            zero: self.reader.time_range().0,
        }
    }
}

#[test]
fn a_recording_is_removed_also_when_the_test_fails() {
    let mut path = PathBuf::new();
    let failed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let recording = Recording::demo("fails", 0.1);
        path = recording.dir.path().to_path_buf();
        assert!(path.exists());
        std::panic::resume_unwind(Box::new(()));
    }));
    assert!(failed.is_err() && path.starts_with(std::env::temp_dir()) && !path.exists());
}
