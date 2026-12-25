//! The shell's own configuration, and the store that keeps it up to date.

use std::net::{Ipv4Addr, SocketAddrV4};
use std::path::PathBuf;
use std::sync::Arc;

use base::containers::FixedStr;
use base::ids::TeamColor;
use base::msg::control;
use base::time::Duration;
use config::{Change, Config, Problem, SaveTo, Shared, Source, Store};

use io::convert::LinkCfg;
use proto::robot::udp;

use crate::safety::MAX_PANIC_LIMIT;

/// The whole configuration: the shell and every module.
///
/// It is plain data without heap memory, so a real-time thread can copy it.
#[derive(Config, Clone, Copy, Debug, PartialEq)]
pub struct Cfg {
    pub shell: ShellCfg,
    /// How commands are turned into what each kind of robot and simulator is sent
    pub link: LinkCfg,
    /// How the filtered world is made of what the cameras see
    pub vision: vision::Config,
    /// How the game state is made of what the game controller says
    pub referee: referee::RefereeCfg,
    /// The AI, and navigation in it
    pub soccer: soccer::Config,
}

#[derive(Config, Clone, Copy, Debug, PartialEq)]
pub struct ShellCfg {
    /// Which teams this process plays. Each gets its own AI thread. The command line can
    /// override it
    #[config(default = Teams::None, user, restart = "process")]
    pub teams: Teams,
    /// How often the AI ticks
    #[config(default = 100, unit = "Hz", range = 50..=1000, restart = "process")]
    pub tick_rate: u32,
    /// Threads that help each AI thread with planning. 0 plans on the AI thread alone
    #[config(default = 2, range = 0..=32, user, restart = "process")]
    pub workers: u32,
    /// Where the random numbers of the AI start. Runs with the same seed and the same inputs
    /// play the same. A change counts from the next time an AI starts afresh
    // Not a `u64`: TOML has no integer for the upper half of those, so a recording could not hold it.
    #[config(default = 1)]
    pub seed: u32,
    pub safety: SafetyCfg,
    pub recording: RecordingCfg,
    pub network: NetworkCfg,
}

impl ShellCfg {
    pub fn tick_period(&self) -> Duration {
        Duration::from_secs(1) / f64::from(self.tick_rate)
    }
}

#[derive(Config, Clone, Copy, PartialEq, Eq, Debug)]
pub enum Teams {
    None,
    Yellow,
    Blue,
    Both,
}

impl Teams {
    pub fn contains(self, team: TeamColor) -> bool {
        match self {
            Self::None => false,
            Self::Yellow => team == TeamColor::Yellow,
            Self::Blue => team == TeamColor::Blue,
            Self::Both => true,
        }
    }
}

/// The limits behind the rules in [`crate::safety`].
#[derive(Config, Clone, Copy, Debug, PartialEq)]
pub struct SafetyCfg {
    /// A robot under manual or bench control halts when nothing was heard from the person for
    /// this long
    // A longer one would make a robot drive again on the last orders of a person who is gone.
    #[config(
        default = Duration::from_millis(200),
        range = Duration::from_millis(50)..=Duration::from_secs(2),
        restart = "process"
    )]
    pub manual_timeout: Duration,
    /// Robots driven by the AI halt when vision has shown nothing new for this long
    #[config(default = Duration::from_millis(150), range = Duration::from_millis(50)..=Duration::from_secs(2))]
    pub world_timeout: Duration,
    /// Robots halt when the AI has not produced commands for this long. Keep it at several
    /// tick periods
    #[config(default = Duration::from_millis(100), range = Duration::from_millis(50)..=Duration::from_secs(1))]
    pub commands_timeout: Duration,
    /// Robots halt when the thread that hears the stop button has not run for this long
    #[config(default = Duration::from_millis(250), range = Duration::from_millis(50)..=Duration::from_secs(2))]
    pub housekeeping_timeout: Duration,
    /// Lets manual and bench control move robots while the referee says halt, or went silent.
    /// For the lab only. When no referee was heard since the start they can move robots anyway
    #[config(default = false, user)]
    pub manual_ignores_halt: bool,
    /// So many panicking ticks of one module within `panic_window` set the emergency stop
    #[config(default = 3, range = 1..=MAX_PANIC_LIMIT as u32)]
    pub panic_limit: u32,
    /// How long a panicking tick counts
    #[config(default = Duration::from_secs(30), range = Duration::from_secs(1)..=Duration::from_secs(600))]
    pub panic_window: Duration,
    /// How long the halt command is repeated before the process ends
    #[config(default = Duration::from_millis(300), range = Duration::from_millis(50)..=Duration::from_secs(3))]
    pub final_halt: Duration,
}

