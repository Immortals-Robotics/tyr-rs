//! The live driver: real sockets, real time, real robots.
//!
//! | Thread | Priority | Does |
//! |---|---|---|
//! | the caller's | real-time | orders over the control socket, configuration, counters, shutdown |
//! | `vision`, `referee` | real-time | receive packets and stamp their arrival |
//! | `perception` | real-time | makes a [`World`] of what has arrived and publishes it |
//! | `yellow`, `blue` | real-time | a tick of the team at a fixed rate, from the world to its commands |
//! | `discovery` | normal | knows which of our own robots there are, and where |
//! | `config` | normal | waits for the recorder to take each version of the configuration |
//!
//! A team's thread also sends its commands and receives what its robots report. No call on those
//! sockets blocks. Every team has a worker pool besides. The recorder and the log printer are threads of
//! [`crate::session`] and [`crate::logging`].
//!
//! The threads share `Shared`. The real-time ones only copy out of it and try its locks. What they
//! have to say to people they count in `Counts`, and this thread prints it.
//!
//! **Everything that stops robots from outside runs on the caller's thread**: the stop button, the halt
//! for a team that hangs, the end of the run. It also reads and writes files. So it is as urgent as the
//! threads that move the robots, it never waits for another thread, and it leaves a sign of life at
//! every turn. When that is older than `safety.housekeeping_timeout`, the threads that send let no
//! robot move until the next one.
//!
//! **A team ticks only while somebody plays it**: its AI is switched on, or a person holds one of
//! its robots and is still heard. Then it halts its robots for `safety.final_halt` and says nothing
//! more, because another program may command robots of that colour.
//!
//! **The end** comes with Ctrl+C, the caller's stop flag, or a thread that died. Then nobody ticks
//! any more, and this thread tells every robot that was played to halt for `safety.final_halt`. So
//! the halt goes out even when a team's thread hangs.

mod control;
mod link;
mod perception;
mod robots;
mod team;

use std::collections::VecDeque;
use std::fmt;
use std::io;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{self, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU16, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, TryLockError};
use std::thread::{self, JoinHandle};

use ::io::netif::{self, Interface};
use base::ids::TeamColor;
use base::msg::Manual;
use base::msg::shell::StopReason;
use base::time::{Duration, Timestamp};
use config::{ProblemKind, Snapshot, Source as Layer};
use jobs::Jobs;
use record::buffer::Filter;
use record::recorder::{Producer, Recorder, Stats};
use record::store::SegmentSize;

use crate::cli::{Args, Record};
use crate::clock::Clock;
use crate::logging::Log;
use crate::modules::Modules;
use crate::os::{self, Priority};
use crate::pipeline::World;
use crate::safety::{PanicCount, SharedLatch, halt_all, is_stale};
use crate::session;
use crate::shell_cfg::{Cfg, Link, Live, SafetyCfg};
use crate::streams::{CONFIG_ROOM, PERCEPTION_ROOM, SITES_ROOM, Source, TEAM_ROOM};
use crate::sync::{Slot, queue};
use guard::{self, Panic};

use control::Housekeeper;
use link::Wire;
use robots::Addresses;

/// How a run ended.
#[derive(Debug)]
pub struct Outcome {
    /// Where the recording is, if there is one, and what the recorder counted.
    pub session: Option<(PathBuf, Stats)>,
    /// What went wrong while it ran. `None` when somebody ended it and everything came to an end.
    pub failure: Option<String>,
}

/// Why it did not start. Nothing was sent to anybody.
#[derive(Debug)]
pub enum Error {
    /// A configuration file cannot be used. The log says why.
    Config,
    Socket(&'static str, ::io::net::Error),
    Thread(io::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            // Playing with defaults instead of what the team has tuned is worse than not starting.
            Self::Config => write!(f, "the configuration cannot be used"),
            Self::Socket(what, error) => write!(f, "{what}: {error}"),
            Self::Thread(error) => write!(f, "cannot start a thread: {error}"),
        }
    }
}

impl std::error::Error for Error {}

/// What the threads have in common.
struct Shared {
    clock: Clock,
    log: Log,
    /// Everybody stops when it is set. The caller has it too.
    stop: Arc<AtomicBool>,
    latch: SharedLatch,
    /// When the housekeeping thread last began a turn, in nanoseconds.
    housekeeping: AtomicI64,
    cfg: Arc<config::Shared<Cfg>>,
    modules: Modules,
    #[cfg(feature = "hot-reload")]
    code: crate::reload::Newest,
    world: Slot<World>,
    /// The newest orders by hand, for whichever team they are.
    manual: Slot<Manual>,
    /// Which debug sites are switched on or off, for every thread that ticks.
    filters: Newest<Filter>,
    /// The network interfaces of this machine, for the threads that receive.
    interfaces: Newest<Vec<Interface>>,
    /// By [`TeamColor::index`].
    teams: [TeamShared; 2],
    counts: Counts,
}

impl Shared {
    fn new(
        clock: Clock,
        log: Log,
        stop: Arc<AtomicBool>,
        cfg: Arc<config::Shared<Cfg>>,
        modules: Modules,
    ) -> Self {
        Self {
            clock,
            log,
            stop,
            latch: SharedLatch::default(),
            housekeeping: AtomicI64::new(0),
            cfg,
            modules,
            #[cfg(feature = "hot-reload")]
            code: Default::default(),
            world: Slot::new(World::default()),
            manual: Slot::new(Manual::default()),
            filters: Newest::default(),
            interfaces: Newest::default(),
            teams: Default::default(),
            counts: Counts::default(),
        }
    }

    fn stopping(&self) -> bool {
        self.stop.load(Ordering::Acquire)
    }

    /// The housekeeping thread was alive at `at` and has handled every order that had arrived by
    /// then.
    fn keep_alive(&self, at: Timestamp) {
        self.housekeeping.store(at.as_nanos(), Ordering::Release);
    }

    /// Whether the housekeeping thread is stuck, so that nobody could stop the robots.
    fn housekeeping_hangs(&self, now: Timestamp, cfg: &SafetyCfg) -> bool {
        let alive = Timestamp::from_nanos(self.housekeeping.load(Ordering::Acquire));
        is_stale(alive, now, cfg.housekeeping_timeout)
    }

