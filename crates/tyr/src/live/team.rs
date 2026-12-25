//! The thread of one team.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use ::io::convert::expire;
use base::ids::{MAX_ROBOTS, Module, RobotId, TeamColor};
use base::msg::shell::Operator;
use base::msg::{Feedback, Manual};
use base::time::{Duration, Timestamp};
use config::Snapshot;
use jobs::Jobs;
use record::log;
use record::recorder::Producer;
use record::sink::{Context, install};

use super::link::{NotSent, Wire};
use super::robots::{Orders, RobotLinks};
use super::{Count, Shared};
use crate::pipeline::{Team, TeamInput, TeamOutput, World, team_record, team_step};
use crate::safety::{PanicCount, check_at_link, hold_still, is_stale};
use crate::shell_cfg::Cfg;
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
    /// Ticks so far, which is the index of the next one.
    ticks: u64,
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
            team: Team::new(color, rec.as_ref(), shared.modules),
            jobs,
            rec,
            wire,
            links,
            cfg: shared.cfg.snapshot(),
            out: TeamOutput::default(),
            ticks: 0,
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
        let safety = &cfg.shell.safety;
        let final_halt = safety.final_halt;
        // A person who fell silent does not play any more. Their robots have halted for that already.
        let held = !manual.orders.is_empty() && !is_stale(manual.time, now, safety.manual_timeout);
        if operator.run || held {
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
            shared.tick_panicked(who, panic, &mut self.panics, safety);
        }
        let alone = shared.housekeeping_hangs(now, safety);
        if alone {
            // What is recorded as arbitrated has to be what replay makes of the inputs, so this is
            // where the recording says why the robots stand still all the same.
            let team = Some(self.color);
            let ctx =
                Context { module: Module::Soccer as u8, team, tick: self.ticks, time: now, mirror: false };
            let _sink = install(&mut self.team.debug, ctx);
            log::error!("the housekeeping thread hangs: no robot moves");
        }
        self.ticks += 1;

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
            let commands = if alone { hold_still(commands) } else { *commands };
            let checked = check_at_link(&commands, shared.latch.get(), shared.clock.now(), safety);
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

#[cfg(test)]
mod tests {
    use base::msg::{Facing, ManualOrder, WorldFrame};
    use base::{Angle, Vec2};
    use proto::Message as _;
    use proto::sim::{RobotControl, RobotControlResponse, RobotFeedback};
    use record::store::SegmentSize;

    use super::super::tests::{shared, simulator};
    use super::*;
    use crate::session;
    use crate::streams::TEAM_ROOM;

    #[global_allocator]
    static ALLOC: testkit::CountingAlloc = testkit::CountingAlloc;

    /// The whole tick of the team's thread, with a simulator that answers and with a recording.
    #[test]
    fn a_tick_does_not_allocate() {
        let shared = shared();
        let dir = std::env::temp_dir().join(format!("tyr-live-alloc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let now = shared.clock.now();
        let size = SegmentSize { bytes: 32 << 20, rows: 4096 };
        let session =
            session::begin(&dir, &shared.cfg.snapshot().value, 1, now, now, [TEAM_ROOM], size).unwrap();
        let [rec] = session.producers;
        let (socket, wire) = simulator();
        // With workers, as in a real run.
        let jobs = Jobs::new(1, "test-", None);
        let mut player = Player::new(&shared, TeamColor::Yellow, wire, None, jobs, Some(rec));
        shared.teams[0].run.store(true, Ordering::Relaxed);

        let mut moved = 0;
        for tick in 0..100 {
            let now = shared.clock.now();
            let mut frame = WorldFrame { id: tick + 1, time: now, ..WorldFrame::default() };
            frame.referee.game = base::msg::GameState::Running;
            let mut manual = Manual { team: TeamColor::Yellow, time: now, ..Manual::default() };
            for i in 0..11 {
                frame.robots[0].insert(RobotId::from_index(i), Default::default());
                let facing = Facing::Angle { angle: Angle::ZERO };
                let order = ManualOrder::GoTo { target: Vec2::splat(tick as f32 + 100.0), facing };
                manual.orders.insert(RobotId::from_index(i), order);
            }
            let at = Some(now);
            shared.world.publish(&World { frame, packet_arrival: at, frame_arrival: at, published: at });
            shared.manual.publish(&manual);
            if tick % 10 == 0 {
                shared.filters.publish(Default::default());
            }
            player.rec.as_ref().unwrap().wait_for_room();
            let mut step = || player.tick(&shared, now);
            if tick < 5 {
                step()
            } else {
                testkit::assert_no_alloc(step)
            }

            let mut buf = [0; 2048];
            let (len, from) = socket.recv_from(&mut buf).unwrap();
            let robots = RobotControl::decode(&buf[..len]).unwrap().robot_commands;
            assert_eq!(robots.len(), 11);
            moved +=
                u32::from(player.out.arbitrated.commands.robots.iter().any(|(_, command)| !command.halt));
            let feedback = robots.iter().map(|robot| RobotFeedback {
                id: robot.id,
                dribbler_ball_contact: Some(true),
                custom: None,
            });
            let reply = RobotControlResponse { errors: vec![], feedback: feedback.collect() };
            socket.send_to(&reply.encode_to_vec(), from).unwrap();
        }
        assert!(moved > 90, "{moved}");
        assert_eq!(player.feedback.robots.len(), 11);
        assert!(session.recorder.stop().1.is_ok());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
