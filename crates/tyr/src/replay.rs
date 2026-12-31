//! The replay driver: runs a recording through the pipeline again, as fast as it can.
//!
//! **A session of ours** is repeated tick by tick, as its tick records say: the same packets in
//! the same steps, the same times, the configuration of the same version, and for a team the
//! same world, orders and feedback. The world is the one that replay itself made, so a fault in
//! perception shows in everything after it. The order of the ticks follows from the worlds that
//! the teams used and not from the time: a thread can stall between the start of its tick and the
//! moment it takes the newest world, for any number of steps of perception. All outputs are compared with the recorded ones,
//! byte for byte, and any difference means that the code changed or is not deterministic.
//!
//! It can start in the middle, at the newest snapshots before a moment. With the code that made the
//! recording everything comes out as if it had started at the beginning. With other code one sees what
//! that would have done from there on. A module whose state has another type now cannot go on with the
//! recorded one and starts afresh.
//!
//! **A league log** has only packets. Perception steps once for each, and the teams tick at the
//! configured rate in the log's time, as if nobody touched anything. There is nothing to compare
//! with; it is a way to look at a match, and to try code on it.
//!
//! Either can be recorded to a new session. The replay of a session keeps its times, so what is new in
//! there are the outputs and the debug items, and not how long a tick took.
//!
//! A recording can have gaps (the recorder fell behind), end early (the process died) or be
//! damaged. Replay does what is left of it and reports what was missing. The ticks after a gap
//! ran with state that replay cannot have, so expect them to differ.

use std::collections::BTreeSet;
use std::fmt;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::vec::IntoIter;

use base::Record;
use base::ids::{Module, TeamColor};
use base::msg::shell::{Arbitrated, Operator};
use base::msg::{Commands, Feedback, WorldFrame};
use base::schema::to_bytes;
use base::time::{Duration, Timestamp};
use io::gamelog::{self, MessageType};
use jobs::Jobs;
use record::reader::{Body, Entry, Message, Reader, State, StreamId};
use record::recorder::{Recorder, Stats};
use record::store::{self, ConfigPart, Kind, SegmentSize, TickRecord};

use crate::headless::{Headless, Moments};
use crate::modules::{Modules, Roles};
use crate::pipeline::{PacketCounts, PerceptionMemory, TeamMemory, World};
use crate::session;
use crate::shell_cfg::{Cfg, Teams};
use crate::streams::{HEADLESS_ROOM, Source};

#[derive(Clone, Debug)]
pub struct Options {
    /// Instead of the recorded configuration, to see what other values do. For a league log
    /// `None` means the defaults.
    pub cfg: Option<Cfg>,
    /// Which teams tick. `None` means all that a session has, or those that the configuration
    /// names for a league log.
    pub teams: Option<Teams>,
    /// Starts with the newest snapshots that are not later than this, counted from the start of the
    /// session. `None` starts at the beginning. Not for league logs, and nor is `to`.
    pub from: Option<Duration>,
    /// Leaves out the ticks after this, counted in the same way.
    pub to: Option<Duration>,
    /// Where to create a session with the results. Nothing in it is deleted.
    pub record: Option<PathBuf>,
    /// The wall clock's time, which names that session.
    pub created: Timestamp,
    /// Those that made the recording, or the outputs differ. A recording does not say which.
    pub modules: Modules,
}

#[derive(Debug)]
pub enum Error {
    Session(store::Error),
    Log(gamelog::Error),
    /// `from` or `to` with a league log.
    NoSnapshots,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Session(error) => write!(f, "{error}"),
            Self::Log(error) => write!(f, "{error}"),
            Self::NoSnapshots => {
                write!(f, "a league log can only be run whole: record that, and take a part of the session")
            }
        }
    }
}

impl std::error::Error for Error {}

impl From<store::Error> for Error {
    fn from(error: store::Error) -> Self {
        Self::Session(error)
    }
}

impl From<gamelog::Error> for Error {
    fn from(error: gamelog::Error) -> Self {
        Self::Log(error)
    }
}

/// A tick of the original and something that belongs to it, for a person to look up.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Place {
    /// What was wrong there or is not there: a message type, `tick`, `input` or `config`.
    pub what: &'static str,
    pub module: Module,
    pub team: Option<TeamColor>,
    pub tick: u64,
    /// `None` when the tick itself is missing, and with it its time.
    pub time: Option<Timestamp>,
}

impl fmt::Display for Place {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} of {} ", self.what, self.module)?;
        if let Some(team) = self.team {
            write!(f, "{team} ")?;
        }
        write!(f, "tick {}", self.tick)?;
        self.time.map_or(Ok(()), |time| write!(f, " at {time}"))
    }
}

