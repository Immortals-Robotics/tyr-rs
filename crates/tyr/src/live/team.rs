//! The thread of one team.

use std::sync::atomic::Ordering;

use ::io::convert::expire;
use base::ids::{MAX_ROBOTS, Module, TeamColor};
use base::msg::shell::Operator;
use base::msg::{Feedback, Manual};
use base::time::Timestamp;
use config::Snapshot;
use jobs::Jobs;
use record::log;
use record::recorder::Producer;
use record::sink::{Context, install};

use super::link::{NotSent, Wire};
use super::{Count, Shared};
#[cfg(feature = "hot-reload")]
use crate::pipeline::Reloaded;
use crate::pipeline::{FEEDBACK_AGE, Team, TeamInput, TeamOutput, World, team_record, team_step};
use crate::safety::{PanicCount, check_at_link, hold_still, is_stale};
use crate::shell_cfg::Cfg;
use crate::ticker::{self, Ticker};

pub(super) fn run(shared: &Shared, color: TeamColor, wire: Wire, jobs: Jobs, rec: Option<Producer>) {
    let mut player = Player::new(shared, color, wire, jobs, rec);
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
    filter_seen: u64,
    /// Nobody plays the team from then on, unless somebody still does.
    quiet_from: Timestamp,
    /// When each robot last had to be commanded.
    due: [Timestamp; MAX_ROBOTS],
}

