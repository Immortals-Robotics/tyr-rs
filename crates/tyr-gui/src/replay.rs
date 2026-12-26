//! Replays the game from the cursor on with the AI as it is built now, and switches between the
//! original and what came out, at the same moment.
//!
//! `tyr replay` does the work, and leaves a session of its own that keeps the original's times. It
//! begins at the last snapshot of the state before the cursor, which are 2 s apart. Both sessions stay
//! open, so switching is a matter of a frame.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use base::{Duration, Timestamp};
use egui::{Button, ComboBox, Key, RichText, Ui};

use crate::panes::plays::file::USER;
use crate::panes::{Action, Cx};
use crate::source::Source;
use crate::timefmt;
use crate::transport::{Mode, Transport};
use crate::tyr::{self, STOPPED, Scratch, Task};
use crate::widgets::icons;

/// How much is replayed from the cursor on, in seconds. `None` is all that there is.
const LENGTHS: [Option<i64>; 4] = [Some(3), Some(10), Some(30), None];

/// What switches between the original and the replay.
pub const SWITCH: Key = Key::R;

pub struct State {
    length: Option<i64>,
    /// The replay uses the configuration file as it is saved now, and not what was recorded.
    from_file: bool,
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
    /// Where the replay was asked for, until it is on the screen for the first time.
    asked: Option<Timestamp>,
    /// The moment that was on the screen, when the one that is shown now does not have it, and the
    /// nearest that it has.
    cut: Option<(Timestamp, Timestamp)>,
}

/// What a run has to do.
#[derive(Debug, PartialEq)]
struct Order {
    session: PathBuf,
    from: Duration,
    to: Option<Duration>,
    /// Instead of the recorded configuration.
    config: Option<PathBuf>,
    dir: PathBuf,
    /// What no one looks at any more.
    old: Vec<PathBuf>,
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
    /// Some module could not go on from the snapshot, the new code panicked, or something is wrong with
    /// the configuration file.
    warns: bool,
}

impl Default for State {
    fn default() -> Self {
        Self {
            length: Some(10),
            from_file: false,
            running: None,
            pair: None,
            scratch: Scratch::new("replays"),
        }
    }
}

impl State {
    /// Another session is on the screen now, or none.
    pub fn forget(&mut self) {
        (self.running, self.pair) = (None, None);
    }

    /// Starts a replay of the original from the cursor on. `shown` is the session on the screen, and
    /// `config` the configuration file.
    pub fn start(
        &mut self,
        shown: &Source,
        cursor: Timestamp,
        config: &Path,
        ctx: &egui::Context,
    ) -> Result<(), String> {
        let order = self.order(shown, cursor, config);
        let work = move |stop: &AtomicBool| run(order, stop);
        let ctx = ctx.clone();
        // One that is going on is not wanted any more.
        self.running = None;
        let task = Task::start("replay", work, move || ctx.request_repaint());
        let task = task.map_err(|error| format!("Cannot start a thread: {error}"))?;
        self.running = Some(Running { task, at: cursor });
        Ok(())
    }

    fn order(&mut self, shown: &Source, cursor: Timestamp, config: &Path) -> Order {
        let (original, replayed) = match &self.pair {
            Some(pair) if pair.replay_shown => (&pair.other, Some(shown)),
            Some(pair) => (shown, Some(&pair.other)),
            None => (shown, None),
        };
        let from = cursor - original.range().0;
        let to = self.length.map(|seconds| from + Duration::from_secs(seconds));
        let (dir, old) = self.scratch.next(replayed.map(|source| source.dir.as_path()));
        let config = self.from_file.then(|| config.to_path_buf());
        Order { session: original.dir.clone(), from, to, config, dir, old }
    }