#[derive(Debug, Default)]
pub struct Report {
    /// How far into the session the snapshot was that perception started with. Zero when there was none,
    /// and `None` when nobody asked for a start in the middle.
    pub began: Option<Duration>,
    /// The modules that could not go on with what was in their snapshot, and started afresh.
    pub afresh: Vec<(Module, Option<TeamColor>)>,
    pub perception_ticks: u64,
    /// By [`TeamColor::index`].
    pub team_ticks: [u64; 2],
    /// Outputs that the recording has too, and those of them that differ.
    pub compared: u64,
    pub mismatches: u64,
    pub first_mismatch: Option<Place>,
    /// Records that a tick refers to, or that should be there, and that cannot be read. They were
    /// dropped or damaged, or their type has another layout in this build.
    pub missing: u64,
    pub first_missing: Option<Place>,
    /// Rows of the session that make no sense.
    pub corrupt: u64,
    /// Replayed ticks that panicked.
    pub panics: u64,
    /// Ticks of a module that panicked in the original and not here, as after the bug was fixed.
    /// What they made has nothing to be compared with, and is neither a mismatch nor missing.
    pub panics_gone: u64,
    pub first_panic_gone: Option<Place>,
    /// The other way round.
    pub panics_new: u64,
    pub first_panic_new: Option<Place>,
    pub packets: PacketCounts,
    /// Messages of a league log in a protocol that the stack does not use.
    pub skipped: u64,
    /// How the session ended; `None` for a league log.
    pub state: Option<State>,
    /// Why the rest of the recording could not be read.
    pub damage: Option<String>,
    /// What is wrong with the recorded configurations for this build.
    pub config_problems: Vec<String>,
    /// [`Headless::hash`] at the end.
    pub hash: u64,
    /// The new session.
    pub recorded: Option<(PathBuf, Stats)>,
    /// Why that one ended early. The replay itself is complete all the same.
    pub record_error: Option<String>,
}

impl Report {
    /// Whether everything was there and came out the same. A replay that had nothing to compare
    /// shows nothing, so it does not pass.
    pub fn passed(&self) -> bool {
        self.compared > 0
            && self.mismatches == 0
            && self.missing == 0
            && self.panics_gone == 0
            && self.panics_new == 0
            && self.afresh.is_empty()
            && self.corrupt == 0
            && self.damage.is_none()
    }

    fn miss(&mut self, count: u64, place: Place) {
        if count > 0 {
            self.missing = self.missing.saturating_add(count);
            self.first_missing.get_or_insert(place);
        }
    }

    fn mismatch(&mut self, place: Place) {
        self.mismatches += 1;
        self.first_mismatch.get_or_insert(place);
    }

    /// Compares whether a tick panicked. When it did only once, what it made is there only once.
    fn compare_panic(&mut self, recorded: bool, replayed: bool, place: Place) {
        let (count, first) = match (recorded, replayed) {
            (true, false) => (&mut self.panics_gone, &mut self.first_panic_gone),
            (false, true) => (&mut self.panics_new, &mut self.first_panic_new),
            _ => return,
        };
        *count += 1;
        first.get_or_insert(place);
    }

    /// Compares an output with the recorded one. `None` is no output.
    fn compare<T: Record>(&mut self, recorded: Option<Message<'_>>, replayed: Option<&T>, place: Place) {
        match (recorded, replayed) {
            (None, None) => {}
            (None, Some(_)) => self.miss(1, place),
            (Some(recorded), replayed) => {
                self.compared += 1;
                if replayed.is_none_or(|replayed| to_bytes(replayed) != recorded.bytes) {
                    self.mismatch(place);
                }
            }
        }
    }
}

