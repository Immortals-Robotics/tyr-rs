//! The stack that the demo plays: it listens on a control socket and takes the orders the
//! real one takes, so that the controls of the GUI can be tried without robots.
//!
//! The configuration is a real [`Store`], so edits, refusals, pending edits and saves behave
//! as they do in the stack. The rules of who moves a robot are a short imitation of the
//! stack's, enough to show every answer it can give.

use std::net::{Ipv4Addr, SocketAddrV4};
use std::path::Path;

use base::containers::{FixedStr, FixedVec, RobotArray};
use base::geom::Rect;
use base::msg::control::{Holder, Reply, Request, Status};
use base::msg::shell::{HaltCause, Operator, Stop, StopLatch, StopReason};
use base::msg::{CommandOwner, GameState, Manual, ManualOrder};
use base::{Angle, Duration, RobotId, TeamColor, Timestamp, Vec2};
use config::{Change, Config, SaveTo, Source, Store};
use io::control::Server;
use record::buffer::Override;

/// What the made-up modules can be told. It has a value of every kind the editor knows.
#[derive(Config, Clone, Debug)]
pub struct Cfg {
    pub shell: ShellCfg,
    pub soccer: SoccerCfg,
    pub vision: VisionCfg,
}

/// The process and its threads
#[derive(Config, Clone, Debug)]
pub struct ShellCfg {
    /// Ticks of the AI per second
    #[config(default = 100, unit = "Hz", range = 10..=1000, restart = "process")]
    pub tick_rate: u32,
    /// Which teams this process plays
    #[config(default = Teams::Both, user)]
    pub teams: Teams,
    pub network: NetworkCfg,
    pub safety: SafetyCfg,
}

#[derive(Config, Clone, Copy, PartialEq, Eq, Debug)]
pub enum Teams {
    None,
    Yellow,
    Blue,
    Both,
}

/// Addresses of the league software
#[derive(Config, Clone, Debug)]
pub struct NetworkCfg {
    /// Multicast group and port of SSL-Vision
    #[config(default = SocketAddrV4::new(Ipv4Addr::new(224, 5, 23, 2), 10006), user, restart = "process")]
    pub vision: SocketAddrV4,
}

/// When robots are halted whatever commands them
#[derive(Config, Clone, Debug)]
pub struct SafetyCfg {
    /// A robot held by hand halts when nothing was heard from the person for this long
    #[config(
        default = Duration::from_millis(200),
        range = Duration::from_millis(50)..=Duration::from_secs(2),
        restart = "process"
    )]
    pub manual_timeout: Duration,
    /// Lets robots held by hand move while the referee says halt. For the lab only
    #[config(default = false, user)]
    pub manual_ignores_halt: bool,
}

/// The soccer AI
#[derive(Config, Clone, Debug)]
pub struct SoccerCfg {
    pub goalie: GoalieCfg,
    pub attack: AttackCfg,
    pub kickoff: KickoffCfg,
    pub kick: KickCfg,
    /// The team name sent to the game controller
    #[config(default = FixedStr::from_str_truncated("Immortals"), restart = "module")]
    pub name: FixedStr<32>,
}

/// The goalie
#[derive(Config, Clone, Debug)]
pub struct GoalieCfg {
    /// Depth of the notch in the goalie box
    #[config(default = 600.0, unit = "mm", range = 0.0..=2000.0, step = 10.0)]
    pub box_notch: f32,
    /// How long the ball must be clear before the goalie stops clearing
    #[config(default = Duration::from_millis(300))]
    pub clear_hysteresis: Duration,
}

/// Shots at the goal
#[derive(Config, Clone, Debug)]
pub struct AttackCfg {
    /// Widest angle of a shot that is still taken
    #[config(default = Angle::from_deg(25.0), range = 0.0..=90.0)]
    pub shot_cone: Angle,
    /// Shoot from the own half
    #[config(default = false)]
    pub aggressive: bool,
}

/// Kickoffs
#[derive(Config, Clone, Debug)]
pub struct KickoffCfg {
    /// Where the robots wait at a kickoff
    #[config(default = kickoff_positions(), unit = "mm")]
    pub positions: FixedVec<Vec2, 8>,
}

fn kickoff_positions() -> FixedVec<Vec2, 8> {
    let mut positions = FixedVec::new();
    // Two fit.
    let _ = positions.extend_from_slice(&[Vec2::new(-200.0, 0.0), Vec2::new(-1000.0, 1500.0)]);
    positions
}

