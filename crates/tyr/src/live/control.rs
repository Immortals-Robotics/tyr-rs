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
use base::msg::control::{Holder, Reply, Request, Status};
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
            Request::Status => return Reply::Status { status: self.status(arrived) },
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
                let held = |manual: &Manual| (manual.team, manual.orders.mask());
                let (before, after) = (held(&self.manual), held(manual));
                // The person who let go, seconds ago, has not seen what the robots did since.
                let frees = before.1 != 0 && (after.0 != before.0 || before.1 & !after.1 != 0);
                if let Some(why) = self.waited(arrived).filter(|_| frees) {
                    return refuse(why);
                }
                match self.holder(arrived, shared.clock.now()) {
                    Holder::Other => return refuse("another client holds robots by hand"),
                    // Leaving a robot out gives it to the AI, and it drives off. Only its own holder can
                    // mean that; somebody else may not even know that it is held.
                    Holder::Gone if self.holder != arrived.connection => {
                        let covers = after.0 == before.0 && before.1 & !after.1 == 0;
                        if !covers {
                            let held = Held(before);
                            return refuse(&format!(
                                "still held by a client that is gone: {held}; take over all of them or \
                                 release all"
                            ));
                        }
                    }
                    Holder::Nobody | Holder::You | Holder::Gone => {}
                }
                self.hold(arrived, manual);
            }
            Request::Release => {
                if let Some(why) = self.waited(arrived) {
                    return refuse(why);
                }
                if self.holder(arrived, shared.clock.now()) == Holder::Other {
                    return refuse("another client holds robots by hand");
                }
                self.hold(arrived, &Manual { team: self.manual.team, ..Manual::default() });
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

    /// From now on the robots in `manual` are held, by the connection that this arrived on.
    fn hold(&mut self, arrived: Arrived, manual: &Manual) {
        let [before, after] = [&self.manual, manual].map(|manual| (manual.team, manual.orders.mask()));
        self.holder = arrived.connection;
        // Not the time now: orders that waited while we hung are as old as they are.
        self.manual = Manual { time: arrived.time, ..*manual };
        self.shared.manual.publish(&self.manual);
        // It comes many times a second. What is in the orders is in the recording.
        if before != after && before.1 | after.1 != 0 {
            let log = &self.shared.log;
            log.info(format_args!("held by hand: {}, before {}", Held(after), Held(before)));
        }
    }

    /// Who holds the robots in `manual`, as seen by the connection that this arrived on.
    fn holder(&self, arrived: Arrived, now: Timestamp) -> Holder {
        let timeout = self.shared.cfg.snapshot().value.shell.safety.manual_timeout;
        if self.manual.orders.is_empty() {
            Holder::Nobody
        } else if is_stale(self.manual.time, now, timeout) {
            Holder::Gone
        } else if self.holder == arrived.connection {
            Holder::You
        } else {
            Holder::Other
        }
    }

    fn status(&self, arrived: Arrived) -> Status {
        let now = self.shared.clock.now();
        Status {
            time: now,
            session: FixedStr::from_str_truncated(&self.session),
            stop: self.shared.latch.get().stop.map(|stop| stop.time),
            teams: TeamColor::BOTH.map(|team| self.shared.teams[team.index()].run.load(Ordering::Relaxed)),
            held_team: self.manual.team,
            held: self.manual.orders.mask(),
            holder: self.holder(arrived, now),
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
            let (new, old) = (Short(&change.new), Short(&change.old));
            log.info(format_args!("{} = {new}, before {old}{when}", change.path));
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

/// A value for a line of the log. A list, such as the playbook, can be many kilobytes long.
struct Short<'a>(&'a str);

impl fmt::Display for Short<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        const MOST: usize = 120;
        match self.0.char_indices().nth(MOST) {
            Some((end, _)) => write!(f, "{}... ({} bytes)", &self.0[..end], self.0.len()),
            None => f.write_str(self.0),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{shared, shared_with};
    use super::*;
    use std::sync::Mutex;

    use crate::safety::{AiTick, Sources, arbitrate};
    use crate::streams::{CONFIG_ROOM, SITES_ROOM};
    use crate::sync::queue;
    use base::ids::RobotId;
    use base::msg::shell::StopLatch;
    use base::msg::{Commands, GameState, ManualOrder, RefereeState, RobotCommand, WorldFrame};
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

    /// Two people at two GUIs, A and B, who hold robots of blue unless a test says otherwise.
    struct Hands {
        housekeeper: Housekeeper,
        /// Of the newest order.
        time: Timestamp,
    }

    const A: u64 = 0;
    const B: u64 = 1;

    fn hands() -> Hands {
        let mut cfg = Cfg::default();
        // The longest there is, so that nothing gets old on a slow machine before a test says so.
        cfg.shell.safety.manual_timeout = Duration::from_secs(2);
        let shared = Arc::new(shared_with(cfg, std::io::sink()));
        let time = shared.clock.now();
        let live = Live::open("no such file", "no such file");
        Hands { housekeeper: Housekeeper::new(shared, live, None, None, None), time }
    }

    impl Hands {
        fn send(&mut self, connection: u64, team: TeamColor, robots: &[usize]) -> Reply {
            self.time = self.housekeeper.shared.clock.now();
            let mut manual = Manual { team, ..Manual::default() };
            for &i in robots {
                manual.orders.insert(RobotId::from_index(i), ManualOrder::Hold);
            }
            self.housekeeper.handle(Arrived { connection, time: self.time }, &Request::Manual { manual })
        }

        fn holds(&mut self, connection: u64, robots: &[usize]) {
            assert_eq!(self.send(connection, TeamColor::Blue, robots), Reply::Done);
        }

        fn release(&mut self, connection: u64) -> Reply {
            let arrived = Arrived { connection, time: self.housekeeper.shared.clock.now() };
            self.housekeeper.handle(arrived, &Request::Release)
        }

        /// Whoever holds robots says nothing more for longer than the timeout.
        fn silence(&mut self) {
            self.housekeeper.manual.time = self.time - Duration::from_secs(10);
            self.housekeeper.shared.manual.publish(&self.housekeeper.manual);
        }

        /// The robots of blue that move when the AI and every person want all of theirs to.
        fn moving(&self) -> Vec<usize> {
            let shared = &self.housekeeper.shared;
            let mut manual = Manual::default();
            shared.manual.read(&mut 0, &mut manual);
            let (team, now) = (TeamColor::Blue, shared.clock.now());
            let mut commands = Commands { team, time: now, ..Commands::default() };
            for id in RobotId::all() {
                commands.robots.insert(id, RobotCommand { halt: false, ..RobotCommand::HALT });
            }
            let referee = RefereeState { game: GameState::Running, ..RefereeState::default() };
            let world = WorldFrame { time: now, referee, ..WorldFrame::default() };
            let from = Sources {
                team,
                now,
                latch: StopLatch::default(),
                run: true,
                ai: Some(AiTick { commands: &commands, manual: &manual }),
                manual: &manual,
                world: Some(&world),
            };
            let out = arbitrate(&from, &shared.cfg.snapshot().value.shell.safety);
            out.commands.robots.iter().filter(|(_, c)| !c.halt).map(|(id, _)| id.index()).collect()
        }

        fn status(&mut self, connection: u64) -> Status {
            let arrived = Arrived { connection, time: self.housekeeper.shared.clock.now() };
            match self.housekeeper.handle(arrived, &Request::Status) {
                Reply::Status { status } => status,
                other => panic!("{other:?}"),
            }
        }

        /// What A and B are told.
        fn holders(&mut self) -> [Holder; 2] {
            [A, B].map(|connection| self.status(connection).holder)
        }
    }

    fn all_but(robots: &[usize]) -> Vec<usize> {
        (0..16).filter(|i| !robots.contains(i)).collect()
    }

    /// Prevents: the GUI that holds blue 2 and 5 crashes, somebody else takes blue 3, and 2 and 5 drive
    /// off next to the person who was working on them.
    #[test]
    fn the_robots_of_a_holder_that_is_gone_are_not_freed_by_the_way() {
        let mut hands = hands();
        hands.holds(A, &[2, 5]);
        hands.silence();
        assert_eq!(hands.moving(), all_but(&[2, 5]));
        for (team, robots) in [
            (TeamColor::Blue, &[3][..]),
            (TeamColor::Blue, &[2, 3]),
            (TeamColor::Yellow, &[3]),
            (TeamColor::Yellow, &[2, 3, 5]),
        ] {
            let Reply::Refused { why } = hands.send(B, team, robots) else {
                panic!("{team} {robots:?} is accepted")
            };
            assert_eq!(
                &*why,
                "still held by a client that is gone: blue 2 5; take over all of them or release all"
            );
            assert_eq!(hands.moving(), all_but(&[2, 5]), "{team} {robots:?}");
        }
    }

    #[test]
    fn another_client_can_take_over_all_robots_of_one_that_is_gone() {
        for robots in [&[2, 5][..], &[2, 3, 5]] {
            let mut hands = hands();
            hands.holds(A, &[2, 5]);
            hands.silence();
            hands.holds(B, robots);
            assert_eq!(hands.moving(), all_but(&[]), "B moves them");
            assert_eq!(hands.holders(), [Holder::Other, Holder::You]);
            // They are B's now, to let go one by one.
            hands.holds(B, &[3]);
            hands.silence();
            assert_eq!(hands.moving(), all_but(&[3]));
        }
    }

    /// Prevents: a client that holds nothing says so, as it may do many times a second, and robots that
    /// somebody else left behind drive off.
    #[test]
    fn robots_of_a_holder_that_is_gone_are_released_only_on_purpose() {
        let mut hands = hands();
        hands.holds(A, &[2, 5]);
        assert!(matches!(hands.release(B), Reply::Refused { .. }), "A is still there");
        hands.silence();
        for team in TeamColor::BOTH {
            assert!(matches!(hands.send(B, team, &[]), Reply::Refused { .. }), "{team}");
            assert_eq!(hands.moving(), all_but(&[2, 5]));
        }
        assert_eq!(hands.release(B), Reply::Done);
        assert_eq!((hands.moving(), hands.holders()), (all_but(&[]), [Holder::Nobody; 2]));
        assert_eq!(hands.release(B), Reply::Done, "of nobody");
        hands.holds(B, &[3]);
        assert_eq!(hands.release(B), Reply::Done, "its own");
        assert_eq!(hands.moving(), all_but(&[]));
    }

    /// Prevents: somebody raises the timeout, and a robot drives on with the last orders of a person who
    /// left a second ago.
    #[test]
    fn a_longer_timeout_does_not_bring_a_holder_back() {
        let time = Timestamp::ZERO;
        let mut housekeeper = housekeeper();
        let timeout = |h: &Housekeeper| h.shared.cfg.snapshot().value.shell.safety.manual_timeout;
        let before = timeout(&housekeeper);
        let (path, value) = ("shell.safety.manual_timeout".into(), "'2s'".into());
        let arrived = Arrived { connection: A, time };
        assert_eq!(housekeeper.handle(arrived, &Request::ConfigSet { path, value }), Reply::Done);
        assert_eq!(timeout(&housekeeper), before, "it waits for a restart");
    }

    #[test]
    fn a_release_that_waited_while_the_stack_hung_frees_nobody() {
        let mut hands = hands();
        let late = |hands: &mut Hands, connection, team, robots: &[usize]| {
            let mut manual = Manual { team, ..Manual::default() };
            for &i in robots {
                manual.orders.insert(RobotId::from_index(i), ManualOrder::Hold);
            }
            let time = hands.housekeeper.shared.clock.now() - Duration::from_secs(10);
            hands.housekeeper.handle(Arrived { connection, time }, &Request::Manual { manual })
        };
        hands.holds(A, &[2, 5]);
        hands.silence();
        let time = hands.housekeeper.shared.clock.now() - Duration::from_secs(10);
        let reply = hands.housekeeper.handle(Arrived { connection: B, time }, &Request::Release);
        assert!(matches!(reply, Reply::Refused { .. }));
        assert_eq!(hands.moving(), all_but(&[2, 5]));
        for (connection, team, robots) in
            [(A, TeamColor::Blue, &[][..]), (A, TeamColor::Blue, &[5]), (A, TeamColor::Yellow, &[2, 5])]
        {
            let reply = late(&mut hands, connection, team, robots);
            assert!(matches!(reply, Reply::Refused { .. }), "{connection} {team} {robots:?}");
            assert_eq!(hands.moving(), all_but(&[2, 5]), "{connection} {team} {robots:?}");
        }
        // One that frees nobody is taken, and moves nothing because it is old.
        assert_eq!(late(&mut hands, A, TeamColor::Blue, &[2, 5]), Reply::Done);
        assert_eq!(hands.moving(), all_but(&[2, 5]));
        assert_eq!(hands.release(B), Reply::Done, "given again");
    }

    #[test]
    fn a_holder_can_let_go_of_some_of_its_own_robots() {
        let mut hands = hands();
        hands.holds(A, &[2, 5]);
        hands.holds(A, &[5]);
        assert_eq!(hands.status(A).held, 1 << 5);
        // Also after it was silent for a while: its person is back and says so.
        hands.holds(A, &[2, 5]);
        hands.silence();
        hands.holds(A, &[2]);
        hands.silence();
        assert_eq!(hands.moving(), all_but(&[2]));
    }

    #[test]
    fn the_status_says_which_robots_are_held_and_by_whom() {
        let mut hands = hands();
        let held = |hands: &mut Hands| {
            let [a, b] = [A, B].map(|connection| hands.status(connection));
            assert_eq!((a.held_team, a.held), (b.held_team, b.held));
            (a.held_team, a.held)
        };
        // A's number is also what the holder is before there is one.
        assert_eq!((hands.holders(), hands.status(A).held), ([Holder::Nobody; 2], 0));
        let robots = (TeamColor::Blue, 1 << 2 | 1 << 5);
        hands.holds(A, &[2, 5]);
        assert_eq!((hands.holders(), held(&mut hands)), ([Holder::You, Holder::Other], robots));
        hands.silence();
        assert_eq!((hands.holders(), held(&mut hands)), ([Holder::Gone; 2], robots));
        // What is refused changes nothing.
        assert!(matches!(hands.send(B, TeamColor::Yellow, &[3]), Reply::Refused { .. }));
        assert_eq!((hands.holders(), held(&mut hands)), ([Holder::Gone; 2], robots));
        hands.holds(B, &[2, 5]);
        assert_eq!((hands.holders(), held(&mut hands)), ([Holder::Other, Holder::You], robots));
        hands.silence();
        assert_eq!(hands.release(A), Reply::Done);
        assert_eq!((hands.holders(), hands.status(B).held), ([Holder::Nobody; 2], 0));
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
