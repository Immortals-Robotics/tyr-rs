//! What the caller's thread does with the orders of the GUI, and with the configuration.

use std::collections::VecDeque;
use std::fmt;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use ::io::control::Arrived;
use base::containers::FixedStr;
use base::ids::{Module, TeamColor};
use base::msg::Manual;
use base::msg::control::{Reply, Request, Status};
use base::msg::shell::{MAX_SITES, Override, Sites, StopReason};
use base::time::{Duration, Timestamp};
use config::{Change, Problem, Restart, SaveTo, Source};
use record::buffer::Filter;
use record::recorder::Producer;

use super::{Count, Shared, retire};
use crate::safety::is_stale;
use crate::session::record_config;
use crate::shell_cfg::{Cfg, Live, Update};
use crate::sync::{Receiver, RecvTimeoutError, Sender};

pub(super) struct Housekeeper {
    shared: Arc<Shared>,
    live: Live,
    rec: Option<Sender<Version>>,
    /// For [`Sites`] alone, so it is never full because of something else.
    sites_rec: Option<Producer>,
    /// The directory of the recording, or empty.
    session: String,
    /// The newest orders by hand, and the connection they came from.
    manual: Manual,
    holder: u64,
    sites: Vec<Override>,
    sites_changed: bool,
    /// The recording does not have `sites` yet.
    sites_unrecorded: bool,
    /// How many times they were recorded.
    sites_records: u64,
    old_filters: VecDeque<Filter>,
}

impl Housekeeper {
    pub(super) fn new(
        shared: Arc<Shared>,
        live: Live,
        rec: Option<Sender<Version>>,
        sites_rec: Option<Producer>,
        session: Option<&Path>,
    ) -> Self {
        Self {
            shared,
            live,
            rec,
            sites_rec,
            session: session.map(|dir| dir.display().to_string()).unwrap_or_default(),
            manual: Manual::default(),
            holder: 0,
            sites: vec![],
            sites_changed: false,
            sites_unrecorded: false,
            sites_records: 0,
            old_filters: VecDeque::new(),
        }
    }

