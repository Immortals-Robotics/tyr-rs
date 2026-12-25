//! Replays the game from the cursor on with the AI as it is built now, and switches between the
//! original and what came out, at the same moment.
//!
//! `tyr replay` does the work, and leaves a session of its own that keeps the original's times. It
//! begins at the last snapshot of the state before the cursor, which are 2 s apart. Both sessions stay
//! open, so switching is a matter of a frame.

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use base::{Duration, Timestamp};
use egui::{Button, ComboBox, Key, RichText, Ui};

use crate::panes::{Action, Cx};
use crate::source::Source;
use crate::timefmt;
use crate::transport::{Mode, Transport};
use crate::tyr::{self, STOPPED, Scratch, Task};

/// How much is replayed from the cursor on, in seconds. `None` is all that there is.
const LENGTHS: [Option<i64>; 4] = [Some(3), Some(10), Some(30), None];

/// What switches between the original and the replay.
pub const SWITCH: Key = Key::R;

pub struct State {
    length: Option<i64>,
    running: Option<Running>,
    pair: Option<Pair>,
    scratch: Scratch,
}

struct Running {
    task: Task<Done>,
    /// The cursor when it was asked for.
    at: Timestamp,
}

/// What a run left.
struct Done {
    session: PathBuf,
    report: Report,
}

/// An original and its replay. One of them is on the screen.
struct Pair {
    /// The one that is not on the screen.
    other: Source,
    replay_shown: bool,
    report: Report,
}

/// What `tyr replay` says about it.
#[derive(Clone, Debug, Default, PartialEq)]
struct Report {
    /// All of it, without the times of the log.
    text: String,
    /// The line about what comes out different.
    result: String,
    /// The first output that differs.
    differs: Option<Timestamp>,
    /// Some module could not go on from the snapshot.
    afresh: bool,
}

impl Default for State {
    fn default() -> Self {
        Self { length: Some(10), running: None, pair: None, scratch: Scratch::new("replays") }
    }
}

impl State {
    /// Another session is on the screen now, or none.
    pub fn forget(&mut self) {
        (self.running, self.pair) = (None, None);
    }

    /// Starts a replay of the original from the cursor on. `shown` is the session on the screen.
    pub fn start(&mut self, shown: &Source, cursor: Timestamp, ctx: &egui::Context) -> Result<(), String> {
        let (original, replayed) = match &self.pair {
            Some(pair) if pair.replay_shown => (&pair.other, Some(shown)),
            Some(pair) => (shown, Some(&pair.other)),
            None => (shown, None),
        };
        let from = cursor - original.range().0;
        let to = self.length.map(|seconds| from + Duration::from_secs(seconds));
        let session = original.dir.clone();
        let (dir, old) = self.scratch.next(replayed.map(|source| source.dir.as_path()));
        let work = move |stop: &AtomicBool| {
            tyr::remove(old);
            run(&session, &dir, from, to, stop)
        };
        let ctx = ctx.clone();
        // One that is going on is not wanted any more.
        self.running = None;
        let task = Task::start("replay", work, move || ctx.request_repaint());
        let task = task.map_err(|error| format!("Cannot start a thread: {error}"))?;
        self.running = Some(Running { task, at: cursor });
        Ok(())
    }

    /// Once a run is done, shows what came out, at the moment that it was asked for. Returns what went
    /// wrong.
    pub fn poll(
        &mut self,
        shown: &mut Option<Source>,
        transport: &mut Transport,
        ctx: &egui::Context,
    ) -> Option<String> {
        let running = self.running.as_ref()?;
        let outcome = running.task.poll()?;
        let at = running.at;
        self.running = None;
        let failed = |why: &str| Some(format!("The replay did not work. {why}"));
        let done = match outcome {
            Ok(done) => done,
            Err(why) if why == STOPPED => return None,
            // A program that does not know what it is asked explains itself at length.
            Err(why) => return failed(&why.lines().take(4).collect::<Vec<_>>().join("\n")),
        };
        let repaint = ctx.clone();
        let mut replay = match Source::open(&done.session, move || repaint.request_repaint()) {
            Ok(replay) => replay,
            Err(error) => return failed(&error.to_string()),
        };
        let was_shown = shown.take()?;
        let original = match self.pair.take() {
            Some(pair) if pair.replay_shown => pair.other,
            _ => was_shown,
        };
        (replay.zero, replay.name) = (original.zero, original.name.clone());
        *shown = Some(replay);
        self.pair = Some(Pair { other: original, replay_shown: true, report: done.report });
        transport.seek(at);
        None
    }

    /// Shows the other one of the pair, at the same moment.
    pub fn switch(&mut self, shown: &mut Option<Source>, transport: &mut Transport) {
        let (Some(pair), Some(shown)) = (&mut self.pair, shown) else { return };
        std::mem::swap(&mut pair.other, shown);
        pair.replay_shown = !pair.replay_shown;
        if transport.mode == Mode::Follow {
            // The other one ends somewhere else.
            transport.seek(transport.cursor);
        }
    }