/// One line per fact, the verdict last.
impl fmt::Display for Report {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let [yellow, blue] = self.team_ticks;
        match self.began {
            None => {}
            Some(Duration::ZERO) => writeln!(f, "began at the start of the recording")?,
            Some(began) => writeln!(f, "began with a snapshot at {:.3} s", began.as_secs_f64())?,
        }
        for (module, team) in &self.afresh {
            let team = team.map_or(String::new(), |team| format!(" {team}"));
            writeln!(f, "{module}{team} started afresh: the snapshot has no state that this build can use")?;
        }
        writeln!(
            f,
            "replayed {} ticks of perception, {yellow} of yellow, {blue} of blue",
            self.perception_ticks
        )?;
        if self.panics > 0 {
            writeln!(f, "{} ticks panicked", self.panics)?;
        }
        if self.packets != PacketCounts::default() {
            let PacketCounts { undecodable, overflow } = self.packets;
            writeln!(f, "packets of vision and referee: {undecodable:?} unusable, {overflow:?} too many")?;
        }
        if self.skipped > 0 {
            writeln!(f, "skipped {} messages of other protocols", self.skipped)?;
        }
        for problem in &self.config_problems {
            writeln!(f, "recorded configuration: {problem}")?;
        }
        match self.state {
            Some(State::Crashed) => writeln!(f, "the session was never closed: its process died")?,
            Some(State::Live) => writeln!(f, "the session is still being recorded")?,
            _ => {}
        }
        if let Some(damage) = &self.damage {
            writeln!(f, "the recording is damaged and was read up to there: {damage}")?;
        }
        if self.corrupt > 0 {
            writeln!(f, "{} records make no sense", self.corrupt)?;
        }
        if let Some(place) = &self.first_missing {
            writeln!(f, "{} records are missing, the first is the {place}", self.missing)?;
        }
        if let Some(place) = &self.first_panic_gone {
            let count = self.panics_gone;
            writeln!(
                f,
                "{count} ticks panicked in the original and not in the replay, the first is the {place}"
            )?;
        }
        if let Some(place) = &self.first_panic_new {
            let count = self.panics_new;
            writeln!(
                f,
                "{count} ticks panicked in the replay and not in the original, the first is the {place}"
            )?;
        }
        if let Some((dir, stats)) = &self.recorded {
            writeln!(f, "recorded to {}", dir.display())?;
            if *stats != (Stats { debug_dropped: 0, records_dropped: 0, records_too_large: 0, ..*stats }) {
                writeln!(f, "that recording is not complete: {stats:?}")?;
            }
        }
        if let Some(error) = &self.record_error {
            writeln!(f, "that recording ended early: {error}")?;
        }
        writeln!(f, "output hash {:016x}", self.hash)?;
        match &self.first_mismatch {
            Some(place) => {
                write!(f, "{} of {} outputs differ, the first is the {place}", self.mismatches, self.compared)
            }
            None if self.compared == 0 => write!(f, "nothing to compare with"),
            None => write!(f, "all {} outputs are the same", self.compared),
        }
    }
}

/// Replays a session's directory or a league log.
pub fn run(path: &Path, options: &Options, jobs: Jobs) -> Result<Report, Error> {
    if path.is_dir() {
        replay_session(path, options, jobs)
    } else if options.from.is_some() || options.to.is_some() {
        Err(Error::NoSnapshots)
    } else {
        replay_log(path, options, jobs)
    }
}

/// The headless driver, and the recorder when it records.
struct Run {
    headless: Headless,
    recorder: Option<(PathBuf, Recorder)>,
}

impl Run {
    fn start(
        options: &Options,
        cfg: &Cfg,
        version: u64,
        started: Timestamp,
        jobs: Jobs,
    ) -> Result<Self, Error> {
        let Some(root) = &options.record else {
            return Ok(Self {
                headless: Headless::new(cfg, version, jobs, None, options.modules),
                recorder: None,
            });
        };
        let size = SegmentSize::default();
        let new = session::begin(root, cfg, version, options.created, started, [HEADLESS_ROOM], size)?;
        let [rec] = new.producers;
        Ok(Self {
            headless: Headless::new(cfg, version, jobs, Some(rec), options.modules),
            recorder: Some((new.dir, new.recorder)),
        })
    }

    fn finish(self, report: &mut Report) {
        report.packets = self.headless.perception.counts;
        report.hash = self.headless.hash();
        if let Some((dir, recorder)) = self.recorder {
            let (stats, result) = recorder.stop();
            report.recorded = Some((dir, stats));
            report.record_error = result.err().map(|error| error.to_string());
        }
    }
}

/// The tick records of one stream, in order.
struct Ticks {
    records: IntoIter<u64>,
    module: Module,
    team: Option<TeamColor>,
    /// No tick is taken after it.
    until: Timestamp,
    next: Option<TickRecord>,
    /// The index that `next` has if nothing is missing before it.
    expected: u64,
}

impl Ticks {
    /// Those from the index `first` on.
    fn new(
        reader: &Reader,
        module: Module,
        team: Option<TeamColor>,
        first: u64,
        until: Timestamp,
        report: &mut Report,
    ) -> Self {
        let records = reader.from_key(StreamId::tick(module as u8, team), first).to_vec().into_iter();
        let mut ticks = Self { records, module, team, until, next: None, expected: first };
        ticks.next = ticks.read(reader, report);
        ticks
    }

    /// A record that cannot be read shows as a gap in the indices.
    fn read(&mut self, reader: &Reader, report: &mut Report) -> Option<TickRecord> {
        let tick = self.records.find_map(|number| match reader.get(number).ok()?.body {
            Body::Tick(tick) => Some(tick.record),
            _ => None,
        })?;
        if tick.time > self.until {
            return None;
        }
        let first_lost = Place { tick: self.expected, time: None, ..self.place("tick", &tick) };
        report.miss(tick.index.saturating_sub(self.expected), first_lost);
        self.expected = tick.index.saturating_add(1);
        Some(tick)
    }

    fn take(&mut self, reader: &Reader, report: &mut Report) -> Option<TickRecord> {
        let tick = self.next.take()?;
        self.next = self.read(reader, report);
        Some(tick)
    }