    /// Why an order that lets robots move is not carried out: it waited while this thread hung, and
    /// the person who gave it has not seen what happened since. An order that stops them is never
    /// too old.
    fn waited(&self, arrived: Arrived) -> Option<&'static str> {
        let timeout = self.shared.cfg.snapshot().value.shell.safety.manual_timeout;
        is_stale(arrived.time, self.shared.clock.now(), timeout)
            .then_some("the order waited too long while the stack hung; give it again")
    }

    pub(super) fn handle(&mut self, arrived: Arrived, request: &Request) -> Reply {
        let shared = self.shared.clone();
        let log = &shared.log;
        match request {
            Request::Status => return Reply::Status { status: self.status() },
            Request::Stop => {
                let before = shared.latch.get();
                shared.latch.trip(StopReason::Operator, shared.clock.now());
                match before.stop {
                    None => log.warn(format_args!("EMERGENCY STOP by the operator")),
                    Some(stop) => log.info(format_args!("stop: it is set already ({:?})", stop.reason)),
                }
            }
            Request::Rearm { stop } => {
                if let Some(why) = self.waited(arrived) {
                    log.warn(format_args!("rearm: {why}"));
                    return refuse(why);
                }
                let before = shared.latch.get();
                if !shared.latch.rearm(*stop) {
                    let why = match before.stop {
                        None => "no stop is set",
                        Some(_) => "the stop was set again after the one that this lifts",
                    };
                    log.warn(format_args!("rearm: {why}"));
                    return refuse(why);
                }
                let reason = before.stop.map(|stop| stop.reason).unwrap_or_default();
                log.warn(format_args!("the emergency stop is lifted; it was {reason:?}"));
            }
            Request::Manual { manual } => {
                let timeout = shared.cfg.snapshot().value.shell.safety.manual_timeout;
                let held = !self.manual.orders.is_empty()
                    && !is_stale(self.manual.time, shared.clock.now(), timeout);
                if held && self.holder != arrived.connection {
                    return refuse("another client holds robots by hand");
                }
                self.holder = arrived.connection;
                // Not the time now: orders that waited while we hung are as old as they are.
                let manual = Manual { time: arrived.time, ..*manual };
                shared.manual.publish(&manual);
                let held = |manual: &Manual| (manual.team, manual.orders.mask());
                // It comes many times a second. What is in the orders is in the recording.
                let (before, after) = (held(&self.manual), held(&manual));
                if before != after && before.1 | after.1 != 0 {
                    log.info(format_args!("held by hand: {}, before {}", Held(after), Held(before)));
                }
                self.manual = manual;
            }
            Request::Team { team, run } => {
                if let Some(why) = self.waited(arrived).filter(|_| *run) {
                    log.warn(format_args!("the AI of {team} is not switched on: {why}"));
                    return refuse(why);
                }
                let before = shared.teams[team.index()].run.swap(*run, Ordering::Relaxed);
                let name = |run| if run { "on" } else { "off" };
                log.info(format_args!("the AI of {team} is {}, before {}", name(*run), name(before)));
            }
            Request::ConfigSet { path, value } => match self.live.set(path, value) {
                Ok(update) => self.updated(&update),
                Err(problem) => return refused(&problem),
            },
            Request::ConfigReset { path, to_default } => {
                let layer = if *to_default { Source::Default } else { Source::Project };
                let update = self.live.reset(path, layer);
                self.updated(&update);
            }
            Request::ConfigRevert { path } => {
                let update = self.live.revert(path);
                self.updated(&update);
            }
            Request::ConfigSave { path, per_machine } => {
                let pending = self.live.store().pending().len();
                let to = if *per_machine { SaveTo::User } else { SaveTo::Home };
                let (update, problems) = self.live.save(path, to);
                self.updated(&update);
                log.info(format_args!(
                    "saved the configuration: {pending} edits were pending, {} are now",
                    self.live.store().pending().len()
                ));
                problems.iter().for_each(|problem| log.warn(format_args!("{problem}")));
                if let Some(problem) = problems.first() {
                    return refused(problem);
                }
            }
            Request::Site { id, on } => {
                let at = self.sites.iter().position(|site| site.site == *id);
                if at.is_none() && on.is_some() && self.sites.len() == MAX_SITES {
                    return refuse("too many debug sites are switched");
                }
                let before = at.map(|at| self.sites.swap_remove(at).enabled);
                self.sites.extend(on.map(|enabled| Override { site: *id, enabled }));
                self.sites_changed |= before != *on;
                log.info(format_args!("debug site {id:#010x} is {}, before {}", Switch(*on), Switch(before)));
            }
        }
        Reply::Done
    }

    fn status(&self) -> Status {
        Status {
            time: self.shared.clock.now(),
            session: FixedStr::from_str_truncated(&self.session),
            stop: self.shared.latch.get().stop.map(|stop| stop.time),
            teams: TeamColor::BOTH.map(|team| self.shared.teams[team.index()].run.load(Ordering::Relaxed)),
            config_version: self.live.version(),
            config_pending: self.live.store().pending().len() as u32,
        }
    }

    /// Takes over what changed in the files.
    pub(super) fn poll_config(&mut self) {
        let Some(update) = self.live.poll() else { return };
        self.shared.log.info(format_args!("read the configuration files again"));
        for problem in self.live.store().problems() {
            self.shared.log.warn(format_args!("{problem}"));
        }
        self.updated(&update);
    }

    /// Records and logs a configuration that is in force already.
    fn updated(&mut self, update: &Update) {
        /// More lines than this at once are of no use to anybody. The recording has them all.
        const MOST: usize = 20;
        if update.changes.is_empty() {
            return;
        }
        if let Some(rec) = &self.rec {
            let version = Version {
                number: update.version,
                time: self.shared.clock.now(),
                cfg: self.live.store().running(),
                changes: update.changes.clone(),
            };
            self.shared.counts.add(Count::ConfigNotRecorded, u64::from(!rec.push(version)));
        }
        let log = &self.shared.log;
        for change in update.changes.iter().take(MOST) {
            let when = match change.restart {
                Restart::Live => "",
                Restart::Module | Restart::Process => " (after a restart)",
            };
            log.info(format_args!("{} = {}, before {}{when}", change.path, change.new, change.old));
        }
        if update.changes.len() > MOST {
            log.info(format_args!("and {} more values", update.changes.len() - MOST));
        }
    }

    /// Records and hands out the switched debug sites, once for all orders since the last call.
    pub(super) fn publish_filters(&mut self) {
        self.sites_unrecorded |= self.sites_changed;
        if self.sites_unrecorded {
            self.record_sites();
        }
        if std::mem::take(&mut self.sites_changed) {
            let filter = Filter::new(&self.sites);
            retire(&mut self.old_filters, filter.clone());
            self.shared.filters.publish(filter);
        }
    }

    /// Neither waits nor allocates. When there is no room the next turn tries again, with what is
    /// switched by then.
    fn record_sites(&mut self) {
        let recorded = self.sites_rec.as_mut().is_none_or(|rec| {
            let sites = Sites { switched: self.sites.iter().copied().collect() };
            rec.message(Module::Shell as u8, None, self.sites_records, self.shared.clock.now(), &sites)
        });
        self.sites_records += u64::from(recorded);
        self.sites_unrecorded = !recorded;
    }
}