    /// Whether what is on the screen came out of a replay.
    pub fn is_shown(&self) -> bool {
        self.pair.as_ref().is_some_and(|pair| pair.replay_shown)
    }
}

/// The program counts from the first moment of the session. All digits, so that not one tick is missed.
fn seconds(time: Duration) -> String {
    let ns = time.as_nanos().max(0);
    format!("{}.{:09}", ns / 1_000_000_000, ns % 1_000_000_000)
}

fn run(
    session: &Path,
    dir: &Path,
    from: Duration,
    to: Option<Duration>,
    stop: &AtomicBool,
) -> Result<Done, String> {
    let record = dir.join("sessions");
    let said = tyr::run(dir, stop, |command| {
        command.arg("replay").arg(session).arg("--from").arg(seconds(from));
        if let Some(to) = to {
            command.arg("--to").arg(seconds(to));
        }
        command.arg("--record").arg(&record);
    })?;
    Ok(Done { session: tyr::session_in(&record)?, report: report(&said) })
}

fn report(said: &str) -> Report {
    // `1798230383.445901s INFO shell began with a snapshot at 4.065 s`
    let lines = said.lines().map(|line| line.splitn(4, ' ').nth(3).unwrap_or(line));
    let lines: Vec<_> = lines.filter(|line| !line.starts_with("recorded to")).collect();
    let result = lines.last().copied().unwrap_or_default();
    // `3 of 2010 outputs differ, the first is the Commands of soccer blue tick 412 at 1798230383.445901s`
    let (result, first) = result.split_once(", the first is").unwrap_or((result, ""));
    let time = first.rsplit_once(" at ").and_then(|(_, time)| time.strip_suffix('s')?.parse().ok());
    // It is rounded, and the cursor must not be before it.
    let differs = time.map(|time| Timestamp::from_secs_f64(time) + Duration::from_micros(1));
    Report {
        text: lines.join("\n"),
        // There is not much room for it, and the whole text is in the tooltip.
        result: result.replace(" outputs", ""),
        differs,
        afresh: lines.iter().any(|line| line.contains("started afresh")),
    }
}

/// The controls, from the right end of what is free in the row.
pub fn ui(ui: &mut Ui, cx: &mut Cx<'_>, state: &mut State) {
    let Some(session) = cx.session else { return };
    if state.running.is_some() {
        if ui.button("Cancel").clicked() {
            state.running = None;
        }
        ui.label("Replaying");
        ui.spinner();
    } else {
        length(ui, &mut state.length);
        // At the end there is nothing to replay; a session that is followed is always there.
        let any = cx.transport.cursor < session.range.1;
        let button = ui.add_enabled(any, Button::new("Replay from here"));
        let button = button.on_hover_text(
            "Give the recorded camera and referee packets to the AI as it is built now, and show what it \
             does. After a change build it first: cargo build -p tyr, with --release if this window was \
             built so.\n\
             It begins at the last snapshot before the cursor, up to 2 s earlier, so at the cursor the AI \
             is in a state that it made itself. The configuration is the recorded one. The world does not \
             answer: robots and ball go on as they did in the recording.",
        );
        let why_not = "Nothing was recorded after the cursor. Go back to the moment first.";
        if button.on_disabled_hover_text(why_not).clicked() {
            cx.actions.push(Action::Replay);
        }
    }
    let Some(pair) = &state.pair else { return };
    ui.separator();
    result(ui, cx.transport, pair);
    // From right to left.
    for (replay, name) in [(true, "Replay"), (false, "Original")] {
        let button = Button::selectable(pair.replay_shown == replay, name).frame_when_inactive(true);
        let hint = "Show the original or the replay at this moment (R switches)";
        if ui.add(button).on_hover_text(hint).clicked() && pair.replay_shown != replay {
            cx.actions.push(Action::SwitchReplay);
        }
    }
}

fn length(ui: &mut Ui, length: &mut Option<i64>) {
    let name = |length: Option<i64>| length.map_or("to the end".into(), |seconds| format!("{seconds} s"));
    let combo = ComboBox::from_id_salt("replay length").width(76.0).selected_text(name(*length));
    let combo = combo.show_ui(ui, |ui| {
        for choice in LENGTHS {
            ui.selectable_value(length, choice, name(choice));
        }
    });
    combo.response.on_hover_text("How much is replayed from the cursor on");
}