    /// The worlds that are used before the world `end`.
    fn worlds(&self, reader: &Reader, end: u64) -> impl Iterator<Item = u64> {
        let later =
            self.records.as_slice().iter().filter_map(|&number| match reader.get(number).ok()?.body {
                Body::Tick(tick) => Some(tick.record.world),
                _ => None,
            });
        let next = self.next.as_ref().map(|tick| tick.world);
        next.into_iter().chain(later).map(|world| world.unwrap_or(0)).take_while(move |world| *world < end)
    }

    fn place(&self, what: &'static str, tick: &TickRecord) -> Place {
        Place { what, module: self.module, team: self.team, tick: tick.index, time: Some(tick.time) }
    }
}

fn moments(tick: &TickRecord) -> Moments {
    Moments { start: tick.start, end: tick.end, commands_sent: tick.commands_sent }
}

/// The record of one tick.
fn tick_of(reader: &Reader, id: StreamId, index: u64) -> Option<TickRecord> {
    match reader.get(reader.with_key(id, index)?).ok()?.body {
        Body::Tick(tick) => Some(tick.record),
        _ => None,
    }
}

/// The recorded packets of both sources, by their common number.
struct Inputs {
    /// What is left of each stream.
    streams: [IntoIter<u64>; 2],
}

impl Inputs {
    /// Those from the number `first` on. `next` would get there too, but slowly.
    fn new(reader: &Reader, first: u64) -> Self {
        let left = |source| reader.from_key(StreamId::input(source as u8), first).to_vec().into_iter();
        Self { streams: Source::ALL.map(left) }
    }

    /// The next packet in `range`. Those before it belong to a tick that is missing, and are
    /// passed over.
    fn next<'r>(&mut self, reader: &'r Reader, range: &Range<u64>) -> Option<(Source, Entry<'r>)> {
        let mut first: Option<(Source, Entry<'r>)> = None;
        for source in Source::ALL {
            let stream = &mut self.streams[source as usize];
            while let Some(&number) = stream.as_slice().first() {
                match reader.get(number) {
                    Ok(entry) if entry.key >= range.start => {
                        let is_first = first.as_ref().is_none_or(|(_, other)| entry.key < other.key);
                        if entry.key < range.end && is_first {
                            first = Some((source, entry));
                        }
                        break;
                    }
                    _ => _ = stream.next(),
                }
            }
        }
        if let Some((source, _)) = first {
            self.streams[source as usize].next();
        }
        first
    }
}

/// The recorded messages of one type from one module.
#[derive(Clone, Copy)]
struct Messages {
    /// `None` when the session has none of this layout.
    id: Option<StreamId>,
}

impl Messages {
    fn new<T: Record>(reader: &Reader, module: Module, team: Option<TeamColor>) -> Self {
        let id = reader.type_of::<T>().map(|ty| StreamId::message(module as u8, team, ty.number));
        Self { id }
    }

    fn entry<'r>(&self, reader: &'r Reader, key: u64) -> Option<Entry<'r>> {
        reader.get(reader.with_key(self.id?, key)?).ok()
    }

    fn get<'r>(&self, reader: &'r Reader, key: u64) -> Option<Message<'r>> {
        match self.entry(reader, key)?.body {
            Body::Message(message) => Some(message),
            _ => None,
        }
    }

    fn read<T: Record>(&self, reader: &Reader, key: u64) -> Option<T> {
        self.get(reader, key)?.read().ok()
    }
}

/// What the shell remembered after the tick `key` of a thread. The states of its modules have the same key.
struct Snapshot<T> {
    key: u64,
    time: Timestamp,
    memory: T,
}

/// The snapshot that a thread starts with when the replay starts at `from`. `None` is the beginning.
fn snapshot<T: Record>(
    reader: &Reader,
    ticks: StreamId,
    from: Option<Timestamp>,
    usable: impl Fn(&T) -> bool,
) -> Option<Snapshot<T>> {
    let ty = reader.type_of::<T>()?.number;
    let id = StreamId::message(Module::Shell as u8, ticks.team, ty);
    let read = |number: &u64| {
        let Entry { key, time, body: Body::Message(message), .. } = reader.get(*number).ok()? else {
            return None;
        };
        Some(Snapshot { key, time, memory: message.read().ok()? }).filter(|it| usable(&it.memory))
    };
    // Backwards from that moment, and not through all of them: reading one unpacks what is around it.
    let newest = from.and_then(|from| {
        let until = reader.window(id, Timestamp::from_nanos(i64::MIN), from);
        until.iter().rev().find_map(read)
    });
    newest.or_else(|| {
        // A session that began in the middle of another has no tick before its first snapshot, and none
        // at all if it ended before the next one.
        let is_first = |key| reader.from_key(ticks, key).len() == reader.stream(ticks).len();
        reader.stream(id).iter().find_map(read).filter(|first| is_first(first.key))
    })
}

