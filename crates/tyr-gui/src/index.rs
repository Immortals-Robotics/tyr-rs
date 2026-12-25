//! What the viewer knows about a session beyond the reader's own index: the logs in time
//! order, the plot series, how often each call site emitted, and markers for the timeline.
//!
//! The recording keeps the debug items of a tick together, so finding all logs or all
//! samples of one plot means walking every tick once. [`Ingest`] does that walk, on a worker
//! thread (see [`crate::source`]), and hands what it found to the [`Index`] in [`Batch`]es.
//! Everything in the index only grows, and the panes read it without touching the recording
//! again, except for the text of the log lines they show.

use std::collections::HashMap;

use base::{Duration, TeamColor, Timestamp};
use record::item::{Body as ItemBody, Level, PlotValue, decode_at, decode_with_offsets};
use record::reader::{Body, Reader};
use record::schema::{Schema, SchemaKind, Value};
use record::store::ConfigPart;

use crate::sites::stream_name;

/// The ticks of one module for one team.
pub struct TickStream {
    pub module: u8,
    pub team: Option<TeamColor>,
    /// `soccer blue`, see [`stream_name`].
    pub name: String,
    /// When each tick started, oldest first.
    pub starts: Vec<Timestamp>,
    /// Ticks whose debug items the recorder dropped, and ticks that emitted more than fit.
    pub lost: u64,
    pub cut: u64,
}

impl TickStream {
    /// How many ticks started in the second up to and including `time`.
    pub fn ticks_in_last_second(&self, time: Timestamp) -> usize {
        let until = |time| self.starts.partition_point(|start| *start <= time);
        until(time) - until(time - Duration::from_secs(1))
    }
}

/// Where one log line is. Its text stays in the recording; see [`log_text`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LogRef {
    /// Start of the tick that logged it.
    pub time: Timestamp,
    /// The tick's record number.
    pub record: u64,
    /// Of the item in the tick's debug bytes.
    pub offset: u32,
    pub site: u32,
    /// Position in [`Index::streams`].
    pub stream: u16,
    pub level: Level,
}

/// The values of a plot series, in the precision they were emitted in.
pub enum Samples {
    Number(Vec<f64>),
    Vec2(Vec<[f32; 2]>),
    Vec3(Vec<[f32; 3]>),
}