    /// Once a run is done, shows what came out, at the moment that it was asked for. Who went back to
    /// what is live now stays there. Returns what went wrong.
    pub fn poll(
        &mut self,
        shown: &mut Option<Source>,
        transport: &mut Transport,
        ctx: &egui::Context,
    ) -> Option<String> {
        if let Some(pair) = &mut self.pair {
            // The original may go on, and what can be replayed of it with it.
            pair.other.poll();
        }
        let running = self.running.as_ref()?;
        let outcome = running.task.poll()?;
        let at = running.at;
        self.running = None;
        let failed = |why: &str| Some(format!("The replay did not work. {why}"));
        let done = match outcome {
            Ok(done) => done,
            Err(why) if why == STOPPED => return None,
            Err(why) => return failed(&reason(&why)),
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
        let mut pair =
            Pair { other: replay, replay_shown: false, report: done.report, asked: Some(at), cut: None };
        let mut original = original;
        if transport.mode != Mode::Follow {
            pair.switch(&mut original, transport);
        }
        (*shown, self.pair) = (Some(original), Some(pair));
        None
    }

    /// Shows the other one of the pair, at the same moment.
    pub fn switch(&mut self, shown: &mut Option<Source>, transport: &mut Transport) {
        if let (Some(pair), Some(shown)) = (&mut self.pair, shown) {
            pair.switch(shown, transport);
        }
    }

    /// The end of the original, when what is on the screen ends at `shown`.
    fn end(&self, shown: Timestamp) -> Timestamp {
        let original = self.pair.as_ref().filter(|pair| pair.replay_shown);
        original.map_or(shown, |pair| pair.other.range().1)
    }

    /// Whether what is on the screen came out of a replay.
    pub fn is_shown(&self) -> bool {
        self.pair.as_ref().is_some_and(|pair| pair.replay_shown)
    }
}

impl Order {
    /// Where the new session goes.
    fn record(&self) -> PathBuf {
        self.dir.join("sessions")
    }

    /// What the program is asked.
    fn arguments(&self) -> Vec<OsString> {
        let mut all = vec!["replay".into(), self.session.clone().into()];
        let mut add = |option: &str, value: OsString| all.extend([option.into(), value]);
        add("--from", seconds(self.from).into());
        if let Some(to) = self.to {
            add("--to", seconds(to).into());
        }
        if let Some(config) = &self.config {
            add("--config", config.into());
            add("--user", USER.into());
        }
        add("--record", self.record().into());
        all
    }
}

impl Pair {
    fn switch(&mut self, shown: &mut Source, transport: &mut Transport) {
        std::mem::swap(&mut self.other, shown);
        self.replay_shown = !self.replay_shown;
        if let Some(asked) = self.asked.take() {
            transport.seek(asked);
        } else if transport.mode == Mode::Follow {
            // The other one ends somewhere else.
            transport.seek(transport.cursor);
        }
        // Someone who did not go elsewhere meanwhile is back where they were.
        let cut = self.cut.filter(|(_, nearest)| *nearest == transport.cursor);
        let wanted = cut.map_or(transport.cursor, |(wanted, _)| wanted);
        let (start, end) = shown.range();
        transport.cursor = wanted.clamp(start, end);
        self.cut = (transport.cursor != wanted).then_some((wanted, transport.cursor));
    }
}

/// The program counts from the first moment of the session. All digits, so that not one tick is missed.
fn seconds(time: Duration) -> String {
    let ns = time.as_nanos().max(0);
    format!("{}.{:09}", ns / 1_000_000_000, ns % 1_000_000_000)
}

fn run(order: Order, stop: &AtomicBool) -> Result<Done, String> {
    let (record, arguments) = (order.record(), order.arguments());
    tyr::remove(order.old);
    let said = tyr::run(&order.dir, stop, |command| {
        command.args(arguments);
    })?;
    let mut report = report(&said);
    if let Some(config) = &order.config {
        let text = format!("with the configuration in {} and {USER}\n{}", config.display(), report.text);
        report.text = text;
    }
    Ok(Done { session: tyr::session_in(&record)?, report })
}

/// A line of the log without the time, the level and the module.
fn message(line: &str) -> &str {
    // `1798230383.445901s INFO shell began with a snapshot at 4.065 s`
    let is_time = |word: &str| word.ends_with('s') && word.starts_with(|c: char| c.is_ascii_digit());
    let mut words = line.splitn(4, ' ');
    if words.next().is_some_and(is_time) { words.nth(2).unwrap_or(line) } else { line }
}

/// Why it failed, from all that the program said.
fn reason(why: &str) -> String {
    // One that does not know what it is asked explains itself at length after an empty line.
    let lines: Vec<_> = why.lines().take_while(|line| !line.is_empty()).map(message).collect();
    // A notice has no room for all that a log can have. What went wrong is near the end.
    lines[lines.len().saturating_sub(8)..].join("\n")
}

fn report(said: &str) -> Report {
    let lines = said.lines().map(message);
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
        warns: said.lines().any(|line| line.split(' ').nth(1) == Some("WARN"))
            || lines
                .iter()
                .any(|line| line.contains("started afresh") || line.contains("panicked in the replay")),
    }
}