#[derive(Config, Clone, Copy, Debug, PartialEq)]
pub struct RecordingCfg {
    /// Record every run. The command line can override it
    #[config(default = true, user, restart = "process")]
    pub enabled: bool,
    /// Where sessions go, one directory each. It must be on a local disk
    #[config(default = "sessions".into(), user, restart = "process")]
    pub dir: FixedStr<256>,
    /// The oldest sessions are deleted at the start until this many are left, the new one
    /// included
    #[config(default = 50, range = 1..=100_000, user, restart = "process")]
    pub max_sessions: u32,
    /// The oldest sessions are deleted at the start until they take no more than this. A
    /// session that is being recorded can exceed it
    #[config(default = 50, unit = "GB", range = 1..=100_000, user, restart = "process")]
    pub max_size: u32,
}

/// The league's groups and ports, and those of our own robots, which `docs/robot-link.md` names.
#[derive(Config, Clone, Copy, Debug, PartialEq)]
pub struct NetworkCfg {
    /// Multicast group and port of SSL-Vision, or an address of this machine that it sends to
    #[config(default = SocketAddrV4::new(Ipv4Addr::new(224, 5, 23, 2), 10006), user, restart = "process")]
    pub vision: SocketAddrV4,
    /// Multicast group and port of the game controller, or an address of this machine that it
    /// sends to
    #[config(default = SocketAddrV4::new(Ipv4Addr::new(224, 5, 23, 1), 10003), user, restart = "process")]
    pub referee: SocketAddrV4,
    /// TCP port, on this machine only, that takes the orders of the GUI
    #[config(default = control::PORT, range = 1..=65535, user, restart = "process")]
    pub control_port: u16,
    /// Where commands go
    #[config(default = Link::Simulator, user, restart = "process")]
    pub link: Link,
    pub simulator: SimulatorCfg,
    pub robots: RobotsCfg,
}

#[derive(Config, Clone, Copy, PartialEq, Eq, Debug)]
pub enum Link {
    /// Nowhere: the AI runs and nothing moves.
    None,
    Simulator,
    Robots,
}

/// A simulator that speaks the league's protocol.
#[derive(Config, Clone, Copy, Debug, PartialEq)]
pub struct SimulatorCfg {
    /// Takes commands to place the ball and the robots
    #[config(default = SocketAddrV4::new(Ipv4Addr::LOCALHOST, 10300), user, restart = "process")]
    pub control: SocketAddrV4,
    /// Takes commands for the blue robots
    #[config(default = SocketAddrV4::new(Ipv4Addr::LOCALHOST, 10301), user, restart = "process")]
    pub blue: SocketAddrV4,
    /// Takes commands for the yellow robots
    #[config(default = SocketAddrV4::new(Ipv4Addr::LOCALHOST, 10302), user, restart = "process")]
    pub yellow: SocketAddrV4,
}

#[derive(Config, Clone, Copy, Debug, PartialEq)]
pub struct RobotsCfg {
    /// The one team our robots play for. Commands of the other team never reach them
    #[config(default = TeamColor::Yellow, user, restart = "process")]
    pub team: TeamColor,
    /// UDP port on which robots announce themselves
    #[config(default = udp::DISCOVERY_PORT, range = 1..=65535, restart = "process")]
    pub discovery_port: u16,
    /// UDP port on which a robot takes its commands
    #[config(default = udp::COMMAND_PORT, range = 1..=65535, restart = "process")]
    pub command_port: u16,
    /// Also send to the radio base station, for the older robots
    #[config(default = false, user, restart = "process")]
    pub radio: bool,
    /// Address of the radio base station
    #[config(default = SocketAddrV4::new(Ipv4Addr::new(224, 5, 92, 5), 60005), user, restart = "process")]
    pub radio_address: SocketAddrV4,
}

/// The configuration with its files. The housekeeping thread owns it; other threads hold a
/// copy that they refresh from [`shared`](Self::shared) at the start of a tick.
pub struct Live {
    store: Store<Cfg>,
    shared: Arc<Shared<Cfg>>,
    version: u64,
}

/// Something was read from the files, or edited.
#[derive(Debug, PartialEq)]
pub struct Update {
    /// Of the configuration now in force: the one in a `Snapshot` and in the recording. It is
    /// a new one only if something changed.
    pub version: u64,
    /// May be empty: then only [`Store::problems`] is new.
    pub changes: Vec<Change>,
}

impl Live {
    pub fn open(project: impl Into<PathBuf>, user: impl Into<PathBuf>) -> Self {
        let store = Store::<Cfg>::open(project, user);
        let shared = Arc::new(Shared::new(store.running()));
        let version = shared.snapshot().version;
        Self { store, shared, version }
    }

    pub fn store(&self) -> &Store<Cfg> {
        &self.store
    }

    pub fn shared(&self) -> Arc<Shared<Cfg>> {
        self.shared.clone()
    }

    pub fn version(&self) -> u64 {
        self.version
    }