/// All messages of a module and team with this key. The state is the one of a type that the module can
/// read.
fn messages(
    reader: &Reader,
    module: Module,
    team: Option<TeamColor>,
    key: u64,
) -> impl Iterator<Item = Message<'_>> {
    let streams = reader
        .streams()
        .filter(move |id| id.kind == Kind::Message && id.source == module as u8 && id.team == team);
    streams.filter_map(move |id| match reader.get(reader.with_key(id, key)?).ok()?.body {
        Body::Message(message) => Some(message),
        _ => None,
    })
}

/// The recorded configurations.
struct Configs {
    /// By version, ascending.
    all: Vec<(u64, Cfg)>,
    /// Replaces them all.
    fixed: Option<Cfg>,
    /// When the replay starts. What was changed before counts from there in the new session, whose times
    /// have to rise.
    began: Timestamp,
    /// The version in force, `None` before the first tick.
    selected: Option<u64>,
    /// Values and changes that the new session does not have yet.
    not_copied: [IntoIter<u64>; 2],
}

impl Configs {
    fn new(reader: &Reader, options: &Options, began: Timestamp, report: &mut Report) -> Self {
        let mut all: Vec<(u64, Cfg)> = vec![];
        let [values, changes] =
            [ConfigPart::Values, ConfigPart::Change].map(|part| reader.stream(StreamId::config(part)));
        for &number in values.iter().filter(|_| options.cfg.is_none()) {
            let Ok(entry) = reader.get(number) else { continue };
            let Body::Config(_, bytes) = entry.body else { continue };
            let (cfg, problems) = config::from_text::<Cfg>(&String::from_utf8_lossy(bytes));
            for problem in problems {
                // The same one is in every version.
                let text = problem.to_string();
                if !report.config_problems.contains(&text) {
                    report.config_problems.push(text);
                }
            }
            all.push((entry.key, cfg));
        }
        all.sort_by_key(|(version, _)| *version);
        let not_copied = [values, changes].map(|records| Vec::from(records).into_iter());
        Self { all, fixed: options.cfg, began, selected: None, not_copied }
    }

    fn first(&self) -> (u64, Cfg) {
        self.fixed.map(|cfg| (1, cfg)).or(self.all.first().copied()).unwrap_or((1, Cfg::default()))
    }

    /// Puts `version` in force, or the one before it if that is missing. Returns whether it is
    /// there.
    fn select(&mut self, reader: &Reader, version: u64, headless: &mut Headless) -> bool {
        if self.fixed.is_some() || self.selected == Some(version) {
            return true;
        }
        self.selected = Some(version);
        let end = self.all.partition_point(|(recorded, _)| *recorded <= version);
        let found = self.all[..end].last().copied();
        headless.use_config(&found.unwrap_or_else(|| self.first()).1, version);
        self.copy(reader, version, headless);
        found.is_some_and(|(recorded, _)| recorded == version)
    }

    /// Copies what was recorded up to `version` to the new session, which began with the first.
    fn copy(&mut self, reader: &Reader, version: u64, headless: &mut Headless) {
        let (first, _) = self.first();
        for (part, records) in [ConfigPart::Values, ConfigPart::Change].into_iter().zip(&mut self.not_copied)
        {
            while let Some(&number) = records.as_slice().first() {
                if let Ok(Entry { key, time, body: Body::Config(_, bytes), .. }) = reader.get(number) {
                    if key > version {
                        break;
                    }
                    if key > first
                        && let Some(rec) = headless.rec()
                    {
                        rec.config(part, key, time.max(self.began), bytes);
                    }
                }
                records.next();
            }
        }
    }
}

/// What is recorded of one team.
struct TeamReplay {
    ticks: Ticks,
    commands: Messages,
    roles: Messages,
    arbitrated: Messages,
    operators: Messages,
    feedbacks: Messages,
    /// The newest that could be read.
    operator: Operator,
    feedback: Feedback,
}