impl Samples {
    pub fn len(&self) -> usize {
        match self {
            Self::Number(values) => values.len(),
            Self::Vec2(values) => values.len(),
            Self::Vec3(values) => values.len(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// How many lines the series draws: a vector shows its components and its length.
    pub fn components(&self) -> &'static [&'static str] {
        match self {
            Self::Number(_) => &[""],
            Self::Vec2(_) => &["x", "y", "length"],
            Self::Vec3(_) => &["x", "y", "z", "length"],
        }
    }

    /// Component `component` of sample `i`, in the order of [`Self::components`].
    pub fn get(&self, i: usize, component: usize) -> f64 {
        let part = |parts: &[f32]| match parts.get(component) {
            Some(part) => f64::from(*part),
            None => parts.iter().map(|part| f64::from(*part).powi(2)).sum::<f64>().sqrt(),
        };
        match self {
            Self::Number(values) => values[i],
            Self::Vec2(values) => part(&values[i]),
            Self::Vec3(values) => part(&values[i]),
        }
    }
}

/// One plotted series: a call site, the stream that emitted it, the index within a family
/// and the kind of value. Two series never share all four, so a number and a vector plotted
/// under one name stay apart.
pub struct Series {
    /// Position in [`Index::streams`].
    pub stream: u16,
    pub site: u32,
    pub index: Option<u16>,
    /// For each sample, the tick it came from: a position in the stream's `starts`.
    pub ticks: Vec<u32>,
    pub samples: Samples,
}

/// How much a call site emitted.
#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub struct SiteUse {
    pub count: u64,
    /// Start of the last tick that used it.
    pub last: Timestamp,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum MarkerKind {
    /// The game state changed.
    Referee,
    /// A config value changed.
    Config,
}

/// A moment worth finding again on the timeline.
#[derive(Clone, Debug, PartialEq)]
pub struct Marker {
    pub time: Timestamp,
    pub kind: MarkerKind,
    pub label: String,
}

#[derive(Default)]
pub struct Index {
    pub streams: Vec<TickStream>,
    /// Every log line, by time and then by the order written.
    pub logs: Vec<LogRef>,
    /// Positions in `logs` of the warnings and errors.
    pub alerts: Vec<u32>,
    pub series: Vec<Series>,
    pub site_use: HashMap<u32, SiteUse>,
    /// By time.
    pub markers: Vec<Marker>,
    /// Records ingested, out of the records the worker's reader has seen.
    pub records_done: u64,
    pub records_seen: u64,
    /// The session has ended and all of it is ingested.
    pub complete: bool,
    /// Counts the batches taken in, so a pane can tell that there is new data.
    pub generation: u64,
    /// Counts the times a log line was put anywhere but at the end of `logs`. Positions in
    /// `logs` that a pane remembers are stale once this changes.
    pub logs_epoch: u64,
}

impl Index {
    pub fn stream(&self, module: u8, team: Option<TeamColor>) -> Option<&TickStream> {
        self.streams.iter().find(|stream| stream.module == module && stream.team == team)
    }

    /// How much of the recording is indexed, of what the worker's reader has seen.
    pub fn percent_done(&self) -> u64 {
        100 * self.records_done / self.records_seen.max(1)
    }

    /// When sample `i` of `series` was emitted.
    pub fn sample_time(&self, series: &Series, i: usize) -> Timestamp {
        self.streams[series.stream as usize].starts[series.ticks[i] as usize]
    }

    /// The samples of `series` from `from` to `to`, both included, as a range of positions.
    pub fn sample_range(&self, series: &Series, from: Timestamp, to: Timestamp) -> std::ops::Range<usize> {
        let starts = &self.streams[series.stream as usize].starts;
        let start = series.ticks.partition_point(|tick| starts[*tick as usize] < from);
        let end = series.ticks.partition_point(|tick| starts[*tick as usize] <= to);
        start..end
    }

    /// The logs up to and including `time`, as a count from the start of `logs`.
    pub fn logs_until(&self, time: Timestamp) -> usize {
        self.logs.partition_point(|log| log.time <= time)
    }

    pub fn apply(&mut self, batch: Batch) {
        for (module, team) in batch.new_streams {
            let name = stream_name(module, team);
            self.streams.push(TickStream { module, team, name, starts: Vec::new(), lost: 0, cut: 0 });
        }
        for tick in batch.ticks {
            let stream = &mut self.streams[tick.stream as usize];
            stream.starts.push(tick.start);
            stream.lost += u64::from(tick.lost);
            stream.cut += u64::from(tick.cut);
        }
        for new in batch.new_series {
            let samples = match new.kind {
                PlotKind::Number => Samples::Number(Vec::new()),
                PlotKind::Vec2 => Samples::Vec2(Vec::new()),
                PlotKind::Vec3 => Samples::Vec3(Vec::new()),
            };
            self.series.push(Series {
                stream: new.stream,
                site: new.site,
                index: new.index,
                ticks: Vec::new(),
                samples,
            });
        }
        for sample in batch.samples {
            let series = &mut self.series[sample.series as usize];
            series.ticks.push(sample.tick);
            // A series is created for the kind of its first value, and the kind is part of
            // what tells series apart, so the two always agree.
            match (&mut series.samples, sample.value) {
                (Samples::Number(values), PlotValue::Number(value)) => values.push(value),
                (Samples::Vec2(values), PlotValue::Vec2(value)) => values.push(value.to_array()),
                (Samples::Vec3(values), PlotValue::Vec3(value)) => values.push(value.to_array()),
                _ => _ = series.ticks.pop(),
            }
        }
        for (site, used) in batch.site_use {
            let total = self.site_use.entry(site).or_default();
            total.count += used.count;
            total.last = total.last.max(used.last);
        }
        self.take_logs(batch.logs);
        for marker in batch.markers {
            let at = self.markers.partition_point(|other| other.time <= marker.time);
            self.markers.insert(at, marker);
        }
        self.records_done = batch.records_done;
        self.records_seen = batch.records_seen;
        self.complete = batch.complete;
        self.generation += 1;
    }

    /// `logs` is in order. Nearly always all of it belongs at the end.
    fn take_logs(&mut self, logs: Vec<LogRef>) {
        let key = |log: &LogRef| (log.time, log.record, log.offset);
        let Some(first) = logs.first() else { return };
        // Lines of a tick that came late go among those that are there: one merge from
        // where the first of them belongs.
        let from = match self.logs.last() {
            Some(last) if key(last) > key(first) => {
                self.logs.partition_point(|other| key(other) <= key(first))
            }
            _ => self.logs.len(),
        };
        if from < self.logs.len() {
            let mut there = self.logs.split_off(from).into_iter().peekable();
            let mut new = logs.into_iter().peekable();
            self.logs.reserve(there.len() + new.len());
            loop {
                let next = match (there.peek(), new.peek()) {
                    (Some(a), Some(b)) if key(a) <= key(b) => there.next(),
                    (_, Some(_)) => new.next(),
                    (Some(_), None) => there.next(),
                    (None, None) => break,
                };
                self.logs.extend(next);
            }
            self.logs_epoch += 1;
            let kept = self.alerts.partition_point(|at| (*at as usize) < from);
            self.alerts.truncate(kept);
        } else {
            self.logs.extend(logs);
        }
        let alerts = self.logs.iter().enumerate().skip(from).filter(|(_, log)| is_alert(log.level));
        self.alerts.extend(alerts.map(|(at, _)| at as u32));
    }
}

fn is_alert(level: Level) -> bool {
    matches!(level, Level::Error | Level::Warn)
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum PlotKind {
    Number,
    Vec2,
    Vec3,
}

pub struct NewSeries {
    pub stream: u16,
    pub site: u32,
    pub index: Option<u16>,
    pub kind: PlotKind,
}

pub struct NewTick {
    pub stream: u16,
    pub start: Timestamp,
    pub lost: bool,
    pub cut: bool,
}

pub struct NewSample {
    pub series: u32,
    pub tick: u32,
    pub value: PlotValue,
}

/// What [`Ingest::run`] found in a run of records, in the form [`Index::apply`] takes.
#[derive(Default)]
pub struct Batch {
    pub new_streams: Vec<(u8, Option<TeamColor>)>,
    pub ticks: Vec<NewTick>,
    pub new_series: Vec<NewSeries>,
    pub samples: Vec<NewSample>,
    pub site_use: HashMap<u32, SiteUse>,
    pub logs: Vec<LogRef>,
    pub markers: Vec<Marker>,
    pub records_done: u64,
    pub records_seen: u64,
    pub complete: bool,
}

/// A stream that has not ticked for this long does not hold back the logs of the others.
const SILENT_NS: i64 = 500_000_000;

/// Walks the records of a session in the order written and collects what the index holds.
#[derive(Default)]
pub struct Ingest {
    /// The next record to look at.
    next: u64,
    streams: Vec<StreamState>,
    series: HashMap<(u16, u32, Option<u16>, PlotKind), u32>,
    /// Logs not handed on yet: a stream that ticks later can still log something older.
    held: Vec<LogRef>,
    /// Where the game state is in each message type that has one.
    games: HashMap<u32, Option<(usize, Schema)>>,
    last_game: String,
}

struct StreamState {
    module: u8,
    team: Option<TeamColor>,
    ticks: u32,
    /// Start of its newest tick. Its next one starts no earlier.
    newest: Timestamp,
}

impl Ingest {
    /// Takes in the records the reader has from where the last call stopped, at most `limit`
    /// of them. `ended` says that the session will get no more records; once everything is
    /// taken in, the batch is then marked complete.
    pub fn run(&mut self, reader: &Reader, limit: u64, ended: bool) -> Batch {
        let mut batch = Batch::default();
        let end = reader.records().min(self.next.saturating_add(limit));
        for number in self.next..end {
            // A record that cannot be read is skipped: the reader has counted it as corrupt.
            let Ok(entry) = reader.get(number) else { continue };
            match entry.body {
                Body::Tick(tick) => {
                    let stream = self.stream(entry.source, entry.team, &mut batch);
                    let state = &mut self.streams[stream as usize];
                    let ordinal = state.ticks;
                    state.ticks += 1;
                    state.newest = entry.time;
                    batch.ticks.push(NewTick {
                        stream,
                        start: entry.time,
                        lost: tick.debug_lost,
                        cut: tick.debug_cut,
                    });
                    self.tick_items(number, stream, ordinal, entry.time, tick.debug, &mut batch);
                }
                Body::Message(message) => {
                    let ty = message.ty.number;
                    let place = self.games.entry(ty).or_insert_with(|| game_place(&message.ty.schema));
                    let Some((offset, schema)) = place else { continue };
                    let bytes = message.bytes.get(*offset..*offset + schema.size);
                    let Some(label) = bytes.and_then(|bytes| schema.decode(bytes)).and_then(game_label)
                    else {
                        continue;
                    };
                    if label != self.last_game {
                        self.last_game.clone_from(&label);
                        batch.markers.push(Marker { time: entry.time, kind: MarkerKind::Referee, label });
                    }
                }
                Body::Config(ConfigPart::Change, bytes) => {
                    if let Some(label) = std::str::from_utf8(bytes).ok().and_then(crate::cfg::change_label) {
                        batch.markers.push(Marker { time: entry.time, kind: MarkerKind::Config, label });
                    }
                }
                _ => {}
            }
        }
        self.next = end;
        let complete = ended && end == reader.records();
        self.release_logs(complete, &mut batch);
        batch.records_done = end;
        batch.records_seen = reader.records();
        batch.complete = complete;
        batch
    }

    fn stream(&mut self, module: u8, team: Option<TeamColor>, batch: &mut Batch) -> u16 {
        let found = self.streams.iter().position(|stream| stream.module == module && stream.team == team);
        found.unwrap_or_else(|| {
            let newest = Timestamp::from_nanos(i64::MIN);
            self.streams.push(StreamState { module, team, ticks: 0, newest });
            batch.new_streams.push((module, team));
            self.streams.len() - 1
        }) as u16
    }

    fn tick_items(
        &mut self,
        record: u64,
        stream: u16,
        tick: u32,
        time: Timestamp,
        debug: &[u8],
        batch: &mut Batch,
    ) {
        for (offset, item) in decode_with_offsets(debug) {
            let offset = offset as u32;
            match item.body {
                ItemBody::Site(_) => continue,
                ItemBody::Log { level, .. } => {
                    self.held.push(LogRef { time, record, offset, site: item.site, stream, level });
                }
                ItemBody::Plot { index, value } => {
                    let kind = match value {
                        PlotValue::Number(_) => PlotKind::Number,
                        PlotValue::Vec2(_) => PlotKind::Vec2,
                        PlotValue::Vec3(_) => PlotKind::Vec3,
                    };
                    let next = self.series.len() as u32;
                    let series = *self.series.entry((stream, item.site, index, kind)).or_insert_with(|| {
                        batch.new_series.push(NewSeries { stream, site: item.site, index, kind });
                        next
                    });
                    batch.samples.push(NewSample { series, tick, value });
                }
                ItemBody::Draw { .. } => {}
            }
            let used = batch.site_use.entry(item.site).or_default();
            used.count += 1;
            used.last = used.last.max(time);
        }
    }

    /// Hands on the held logs that no stream can still get in front of.
    fn release_logs(&mut self, all: bool, batch: &mut Batch) {
        let newest = self.streams.iter().map(|stream| stream.newest).max();
        let Some(newest) = newest else { return };
        let ticking = self.streams.iter().filter(|stream| (newest - stream.newest).as_nanos() < SILENT_NS);
        let safe = ticking.map(|stream| stream.newest).min().unwrap_or(newest);
        self.held.sort_unstable_by_key(|log| (log.time, log.record, log.offset));
        let count = if all { self.held.len() } else { self.held.partition_point(|log| log.time < safe) };
        batch.logs.extend(self.held.drain(..count));
    }
}

/// The level and text of a log line, read from the recording. `None` when the reader has not
/// taken in its record yet, which can happen for a frame or two while a session is live.
pub fn log_text<'a>(reader: &'a Reader, log: &LogRef) -> Option<&'a str> {
    let Body::Tick(tick) = reader.get(log.record).ok()?.body else { return None };
    match decode_at(tick.debug, log.offset as usize)?.body {
        ItemBody::Log { text, .. } => Some(text),
        _ => None,
    }
}

/// Where a message type keeps the game state: the field `referee.game` of a world frame, or
/// `game` of a referee state published on its own.
///
/// Told by the name of the type that has it. The recorded state of the referee module has a
/// `game` too, which is not always the one that was published: it outlives a silence.
fn game_place(schema: &Schema) -> Option<(usize, Schema)> {
    let (offset, inner) = field(schema, "referee").unwrap_or((0, schema));
    if inner.name != "RefereeState" {
        return None;
    }
    let (game, schema) = field(inner, "game")?;
    matches!(schema.kind, SchemaKind::Enum(_)).then(|| (offset + game, schema.clone()))
}

/// The offset and schema of a field of a struct.
pub fn field<'a>(schema: &'a Schema, name: &str) -> Option<(usize, &'a Schema)> {
    let SchemaKind::Struct(fields) = &schema.kind else { return None };
    fields.iter().find(|field| field.name == name).map(|field| (field.offset, &field.ty))
}