/// A configuration on its way to the recording.
pub(super) struct Version {
    number: u64,
    time: Timestamp,
    cfg: Cfg,
    changes: Vec<Change>,
}

/// How many can wait. Dragging a slider makes 60 a second.
pub(super) const VERSIONS: usize = 256;

/// The thread that records the configuration, until the housekeeper is gone and the queue is empty.
///
/// Replay needs every version, and the recorder has room for few of them at a time, so somebody has
/// to wait for it. The thread that hears the stop button must not.
pub(super) fn record_versions(versions: &Receiver<Version>, mut rec: Producer) {
    loop {
        match versions.pop(Duration::from_secs(1)) {
            Ok(Version { number, time, cfg, changes }) => {
                rec.wait_for_room();
                record_config(&mut rec, number, time, &cfg, &changes);
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
    }
}

fn refused(problem: &Problem) -> Reply {
    refuse(&problem.to_string())
}

fn refuse(why: &str) -> Reply {
    Reply::Refused { why: FixedStr::from_str_truncated(why) }
}

/// Robots that a person holds.
struct Held((TeamColor, u16));

impl fmt::Display for Held {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (team, robots) = self.0;
        if robots == 0 {
            return write!(f, "none");
        }
        write!(f, "{team}")?;
        (0..16).filter(|i| robots & 1 << i != 0).try_for_each(|i| write!(f, " {i}"))
    }
}

struct Switch(Option<bool>);

impl fmt::Display for Switch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self.0 {
            None => "as declared",
            Some(true) => "on",
            Some(false) => "off",
        })
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::shared;
    use super::*;
    use std::sync::Mutex;

    use crate::streams::{CONFIG_ROOM, SITES_ROOM};
    use crate::sync::queue;
    use record::reader::{Body, Reader, StreamId};
    use record::recorder;
    use record::store::{SegmentSize, Writer};

    fn housekeeper() -> Housekeeper {
        let mut shared = shared();
        let live = Live::open("no such file", "no such file");
        shared.cfg = live.shared();
        assert_eq!(shared.cfg.snapshot().value, Cfg::default());
        Housekeeper::new(Arc::new(shared), live, None, None, None)
    }

    /// Prevents: the disk hangs, somebody drags a slider, and the thread that hears the stop button
    /// waits for the disk.
    #[test]
    fn a_recorder_that_hangs_does_not_hold_up_housekeeping() {
        let dir = std::env::temp_dir().join(format!("tyr-live-versions-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let size = SegmentSize { bytes: 8 << 20, rows: 4096 };
        let writer =
            Writer::create(&dir.join("session"), Timestamp::ZERO, Timestamp::ZERO, "", size).unwrap();
        // The recorder does not write before it gets this lock.
        static DISK: Mutex<()> = Mutex::new(());
        let hangs = DISK.lock();
        let (recorder, [producer]) = recorder::start(writer, [CONFIG_ROOM], || drop(DISK.lock())).unwrap();
        let (sender, versions) = queue(VERSIONS);
        let mut housekeeper = Housekeeper { rec: Some(sender), ..housekeeper() };
        let recording = std::thread::spawn(move || record_versions(&versions, producer));

        // None of these waits, or this would hang: nobody lets the recorder go on yet.
        let arrived = Arrived { connection: 1, time: Timestamp::ZERO };
        let mut set = |n: usize| {
            let (path, value) = ("shell.safety.panic_window".into(), (*format!("'{}ms'", 2000 + n)).into());
            assert_eq!(housekeeper.handle(arrived, &Request::ConfigSet { path, value }), Reply::Done);
        };
        (0..VERSIONS).for_each(&mut set);
        drop(hangs);
        let shared = housekeeper.shared.clone();
        drop(housekeeper);
        recording.join().unwrap();
        let (stats, result) = recorder.stop();
        result.unwrap();
        assert_eq!((stats.records_dropped, stats.records_written), (0, 2 * VERSIONS as u64));
        assert_eq!(shared.counts.0[Count::ConfigNotRecorded as usize].load(Ordering::Relaxed), 0);
        std::fs::remove_dir_all(&dir).unwrap();

        // One that never comes back costs versions, and says so.
        let (sender, _versions) = queue(2);
        let mut housekeeper = Housekeeper { rec: Some(sender), ..self::housekeeper() };
        for n in 0..5 {
            let (path, value) = ("shell.safety.panic_window".into(), (*format!("'{}ms'", 2000 + n)).into());
            assert_eq!(housekeeper.handle(arrived, &Request::ConfigSet { path, value }), Reply::Done);
        }
        let lost = &housekeeper.shared.counts.0[Count::ConfigNotRecorded as usize];
        assert_eq!(lost.load(Ordering::Relaxed), 3);
    }

    /// Prevents: the recorder has no room at the moment of the last click, and the recording shows the
    /// wrong sites from then on.
    #[test]
    fn switched_sites_that_found_no_room_are_recorded_later() {
        let dir = std::env::temp_dir().join(format!("tyr-live-sites-room-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let size = SegmentSize { bytes: 8 << 20, rows: 4096 };
        let writer =
            Writer::create(&dir.join("session"), Timestamp::ZERO, Timestamp::ZERO, "", size).unwrap();
        static DISK: Mutex<()> = Mutex::new(());
        let hangs = DISK.lock();
        let room = SITES_ROOM;
        let (recorder, [producer]) = recorder::start(writer, [room], || drop(DISK.lock())).unwrap();
        let mut housekeeper = Housekeeper { sites_rec: Some(producer), ..housekeeper() };
        let arrived = Arrived { connection: 1, time: Timestamp::ZERO };
        let clicks = room.records as u32 + 3;
        for id in 0..clicks {
            assert_eq!(housekeeper.handle(arrived, &Request::Site { id, on: Some(false) }), Reply::Done);
            housekeeper.publish_filters();
        }
        assert!(housekeeper.sites_unrecorded);
        drop(hangs);
        while housekeeper.sites_unrecorded {
            std::thread::sleep(std::time::Duration::from_millis(1));
            housekeeper.publish_filters();
        }
        recorder.stop().1.unwrap();

        let reader = Reader::open(&dir.join("session")).unwrap();
        let ty = reader.type_of::<Sites>().unwrap().number;
        let records = reader.stream(StreamId::message(Module::Shell as u8, None, ty));
        assert_eq!(records.len(), room.records + 1);
        let Body::Message(last) = reader.get(records[room.records]).unwrap().body else { panic!() };
        assert_eq!(last.read::<Sites>().unwrap().switched.len(), clicks as usize);
        drop(reader);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Prevents: the stack hangs for seconds while a person presses "rearm" or switches a team on,
    /// and when it is back it lets the robots go for a person who has looked away long ago.
    #[test]
    fn an_order_to_go_that_waited_is_refused_and_an_order_to_stop_is_not() {
        let mut housekeeper = housekeeper();
        let shared = housekeeper.shared.clone();
        let team = TeamColor::Blue;
        let runs = || shared.teams[team.index()].run.load(Ordering::Relaxed);
        shared.teams[team.index()].run.store(false, Ordering::Relaxed);
        let fresh = Arrived { connection: 1, time: shared.clock.now() };
        let old = Arrived { connection: 1, time: shared.clock.now() - Duration::from_secs(1) };
        let refused = |reply| matches!(reply, Reply::Refused { .. });

        assert!(refused(housekeeper.handle(old, &Request::Team { team, run: true })));
        assert!(!runs());
        assert_eq!(housekeeper.handle(fresh, &Request::Team { team, run: true }), Reply::Done);
        assert!(runs());
        assert_eq!(housekeeper.handle(old, &Request::Team { team, run: false }), Reply::Done);
        assert!(!runs());

        assert_eq!(housekeeper.handle(old, &Request::Stop), Reply::Done);
        let stop = shared.latch.get().stop.unwrap().time;
        assert!(refused(housekeeper.handle(old, &Request::Rearm { stop })));
        assert!(shared.latch.get().is_set());
        assert_eq!(housekeeper.handle(fresh, &Request::Rearm { stop }), Reply::Done);
        assert!(!shared.latch.get().is_set());
    }

    /// Prevents: a client that makes up numbers fills the memory of the stack.
    #[test]
    fn the_switched_sites_are_bounded() {
        let mut housekeeper = housekeeper();
        let arrived = Arrived { connection: 1, time: housekeeper.shared.clock.now() };
        let mut switch = |id, on| housekeeper.handle(arrived, &Request::Site { id, on });
        for id in 0..MAX_SITES as u32 {
            assert_eq!(switch(id, Some(true)), Reply::Done);
        }
        assert!(matches!(switch(99_999, Some(true)), Reply::Refused { .. }));
        assert_eq!(switch(5, Some(false)), Reply::Done, "a known one can still change");
        assert_eq!(switch(99_999, None), Reply::Done, "nothing to take back");
        assert_eq!(switch(5, None), Reply::Done);
        assert_eq!(switch(99_999, Some(true)), Reply::Done, "there is room again");
        assert_eq!(housekeeper.sites.len(), MAX_SITES);
    }
}
