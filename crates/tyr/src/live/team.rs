//! The thread of one team.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use ::io::convert::expire;
use base::ids::{MAX_ROBOTS, RobotId, TeamColor};
use base::msg::{Feedback, Manual};
use base::time::{Duration, Timestamp};
use config::Snapshot;
use jobs::Jobs;
use record::recorder::Producer;

use super::link::{NotSent, Wire};
use super::robots::{Orders, RobotLinks};
use super::{Count, Shared};
use crate::pipeline::{Team, TeamInput, TeamOutput, World, team_record, team_step};
use crate::safety::{PanicCount, check_at_link};
use crate::shell_cfg::Cfg;
use crate::streams::Operator;
use crate::ticker::{self, Ticker};

/// A robot that has not reported for this long is left out of the feedback, so that an old ball
/// contact does not linger. A simulator answers every command. How often each kind of status of a
/// real robot comes is not documented; TyrSharp waits a second.
const SILENT_IN_SIMULATION: Duration = Duration::from_millis(300);
const SILENT: Duration = Duration::from_secs(1);

pub(super) fn run(
    shared: &Shared,
    color: TeamColor,
    wire: Wire,
    links: Option<Arc<RobotLinks>>,
    jobs: Jobs,
    rec: Option<Producer>,
) {
    let mut player = Player::new(shared, color, wire, links, jobs, rec);
    // Fixed for the run, as its configuration value says.
    let mut ticker = Ticker::new(player.cfg.value.shell.tick_period(), shared.clock.now());
    let mut skipped = 0;
    while !shared.stopping() {
        let (start, _) = ticker::wait(&mut ticker, &shared.clock);
        player.tick(shared, start);
        shared.counts.add(Count::LateTicks, ticker.skipped() - skipped);
        skipped = ticker.skipped();
    }
}

/// Everything one team's thread owns.
struct Player {
    color: TeamColor,
    team: Team,
    jobs: Jobs,
    rec: Option<Producer>,
    wire: Wire,
    links: Option<Arc<RobotLinks>>,
    cfg: Snapshot<Cfg>,
    out: TeamOutput,
    panics: PanicCount,
    // The inputs, and which version of each was seen last.
    world: World,
    world_seen: u64,
    manual: Manual,
    manual_seen: u64,
    feedback: Feedback,
    reports_seen: [u64; MAX_ROBOTS],
    filter_seen: u64,
    /// Nobody plays the team from then on, unless somebody still does.
    quiet_from: Timestamp,
    /// When each robot last had to be commanded.
    due: [Timestamp; MAX_ROBOTS],
}

impl Player {
    fn new(
        shared: &Shared,
        color: TeamColor,
        wire: Wire,
        links: Option<Arc<RobotLinks>>,
        jobs: Jobs,
        rec: Option<Producer>,
    ) -> Self {
        const NEVER: Timestamp = Timestamp::ZERO;
        Self {
            color,
            team: Team::new(color, rec.as_ref()),
            jobs,
            rec,
            wire,
            links,
            cfg: shared.cfg.snapshot(),
            out: TeamOutput::default(),
            panics: PanicCount::default(),
            world: World::default(),
            world_seen: 0,
            manual: Manual::default(),
            manual_seen: 0,
            feedback: Feedback { team: color, ..Feedback::default() },
            reports_seen: [0; MAX_ROBOTS],
            filter_seen: 0,
            quiet_from: NEVER,
            due: [NEVER; MAX_ROBOTS],
        }
    }

    /// One tick, or nothing while nobody plays the team.
    fn tick(&mut self, shared: &Shared, start: Timestamp) {
        let state = &shared.teams[self.color.index()];
        shared.cfg.refresh(&mut self.cfg);
        shared.world.read(&mut self.world_seen, &mut self.world);
        shared.manual.read(&mut self.manual_seen, &mut self.manual);
        if let Some(filter) = shared.filters.refresh(&mut self.filter_seen) {
            self.team.debug.filter = filter;
        }
        // Also when nobody plays, or the last replies would seem new when somebody does again.
        self.receive(shared);

        let cfg = &self.cfg.value;
        let nobody = Manual { team: self.color, ..Manual::default() };
        let manual = if self.manual.team == self.color { self.manual } else { nobody };
        let operator = Operator { manual, latch: shared.latch.get(), run: state.run.load(Ordering::Relaxed) };
        // After the inputs, so that none of them is from the future.
        let now = shared.clock.now();
        let final_halt = cfg.shell.safety.final_halt;
        if operator.run || !manual.orders.is_empty() {
            self.quiet_from = now + final_halt;
        }
        if now >= self.quiet_from {
            if state.playing.swap(false, Ordering::AcqRel)
                && let Some(links) = &self.links
            {
                links.orders.publish(&Orders { playing: false, commands: self.out.arbitrated.commands });
            }
            return;
        }

        let input = TeamInput {
            start,
            now,
            world: self.world.seen(),
            operator: &operator,
            feedback: &self.feedback,
            cfg,
            config_version: self.cfg.version,
        };
        team_step(&mut self.team, &input, &mut self.jobs, &mut self.out);
        if let Some(panic) = &self.out.panic {
            let who = if self.color == TeamColor::Yellow { "yellow" } else { "blue" };
            shared.tick_panicked(who, panic, &mut self.panics, &cfg.shell.safety);
        }

        // A robot that is not seen any more, or was let go, is told to halt for a while, since it
        // would go on with the last thing it heard.
        let robots = self.world.frame.team(self.color).mask() | manual.orders.mask();
        let mut addressed = 0;
        for (i, due) in self.due.iter_mut().enumerate() {
            if robots & 1 << i != 0 {
                *due = now;
            }
            addressed |= u16::from(now - *due < final_halt) << i;
        }
        state.addressed.fetch_or(addressed, Ordering::Relaxed);

        let mut sent = None;
        // From the stop on the final halt is the last word.
        if !shared.stopping() {
            let commands = &self.out.arbitrated.commands;
            if let Some(links) = &self.links {
                // Checked by the thread of each robot, when it sends them.
                links.orders.publish(&Orders { playing: true, commands: *commands });
                sent = Some(shared.clock.now());
            }
            let checked = check_at_link(commands, shared.latch.get(), shared.clock.now(), &cfg.shell.safety);
            match self.wire.send(&checked, addressed, &cfg.link) {
                Ok(true) => sent = Some(shared.clock.now()),
                Ok(false) => {}
                Err(NotSent) => shared.counts.add(Count::NotSent, 1),
            }
        }
        let end = shared.clock.now();
        state.alive.store(end.as_nanos(), Ordering::Release);
        state.playing.store(true, Ordering::Release);
        team_record(&mut self.team, &input, &self.out, end, sent, self.rec.as_mut());
    }

    /// Brings the feedback up to date.
    fn receive(&mut self, shared: &Shared) {
        let now = shared.clock.now();
        if let Wire::Simulator(simulator) = &mut self.wire {
            let trouble = simulator.receive(now, &mut self.feedback, &shared.log);
            shared.counts.add(Count::BadReplies, trouble.undecodable);
            shared.counts.add(Count::SimulatorErrors, trouble.errors);
        }
        if let Some(links) = &self.links {
            for id in RobotId::all() {
                let mut report = Default::default();
                if links.reports[id.index()].read(&mut self.reports_seen[id.index()], &mut report) {
                    self.feedback.robots.insert(id, report);
                }
            }
        }
        let limit = if self.links.is_some() { SILENT } else { SILENT_IN_SIMULATION };
        expire(&mut self.feedback, now, limit);
    }
}