    /// Looks for changed files and publishes what they change. Call it every 200 ms or so; a
    /// change takes effect at the second call after it, when the file has settled.
    pub fn poll(&mut self) -> Option<Update> {
        let changes = self.store.poll()?;
        Some(self.publish(changes))
    }

    /// [`Store::set`], published like a change of a file. So are the other edits.
    pub fn set(&mut self, path: &str, toml_text: &str) -> Result<Update, Problem> {
        let changes = self.store.set(path, toml_text)?;
        Ok(self.publish(changes))
    }

    /// [`Store::reset`].
    pub fn reset(&mut self, path: &str, layer: Source) -> Update {
        let changes = self.store.reset(path, layer);
        self.publish(changes)
    }

    /// [`Store::revert`].
    pub fn revert(&mut self, path: &str) -> Update {
        let changes = self.store.revert(path);
        self.publish(changes)
    }

    /// [`Store::save`]. The update has what others changed in the files since the last poll.
    pub fn save(&mut self, path: &str, to: SaveTo) -> (Update, Vec<Problem>) {
        let (changes, problems) = self.store.save(path, to);
        (self.publish(changes), problems)
    }

    fn publish(&mut self, changes: Vec<Change>) -> Update {
        if !changes.is_empty() {
            self.version = self.shared.publish(self.store.running());
        }
        Update { version: self.version, changes }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    /// The GUI's field pane finds the two by these names, and switches its button off without them.
    #[test]
    fn the_region_of_interest_is_where_the_gui_looks_for_it() {
        let schema = config::schema::<Cfg>();
        for path in ["vision.roi.enabled", "vision.roi.area"] {
            assert!(schema.iter().any(|entry| entry.path == path), "{path}");
        }
    }

    #[test]
    fn defaults_are_valid_and_survive_a_file() {
        let (cfg, problems) = config::from_text::<Cfg>(&config::to_text(&Cfg::default()));
        assert_eq!(problems, []);
        assert_eq!(cfg, Cfg::default());
        assert_eq!(cfg.shell.tick_period(), Duration::from_millis(10));
        assert_eq!(cfg.shell.teams, Teams::None, "nothing moves until somebody asks for it");
        let safety = &cfg.shell.safety;
        assert!(!safety.manual_ignores_halt);
        assert!(safety.commands_timeout >= cfg.shell.tick_period() * 3);
        // The snapshot of a real-time thread must not own heap memory.
        assert!(!std::mem::needs_drop::<Cfg>());
    }

    #[test]
    fn a_tick_rate_of_zero_is_refused() {
        let (cfg, problems) = config::from_text::<Cfg>("shell.tick_rate = 0");
        assert_eq!(problems.len(), 1);
        assert_eq!(cfg.shell.tick_rate, 100);
    }

    #[test]
    fn teams() {
        let both = |teams: Teams| TeamColor::BOTH.map(|team| teams.contains(team));
        assert_eq!(both(Teams::None), [false, false]);
        assert_eq!(both(Teams::Yellow), [true, false]);
        assert_eq!(both(Teams::Blue), [false, true]);
        assert_eq!(both(Teams::Both), [true, true]);
    }

    #[test]
    fn a_changed_file_reaches_the_snapshots() {
        let dir = std::env::temp_dir().join(format!("tyr-shell-cfg-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let (project, user) = (dir.join("config.toml"), dir.join("user.toml"));
        fs::write(&project, "shell.workers = 1").unwrap();
        fs::write(&user, "shell.teams = 'Blue'").unwrap();

        let mut live = Live::open(&project, &user);
        let shared = live.shared();
        let mut snapshot = shared.snapshot();
        assert_eq!(live.store().problems(), []);
        assert_eq!((snapshot.value.shell.workers, snapshot.value.shell.teams), (1, Teams::Blue));
        assert_eq!(live.version(), snapshot.version);
        assert_eq!(live.poll(), None);

        fs::write(&project, "shell.safety.world_timeout = '120ms'").unwrap();
        assert_eq!(live.poll(), None, "not settled yet");
        let update = live.poll().unwrap();
        let paths: Vec<_> = update.changes.iter().map(|change| change.path.as_str()).collect();
        assert_eq!(paths, ["shell.workers", "shell.safety.world_timeout"]);
        assert!(shared.refresh(&mut snapshot));
        assert_eq!(snapshot.version, update.version);
        assert_eq!(snapshot.value.shell.safety.world_timeout, Duration::from_millis(120));

        // A broken file changes nothing, and is reported.
        fs::write(&project, "shell.safety.world_timeout = ").unwrap();
        live.poll();
        let version = update.version;
        assert_eq!(live.poll(), Some(Update { version, changes: vec![] }));
        assert_eq!(live.store().problems().len(), 1);
        assert!(!shared.refresh(&mut snapshot));
        fs::remove_dir_all(&dir).unwrap();
    }
}