/// Kicker calibration
#[derive(Config, Clone, Debug)]
pub struct KickCfg {
    /// Kick speed per unit of charge, for the robots that were measured
    #[config(default = measured_robots())]
    pub calibration: RobotArray<f32>,
}

fn measured_robots() -> RobotArray<f32> {
    let mut robots = RobotArray::new();
    robots.insert(RobotId::from_index(3), 1.05);
    robots
}

/// The vision filter
#[derive(Config, Clone, Debug)]
pub struct VisionCfg {
    pub ball: BallCfg,
    pub roi: RoiCfg,
    /// Detections of two cameras closer than this are one object
    #[config(default = 150.0, unit = "mm", range = 0.0..=500.0, step = 5.0)]
    pub merge_distance: f32,
}

/// The region of interest: the part of the field that is looked at
#[derive(Config, Clone, Copy, Debug)]
pub struct RoiCfg {
    /// Ignore every detection outside the region
    #[config(default = false, user)]
    pub enabled: bool,
    /// Two opposite corners of the region
    #[config(default = [Vec2::splat(-20000.0), Vec2::splat(20000.0)], unit = "mm", user)]
    pub area: [Vec2; 2],
}

impl RoiCfg {
    pub fn contains(&self, position: Vec2) -> bool {
        !self.enabled || Rect::from_corners(self.area[0], self.area[1]).contains(position)
    }
}

/// The ball filter
#[derive(Config, Clone, Debug)]
pub struct BallCfg {
    /// A ball faster than this is a wrong detection
    #[config(default = None, unit = "mm/s")]
    pub max_speed: Option<f32>,
}

/// A change of the configuration that is in force and not recorded yet.
pub struct Update {
    pub version: u64,
    pub changes: Vec<Change>,
}

pub struct Stack {
    /// `None` for a demo that is written in one go, which nobody can talk to.
    server: Option<Server>,
    pub store: Store<Cfg>,
    /// `shell.safety.manual_timeout` as it was at the start: a change of it waits for a restart.
    manual_timeout: Duration,
    pub config_version: u64,
    /// The config changes since the last [`Stack::take_updates`].
    updates: Vec<Update>,
    pub stop: Option<Stop>,
    pub run: [bool; 2],
    pub manual: Manual,
    /// The debug sites that are switched, and a number that changes when they do.
    pub sites: Vec<Override>,
    pub sites_version: u64,
    /// The sites that [`Stack::show_site`] has switched on.
    shown: Vec<u32>,
    /// The directory of the recording, as the status reports it.
    session: String,
}

impl Stack {
    /// The configuration files are looked for in `dir`, and written there by a save.
    pub fn new(dir: &Path, listen: bool) -> Result<Self, io::net::Error> {
        let store = Store::<Cfg>::open(dir.join("config.toml"), dir.join("user.toml"));
        Ok(Self {
            server: if listen { Some(Server::bind(0)?) } else { None },
            manual_timeout: store.value().shell.safety.manual_timeout,
            store,
            config_version: 1,
            updates: vec![],
            stop: None,
            run: [true; 2],
            manual: Manual::default(),
            sites: vec![],
            sites_version: 0,
            shown: vec![],
            session: std::path::absolute(dir).unwrap_or_else(|_| dir.to_path_buf()).display().to_string(),
        })
    }

    pub fn port(&self) -> Option<u16> {
        self.server.as_ref().map(Server::local_port)
    }

    /// Carries out what the control socket has brought.
    pub fn poll(&mut self, now: Timestamp) {
        let Some(mut server) = self.server.take() else { return };
        server.poll(now, |_, request| self.handle(request, now));
        self.server = Some(server);
    }