fn replay_session(dir: &Path, options: &Options, jobs: Jobs) -> Result<Report, Error> {
    let mut report = Report::default();
    let mut reader = Reader::open(dir)?;
    // Meets the error again that `open` keeps to itself.
    report.damage = reader.poll().err().map(|error| error.to_string());
    report.state = Some(reader.state());
    report.corrupt = reader.corrupt();
    let session = &mut reader;
    let reader = &*session;

    let (started, _) = reader.time_range();
    let from = options.from.map(|from| started + from);
    let until = options.to.map_or(Timestamp::from_nanos(i64::MAX), |to| started + to);
    let wanted = |team: &TeamColor| options.teams.is_none_or(|teams| teams.contains(*team));
    let mut team_starts = [None, None];
    let mut teams: Vec<TeamReplay> = TeamColor::BOTH
        .into_iter()
        .filter(wanted)
        .map(|color| {
            let team = Some(color);
            let ticks = StreamId::tick(Module::Soccer as u8, team);
            let start = snapshot::<TeamMemory>(reader, ticks, from, |_| true);
            let first = start.as_ref().map_or(0, |start| start.key + 1);
            team_starts[color.index()] = start;
            TeamReplay {
                ticks: Ticks::new(reader, Module::Soccer, team, first, until, &mut report),
                commands: Messages::new::<Commands>(reader, Module::Soccer, team),
                roles: Messages::new::<Roles>(reader, Module::Soccer, team),
                arbitrated: Messages::new::<Arbitrated>(reader, Module::Shell, team),
                operators: Messages::new::<Operator>(reader, Module::Shell, team),
                feedbacks: Messages::new::<Feedback>(reader, Module::Shell, team),
                operator: Operator::default(),
                feedback: Feedback::default(),
            }
        })
        .collect();

    let recorded_worlds = Messages::new::<WorldFrame>(reader, Module::Vision, None);
    let start =
        snapshot::<PerceptionMemory>(reader, StreamId::tick(Module::Vision as u8, None), from, |memory| {
            memory.world == 0 || recorded_worlds.get(reader, memory.world).is_some()
        });
    let first = start.as_ref().map_or(0, |start| start.key + 1);
    let mut perception = Ticks::new(reader, Module::Vision, None, first, until, &mut report);
    let mut inputs = Inputs::new(reader, perception.next.as_ref().map_or(0, |tick| tick.inputs.start));

    let began = start.as_ref().map_or(started, |start| start.time);
    let mut configs = Configs::new(reader, options, began, &mut report);
    let (version, cfg) = configs.first();
    report.began = from.map(|_| began - started);
    let Run { mut headless, recorder } = Run::start(options, &cfg, version, began, jobs)?;

    // The number that the newest step of perception gave its world in the recording. Replay has
    // that world too, unless its own step panicked.
    let mut made = None;
    // The newest world when perception starts. A team can start earlier, above all one that has not
    // played for a while, and gets the worlds up to there from the recording.
    let mut given = 0;
    if let Some(Snapshot { key, time, memory }) = start {
        given = memory.world;
        made = Some(given).filter(|world| *world != 0);
        let mut worlds: BTreeSet<u64> =
            teams.iter().flat_map(|team| team.ticks.worlds(reader, given)).collect();
        worlds.extend(made);
        for id in worlds {
            let Some(Entry { time, body: Body::Message(message), .. }) = recorded_worlds.entry(reader, id)
            else {
                continue;
            };
            if let (Some(rec), Ok(frame)) = (headless.rec(), message.read::<WorldFrame>()) {
                rec.message(Module::Vision as u8, None, id, time, &frame);
            }
        }
        let frame = recorded_worlds.read(reader, given).unwrap_or_default();
        let modules = [Module::Vision, Module::Referee];
        let states = modules.map(|module| messages(reader, module, None, key));
        let restored = headless.restore_perception((key, time), &memory, &frame, states);
        let afresh = modules.into_iter().zip(restored).filter(|(_, restored)| !restored);
        report.afresh.extend(afresh.map(|(module, _)| (module, None)));
    }
    for (color, start) in TeamColor::BOTH.into_iter().zip(team_starts) {
        let Some(Snapshot { key, time, memory }) = start else { continue };
        let states = messages(reader, Module::Soccer, Some(color), key);
        if !headless.restore_team(color, (key, time), &memory, states) {
            report.afresh.push((Module::Soccer, Some(color)));
        }
    }

    loop {
        // Nothing of the step before refers to the recording any more.
        session.trim();
        let reader = &*session;
        // The team that needs the oldest world goes next, and perception goes on only until it has
        // made that one. The worlds of a team never go back, so nobody needs an older one again.
        let next_team = teams
            .iter_mut()
            .filter_map(|team| {
                let tick = team.ticks.next.as_ref()?;
                Some(((tick.world.unwrap_or(0), tick.start), team))
            })
            .min_by_key(|(order, _)| *order);
        let perceives = match (&perception.next, &next_team) {
            (None, _) => false,
            (Some(_), None) => true,
            // A step that goes beyond the world means that the one that made it is missing.
            (Some(step), Some(((needed, _), _))) => {
                made.unwrap_or(0) < *needed && step.world.is_none_or(|next| next <= *needed)
            }
        };
        if perceives {
            let Some(tick) = perception.take(reader, &mut report) else { break };
            let place = |what| perception.place(what, &tick);
            let found = configs.select(reader, tick.config_version, &mut headless);
            report.miss(u64::from(!found), place("config"));
            let mut packets = 0;
            while let Some((source, entry)) = inputs.next(reader, &tick.inputs) {
                if let Body::Input(bytes) = entry.body {
                    headless.feed(source, entry.time, bytes);
                }
                packets += 1;
            }
            let expected = tick.inputs.end.saturating_sub(tick.inputs.start);
            report.miss(expected.saturating_sub(packets), place("input"));

            headless.perception.resume(&tick);
            report.perception_ticks += 1;
            let world = headless.perceive_at(tick.time, &moments(&tick)).ok().copied();
            report.panics += u64::from(world.is_none());
            let [vision, referee] = headless.perception.panicked();
            report.compare_panic(tick.panicked, vision, place("tick"));
            let of_referee = Place { module: Module::Referee, ..place("tick") };
            match tick_of(reader, StreamId::tick(Module::Referee as u8, None), tick.index) {
                Some(tick) => report.compare_panic(tick.panicked, referee, of_referee),
                None => report.miss(1, of_referee),
            }
            // Without a world in one of the two, a panic says why.
            if let (Some(id), Some(world)) = (tick.world, &world) {
                match recorded_worlds.get(reader, id) {
                    None => report.miss(1, place("WorldFrame")),
                    recorded => report.compare(recorded, Some(&world.frame), place("WorldFrame")),
                }
            }
            made = tick.world.or(made);
        } else {
            let Some((_, team)) = next_team else { break };
            let Some(tick) = team.ticks.take(reader, &mut report) else { break };
            let Some(color) = team.ticks.team else { break };
            let place = |what| team.ticks.place(what, &tick);
            let found = configs.select(reader, tick.config_version, &mut headless);
            report.miss(u64::from(!found), place("config"));

            // The tick used the last of each range. An empty one says that it had none.
            let last = |range: &Range<u64>| range.end.checked_sub(1).filter(|_| !range.is_empty());
            if let Some(key) = last(&tick.manual) {
                match team.operators.read(reader, key) {
                    Some(operator) => team.operator = operator,
                    None => report.miss(1, place("Operator")),
                }
            }
            if let Some(key) = last(&tick.feedback) {
                match team.feedbacks.read(reader, key) {
                    Some(feedback) => team.feedback = feedback,
                    None => report.miss(1, place("Feedback")),
                }
            }
            let mut world = None;
            if let Some(id) = tick.world {
                let mut frame = Some(headless.world.frame).filter(|f| made == Some(id) && f.id == id);
                if frame.is_none() {
                    // The step that made it is missing, or was before the start, or panicked in the
                    // replay, which is reported there. The recorded one is as good.
                    frame = recorded_worlds.read(reader, id);
                    let missing = made != Some(id) && (id > given || frame.is_none());
                    report.miss(u64::from(missing), place("world"));
                }
                // The arrivals as recorded: after a gap the replay has not seen every packet.
                world = frame.map(|frame| World {
                    frame,
                    packet_arrival: tick.packet_arrival,
                    frame_arrival: tick.frame_arrival,
                    published: tick.world_published,
                });
            }

            headless.team(color).resume(&tick);
            report.team_ticks[color.index()] += 1;
            let out = headless.tick_team_at(
                color,
                tick.time,
                &moments(&tick),
                world.as_ref(),
                &team.operator,
                &team.feedback,
            );
            report.panics += u64::from(out.panic.is_some());
            report.compare_panic(tick.panicked, out.panic.is_some(), place("tick"));
            if tick.panicked == out.panic.is_some() {
                report.compare(
                    team.commands.get(reader, tick.index),
                    out.commands.as_ref(),
                    place("Commands"),
                );
                report.compare(team.roles.get(reader, tick.index), out.roles.as_ref(), place("Roles"));
            }
            report.compare(
                team.arbitrated.get(reader, tick.index),
                Some(&out.arbitrated),
                place("Arbitrated"),
            );
        }
    }
    Run { headless, recorder }.finish(&mut report);
    Ok(report)
}