/// What came out different, and the way to it.
fn result(ui: &mut Ui, transport: &mut Transport, pair: &Pair) {
    let Report { text, result, differs, afresh } = &pair.report;
    let mut label = RichText::new(result);
    if *afresh {
        label = label.color(ui.visuals().warn_fg_color);
    }
    let Some(first) = *differs else {
        ui.label(label).on_hover_text(text);
        return;
    };
    let zero = pair.other.zero;
    let hint = format!("{text}\n\nClick: go to the first difference, at {}", timefmt::session(first, zero));
    if ui.button(label).on_hover_text(hint).clicked() {
        transport.seek(first);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{START, TempDir};

    const SAID: &str = "\
1798230383.445901s INFO shell began with a snapshot at 4.065 s
1798230383.445923s INFO shell soccer blue started afresh: the snapshot has no state that this build can use
1798230383.445924s INFO shell recorded to out/2026-12-25_20-26-23
1798230383.445925s INFO shell 3 of 2010 outputs differ, the first is the Commands of soccer blue tick 412 at 1798230380.123457s
";

    #[test]
    fn the_report_says_what_differs_and_since_when() {
        let differs = report(SAID);
        assert_eq!(differs.result, "3 of 2010 differ");
        assert!(differs.afresh && differs.text.starts_with("began with") && !differs.text.contains("out/"));
        // The tick may have started up to half a microsecond after the time that is printed.
        let tick = Timestamp::from_nanos(1_798_230_380_123_457_499);
        let first = differs.differs.unwrap();
        assert!(first >= tick && first - tick < Duration::from_micros(3), "{first:?}");

        let same = report("1.5s INFO shell all 1263 outputs are the same\n");
        assert_eq!((same.result.as_str(), same.differs, same.afresh), ("all 1263 are the same", None, false));
        // Of a tick that is missing there is no time.
        let missing =
            report("1.5s INFO shell 1 of 2 outputs differ, the first is the tick of soccer blue tick 4");
        assert_eq!((missing.result.as_str(), missing.differs), ("1 of 2 differ", None));
        assert_eq!(report(""), Report::default());
    }

    #[test]
    fn not_a_digit_of_the_time_is_lost() {
        assert_eq!(seconds(Duration::from_nanos(4_065_000_001)), "4.065000001");
        assert_eq!(seconds(Duration::from_nanos(-5)), "0.000000000");
    }

    /// The state after a run that left a session from 2 s to 3 s into the original.
    fn replayed(state: &mut State, shown: &mut Option<Source>, transport: &mut Transport, dir: &TempDir) {
        let session = dir.path().join(state.scratch.next(None).0.file_name().unwrap());
        crate::demo::write(&session, START + Duration::from_secs(2), 1.0).unwrap();
        let task = Task::start("test", |_| Ok(Done { session, report: report(SAID) }), || {}).unwrap();
        state.running = Some(Running { task, at: transport.cursor });
        while state.running.is_some() {
            assert_eq!(state.poll(shown, transport, &egui::Context::default()), None);
            std::thread::yield_now();
        }
    }

    #[test]
    fn the_original_and_the_replay_are_shown_at_the_same_moment() {
        let (original, replays) = (TempDir::new("original"), TempDir::new("replays"));
        crate::demo::write(original.path(), START, 4.0).unwrap();
        let mut shown = Some(Source::open(original.path(), || {}).unwrap());
        let (mut state, mut transport) = (State::default(), Transport::default());
        let at = START + Duration::from_millis(2500);
        (transport.cursor, transport.mode) = (at, Mode::Playing);
        replayed(&mut state, &mut shown, &mut transport, &replays);
        assert!(state.is_shown());
        assert_eq!((transport.cursor, transport.mode), (at, Mode::Paused));
        let replay = shown.as_ref().unwrap();
        assert_eq!(replay.range().0, START + Duration::from_secs(2));
        assert_eq!(replay.zero, START, "times count from the start of the original");

        state.switch(&mut shown, &mut transport);
        assert!(!state.is_shown() && shown.as_ref().unwrap().dir == original.path());
        assert_eq!(transport.cursor, at);

        // Again, with the original on the screen and then with the replay: the original stays.
        for _ in 0..2 {
            replayed(&mut state, &mut shown, &mut transport, &replays);
            assert!(state.is_shown());
            let pair = state.pair.as_ref().unwrap();
            assert_eq!(pair.other.dir, original.path());
            assert_eq!(shown.as_ref().unwrap().zero, START);
        }
        state.forget();
        state.switch(&mut shown, &mut transport);
        assert!(!state.is_shown() && shown.is_some());
    }

    #[test]
    fn a_run_that_fails_leaves_the_screen_as_it_is() {
        let original = TempDir::new("failed");
        crate::demo::write(original.path(), START, 0.1).unwrap();
        let mut shown = Some(Source::open(original.path(), || {}).unwrap());
        let serial = shown.as_ref().unwrap().serial;
        let (mut state, mut transport) = (State::default(), Transport::default());
        for (why, told) in [("It failed.\na\nb\nc\nd", true), (STOPPED, false)] {
            let task = Task::start("test", |_| Err(why.into()), || {}).unwrap();
            state.running = Some(Running { task, at: START });
            let problem = loop {
                let problem = state.poll(&mut shown, &mut transport, &egui::Context::default());
                if state.running.is_none() {
                    break problem;
                }
                std::thread::yield_now();
            };
            assert_eq!(problem.is_some(), told, "{problem:?}");
            assert!(problem.is_none_or(|text| text.ends_with("It failed.\na\nb\nc")));
            assert!(state.pair.is_none() && shown.as_ref().unwrap().serial == serial);
        }
    }
}
