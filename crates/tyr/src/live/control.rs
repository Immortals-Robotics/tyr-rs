//! What the caller's thread does with the orders of the GUI, and with the configuration.

use std::collections::VecDeque;
use std::fmt;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use ::io::control::Arrived;
use base::containers::FixedStr;
use base::ids::TeamColor;
use base::msg::Manual;
use base::msg::control::{Reply, Request, Status};
use config::{Problem, Restart, SaveTo, Source};
use record::buffer::{Filter, Override};
use record::recorder::Producer;

use super::{Shared, retire};
use crate::safety::{StopReason, is_stale};
use crate::session::record_config;
use crate::shell_cfg::{Live, Update};

/// The most debug sites that differ from how they are declared. More than the whole stack has; the
/// numbers come from outside, and each stays until it is taken back.
const MAX_SITES: usize = 4096;

pub(super) struct Housekeeper {
    shared: Arc<Shared>,
    live: Live,
    rec: Option<Producer>,
    /// The directory of the recording, or empty.
    session: String,
    /// The newest orders by hand, and the connection they came from.
    manual: Manual,
    holder: u64,
    sites: Vec<Override>,
    sites_changed: bool,
    old_filters: VecDeque<Filter>,
}

impl Housekeeper {
    pub(super) fn new(
        shared: Arc<Shared>,
        live: Live,
        rec: Option<Producer>,
        session: Option<&Path>,
    ) -> Self {
        Self {
            shared,
            live,
            rec,
            session: session.map(|dir| dir.display().to_string()).unwrap_or_default(),
            manual: Manual::default(),
            holder: 0,
            sites: vec![],
            sites_changed: false,
            old_filters: VecDeque::new(),
        }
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
        if let Some(rec) = &mut self.rec {
            // Dragging a slider makes many versions, and replay needs all of them.
            rec.wait_for_room();
            let cfg = self.live.store().running();
            record_config(rec, update.version, self.shared.clock.now(), &cfg, &update.changes);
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

    /// Hands out the switched debug sites, once for all orders since the last call.
    pub(super) fn publish_filters(&mut self) {
        if std::mem::take(&mut self.sites_changed) {
            let filter = Filter::new(&self.sites);
            retire(&mut self.old_filters, filter.clone());
            self.shared.filters.publish(filter);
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
    use crate::shell_cfg::Cfg;

    fn housekeeper() -> Housekeeper {
        let mut shared = shared();
        let live = Live::open("no such file", "no such file");
        shared.cfg = live.shared();
        assert_eq!(shared.cfg.snapshot().value, Cfg::default());
        Housekeeper::new(Arc::new(shared), live, None, None)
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