    pub fn handle(&mut self, request: &Request, now: Timestamp) -> Reply {
        let changes = match request {
            Request::Status => return Reply::Status { status: self.status(now) },
            Request::Stop => {
                // A stop that is asked for again is a newer stop: a re-arm that was decided
                // before it does not lift it.
                let reason = self.stop.map_or(StopReason::Operator, |stop| stop.reason);
                self.stop = Some(Stop { reason, time: now });
                vec![]
            }
            Request::Rearm { stop } => {
                match self.stop {
                    Some(set) if set.time == *stop => self.stop = None,
                    Some(_) => return refused("the stop was set again after the one that this lifts"),
                    None => return refused("no stop is set"),
                }
                vec![]
            }
            Request::Manual { manual } => {
                self.manual = Manual { time: now, ..*manual };
                vec![]
            }
            Request::Release => {
                self.manual = Manual::default();
                vec![]
            }
            Request::Team { team, run } => {
                self.run[team.index()] = *run;
                vec![]
            }
            Request::ConfigSet { path, value } => match self.store.set(path, value) {
                Ok(changes) => changes,
                Err(problem) => return refused(&problem.to_string()),
            },
            Request::ConfigReset { path, to_default } => {
                self.store.reset(path, if *to_default { Source::Default } else { Source::Project })
            }
            Request::ConfigRevert { path } => self.store.revert(path),
            Request::ConfigSave { path, per_machine } => {
                let to = if *per_machine { SaveTo::User } else { SaveTo::Home };
                let (changes, problems) = self.store.save(path, to);
                self.changed(changes);
                return problems.first().map_or(Reply::Done, |problem| refused(&problem.to_string()));
            }
            Request::Site { id, on } => {
                self.switch_site(*id, *on);
                vec![]
            }
        };
        self.changed(changes);
        Reply::Done
    }

    /// Notes that `changes` are in force from now on.
    pub fn changed(&mut self, changes: Vec<Change>) {
        if !changes.is_empty() {
            self.config_version += 1;
            self.updates.push(Update { version: self.config_version, changes });
        }
    }

    pub fn take_updates(&mut self) -> Vec<Update> {
        std::mem::take(&mut self.updates)
    }

    pub fn switch_site(&mut self, site: u32, on: Option<bool>) {
        self.sites.retain(|switched| switched.site != site);
        self.sites.extend(on.map(|enabled| Override { site, enabled }));
        self.sites_version += 1;
    }

    /// Switches a site on the first time it is called for it, and never again, so that what
    /// a person switched afterwards stays.
    pub fn show_site(&mut self, site: u32) {
        if !self.shown.contains(&site) {
            self.shown.push(site);
            self.switch_site(site, Some(true));
        }
    }

    /// One window talks to it, so nobody else holds robots.
    fn status(&self, now: Timestamp) -> Status {
        let holder = if self.manual.orders.is_empty() {
            Holder::Nobody
        } else if now - self.manual.time > self.manual_timeout {
            Holder::Gone
        } else {
            Holder::You
        };
        Status {
            time: now,
            session: FixedStr::from_str_truncated(&self.session),
            stop: self.stop.map(|stop| stop.time),
            teams: self.run,
            held_team: self.manual.team,
            held: self.manual.orders.mask(),
            holder,
            config_version: self.config_version,
            config_pending: self.store.pending().len() as u32,
        }
    }

    /// What one team's tick sees of the people.
    pub fn operator(&self, team: TeamColor) -> Operator {
        let manual =
            if self.manual.team == team { self.manual } else { Manual { team, ..Manual::default() } };
        Operator { manual, latch: StopLatch { stop: self.stop }, run: self.run[team.index()] }
    }

    /// Who commands a robot, and why it halts if somebody other than its owner says so.
    pub fn rule(
        &self,
        team: TeamColor,
        id: RobotId,
        game: GameState,
        now: Timestamp,
    ) -> (CommandOwner, Option<HaltCause>) {
        let safety = &self.store.value().shell.safety;
        let owner = if self.manual.team == team { self.manual.owner(id) } else { CommandOwner::Ai };
        let by_hand = owner != CommandOwner::Ai;
        let halt = if self.stop.is_some() {
            Some(HaltCause::Stopped)
        } else if by_hand && now - self.manual.time > self.manual_timeout {
            Some(HaltCause::ManualTimeout)
        } else if by_hand && game == GameState::Halt && !safety.manual_ignores_halt {
            Some(HaltCause::Referee)
        } else if !by_hand && !self.run[team.index()] {
            Some(HaltCause::Off)
        } else {
            None
        };
        (owner, halt)
    }

    /// The order a robot is held with, if it is.
    pub fn order(&self, team: TeamColor, id: RobotId) -> Option<ManualOrder> {
        (self.manual.team == team).then(|| self.manual.orders.get(id).copied()).flatten()
    }
}