/// The controls, from the right end of what is free in the row.
pub fn ui(ui: &mut Ui, cx: &mut Cx<'_>, state: &mut State, config: &Path) {
    let Some(session) = cx.session else { return };
    if state.running.is_some() {
        if ui.button("Cancel").clicked() {
            state.running = None;
        }
        ui.label("Replaying");
        ui.spinner();
    } else {
        choices(ui, state, config);
        // At the end there is nothing to replay; a session that is followed is always there.
        let any = cx.transport.cursor < state.end(session.range.1);
        let button = ui.add_enabled(any, Button::new(icons::with(icons::REPEAT, "Replay from here")));
        let button = button.on_hover_text(
            "Give the recorded camera and referee packets to the AI as it is built now, and show what it \
             does. After a change build it first: cargo build -p tyr, with --release if this window was \
             built so.\n\
             It begins at the last snapshot before the cursor, up to 2 s earlier, so at the cursor the AI \
             is in a state that it made itself. The world does not answer: robots \
             and ball go on as they did in the recording.",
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

fn choices(ui: &mut Ui, state: &mut State, config: &Path) {
    let name = |length: Option<i64>| length.map_or("to the end".into(), |seconds| format!("{seconds} s"));
    let mut chosen = name(state.length);
    if state.from_file {
        chosen += ", file";
    }
    let combo = ComboBox::from_id_salt("replay length").width(76.0).selected_text(chosen);
    let combo = combo.show_ui(ui, |ui| {
        for choice in LENGTHS {
            ui.selectable_value(&mut state.length, choice, name(choice));
        }
        ui.separator();
        ui.selectable_value(&mut state.from_file, false, "Recorded configuration")
            .on_hover_text("The values that the stack had, with every change made while it ran");
        ui.selectable_value(&mut state.from_file, true, format!("{} as it is now", config.display()))
            .on_hover_text(format!(
                "What a stack has that starts now: this file, with {USER} on top. Edits that were not \
                 saved are not in it. The pane Plays chooses the file."
            ));
    });
    combo.response.on_hover_text("How much is replayed from the cursor on, and with which configuration");
}

/// What came out different, and the way to it.
fn result(ui: &mut Ui, transport: &mut Transport, pair: &Pair) {
    let Report { text, result, differs, warns } = &pair.report;
    let mut label = RichText::new(result);
    if *warns {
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
        assert!(differs.warns && differs.text.starts_with("began with") && !differs.text.contains("out/"));
        // The tick may have started up to half a microsecond after the time that is printed.
        let tick = Timestamp::from_nanos(1_798_230_380_123_457_499);
        let first = differs.differs.unwrap();
        assert!(first >= tick && first - tick < Duration::from_micros(3), "{first:?}");

        let same = report("1.5s INFO shell all 1263 outputs are the same\n");
        assert_eq!((same.result.as_str(), same.differs, same.warns), ("all 1263 are the same", None, false));
        // Of a tick that is missing there is no time.
        let missing =
            report("1.5s INFO shell 1 of 2 outputs differ, the first is the tick of soccer blue tick 4");
        assert_eq!((missing.result.as_str(), missing.differs), ("1 of 2 differ", None));
        assert_eq!(report(""), Report::default());
        let panics = "1.5s INFO shell 2 ticks panicked in the replay and not in the original, the first is x";
        assert!(report(panics).warns);
        let typo = "1.5s WARN shell project file, line 1 column 1, `a`: unknown\n1.5s INFO shell all 3 outputs \
                    are the same";
        assert!(report(typo).warns && !report(&typo.replace("WARN", "INFO")).warns);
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
        let at = START + Duration::from_millis(2500);
        state.running = Some(Running { task, at });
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

        // A moment that the replay, which ends at 3 s, does not have.
        let late = START + Duration::from_millis(3700);
        transport.seek(late);
        state.switch(&mut shown, &mut transport);
        assert_eq!(transport.cursor, shown.as_ref().unwrap().range().1);
        state.switch(&mut shown, &mut transport);
        assert_eq!(transport.cursor, late, "back where it was");
        state.switch(&mut shown, &mut transport);
        transport.seek(at);
        state.switch(&mut shown, &mut transport);
        assert_eq!(transport.cursor, at, "it was moved meanwhile");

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
    fn the_program_is_asked_for_what_was_chosen() {
        let mut order = Order {
            session: "sessions/a".into(),
            from: Duration::from_millis(2500),
            to: None,
            config: None,
            dir: "tmp".into(),
            old: vec![],
        };
        let record = order.record().display().to_string();
        let line = |order: &Order| {
            order.arguments().iter().map(|word| word.to_string_lossy()).collect::<Vec<_>>().join(" ")
        };
        let start = "replay sessions/a --from 2.500000000";
        assert_eq!(line(&order), format!("{start} --record {record}"));
        order.to = Some(Duration::from_secs(5));
        order.config = Some("my.toml".into());
        let rest = "--to 5.000000000 --config my.toml --user user.toml";
        assert_eq!(line(&order), format!("{start} {rest} --record {record}"));
    }

    #[test]
    fn a_replay_is_always_one_of_the_original() {
        let config = Path::new("data/my.toml");
        let (original, replays) = (TempDir::new("order"), TempDir::new("order-replays"));
        crate::demo::write(original.path(), START, 4.0).unwrap();
        let mut shown = Some(Source::open(original.path(), || {}).unwrap());
        let (mut state, mut transport) = (State::default(), Transport::default());
        replayed(&mut state, &mut shown, &mut transport, &replays);
        // As if this one had left what is on the screen.
        let first = state.order(shown.as_ref().unwrap(), START, config);
        assert_eq!((first.from, first.to), (Duration::ZERO, Some(Duration::from_secs(10))));
        assert_eq!(first.config, None, "the recorded one, unless asked otherwise");
        state.from_file = true;
        state.length = None;
        for replay_shown in [true, false] {
            assert_eq!(state.is_shown(), replay_shown);
            let pair = state.pair.as_mut().unwrap();
            let replay = if replay_shown { shown.as_mut().unwrap() } else { &mut pair.other };
            replay.dir = first.dir.join("sessions/replay");
            let order = state.order(shown.as_ref().unwrap(), START + Duration::from_millis(2500), config);
            assert_eq!(order.session, original.path());
            assert_eq!(order.config.as_deref(), Some(config));
            assert_eq!((order.from, order.to), (Duration::from_millis(2500), None));
            assert!(!order.old.contains(&first.dir), "it is still open");
            state.switch(&mut shown, &mut transport);
        }
        state.forget();
        let order = state.order(shown.as_ref().unwrap(), START, config);
        assert!(order.old.contains(&first.dir));
    }

    #[test]
    fn an_original_goes_on_behind_its_replay() {
        let (original, replays) = (TempDir::new("growing"), TempDir::new("growing-replays"));
        let size = record::store::SegmentSize { bytes: 1 << 20, rows: 1024 };
        let mut writer = record::store::Writer::create(original.path(), START, START, "test", size).unwrap();
        let mut write = |number, seconds| {
            let time = START + Duration::from_secs(seconds);
            writer.message(2, None, number, time, &base::msg::RefereeState::default()).unwrap();
        };
        write(0, 0);
        write(1, 4);
        let mut shown = Some(Source::open(original.path(), || {}).unwrap());
        let (mut state, mut transport) = (State::default(), Transport::default());
        replayed(&mut state, &mut shown, &mut transport, &replays);
        assert!(state.is_shown());
        write(2, 9);
        assert_eq!(state.poll(&mut shown, &mut transport, &egui::Context::default()), None);
        let replay = shown.as_ref().unwrap().range().1;
        assert_eq!(state.end(replay), START + Duration::from_secs(9));
        state.switch(&mut shown, &mut transport);
        assert_eq!(state.end(START), START, "the original is what is on the screen");
    }

    #[test]
    fn who_went_back_to_live_stays_there_until_they_ask_for_the_replay() {
        let (original, replays) = (TempDir::new("live"), TempDir::new("live-replays"));
        crate::demo::write(original.path(), START, 4.0).unwrap();
        let mut shown = Some(Source::open(original.path(), || {}).unwrap());
        let (mut state, mut transport) = (State::default(), Transport::default());
        let live = START + Duration::from_secs(4);
        (transport.cursor, transport.mode) = (live, Mode::Follow);
        replayed(&mut state, &mut shown, &mut transport, &replays);
        assert!(!state.is_shown() && shown.as_ref().unwrap().dir == original.path());
        assert_eq!((transport.cursor, transport.mode), (live, Mode::Follow));

        state.switch(&mut shown, &mut transport);
        let asked = START + Duration::from_millis(2500);
        assert!(state.is_shown());
        assert_eq!((transport.cursor, transport.mode), (asked, Mode::Paused));
        // Only the first time.
        state.switch(&mut shown, &mut transport);
        (transport.cursor, transport.mode) = (START + Duration::from_millis(2700), Mode::Follow);
        state.switch(&mut shown, &mut transport);
        let now = START + Duration::from_millis(2700);
        assert_eq!((transport.cursor, transport.mode), (now, Mode::Paused));
    }

    #[test]
    fn a_run_that_fails_leaves_the_screen_as_it_is() {
        let original = TempDir::new("failed");
        crate::demo::write(original.path(), START, 0.1).unwrap();
        let mut shown = Some(Source::open(original.path(), || {}).unwrap());
        let serial = shown.as_ref().unwrap().serial;
        let (mut state, mut transport) = (State::default(), Transport::default());
        let usage = "It failed.\ntyr: unknown option --from\n\nUsage:\n  tyr replay";
        let full = "It failed.\n1.5s INFO shell began\n1.5s INFO shell replayed\n1.5s INFO shell that \
                    recording ended early: disk full\n1.5s INFO shell all 3 outputs are the same";
        for (why, told) in [
            (usage, "The replay did not work. It failed.\ntyr: unknown option --from"),
            (
                full,
                "The replay did not work. It failed.\nbegan\nreplayed\nthat recording ended early: disk \
                 full\nall 3 outputs are the same",
            ),
            (STOPPED, ""),
        ] {
            let task = Task::start("test", |_| Err(why.into()), || {}).unwrap();
            state.running = Some(Running { task, at: START });
            let problem = loop {
                let problem = state.poll(&mut shown, &mut transport, &egui::Context::default());
                if state.running.is_none() {
                    break problem;
                }
                std::thread::yield_now();
            };
            assert_eq!(problem.unwrap_or_default(), told);
            assert!(state.pair.is_none() && shown.as_ref().unwrap().serial == serial);
        }
    }
}