/// `FreeKick Blue` for a free kick of blue: the variant and the team it belongs to.
fn game_label(game: Value<'_>) -> Option<String> {
    let Value::Enum { variant, fields } = &game else { return None };
    let team = fields.iter().find(|(name, _)| *name == "team").and_then(|(_, team)| match team {
        Value::Enum { variant, .. } => Some(*variant),
        _ => None,
    });
    Some(match team {
        Some(team) => format!("{variant} {team}"),
        None => (*variant).to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{Recording, START};
    use base::msg::{GameState, RefereeState};
    use record::item::SiteKind;

    #[test]
    fn a_session_is_indexed_whole() {
        let recording = Recording::demo("whole", 9.0);
        let (reader, index) = (&recording.reader, recording.index_in_batches(100));
        assert_eq!(index.records_done, reader.records());

        // Vision and referee at 60 Hz, soccer twice at 100 Hz.
        let ticks: Vec<_> = index.streams.iter().map(|stream| (stream.module, stream.starts.len())).collect();
        assert_eq!(ticks, [(1, 540), (2, 540), (4, 900), (4, 900)]);
        for stream in &index.streams {
            assert!(stream.starts.is_sorted());
        }
        let blue = index.stream(4, Some(TeamColor::Blue)).unwrap();
        assert_eq!(blue.name, "soccer blue");
        let at = |seconds: i64| blue.starts[0] + Duration::from_secs(seconds);
        assert_eq!([-1, 0, 5].map(|seconds| blue.ticks_in_last_second(at(seconds))), [0, 1, 100]);
        assert_eq!((index.percent_done(), Index::default().percent_done()), (100, 0));

        // Logs are in time order although four streams wrote them, and each can be read.
        assert!(index.logs.len() > 1000, "{}", index.logs.len());
        assert!(index.logs.is_sorted_by_key(|log| (log.time, log.record, log.offset)));
        let texts: Vec<_> = index.logs.iter().map(|log| log_text(reader, log).unwrap()).collect();
        assert!(texts.contains(&"game state is now Stop"), "{:?}", &texts[..5]);
        assert!(texts.contains(&"robot 3 keeps the role supporter"));
        for (at, log) in index.logs.iter().enumerate() {
            assert_eq!(index.alerts.contains(&(at as u32)), log.level <= Level::Warn);
            let site = reader.sites().get(log.site).unwrap();
            assert_eq!(site.kind, SiteKind::Log(log.level));
        }
        assert!(!index.alerts.is_empty());
        assert_eq!(index.logs_until(Timestamp::from_nanos(i64::MAX)), index.logs.len());
        assert_eq!(index.logs_until(Timestamp::from_nanos(0)), 0);

        // One series per robot and team for an indexed plot; a vector keeps its parts.
        let name = |series: &Series| reader.sites().get(series.site).unwrap().name;
        let speeds: Vec<_> = index.series.iter().filter(|series| name(series) == "robot speed").collect();
        assert_eq!(speeds.len(), 12);
        assert!(speeds.iter().all(|series| series.samples.len() == 900 && series.ticks.is_sorted()));
        let velocity = index.series.iter().find(|series| name(series) == "ball velocity").unwrap();
        assert_eq!(velocity.samples.components(), ["x", "y", "length"]);
        let [x, y, length] = [0, 1, 2].map(|part| velocity.samples.get(5, part));
        assert!((x.hypot(y) - length).abs() < 1e-3);
        let first = index.sample_time(velocity, 0);
        assert_eq!(index.sample_range(velocity, first, first), 0..1);
        assert_eq!(index.sample_range(velocity, first, Timestamp::from_nanos(i64::MAX)), 0..900);

        // Every item counts for its site.
        let draws: u64 = reader
            .sites()
            .iter()
            .filter(|(_, site)| site.kind == SiteKind::Draw)
            .map(|(id, _)| index.site_use.get(&id).map_or(0, |used| used.count))
            .sum();
        assert!(draws > 10_000, "{draws}");

        // The game states of the first 9 seconds, and the config change at 8 s.
        let labels: Vec<_> =
            index.markers.iter().map(|marker| (marker.kind, marker.label.as_str())).collect();
        assert_eq!(
            labels,
            [
                (MarkerKind::Referee, "Halt"),
                (MarkerKind::Referee, "Stop"),
                (MarkerKind::Referee, "Kickoff Yellow"),
                (MarkerKind::Referee, "Running"),
                (MarkerKind::Config, "soccer.goalie.box_notch = 900.0"),
            ]
        );
    }

    #[test]
    fn only_a_published_game_state_makes_a_marker() {
        #[derive(base::Record)]
        struct State {
            game: GameState,
        }
        let dir = crate::testing::TempDir::new("states");
        let size = record::store::SegmentSize { bytes: 1 << 16, rows: 64 };
        let mut writer = record::store::Writer::create(dir.path(), START, START, "test", size).unwrap();
        for (n, game) in [GameState::Stop, GameState::Lost, GameState::Running].into_iter().enumerate() {
            let time = START + Duration::from_secs(n as i64);
            let published = RefereeState { game, ..Default::default() };
            writer.message(2, None, n as u64, time, &published).unwrap();
            // It goes on with the command from before the silence.
            writer.message(2, None, n as u64, time, &State { game: GameState::Halt }).unwrap();
        }
        writer.close();
        let index = Recording::open(dir).index();
        let labels: Vec<_> = index.markers.iter().map(|marker| marker.label.as_str()).collect();
        assert_eq!(labels, ["Stop", "Lost", "Running"]);
    }

    /// The same session gives the same index whatever the size of the batches.
    #[test]
    fn batches_do_not_change_the_result() {
        let recording = Recording::demo("batches", 3.0);
        let (whole, index) = (recording.index_in_batches(u64::MAX), recording.index_in_batches(7));
        assert_eq!(index.logs, whole.logs);
        assert_eq!(index.alerts, whole.alerts);
        assert_eq!(index.markers, whole.markers);
        assert_eq!(index.site_use, whole.site_use);
        assert_eq!(index.logs_epoch, 0, "the logs of a healthy session only ever grow at the end");
    }

    #[test]
    fn a_late_log_is_put_where_it_belongs() {
        let log = |ms: i64, level| LogRef {
            time: Timestamp::from_nanos(ms * 1_000_000),
            record: ms as u64,
            offset: 0,
            site: 1,
            stream: 0,
            level,
        };
        let mut index = Index::default();
        index.apply(Batch { logs: vec![log(10, Level::Info), log(30, Level::Error)], ..Default::default() });
        assert_eq!((index.alerts.as_slice(), index.logs_epoch), (&[1][..], 0));
        // A module that hung for a while delivers a tick that started long ago.
        index.apply(Batch { logs: vec![log(20, Level::Warn), log(40, Level::Info)], ..Default::default() });
        let times: Vec<_> = index.logs.iter().map(|log| log.time.as_nanos() / 1_000_000).collect();
        assert_eq!(times, [10, 20, 30, 40]);
        assert_eq!((index.alerts.as_slice(), index.logs_epoch), (&[1, 2][..], 1));
    }
}