impl Player {
    fn new(shared: &Shared, color: TeamColor, wire: Wire, jobs: Jobs, rec: Option<Producer>) -> Self {
        const NEVER: Timestamp = Timestamp::ZERO;
        Self {
            color,
            team: Team::new(color, rec.as_ref(), shared.modules),
            jobs,
            rec,
            wire,
            cfg: shared.cfg.snapshot(),
            out: TeamOutput::default(),
            ticks: 0,
            panics: PanicCount::default(),
            world: World::default(),
            world_seen: 0,
            manual: Manual::default(),
            manual_seen: 0,
            feedback: Feedback { team: color, ..Feedback::default() },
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
            state.playing.store(false, Ordering::Release);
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
        #[cfg(feature = "hot-reload")]
        let reloaded = shared.code.newest().and_then(|code| self.team.play_with(code));
        team_step(&mut self.team, &input, &mut self.jobs, &mut self.out);
        #[cfg(feature = "hot-reload")]
        if let Some(reloaded) = reloaded {
            // The log of the AI, so that a recording shows from where on it is another one.
            let team = Some(self.color);
            let ctx =
                Context { module: Module::Soccer as u8, team, tick: self.ticks, time: now, mirror: false };
            let _sink = install(&mut self.team.debug, ctx);
            match reloaded {
                Reloaded::StateKept => log::info!("new code from this tick on, with the old state"),
                Reloaded::Afresh => {
                    log::info!("new code from this tick on, afresh: its state has another type")
                }
            }
        }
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
            let commands = if alone { hold_still(commands) } else { *commands };
            let now = shared.clock.now();
            let checked = check_at_link(&commands, shared.latch.get(), now, safety);
            match self.wire.send(&checked, addressed, now, &cfg.link) {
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
        match &mut self.wire {
            Wire::None => {}
            Wire::Simulator(simulator) => {
                let trouble = simulator.receive(now, &mut self.feedback, &shared.log);
                shared.counts.add(Count::BadReplies, trouble.undecodable);
                shared.counts.add(Count::SimulatorErrors, trouble.errors);
            }
            Wire::Robots(robots) => {
                let bad = robots.receive(now, &mut self.feedback, &self.cfg.value.link, &shared.log);
                shared.counts.add(Count::BadStatus, bad);
            }
        }
        expire(&mut self.feedback, now, FEEDBACK_AGE);
    }
}

#[cfg(test)]
mod tests {
    use std::net::{Ipv4Addr, UdpSocket};
    use std::sync::Arc;

    use base::ids::RobotId;
    use base::msg::{Facing, ManualOrder, WorldFrame};
    use base::{Angle, Vec2};
    use proto::Message as _;
    use proto::robot::udp;
    use proto::sim::{RobotControl, RobotControlResponse, RobotFeedback};
    use record::store::SegmentSize;

    use super::super::robots::Addresses;
    use super::super::tests::{shared, simulator, wait_until};
    use super::*;
    use crate::session;
    use crate::shell_cfg::Link;
    use crate::streams::TEAM_ROOM;

    #[global_allocator]
    static ALLOC: testkit::CountingAlloc = testkit::CountingAlloc;

    /// The whole tick of the team's thread, with a recording. After each tick `answer` receives
    /// what it sent to 11 robots, and answers for them.
    fn check_ticks(name: &str, wire: Wire, mut answer: impl FnMut(u32)) {
        let shared = shared();
        let dir = std::env::temp_dir().join(format!("tyr-live-alloc-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let now = shared.clock.now();
        let size = SegmentSize { bytes: 32 << 20, rows: 4096 };
        let session =
            session::begin(&dir, &shared.cfg.snapshot().value, 1, now, now, [TEAM_ROOM], size).unwrap();
        let [rec] = session.producers;
        // With workers, as in a real run.
        let jobs = Jobs::new(1, "test-", None);
        let mut player = Player::new(&shared, TeamColor::Yellow, wire, jobs, Some(rec));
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
            moved +=
                u32::from(player.out.arbitrated.commands.robots.iter().any(|(_, command)| !command.halt));
            answer(tick as u32);
        }
        assert!(moved > 90, "{moved}");
        wait_until("the last answers arrive", || {
            player.receive(&shared);
            player.feedback.robots.len() == 11
        });
        assert_eq!(shared.counts.0[Count::BadStatus as usize].load(Ordering::Relaxed), 0);
        assert!(session.recorder.stop().1.is_ok());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_tick_does_not_allocate() {
        let (socket, wire) = simulator();
        check_ticks("simulator", wire, |_| {
            let mut buf = [0; 2048];
            let (len, from) = socket.recv_from(&mut buf).unwrap();
            let robots = RobotControl::decode(&buf[..len]).unwrap().robot_commands;
            assert_eq!(robots.len(), 11);
            let feedback = robots.iter().map(|robot| RobotFeedback {
                id: robot.id,
                dribbler_ball_contact: Some(true),
                custom: None,
            });
            let reply = RobotControlResponse { errors: vec![], feedback: feedback.collect() };
            socket.send_to(&reply.encode_to_vec(), from).unwrap();
        });
    }

    #[test]
    fn a_tick_with_real_robots_does_not_allocate() {
        let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        socket.set_read_timeout(Some(std::time::Duration::from_secs(10))).unwrap();
        let mut shell = Cfg::default().shell;
        shell.network.link = Link::Robots;
        shell.network.robots.command_port = socket.local_addr().unwrap().port();
        let addresses = Arc::new(Addresses::default());
        for i in 0..11 {
            addresses.set(RobotId::from_index(i), Some(Ipv4Addr::LOCALHOST));
        }
        let wire = Wire::open(&shell.network, TeamColor::Yellow, &addresses, Timestamp::ZERO).unwrap();
        check_ticks("robots", wire, |tick| {
            for i in 0..11 {
                let mut buf = [0; 2048];
                let (len, from) = socket.recv_from(&mut buf).unwrap();
                let command = udp::Command::decode(&buf[..len]).unwrap();
                assert_eq!((command.robot, command.seq), (i, tick + 1));
                // The last one starts to answer later, which is a line in the log.
                if i < 10 || tick >= 50 {
                    let session = command.session;
                    let status =
                        udp::Status { robot: i, session, seq: tick, ball: true, ..Default::default() };
                    let len = status.encode(&mut buf);
                    socket.send_to(&buf[..len], from).unwrap();
                }
            }
            // A robot is sent no more than one command in this time.
            std::thread::sleep(std::time::Duration::from_millis(10));
        });
    }
}