fn refused(why: &str) -> Reply {
    Reply::Refused { why: FixedStr::from_str_truncated(why) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::TempDir;

    const NOW: Timestamp = Timestamp::from_nanos(5_000_000_000);

    fn stack(label: &str) -> (TempDir, Stack) {
        let dir = TempDir::new(label);
        std::fs::create_dir_all(dir.path()).unwrap();
        let stack = Stack::new(dir.path(), false).unwrap();
        (dir, stack)
    }

    fn set(path: &str, value: &str) -> Request {
        Request::ConfigSet {
            path: FixedStr::from_str_truncated(path),
            value: FixedStr::from_str_truncated(value),
        }
    }

    fn hold(team: TeamColor, robot: usize) -> Request {
        let mut manual = Manual { team, ..Manual::default() };
        manual.orders.insert(RobotId::from_index(robot), ManualOrder::Hold);
        Request::Manual { manual }
    }

    #[test]
    fn a_config_edit_is_pending_until_it_is_saved() {
        let (_dir, mut stack) = stack("stack-config");
        assert_eq!(stack.handle(&set("soccer.goalie.box_notch", "900"), NOW), Reply::Done);
        let updates = stack.take_updates();
        assert_eq!(updates.len(), 1);
        assert_eq!((updates[0].version, updates[0].changes[0].new.as_str()), (2, "900.0"));
        let pending = |stack: &mut Stack| match stack.handle(&Request::Status, NOW) {
            Reply::Status { status } => status.config_pending,
            other => panic!("{other:?}"),
        };
        assert_eq!(pending(&mut stack), 1);
        let save = Request::ConfigSave { path: FixedStr::new(), per_machine: false };
        assert_eq!(stack.handle(&save, NOW), Reply::Done);
        assert_eq!(pending(&mut stack), 0);
        assert_eq!(stack.store.value().soccer.goalie.box_notch, 900.0);
    }

    #[test]
    fn a_value_out_of_range_is_refused_and_changes_nothing() {
        let (_dir, mut stack) = stack("stack-refuse");
        let reply = stack.handle(&set("soccer.goalie.box_notch", "-5"), NOW);
        assert!(matches!(reply, Reply::Refused { .. }), "{reply:?}");
        assert!(stack.take_updates().is_empty());
        assert_eq!(stack.config_version, 1);
    }

    #[test]
    fn the_rules_say_who_moves_a_robot() {
        let (_dir, mut stack) = stack("stack-rules");
        let (blue, yellow) = (TeamColor::Blue, TeamColor::Yellow);
        let (three, four) = (RobotId::from_index(3), RobotId::from_index(4));
        let rule = |stack: &Stack, team, id, game, after: i64| {
            stack.rule(team, id, game, NOW + Duration::from_millis(after))
        };
        let running = GameState::Running;
        assert_eq!(rule(&stack, blue, three, running, 0), (CommandOwner::Ai, None));

        stack.handle(&hold(blue, 3), NOW);
        assert_eq!(rule(&stack, blue, three, running, 10), (CommandOwner::Manual, None));
        assert_eq!(rule(&stack, blue, four, running, 10), (CommandOwner::Ai, None));
        assert_eq!(rule(&stack, yellow, three, running, 10), (CommandOwner::Ai, None), "the other team's 3");
        let late = rule(&stack, blue, three, running, 500);
        assert_eq!(late, (CommandOwner::Manual, Some(HaltCause::ManualTimeout)), "the person went silent");

        let halted = rule(&stack, blue, three, GameState::Halt, 10);
        assert_eq!(halted, (CommandOwner::Manual, Some(HaltCause::Referee)));
        stack.handle(&set("shell.safety.manual_ignores_halt", "true"), NOW);
        assert_eq!(rule(&stack, blue, three, GameState::Halt, 10), (CommandOwner::Manual, None));

        stack.handle(&Request::Team { team: blue, run: false }, NOW);
        assert_eq!(rule(&stack, blue, four, running, 10), (CommandOwner::Ai, Some(HaltCause::Off)));
        assert_eq!(rule(&stack, blue, three, running, 10), (CommandOwner::Manual, None), "held robots go on");

        stack.handle(&Request::Stop, NOW);
        assert_eq!(rule(&stack, blue, three, running, 10).1, Some(HaltCause::Stopped));
        assert_eq!(rule(&stack, yellow, four, running, 10).1, Some(HaltCause::Stopped));
        let later = NOW + Duration::from_millis(5);
        stack.handle(&Request::Stop, later);
        let stale = stack.handle(&Request::Rearm { stop: NOW }, later);
        assert!(matches!(stale, Reply::Refused { .. }), "a re-arm from before the second stop: {stale:?}");
        assert_eq!(rule(&stack, yellow, four, running, 10).1, Some(HaltCause::Stopped));
        assert_eq!(stack.handle(&Request::Rearm { stop: later }, later), Reply::Done);
        assert_eq!(rule(&stack, yellow, four, running, 10).1, None);
    }
}