    /// Sleeps, but not past a stop.
    fn pause(&self, time: Duration) {
        let until = self.clock.now() + time;
        while !self.stopping() && self.clock.now() < until {
            thread::sleep(std::time::Duration::from_millis(20));
        }
    }

    /// After a panic in a tick of `who`.
    fn tick_panicked(&self, who: &str, panic: &Panic, panics: &mut PanicCount, cfg: &SafetyCfg) {
        self.log.error(format_args!("a tick of {who} panicked: {panic}"));
        let was_set = self.latch.get().is_set();
        self.latch.tick_panicked(panics, self.clock.now(), cfg);
        if !was_set && self.latch.get().stop.is_some_and(|stop| stop.reason == StopReason::Panics) {
            self.log.error(format_args!("EMERGENCY STOP: too many ticks of {who} panicked"));
        }
    }
}

#[derive(Default)]
struct TeamShared {
    /// The AI is switched on.
    run: AtomicBool,
    /// Somebody plays the team, so its robots get commands.
    playing: AtomicBool,
    /// When the team's thread last got through a tick, in nanoseconds. Shows a tick that hangs.
    alive: AtomicI64,
    /// Every robot that was ever sent a command, as a mask.
    addressed: AtomicU16,
}

/// Things that go wrong many times a second when they do.
#[derive(Clone, Copy)]
enum Count {
    VisionDropped,
    RefereeDropped,
    VisionUndecodable,
    RefereeUndecodable,
    VisionOverflow,
    RefereeOverflow,
    LateTicks,
    NotSent,
    BadReplies,
    SimulatorErrors,
    BadBeacons,
    BadStatus,
    ConfigNotRecorded,
}

const COUNTS: [(Count, &str); 13] = [
    (Count::VisionDropped, "vision packets lost, because perception did not keep up"),
    (Count::RefereeDropped, "referee packets lost, because perception did not keep up"),
    (Count::VisionUndecodable, "vision packets that make no sense"),
    (Count::RefereeUndecodable, "referee packets that make no sense"),
    (Count::VisionOverflow, "camera frames skipped, because there were too many at once"),
    (Count::RefereeOverflow, "referee packets skipped, because there were too many at once"),
    (Count::LateTicks, "ticks of a team skipped, because the one before took too long"),
    (Count::NotSent, "times that the system did not take a datagram with commands"),
    (Count::BadReplies, "replies of the simulator that make no sense"),
    (Count::SimulatorErrors, "commands that the simulator complained about"),
    (Count::BadBeacons, "datagrams on the discovery port that are not from a robot"),
    (Count::BadStatus, "datagrams to the robots' link that are not a status of the robot they name"),
    (Count::ConfigNotRecorded, "changes of the configuration missing in the recording, whose disk hangs"),
];

/// Counting neither waits nor allocates, so real-time threads can do it.
#[derive(Default)]
struct Counts([AtomicU64; COUNTS.len()]);

impl Counts {
    fn add(&self, what: Count, more: u64) {
        if more > 0 {
            self.0[what as usize].fetch_add(more, Ordering::Relaxed);
        }
    }

    /// Prints what was counted since the last time.
    fn report(&self, seen: &mut [u64; COUNTS.len()], log: &Log) {
        for (what, text) in COUNTS {
            let now = self.0[what as usize].load(Ordering::Relaxed);
            let more = now - seen[what as usize];
            if more > 0 {
                log.warn(format_args!("{more} {text}"));
            }
            seen[what as usize] = now;
        }
    }
}

/// The newest of something that owns memory and changes rarely.
#[derive(Default)]
struct Newest<T> {
    newest: Mutex<T>,
    /// Written with the lock held.
    version: AtomicU64,
}

impl<T: Clone> Newest<T> {
    fn publish(&self, value: T) {
        let mut newest = self.newest.lock().unwrap_or_else(PoisonError::into_inner);
        *newest = value;
        self.version.fetch_add(1, Ordering::Release);
    }

    /// The newest if it is not the one that was `seen` last, which starts at 0. Never waits. A
    /// [`Filter`] does not touch the heap as long as the publisher keeps those that others may still
    /// have.
    fn refresh(&self, seen: &mut u64) -> Option<T> {
        if self.version.load(Ordering::Acquire) == *seen {
            return None;
        }
        let newest = match self.newest.try_lock() {
            Ok(newest) => newest,
            Err(TryLockError::Poisoned(newest)) => newest.into_inner(),
            Err(TryLockError::WouldBlock) => return None,
        };
        *seen = self.version.load(Ordering::Relaxed);
        Some(newest.clone())
    }
}

/// The threads that this one has to wait for at the end.
struct Threads {
    shared: Arc<Shared>,
    running: Vec<(String, JoinHandle<()>)>,
}

impl Threads {
    fn spawn(
        &mut self,
        name: &str,
        priority: Priority,
        body: impl FnOnce(&Shared) + Send + 'static,
    ) -> Result<(), Error> {
        let shared = self.shared.clone();
        let thread = os::spawn(name, priority, self.shared.log.clone(), move || body(&shared));
        self.running.push((name.to_string(), thread.map_err(Error::Thread)?));
        Ok(())
    }

    /// The first that ended. None should while the driver runs.
    fn dead(&self) -> Option<&str> {
        self.running.iter().find(|(_, thread)| thread.is_finished()).map(|(name, _)| name.as_str())
    }

    /// Those that do not end before `until`.
    fn join(self, until: Timestamp) -> Vec<String> {
        while self.shared.clock.now() < until && !self.running.iter().all(|(_, thread)| thread.is_finished())
        {
            thread::sleep(std::time::Duration::from_millis(1));
        }
        let mut hung = vec![];
        for (name, thread) in self.running {
            if thread.is_finished() {
                // A panic is reported by the panic hook, and by `dead` if it was too early.
                let _ = thread.join();
            } else {
                hung.push(name);
            }
        }
        hung
    }
}

/// Where [`run_with`] is. Its caller can do there what goes wrong in tests.
#[cfg_attr(not(test), expect(dead_code, reason = "only tests look inside"))]
enum Moment<'a> {
    /// The recording is about to start, which can take long.
    Recording,
    /// A turn of the housekeeping begins.
    Turn(&'a mut Threads),
}

