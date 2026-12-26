//! What tests share: a recorded session in a directory that is gone when the test is over, and
//! the texts that a frame drew.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use base::{Duration, Timestamp};
use record::reader::{Reader, State};

use egui::{Event, Modifiers, PointerButton, Pos2, Rect, Ui, vec2};

use crate::demo;
use crate::index::{Index, Ingest};
use crate::panes::{Action, Cx, Pick, Session, Simulator, Stack};
use crate::simulator::View;
use crate::transport::Transport;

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

/// One pane in a window, without a stack.
pub(crate) struct Desk<S> {
    pub(crate) ctx: egui::Context,
    /// The session that is open.
    pub(crate) recording: Option<(Recording, Index)>,
    pub(crate) state: S,
    pub(crate) simulator: View,
    pub(crate) pick: Pick,
    pub(crate) actions: Vec<Action>,
    texts: Vec<(String, Rect)>,
    draw: fn(&mut Ui, &mut Cx<'_>, &mut S),
}

impl<S> Desk<S> {
    pub(crate) fn new(state: S, draw: fn(&mut Ui, &mut Cx<'_>, &mut S)) -> Self {
        let recording = Recording::demo("desk", 0.1);
        let index = recording.index();
        Self {
            ctx: context(),
            recording: Some((recording, index)),
            state,
            simulator: View::default(),
            pick: Pick::default(),
            actions: vec![],
            texts: vec![],
            draw,
        }
    }

    /// Gives `run` what a pane gets in a frame.
    pub(crate) fn with(&mut self, run: impl FnOnce(&mut Cx<'_>, &mut S)) {
        let session = self.recording.as_ref().map(|(recording, index)| recording.session(index));
        let mut held = Default::default();
        let mut cx = Cx {
            session,
            stack: Stack::none(&mut held),
            simulator: Simulator { link: None, view: self.simulator.clone() },
            transport: &mut Transport::default(),
            ops: &Default::default(),
            config: &Default::default(),
            selected: &mut None,
            pick: &mut self.pick,
            gamepad: &Default::default(),
            step_by: &mut None,
            sites: &mut Default::default(),
            switched: &Default::default(),
            actions: &mut self.actions,
            gl: None,
            root: Path::new("."),
        };
        run(&mut cx, &mut self.state);
    }

    pub(crate) fn frame(&mut self, events: Vec<Event>) {
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(900.0, 900.0))),
            events,
            focused: true,
            ..Default::default()
        };
        let draw = self.draw;
        let ctx = self.ctx.clone();
        let mut output = ctx.run_ui(input, |ui| self.with(|cx, state| draw(ui, cx, state)));
        output.textures_delta.clear();
        self.texts = texts(&output);
    }

    pub(crate) fn shows(&self, text: &str) -> bool {
        self.texts.iter().any(|(shown, _)| shown.contains(text))
    }

    /// Where the first text is that has `text` in it.
    pub(crate) fn place(&self, text: &str) -> Pos2 {
        let found = self.texts.iter().find(|(shown, _)| shown.contains(text));
        found.unwrap_or_else(|| panic!("no {text:?} in {:?}", self.texts)).1.center()
    }

    pub(crate) fn click(&mut self, text: &str) {
        self.click_at(self.place(text));
    }

    pub(crate) fn click_at(&mut self, at: Pos2) {
        self.frame(vec![Event::PointerMoved(at)]);
        for pressed in [true, false] {
            let (button, modifiers) = (PointerButton::Primary, Modifiers::NONE);
            self.frame(vec![Event::PointerButton { pos: at, button, pressed, modifiers }]);
        }
        self.frame(vec![]);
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