/// When the teams tick.
struct Rate {
    /// `None` when time has run out: it saturates at its end, and the next tick is never later.
    due: Option<Timestamp>,
    period: Duration,
}

impl Rate {
    /// The first tick is one period after `now`.
    fn start(&mut self, now: Timestamp) {
        self.due = Some(now + self.period).filter(|due| *due > now);
    }

    /// The next tick, if it is due by `until`.
    fn next(&mut self, until: Timestamp) -> Option<Timestamp> {
        let due = self.due.filter(|due| *due <= until)?;
        self.start(due);
        Some(due)
    }

    /// Leaves out the ticks up to `now`.
    fn skip(&mut self, now: Timestamp) {
        if let Some(due) = self.due.filter(|due| *due <= now) {
            let since = Duration::from_nanos((now - due).as_nanos() % self.period.as_nanos());
            self.start(now - since);
        }
    }
}

fn replay_log(path: &Path, options: &Options, jobs: Jobs) -> Result<Report, Error> {
    /// The teams tick for this long after a message and then wait for the next one. Everything
    /// halts long before, and a log can have hours between two matches.
    const QUIET: Duration = Duration::from_secs(1);

    let mut report = Report::default();
    let mut log = gamelog::open(path)?;
    let cfg = options.cfg.unwrap_or_default();
    let teams = options.teams.unwrap_or(cfg.shell.teams);
    let period = cfg.shell.tick_period();
    let mut jobs = Some(jobs);
    // Started by the first message, whose time it needs.
    let mut run: Option<Run> = None;
    let mut now = Timestamp::ZERO;
    let mut rate = Rate { due: None, period };
    loop {
        let message = match log.next() {
            Ok(Some(message)) => message,
            Ok(None) => break,
            Err(error) => {
                report.damage = Some(error.to_string());
                break;
            }
        };
        let source = match message.kind {
            MessageType::Vision => Source::Vision,
            MessageType::Referee => Source::Referee,
            MessageType::Vision2010 | MessageType::Tracker | MessageType::Other(_) => {
                report.skipped += 1;
                continue;
            }
        };
        if let Some(jobs) = jobs.take() {
            now = message.time;
            rate.start(now);
            run = Some(Run::start(options, &cfg, 1, now, jobs)?);
        }
        let Some(Run { headless, .. }) = &mut run else { break };

        let quiet = now + QUIET;
        // Two loggers can disagree about the time, and a joined log can go back in it.
        now = now.max(message.time);
        while let Some(due) = rate.next(now.min(quiet)) {
            for team in TeamColor::BOTH.into_iter().filter(|&team| teams.contains(team)) {
                let feedback = Feedback { team, ..Feedback::default() };
                let out = headless.tick_team(team, due, &Operator::playing(team), &feedback);
                report.panics += u64::from(out.panic.is_some());
                report.team_ticks[team.index()] += 1;
            }
        }
        rate.skip(now);

        headless.feed(source, now, message.bytes);
        report.panics += u64::from(headless.perceive(now).is_err());
        report.perception_ticks += 1;
    }
    if let Some(run) = run {
        run.finish(&mut report);
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Prevents: near the end of time the next tick is always due, and replay never ends.
    #[test]
    fn a_rate_ends_with_time() {
        let period = Duration::from_millis(10);
        let ms = |ms| Timestamp::ZERO + Duration::from_millis(ms);
        let mut rate = Rate { due: None, period };
        assert_eq!(rate.next(Timestamp::MAX), None, "not started");
        rate.start(ms(5));
        let ticks: Vec<_> = std::iter::from_fn(|| rate.next(ms(35))).collect();
        assert_eq!(ticks, [ms(15), ms(25), ms(35)]);
        rate.skip(ms(40));
        assert_eq!(rate.next(ms(45)), Some(ms(45)), "nothing to leave out");
        rate.skip(ms(75));
        assert_eq!((rate.next(ms(84)), rate.next(ms(85))), (None, Some(ms(85))), "it keeps the beat");

        let start = Timestamp::MAX - Duration::from_millis(25);
        rate.start(start);
        let mut left = || std::iter::from_fn(|| rate.next(Timestamp::MAX)).take(10).count();
        assert_eq!((left(), left()), (3, 0), "10 and 20 ms later, and once at the very end");
        rate.start(start);
        rate.skip(Timestamp::MAX);
        assert!(std::iter::from_fn(|| rate.next(Timestamp::MAX)).take(10).count() <= 1);
    }

    /// Prevents: an hour of replay is lost because the disk is full.
    #[test]
    fn a_recording_that_fails_does_not_cost_the_report() {
        let root = std::env::temp_dir().join(format!("tyr-replay-fails-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let cfg = Cfg::default();
        let zero = Timestamp::ZERO;
        let size = SegmentSize { bytes: 2 << 20, rows: 64 };
        let new = session::begin(&root, &cfg, 1, zero, zero, [HEADLESS_ROOM], size).unwrap();
        // The next segment cannot be created over this one.
        std::fs::write(new.dir.join("000001.seg"), b"in the way").unwrap();
        let [rec] = new.producers;
        let mut headless = Headless::new(&cfg, 1, Jobs::inline(), Some(rec), Modules::StandIn);
        for i in 0..100 {
            headless.perceive(zero + Duration::from_millis(i)).unwrap();
        }
        let hash = headless.hash();
        let mut report = Report { compared: 7, ..Report::default() };
        Run { headless, recorder: Some((new.dir, new.recorder)) }.finish(&mut report);
        assert_eq!((report.compared, report.hash), (7, hash));
        assert!(
            report.record_error.is_some() && report.recorded.as_ref().is_some_and(|(_, stats)| stats.failed)
        );
        assert!(report.to_string().contains("that recording ended early"), "{report}");
        std::fs::remove_dir_all(&root).unwrap();
    }
}