/// Plays until `stop` is set, a stop signal arrives (see [`os::catch_stop_signals`]) or a thread
/// dies. Returns after the robots got their final halt.
///
/// The calling thread becomes a real-time thread meanwhile, and has normal priority afterwards.
pub fn run(args: &Args, clock: Clock, stop: Arc<AtomicBool>, log: &Log) -> Result<Outcome, Error> {
    run_with(args, clock, stop, log, |_| {})
}

fn run_with(
    args: &Args,
    clock: Clock,
    stop: Arc<AtomicBool>,
    log: &Log,
    mut at: impl FnMut(Moment<'_>),
) -> Result<Outcome, Error> {
    guard::install_hook();
    let live = Live::open(&args.config, &args.user);
    if !report_problems(&live, log) {
        return Err(Error::Config);
    }
    let cfg = live.store().running();
    let network = &cfg.shell.network;
    // Without it nobody could press the emergency stop. It is also what a second stack on this
    // machine fails at, before it sends anything.
    let port = args.control_port.unwrap_or(network.control_port);
    let bind = || {
        ::io::control::Server::bind(port)
            .map_err(|error| Error::Socket("is another tyr running? the control port", error))
    };
    // Only to see that it can be had, before the start deletes the oldest recording for a run that
    // cannot begin. A client that connected now would wait until the start is done.
    drop(bind()?);

    let addresses = Arc::new(Addresses::default());
    let mut wires = [Wire::None, Wire::None];
    let mut last_wires = [Wire::None, Wire::None];
    for team in TeamColor::BOTH {
        let wire = Wire::open(&cfg.shell.network, team, &addresses, clock.now())
            .map_err(|error| Error::Socket("the link", error))?;
        last_wires[team.index()] = wire.try_clone().map_err(|error| Error::Socket("the link", error))?;
        wires[team.index()] = wire;
    }

    at(Moment::Recording);
    let (session, recorder, producers) = match start_recording(args, &cfg, &live, clock, log) {
        Some((dir, recorder, producers)) => (Some(dir), Some(recorder), producers.map(Some)),
        None => (None, None, [const { None }; 5]),
    };
    let [for_perception, for_yellow, for_blue, for_config, for_sites] = producers;
    let server = match bind() {
        Ok(server) => server,
        Err(error) => {
            // Somebody took it just now.
            recorder.map(|recorder| stop_recording(recorder, log));
            return Err(error);
        }
    };

    let shared = Arc::new(Shared::new(clock, log.clone(), stop, live.shared(), args.modules));
    let teams = args.teams.unwrap_or(cfg.shell.teams);
    for team in TeamColor::BOTH {
        shared.teams[team.index()].run.store(teams.contains(team), Ordering::Relaxed);
    }
    log.info(format_args!(
        "playing: teams {teams:?} at {} Hz, vision {}, referee {}, link {:?}, control port {port}",
        cfg.shell.tick_rate, network.vision, network.referee, network.link
    ));

    let mut threads = Threads { shared: shared.clone(), running: vec![] };
    shared.keep_alive(shared.clock.now());
    let started = start_threads(&mut threads, &cfg, wires, addresses, for_perception, [for_yellow, for_blue]);
    #[cfg(feature = "hot-reload")]
    let started = started.and_then(|()| match &args.library {
        Some(library) => watch_library(&mut threads, library),
        None => Ok(()),
    });
    let mut failure = None;
    let mut config_thread = None;
    if started.is_ok() {
        // It sleeps between its turns, so it takes nothing from the others.
        if let Err(error) = os::set_priority(Priority::Realtime) {
            log.warn(format_args!("housekeeping runs without Realtime priority: {error}"));
        }
        let rec = for_config.and_then(|rec| {
            let (sender, versions) = queue(control::VERSIONS);
            let body = move || control::record_versions(&versions, rec);
            let thread = os::spawn("config", Priority::Normal, log.clone(), body)
                .inspect_err(|error| {
                    log.error(format_args!("changes of the configuration are not recorded: {error}"));
                })
                .ok()?;
            config_thread = Some(thread);
            Some(sender)
        });
        let mut housekeeper = Housekeeper::new(shared.clone(), live, rec, for_sites, session.as_deref());
        // A panic in here must not cost the robots their final halt. The hook prints it.
        let end = catch_unwind(AssertUnwindSafe(|| {
            keep_house(&mut housekeeper, server, &mut threads, &mut last_wires, recorder.as_ref(), &mut at)
        }));
        failure = end.unwrap_or_else(|_| Some("housekeeping panicked".into()));
    }
    if let Some(failure) = &failure {
        log.error(format_args!("ending the run: {failure}"));
    }

    let hung = shut_down(threads, &mut last_wires);
    if !hung.is_empty() {
        let hung = format!("these threads did not end: {}", hung.join(", "));
        log.error(format_args!("{hung}"));
        failure.get_or_insert(hung);
    }
    let _ = os::set_priority(Priority::Normal);
    if let Some(thread) = config_thread {
        // It ends when it has handed over the last version, now that the housekeeper is gone.
        let _ = thread.join();
    }
    let session = session.zip(recorder.map(|recorder| stop_recording(recorder, log)));
    started?;
    Ok(Outcome { session, failure })
}

/// Logs what is wrong with the configuration. False when a file could not be used at all.
fn report_problems(live: &Live, log: &Log) -> bool {
    let mut usable = true;
    for problem in live.store().problems() {
        if matches!(problem.kind, ProblemKind::File | ProblemKind::Syntax) {
            usable = false;
            log.error(format_args!("{problem}"));
        } else {
            log.warn(format_args!("{problem}"));
        }
    }
    let user =
        live.store().schema().iter().enumerate().filter(|(i, _)| live.store().source(*i) == Layer::User);
    for (i, entry) in user {
        log.info(format_args!("{} = {} on this machine", entry.path, live.store().texts()[i]));
    }
    usable
}

type Recording = (PathBuf, Recorder, [Producer; 5]);

/// A recording that cannot start is no reason not to play.
fn start_recording(args: &Args, cfg: &Cfg, live: &Live, clock: Clock, log: &Log) -> Option<Recording> {
    let cfg = &cfg.shell.recording;
    let root = match &args.record {
        Record::To(dir) => dir.as_path(),
        Record::AsConfigured if cfg.enabled => Path::new(cfg.dir.as_str()),
        Record::AsConfigured | Record::Off => {
            log.info(format_args!("not recording"));
            return None;
        }
    };
    // The GUI is told where it is, and may run in another directory.
    let root = path::absolute(root).unwrap_or_else(|_| root.to_path_buf());
    let rooms = [PERCEPTION_ROOM, TEAM_ROOM, TEAM_ROOM, CONFIG_ROOM, SITES_ROOM];
    match session::start(&root, cfg, live, clock.now(), rooms, SegmentSize::default()) {
        Ok(session) => {
            log.info(format_args!("recording to {}", session.dir.display()));
            if let Err(error) = session.pruned {
                log.warn(format_args!("old recordings were not deleted: {error}"));
            }
            Some((session.dir, session.recorder, session.producers))
        }
        Err(error) => {
            log.error(format_args!("NOT RECORDING, {} cannot be used: {error}", root.display()));
            None
        }
    }
}

fn stop_recording(recorder: Recorder, log: &Log) -> Stats {
    let (stats, result) = recorder.stop();
    if let Err(error) = result {
        log.error(format_args!("the recording ended early: {error}"));
    }
    let megabytes = stats.bytes_written as f64 / 1e6;
    log.info(format_args!("recorded {} records, {megabytes:.1} MB", stats.records_written));
    if stats.records_dropped + stats.records_too_large > 0 {
        log.warn(format_args!(
            "the recording has gaps: {} records did not fit in time and {} were too large",
            stats.records_dropped, stats.records_too_large
        ));
    }
    if stats.debug_dropped > 0 {
        log.warn(format_args!("{} ticks were recorded without their debug items", stats.debug_dropped));
    }
    if stats.segments_unpacked > 0 {
        log.warn(format_args!(
            "{} segments of the recording could not be packed and take their full size",
            stats.segments_unpacked
        ));
    }
    stats
}

fn start_threads(
    threads: &mut Threads,
    cfg: &Cfg,
    wires: [Wire; 2],
    addresses: Arc<Addresses>,
    for_perception: Option<Producer>,
    for_teams: [Option<Producer>; 2],
) -> Result<(), Error> {
    let network = &cfg.shell.network;
    let (inlets, packets) = perception::packets();
    for (inlet, addr) in inlets.into_iter().zip([network.vision, network.referee]) {
        let name = match inlet.source {
            Source::Vision => "vision",
            Source::Referee => "referee",
        };
        threads.spawn(name, Priority::Realtime, move |shared| perception::receive(shared, inlet, addr))?;
    }
    threads.spawn("perception", Priority::Realtime, move |shared| {
        perception::run(shared, packets, for_perception);
    })?;

    if network.link == Link::Robots {
        threads.spawn("discovery", Priority::Normal, move |shared| robots::discover(shared, &addresses))?;
    }
    for ((team, wire), rec) in TeamColor::BOTH.into_iter().zip(wires).zip(for_teams) {
        let workers = cfg.shell.workers as usize;
        let name = team.to_string();
        threads.spawn(&name, Priority::Realtime, move |shared| {
            // The tick waits for its workers, so they are as urgent. Without the right to it they
            // work all the same, and the thread of the tick has logged that already.
            let init = |_| {
                guard::guard_worker();
                let _ = os::set_priority(Priority::Realtime);
            };
            let jobs = Jobs::new(workers, &format!("{team}-"), Some(init));
            team::run(shared, team, wire, jobs, rec);
        })?;
    }
    Ok(())
}

/// Lets the teams go on with the AI in `library` each time that it is built again.
#[cfg(feature = "hot-reload")]
fn watch_library(threads: &mut Threads, library: &Path) -> Result<(), Error> {
    use crate::reload::{Code, Watcher};
    let mut watcher = Watcher::new(library);
    threads.spawn("reload", Priority::Normal, move |shared| {
        shared.log.info(format_args!("the AI is reloaded when {} is built", watcher.library().display()));
        while !shared.stopping() {
            match watcher.poll() {
                Some(Ok(code)) => {
                    let old = shared.code.newest().map_or(hot::linked(), Code::table);
                    let how = if code.table().has_state_of(old) {
                        "with the state they have"
                    } else {
                        "afresh, because its state has another type"
                    };
                    shared.log.info(format_args!("the AI was built again: the teams go on with it {how}"));
                    shared.code.publish(code);
                }
                Some(Err(error)) => {
                    shared.log.error(format_args!("the teams keep the AI they have: {error}"));
                }
                None => {}
            }
            shared.pause(Duration::from_millis(100));
        }
    })
}

/// Everything that can wait a few milliseconds, until the end. Returns why if it is not because
/// somebody asked for it.
fn keep_house(
    housekeeper: &mut Housekeeper,
    mut server: ::io::control::Server,
    threads: &mut Threads,
    wires: &mut [Wire; 2],
    recorder: Option<&Recorder>,
    at: &mut impl FnMut(Moment<'_>),
) -> Option<String> {
    const POLL: std::time::Duration = std::time::Duration::from_millis(5);
    const CONFIG: Duration = Duration::from_millis(200);
    const REPORT: Duration = Duration::from_secs(1);
    const INTERFACES: Duration = Duration::from_secs(1);

    let shared = threads.shared.clone();
    let mut cfg = shared.cfg.snapshot();
    let start = shared.clock.now();
    let (mut config_due, mut report_due, mut interfaces_due) = (start, start + REPORT, start);
    let mut interfaces = Interfaces::default();
    let mut last = start;
    let mut seen = [0; COUNTS.len()];
    let mut recorded = Stats::default();
    loop {
        let took = shared.clock.now() - last;
        if took > cfg.value.shell.safety.housekeeping_timeout {
            shared.log.warn(format_args!("housekeeping hung for {took}; no robot moved meanwhile"));
        }
        last += took;
        at(Moment::Turn(threads));
        if os::stop_requested() || shared.stopping() {
            shared.log.info(format_args!("asked to stop"));
            return None;
        }
        if let Some(name) = threads.dead() {
            return Some(format!("the thread {name} died"));
        }
        let now = shared.clock.now();
        server.poll(now, |arrived, request| housekeeper.handle(arrived, request));
        // Only now, and with the time from before the poll: a stop that arrived while this thread
        // hung is set before the robots may move again, and after a poll that took too long they
        // wait for the next one, which reads what arrived during it.
        shared.keep_alive(now);
        housekeeper.publish_filters();
        if now >= config_due {
            housekeeper.poll_config();
            config_due = now + CONFIG;
        }
        if now >= interfaces_due {
            interfaces.watch(&shared);
            interfaces_due = now + INTERFACES;
        }
        shared.cfg.refresh(&mut cfg);
        halt_the_hung(&shared, wires, &cfg);
        if now >= report_due {
            shared.counts.report(&mut seen, &shared.log);
            if let Some(recorder) = recorder {
                report_recorder(&recorder.stats(), &mut recorded, &shared.log);
            }
            report_due = now + REPORT;
        }
        thread::sleep(POLL);
    }
}

/// Watches the network interfaces of the machine for the threads that receive.
#[derive(Default)]
struct Interfaces {
    newest: Option<Vec<Interface>>,
    failing: bool,
}

impl Interfaces {
    fn watch(&mut self, shared: &Shared) {
        match netif::interfaces() {
            Ok(now) => {
                self.failing = false;
                if self.newest.as_ref() != Some(&now) {
                    shared.interfaces.publish(now.clone());
                    self.newest = Some(now);
                }
            }
            // The next look may work, and what is joined stays joined.
            Err(error) => {
                if !self.failing {
                    shared.log.warn(format_args!("{error}"));
                }
                self.failing = true;
            }
        }
    }
}

fn report_recorder(now: &Stats, seen: &mut Stats, log: &Log) {
    if now.failed && !seen.failed {
        log.error(format_args!("the recording has failed; the game goes on without it"));
    }
    let lost = |stats: &Stats| stats.records_dropped + stats.records_too_large;
    if lost(now) > lost(seen) && !now.failed {
        log.warn(format_args!("{} records were lost to the recording", lost(now) - lost(seen)));
    }
    *seen = *now;
}

/// Speaks for a team's thread that is stuck in a tick. Our own robots stop by themselves when they
/// hear nothing, but a simulated robot and one on the radio go on with the last thing they heard.
fn halt_the_hung(shared: &Shared, wires: &mut [Wire; 2], cfg: &Snapshot<Cfg>) {
    for team in TeamColor::BOTH {
        let state = &shared.teams[team.index()];
        // In this order: the team's thread says that it is alive before it says that it plays.
        let playing = state.playing.load(Ordering::Acquire);
        let alive = Timestamp::from_nanos(state.alive.load(Ordering::Acquire));
        let now = shared.clock.now();
        if playing && now - alive > cfg.value.shell.safety.commands_timeout {
            let commands = halt_all(team, now, shared.latch.get().is_set());
            let robots = state.addressed.load(Ordering::Relaxed);
            let sent = wires[team.index()].send(&commands, robots, now, &cfg.value.link);
            shared.counts.add(Count::NotSent, u64::from(sent == Err(link::NotSent)));
        }
    }
}

/// Tells everybody to stop, gives the robots their final halt, and returns the threads that did
/// not end.
fn shut_down(threads: Threads, wires: &mut [Wire; 2]) -> Vec<String> {
    /// How long the threads may take beyond the final halt: longer than any call in them blocks.
    const PATIENCE: Duration = Duration::from_secs(2);

    let shared = threads.shared.clone();
    shared.stop.store(true, Ordering::Release);
    let cfg = shared.cfg.snapshot().value;
    let start = shared.clock.now();
    let end = start + cfg.shell.safety.final_halt;
    let halt = |wires: &mut [Wire; 2]| {
        let now = shared.clock.now();
        for team in TeamColor::BOTH {
            let state = &shared.teams[team.index()];
            if state.playing.load(Ordering::Acquire) {
                let robots = state.addressed.load(Ordering::Relaxed);
                // There is nobody to tell and nothing else to try.
                let _ = wires[team.index()].send(&halt_all(team, now, true), robots, now, &cfg.link);
            }
        }
    };
    let period = std::time::Duration::from_nanos(cfg.shell.tick_period().as_nanos() as u64);
    while shared.clock.now() < end {
        halt(wires);
        thread::sleep(period);
    }
    let hung = threads.join(end + PATIENCE);
    // A tick that was about to send when the stop came may have done so at any time until now. This
    // halt is the last word, so it must not come too soon after the one before to be sent.
    os::sleep_until(&shared.clock, shared.clock.now() + link::SEND_PERIOD);
    halt(wires);
    hung
}

/// Filters that a real-time thread may still have a reference to. It would free one that nobody
/// else has.
const OLD_FILTERS: usize = 256;

fn retire(old: &mut VecDeque<Filter>, filter: Filter) {
    if old.len() == OLD_FILTERS {
        old.pop_front();
    }
    old.push_back(filter);
}

#[cfg(test)]
#[path = "../tests/common/robot.rs"]
mod fake;

#[cfg(test)]
#[path = "../tests/common/ports.rs"]
mod ports;

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;
    use std::net::UdpSocket;
    use std::time::Instant;

    use ::io::control::Client;
    use base::Vec2;
    use base::ids::{Module, RobotId};
    use base::msg::control::{Reply, Request};
    use base::msg::{Commands, ManualOrder, RobotCommand};
    use proto::Message as _;
    use proto::robot::udp::Capacitors;
    use proto::sim::RobotControl;
    use record::log::Level;
    use record::reader::{Body, Reader, State, StreamId};

    use super::fake::{Accepted, FakeRobot};
    use super::*;
    use crate::logging;

    pub(super) fn shared() -> Shared {
        shared_with_log(io::sink())
    }

    pub(super) fn shared_with_log(out: impl io::Write + Send + 'static) -> Shared {
        shared_with(test_cfg(), out)
    }

    pub(super) fn shared_with(cfg: Cfg, out: impl io::Write + Send + 'static) -> Shared {
        let clock = Clock::start();
        // The thread that prints it lives as long as this.
        let (log, _) = logging::start_to(clock, Level::Info, out).unwrap();
        Shared::new(clock, log, Arc::default(), Arc::new(config::Shared::new(cfg)), Modules::StandIn)
    }

    /// The defaults, for a test in which nobody keeps house.
    pub(super) fn test_cfg() -> Cfg {
        let mut cfg = Cfg::default();
        cfg.shell.safety.housekeeping_timeout = Duration::MAX;
        cfg
    }

    /// A log that a test can read.
    #[derive(Clone, Default)]
    pub(super) struct Page(Arc<Mutex<Vec<u8>>>);

    impl io::Write for Page {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().write(bytes)
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl Page {
        pub(super) fn text(&self) -> String {
            String::from_utf8_lossy(&self.0.lock().unwrap()).into_owned()
        }
    }

    pub(super) fn wait_until(what: &str, mut check: impl FnMut() -> bool) {
        let start = Instant::now();
        while !check() {
            assert!(start.elapsed().as_secs() < 30, "waited in vain: {what}");
            thread::sleep(std::time::Duration::from_millis(1));
        }
    }

    /// A simulator that only listens, and a wire to it.
    pub(super) fn simulator() -> (UdpSocket, Wire) {
        let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        socket.set_read_timeout(Some(std::time::Duration::from_secs(10))).unwrap();
        let mut shell = Cfg::default().shell;
        shell.network.simulator.yellow.set_port(socket.local_addr().unwrap().port());
        (socket, Wire::open(&shell.network, TeamColor::Yellow, &Arc::default(), Timestamp::ZERO).unwrap())
    }

    const ROBOT: RobotId = RobotId::from_index(4);

    /// One of our own robots, and yellow's wire to it.
    fn robot() -> (FakeRobot, Wire) {
        let robot = FakeRobot::start(ROBOT.get());
        let mut shell = Cfg::default().shell;
        shell.network.link = Link::Robots;
        shell.network.robots.command_port = robot.port;
        let addresses = Arc::new(Addresses::default());
        addresses.set(ROBOT, Some(Ipv4Addr::LOCALHOST));
        let wire = Wire::open(&shell.network, TeamColor::Yellow, &addresses, Clock::start().now()).unwrap();
        (robot, wire)
    }

    /// False when the command was left out: a robot gets at most 100 of them a second.
    fn drive(shared: &Shared, wire: &mut Wire) -> bool {
        let now = shared.clock.now();
        let mut commands = Commands { team: TeamColor::Yellow, time: now, ..Commands::default() };
        let velocity = Vec2::new(1000.0, 0.0);
        commands.robots.insert(ROBOT, RobotCommand { halt: false, velocity, ..RobotCommand::HALT });
        wire.send(&commands, 0, now, &Cfg::default().link).unwrap()
    }

    /// A tick that never returns must not leave a simulated robot, or one on the radio, with the
    /// last thing it was told.
    #[test]
    fn a_team_whose_thread_hangs_is_halted() {
        let shared = shared();
        let cfg = shared.cfg.snapshot();
        let (socket, wire) = simulator();
        let mut wires = [wire, Wire::None];
        let state = &shared.teams[TeamColor::Yellow.index()];
        state.addressed.store(0b101, Ordering::Relaxed);
        let limit = cfg.value.shell.safety.commands_timeout;
        let mut heard = |playing, silent_for: Duration| {
            state.playing.store(playing, Ordering::Relaxed);
            state.alive.store((shared.clock.now() - silent_for).as_nanos(), Ordering::Relaxed);
            halt_the_hung(&shared, &mut wires, &cfg);
            // Something that is always there, to see that nothing came before it.
            let marker = UdpSocket::bind("127.0.0.1:0").unwrap();
            marker.send_to(b"", socket.local_addr().unwrap()).unwrap();
            let mut buf = [0; 2048];
            let len = socket.recv(&mut buf).unwrap();
            (len > 0).then(|| {
                socket.recv(&mut [0; 1]).unwrap();
                RobotControl::decode(&buf[..len]).unwrap()
            })
        };
        assert_eq!(heard(true, limit * 0.0), None, "it has just ticked");
        assert_eq!(heard(false, limit * 10.0), None, "nobody plays");
        let packet = heard(true, limit * 2.0).unwrap();
        let ids: Vec<_> = packet.robot_commands.iter().map(|command| command.id).collect();
        assert_eq!(ids, [0, 2]);
        for command in packet.robot_commands {
            let Some(proto::sim::MoveCommand::LocalVelocity(velocity)) =
                command.move_command.unwrap().command
            else {
                panic!()
            };
            assert_eq!(velocity, Default::default());
        }
    }

    /// The robot is halted twice: by itself, and by this thread through its copy of the wire.
    #[test]
    fn a_robot_whose_team_hangs_is_halted() {
        let shared = shared();
        let cfg = shared.cfg.snapshot();
        let (robot, mut wire) = robot();
        let mut wires = [wire.try_clone().unwrap(), Wire::None];
        wait_until("it moves", || {
            drive(&shared, &mut wire);
            robot.driven().is_some()
        });
        // Nothing comes any more, not even a halt.
        wait_until("it stops by itself", || robot.driven().is_none());
        assert!(!robot.newest().unwrap().halt);
        wait_until("and empties its capacitors", || robot.capacitors() == Capacitors::Discharge);

        wait_until("it moves again", || {
            drive(&shared, &mut wire);
            robot.driven().is_some()
        });
        let state = &shared.teams[TeamColor::Yellow.index()];
        state.playing.store(true, Ordering::Relaxed);
        let long_ago = shared.clock.now() - cfg.value.shell.safety.commands_timeout * 2.0;
        state.alive.store(long_ago.as_nanos(), Ordering::Relaxed);
        let mut halted = |what: &str, discharge: bool| {
            let before = robot.count();
            wait_until(what, || {
                halt_the_hung(&shared, &mut wires, &cfg);
                robot.count() > before + 30
            });
            // What was on its way before comes first.
            let heard = robot.accepted().split_off(before);
            let told = |accepted: &Accepted| {
                accepted.command.halt && !accepted.command.charge && accepted.command.discharge == discharge
            };
            let after = heard.iter().skip_while(|accepted| !told(accepted));
            assert!(after.clone().count() > 0 && after.clone().all(told), "{heard:?}");
        };
        halted("it is halted, and keeps its charge", false);
        shared.latch.trip(StopReason::Operator, shared.clock.now());
        halted("the emergency stop needs nothing from the team's thread", true);
        assert_eq!(robot.capacitors(), Capacitors::Discharge);

        // The team's thread comes back.
        wait_until("it is commanded as before", || {
            drive(&shared, &mut wire);
            robot.driven().is_some()
        });
    }

    /// Prevents: a tick that never returns keeps the final halt from the robots, or the process
    /// from ending.
    #[test]
    fn a_thread_that_hangs_does_not_stop_the_final_halt() {
        let shared = Arc::new(shared());
        let (socket, wire) = simulator();
        let state = &shared.teams[TeamColor::Yellow.index()];
        state.playing.store(true, Ordering::Relaxed);
        state.addressed.store(1, Ordering::Relaxed);
        let mut threads = Threads { shared: shared.clone(), running: vec![] };
        threads.spawn("good", Priority::Normal, |shared| shared.pause(Duration::from_secs(60))).unwrap();
        let (release, released) = std::sync::mpsc::channel::<()>();
        threads.spawn("stuck", Priority::Normal, move |_| _ = released.recv()).unwrap();

        let start = Instant::now();
        assert_eq!(shut_down(threads, &mut [wire, Wire::None]), ["stuck"]);
        assert!(start.elapsed().as_secs() < 10);
        drop(release);
        socket.set_nonblocking(true).unwrap();
        let halts = std::iter::from_fn(|| socket.recv(&mut [0; 2048]).ok()).count();
        assert!(halts >= 10, "{halts}");
    }

    /// Prevents: the last halt comes so soon after what the wire sent before that the limit of 100
    /// commands a second leaves it out, and the robot goes on with what it heard last.
    #[test]
    fn the_last_thing_a_robot_hears_is_a_halt() {
        let shared = Arc::new(shared());
        let mut cfg = test_cfg();
        // No halts before the last one, which then follows the commands as closely as it ever can.
        cfg.shell.safety.final_halt = Duration::ZERO;
        shared.cfg.publish(cfg);
        let (robot, mut wire) = robot();
        shared.teams[TeamColor::Yellow.index()].playing.store(true, Ordering::Relaxed);
        let threads = Threads { shared: shared.clone(), running: vec![] };
        wait_until("it moves", || {
            drive(&shared, &mut wire);
            robot.driven().is_some()
        });
        // Until one is left out: now the wire has sent all that it may for the moment.
        while drive(&shared, &mut wire) {}

        assert!(shut_down(threads, &mut [wire, Wire::None]).is_empty());
        wait_until("it hears the last halt", || {
            robot.newest().is_some_and(|command| command.halt && command.discharge)
        });
        assert_eq!((robot.driven(), robot.capacitors()), (None, Capacitors::Discharge));
    }

    /// A run of the whole driver with a robot on the bench of yellow, which needs neither vision nor a
    /// referee, and a person who keeps it moving.
    struct Bench {
        simulator: UdpSocket,
        page: Page,
        port: u16,
        stop: Arc<AtomicBool>,
        run: JoinHandle<Outcome>,
        dir: PathBuf,
    }

    impl Bench {
        fn start(name: &str, more: &str, at: impl FnMut(Moment<'_>) + Send + 'static) -> Self {
            let dir = std::env::temp_dir().join(format!("tyr-live-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let simulator = UdpSocket::bind("127.0.0.1:0").unwrap();
            simulator.set_nonblocking(true).unwrap();
            let [vision, referee, port] = [(); 3].map(|()| ports::free_port());
            let text = format!(
                "shell.network.vision = '127.0.0.1:{vision}'\n\
                 shell.network.referee = '127.0.0.1:{referee}'\n\
                 shell.network.simulator.yellow = '{}'\n\
                 {more}\n",
                simulator.local_addr().unwrap()
            );
            std::fs::write(dir.join("config.toml"), text).unwrap();
            let args = Args {
                config: dir.join("config.toml"),
                user: dir.join("user.toml"),
                teams: None,
                record: Record::To(dir.join("sessions")),
                control_port: Some(port),
                modules: Modules::StandIn,
                library: None,
            };
            let (page, stop) = (Page::default(), Arc::new(AtomicBool::new(false)));
            let run = thread::spawn({
                let (page, stop) = (page.clone(), stop.clone());
                move || {
                    let clock = Clock::start();
                    let (log, printer) = logging::start_to(clock, Level::Info, page).unwrap();
                    let outcome = run_with(&args, clock, stop, &log, at);
                    printer.finish();
                    outcome.unwrap()
                }
            });
            Self { simulator, page, port, stop, run, dir }
        }

        /// Sends the order until `done` says so.
        fn drive_until(&self, what: &str, client: &mut Client, mut done: impl FnMut(&Self) -> bool) {
            wait_until(what, || {
                // Neither waits, so that this goes on while the driver hangs.
                client.send(&Request::Manual { manual: driving() }).unwrap();
                client.replies(|reply| assert_eq!(reply, Reply::Done)).unwrap();
                thread::sleep(std::time::Duration::from_millis(15));
                done(self)
            });
        }

        fn client(&self) -> Client {
            let mut client = None;
            wait_until("the control socket opens", || {
                client = Client::connect(self.port, Duration::from_secs(10)).ok();
                client.is_some()
            });
            client.unwrap()
        }

        /// Whether the robot moves, by the newest packet since the last call.
        fn newest(&self) -> Option<bool> {
            std::iter::from_fn(|| self.packet()).last().map(|packet| !is_halt(&packet))
        }

        fn moves(&self) -> bool {
            self.newest() == Some(true)
        }

        fn packet(&self) -> Option<RobotControl> {
            let mut buf = [0; 2048];
            let len = self.simulator.recv(&mut buf).ok()?;
            Some(RobotControl::decode(&buf[..len]).unwrap())
        }

        /// The end of a run that failed: why, and how many halts were the last thing the robot heard.
        fn end(self) -> (Option<String>, usize) {
            wait_until("the driver returns", || self.run.is_finished());
            let heard: Vec<_> = std::iter::from_fn(|| self.packet()).collect();
            let halts = heard.iter().rev().take_while(|packet| is_halt(packet)).count();
            let outcome = self.run.join().unwrap();
            let (session, _) = outcome.session.unwrap();
            assert_eq!(Reader::open(&session).unwrap().state(), State::Closed);
            std::fs::remove_dir_all(&self.dir).unwrap();
            (outcome.failure, halts)
        }
    }

    fn driving() -> Manual {
        let mut manual = Manual { team: TeamColor::Yellow, ..Manual::default() };
        let command = RobotCommand { halt: false, velocity: Vec2::new(300.0, 0.0), ..RobotCommand::HALT };
        manual.orders.insert(RobotId::from_index(9), ManualOrder::Bench { command });
        manual
    }

    fn is_halt(packet: &RobotControl) -> bool {
        assert!(!packet.robot_commands.is_empty());
        packet.robot_commands.iter().all(|command| {
            let Some(proto::sim::MoveCommand::LocalVelocity(velocity)) =
                command.move_command.unwrap().command
            else {
                panic!()
            };
            velocity == Default::default()
        })
    }

    /// From the test into the driver's own thread.
    fn signal() -> (Arc<AtomicBool>, impl Fn() -> bool + Send + 'static) {
        let flag = Arc::new(AtomicBool::new(false));
        (flag.clone(), move || flag.swap(false, Ordering::AcqRel))
    }

    #[test]
    fn a_thread_that_dies_ends_the_run_with_a_halt() {
        let (now, is_now) = signal();
        let bench = Bench::start("dead-thread", "", move |moment| {
            if let Moment::Turn(threads) = moment
                && is_now()
            {
                threads.spawn("doomed", Priority::Normal, |_| panic!("expected by this test")).unwrap();
            }
        });
        let mut client = bench.client();
        bench.drive_until("it moves", &mut client, Bench::moves);
        now.store(true, Ordering::Release);
        let page = bench.page.clone();
        let (failure, halts) = bench.end();
        assert_eq!(failure.as_deref(), Some("the thread doomed died"), "{}", page.text());
        assert!(halts >= 10, "{halts}");
    }

    #[test]
    fn a_panic_in_housekeeping_ends_the_run_with_a_halt() {
        let (now, is_now) = signal();
        let bench = Bench::start("dead-house", "", move |moment| {
            assert!(!matches!(moment, Moment::Turn(_)) || !is_now(), "expected by this test");
        });
        let mut client = bench.client();
        bench.drive_until("it moves", &mut client, Bench::moves);
        now.store(true, Ordering::Release);
        let page = bench.page.clone();
        let (failure, halts) = bench.end();
        assert_eq!(failure.as_deref(), Some("housekeeping panicked"), "{}", page.text());
        assert!(halts >= 10, "{halts}");
    }

    /// Prevents: the thread that hears the stop button hangs, and the robots drive on.
    #[test]
    fn robots_halt_while_housekeeping_hangs() {
        let (now, is_now) = signal();
        let (go_on, hang) = std::sync::mpsc::channel::<()>();
        // The person would be missed after two seconds, which must not be what halts the robot.
        let more = "shell.safety.manual_timeout = '2s'";
        let bench = Bench::start("hung-house", more, move |moment| {
            if matches!(moment, Moment::Turn(_)) && is_now() {
                let _ = hang.recv();
            }
        });
        let mut client = bench.client();
        bench.drive_until("it moves", &mut client, Bench::moves);
        now.store(true, Ordering::Release);
        let start = Instant::now();
        wait_until("it halts", || bench.newest() == Some(false));
        let took = start.elapsed();
        assert!(took.as_millis() < 1500, "{took:?}");
        go_on.send(()).unwrap();
        bench.drive_until("it moves again", &mut client, Bench::moves);
        assert!(bench.page.text().contains("housekeeping hung for"), "{}", bench.page.text());

        // The recording says so too, in the ticks of the team.
        let sessions = std::fs::read_dir(bench.dir.join("sessions")).unwrap();
        let session = sessions.last().unwrap().unwrap().path();
        bench.stop.store(true, Ordering::Release);
        wait_until("the driver returns", || bench.run.is_finished());
        let reader = Reader::open(&session).unwrap();
        let says = |number: &u64| match reader.get(*number).unwrap().body {
            Body::Tick(tick) => tick.debug.windows(13).any(|bytes| bytes == b"thread hangs:"),
            _ => false,
        };
        let ticks = reader.stream(StreamId::tick(Module::Soccer as u8, Some(TeamColor::Yellow)));
        let hung = ticks.iter().filter(|number| says(number)).count();
        assert!(hung > 0 && hung < ticks.len(), "{hung} of {}", ticks.len());
        drop(reader);
        assert_eq!(bench.end().0, None);
    }

    /// Prevents: a client connects while old recordings are being deleted, and what it asks for waits.
    #[test]
    fn nobody_connects_before_the_driver_is_ready() {
        let (go_on, starting) = std::sync::mpsc::channel::<()>();
        let (reached, is_reached) = std::sync::mpsc::channel::<()>();
        let bench = Bench::start("early", "", move |moment| {
            if matches!(moment, Moment::Recording) {
                reached.send(()).unwrap();
                let _ = starting.recv();
            }
        });
        is_reached.recv().unwrap();
        let early = std::net::TcpStream::connect(("127.0.0.1", bench.port));
        assert!(early.is_err(), "refused, and not kept waiting");
        go_on.send(()).unwrap();
        bench.client().request(&Request::Status, Duration::from_secs(10)).unwrap();
        bench.stop.store(true, Ordering::Release);
        assert_eq!(bench.end().0, None);
    }

    #[test]
    fn every_count_has_its_text() {
        for (index, (count, _)) in COUNTS.iter().enumerate() {
            assert_eq!(*count as usize, index);
        }
    }
}
