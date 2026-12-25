//! `sim` command line: config file + flags, run loop, logging.
//!
//! See `docs/sim/design.md` §7.

use std::fmt;
use std::io::Write as _;
use std::net::{SocketAddr, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use config::{Config, Problem};

use sim::field::Division;
use sim::params::{BallParams, Realism, RobotLimits, SimConfig};
use sim_net::endpoints::{BLUE_PORT, CONTROL_PORT, EndpointPorts, YELLOW_PORT};
use sim_net::legacy::LEGACY_COMMAND_PORT;
use sim_net::log::{Level, Log};
use sim_net::runner::{RunOptions, Runner};

use crate::args::{Command, RunArgs};

mod args;

/// Why the program stops.
#[derive(Debug)]
enum Error {
    /// The command line asks for something that does not exist. One line for the user.
    Usage(String),
    Read {
        path: PathBuf,
        error: std::io::Error,
    },
    /// A settings file with mistakes in it: all of them.
    Settings {
        path: PathBuf,
        problems: Vec<Problem>,
    },
    Run(sim_net::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Usage(message) => f.write_str(message),
            Error::Read { path, error } => write!(f, "cannot read {}: {error}", path.display()),
            Error::Settings { path, problems } => {
                write!(f, "{} has mistakes:", path.display())?;
                problems.iter().try_for_each(|problem| write!(f, "\n  {problem}"))
            }
            Error::Run(error) => error.fmt(f),
        }
    }
}

fn usage<T>(message: impl Into<String>) -> Result<T, Error> {
    Err(Error::Usage(message.into()))
}

fn main() -> ExitCode {
    let done =
        args::parse(std::env::args_os().skip(1)).map_err(Error::Usage).and_then(|command| match command {
            Command::Run(args) => run(&args),
            Command::Presets => {
                presets();
                Ok(())
            }
            Command::Help(text) => {
                print(text);
                Ok(())
            }
            Command::Version => {
                print(concat!("sim ", env!("CARGO_PKG_VERSION"), "\n"));
                Ok(())
            }
        });
    match done {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            // When stderr is gone, the exit code still says it.
            let _ = writeln!(std::io::stderr().lock(), "Error: {error}");
            ExitCode::from(if matches!(error, Error::Usage(_)) { 2 } else { 1 })
        }
    }
}

#[allow(clippy::print_stdout)] // what the user asked to see
fn print(text: &str) {
    print!("{text}");
}

fn write_log(level: Level, text: std::fmt::Arguments<'_>) {
    // Formatted first, because stderr is not buffered and would get the line in pieces.
    let line = format!("{level:>5} {text}\n");
    // When stderr is gone there is nowhere left to say so, and the simulation goes on.
    let _ = std::io::stderr().lock().write_all(line.as_bytes());
}

fn run(args: &RunArgs) -> Result<(), Error> {
    let log = Log { least: args.log_level.unwrap_or(Level::Info), write: write_log };

    let mut config = match &args.config {
        Some(path) => load_settings::<SimConfig>(path)?,
        None => SimConfig::default(),
    };

    // Flags override the file.
    let division = match args.division.as_deref() {
        None => Division::A,
        Some(d) => parse_division(d)?,
    };
    if let Some(n) = args.robots {
        if n > 16 {
            return usage("`--robots` takes a whole number from 0 to 16");
        }
        config.initial_robots_per_team = n;
    }
    if let Some(ms) = args.step_ms {
        if !(ms.is_finite() && ms > 0.0) {
            return usage("`--step-ms` takes a number of milliseconds above 0");
        }
        config.substep = ms / 1000.0;
    }
    if let Some(spec) = &args.realism {
        config.realism = load_realism(spec)?;
    }
    if let Some(name) = &args.ball_preset {
        let Some(ball) = BallParams::preset(name) else {
            return usage(format!("`{name}` is not a ball preset ({})", preset_names(BALL)));
        };
        config.ball = ball;
    }
    if let Some(name) = &args.robot_limits {
        let Some(limits) = RobotLimits::preset(name) else {
            return usage(format!("`{name}` is not a set of robot limits ({})", preset_names(LIMITS)));
        };
        config.blue_specs.limits = limits;
        config.yellow_specs.limits = limits;
    }
    if let Some(n) = args.cameras {
        if ![1, 2, 4].contains(&n) {
            return usage("`--cameras` takes 1, 2 or 4");
        }
        // An explicit rig in the config file would win over the count, so drop
        // it and let the auto-placement run.
        config.vision.cameras.clear();
        config.vision.default_camera_count = n;
    }
    if let Some(seed) = &args.seed {
        config.seed = parse_seed(seed)?;
    }

    let mode = args.mode.unwrap_or_default();
    let speed = args.speed.unwrap_or(1.0);
    if !(speed.is_finite() && speed >= 0.0) {
        return usage("`--speed` takes a number, 0 or more");
    }
    // `Duration` has no negative lengths.
    let Ok(max_duration) = args.duration.map(Duration::try_from_secs_f64).transpose() else {
        return usage("`--duration` takes a number of seconds, 0 or more");
    };

    let mut vision_addr = match &args.vision_addr {
        Some(a) => parse_addr(a)?,
        None => sim_net::default_vision_addr(),
    };
    if args.localhost {
        vision_addr.set_ip(std::net::IpAddr::from([127, 0, 0, 1]));
    }

    let ports = EndpointPorts {
        control: CONTROL_PORT,
        blue: BLUE_PORT,
        yellow: YELLOW_PORT,
        legacy: (!args.no_legacy_grsim).then_some(LEGACY_COMMAND_PORT),
        localhost: false,
    };

    let options =
        RunOptions { mode, speed, division, ports, vision_addr, truth: args.truth, max_duration, log };

    log.info(format_args!(
        "starting sim: division {division:?}, robots {}, substep {} ms, seed {}",
        config.initial_robots_per_team,
        config.substep * 1000.0,
        config.seed,
    ));

    Runner::run(config, options).map_err(Error::Run)
}

/// `(name, one-line description)` for every `--realism` preset.
const REALISM: &[(&str, &str)] = &[
    ("none", "no noise, no loss, no delay beyond the fixed 35 ms"),
    ("realistic", "DEFAULT: measured from ten 2026 games (vision.md §8)"),
    ("go26", "German Open 2026 venue: no `area`, many dribbler-LED false balls"),
    ("rc26", "RoboCup 2026 venue: `area` reported, 2-2.6 cm constant camera offset"),
    ("erforce_friendly", "ER-Force \"Friendly\" (alias friendly)"),
    ("erforce_realistic", "ER-Force \"Realistic\""),
    ("erforce_rc2021", "ER-Force \"RC2021\", glued dribbler (alias rc2021)"),
];

/// `(name, one-line description)` for every `--ball-preset`.
const BALL: &[(&str, &str)] = &[
    ("default", "pooled 2026 fit, speed-dependent rolling (alias measured)"),
    ("go26", "German Open 2026 carpet"),
    ("rc26", "RoboCup 2026 carpet"),
    ("erforce", "the constants ER-Force's simulator advertises"),
    ("tigers", "the constants TIGERs advertise"),
    ("grsim", "grSim's ball"),
];

/// `(name, one-line description)` for every `--robot-limits`.
const LIMITS: &[(&str, &str)] = &[
    ("default", "fitted from 2026 game logs (alias measured)"),
    ("tigers", "TIGERs Mannheim envelope"),
    ("erforce", "ER-Force envelope"),
    ("kiks", "KIKS envelope"),
    ("immortals", "Immortals envelope (GO26 logs)"),
    ("fast", "upper envelope seen in the logs"),
    ("grsim", "grSim's unconstrained defaults"),
];

fn preset_names(list: &[(&str, &str)]) -> String {
    let names: Vec<&str> = list.iter().map(|(n, _)| *n).collect();
    format!("known: {}", names.join(", "))
}

#[allow(clippy::print_stdout)] // part of what `presets` prints
fn print_preset_table(title: &str, flag: &str, list: &[(&str, &str)]) {
    println!("# {title} (`{flag}`):");
    let width = list.iter().map(|(n, _)| n.len()).max().unwrap_or(0);
    for (name, description) in list {
        println!("#   {name:<width$}  {description}");
    }
    println!("#");
}

#[allow(clippy::print_stdout)] // the TOML on stdout is the result of the command
fn presets() {
    let text = config::to_text(&SimConfig::default());
    println!("# sim default configuration (`sim presets`)");
    println!("# Save this to a file and pass it with `sim run --config <file>`.");
    println!("#");
    print_preset_table("Realism presets", "--realism", REALISM);
    print_preset_table("Ball presets", "--ball-preset", BALL);
    print_preset_table("Robot limit presets", "--robot-limits", LIMITS);
    println!("# Field presets (`--division`):");
    println!("#   a  12 x 9 m, division A");
    println!("#   b  9 x 6 m, division B");
    println!("#");
    println!("# Camera rigs (`--cameras`): 1 (centre), 2 (measured default), 4 (quadrants).");
    println!("# Every preset is also expressible in this file; the flags only swap");
    println!("# whole tables. Measurements and their evidence: docs/sim/calibration/.");
    println!();
    print!("{text}");
}

fn parse_division(s: &str) -> Result<Division, Error> {
    match s.to_ascii_lowercase().as_str() {
        "a" | "diva" | "div_a" => Ok(Division::A),
        "b" | "divb" | "div_b" => Ok(Division::B),
        other => usage(format!("`{other}` is not a division: `--division` takes a or b")),
    }
}

fn parse_seed(s: &str) -> Result<u64, Error> {
    if s.eq_ignore_ascii_case("random") {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0);
        // Cheap avalanche so nearby launch times give unrelated seeds.
        let mut x = nanos ^ 0x9E37_79B9_7F4A_7C15;
        x ^= x >> 30;
        x = x.wrapping_mul(0xBF58_476D_1CE4_E5B9);
        x ^= x >> 27;
        x = x.wrapping_mul(0x94D0_49BB_1331_11EB);
        x ^= x >> 31;
        return Ok(x);
    }
    s.parse().or_else(|_| usage(format!("`{s}` is not a seed: `--seed` takes a whole number or `random`")))
}

fn load_realism(spec: &str) -> Result<Realism, Error> {
    if let Some(preset) = Realism::preset(spec) {
        return Ok(preset);
    }
    let path = Path::new(spec);
    if !path.exists() {
        return usage(format!("`{spec}` is neither a realism preset ({}) nor a file", preset_names(REALISM)));
    }
    load_settings(path)
}

fn load_settings<T: Config + Default>(path: &Path) -> Result<T, Error> {
    let text = std::fs::read_to_string(path).map_err(|error| Error::Read { path: path.into(), error })?;
    parse_toml(path, &text)
}

/// The settings in `text`, or every problem in it. `path` is for the messages.
fn parse_toml<T: Config + Default>(path: &Path, text: &str) -> Result<T, Error> {
    let (settings, problems) = config::from_text::<T>(text);
    if problems.is_empty() { Ok(settings) } else { Err(Error::Settings { path: path.into(), problems }) }
}

fn parse_addr(s: &str) -> Result<SocketAddr, Error> {
    if let Ok(addr) = s.parse::<SocketAddr>() {
        return Ok(addr);
    }
    // A host name: the first address it has.
    match s.to_socket_addrs().map(|mut addrs| addrs.next()) {
        Ok(Some(addr)) => Ok(addr),
        Ok(None) => usage(format!("`{s}` has no address")),
        Err(error) => usage(format!("`{s}` is not an address: {error}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sim::params::{CameraPhase, DriveModel};

    /// Every name the `presets` command advertises must actually resolve, and
    /// every preset the core knows must be advertised.
    #[test]
    fn advertised_presets_all_resolve() {
        for (name, description) in REALISM {
            assert!(Realism::preset(name).is_some(), "realism preset {name}");
            assert!(!description.is_empty());
        }
        for (name, _) in BALL {
            assert!(BallParams::preset(name).is_some(), "ball preset {name}");
        }
        for (name, _) in LIMITS {
            assert!(RobotLimits::preset(name).is_some(), "limits preset {name}");
        }
        // Aliases resolve too but are not listed separately.
        for alias in ["friendly", "rc2021", "measured", "default"] {
            assert!(Realism::preset(alias).is_some(), "alias {alias}");
        }
        assert!(Realism::preset("nope").is_none());
        assert!(BallParams::preset("nope").is_none());
        assert!(RobotLimits::preset("nope").is_none());
    }

    #[test]
    fn realistic_is_the_default_realism() {
        assert_eq!(SimConfig::default().realism, Realism::realistic());
        assert_eq!(load_realism("realistic").unwrap(), Realism::realistic());
        assert!(load_realism("no-such-preset-or-file").is_err());
    }

    /// The measured 2026 rig: two cameras, 73.3 Hz.
    #[test]
    fn default_vision_config_is_the_measured_rig() {
        let v = SimConfig::default().vision;
        assert_eq!(v.default_camera_count, 2);
        assert!((v.frame_rate - 73.3).abs() < 1e-9);
        assert!(v.cameras.is_empty(), "auto-placed by default");
    }

    #[test]
    fn division_and_seed_parsing() {
        assert!(matches!(parse_division("A").unwrap(), Division::A));
        assert!(matches!(parse_division("div_b").unwrap(), Division::B));
        assert!(parse_division("c").is_err());
        assert_eq!(parse_seed("42").unwrap(), 42);
        assert!(parse_seed("random").is_ok());
        assert!(parse_seed("nope").is_err());
    }

    /// `config/example.toml` must stay loadable, and its documented vision and
    /// realism tables must still be the built-in defaults.
    #[test]
    fn example_config_matches_the_defaults() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("config/example.toml");
        let text = std::fs::read_to_string(&path).expect("read config/example.toml");
        let config: SimConfig = parse_toml(&path, &text).expect("parse config/example.toml");
        assert_eq!(config, SimConfig::default(), "drifted from the defaults");
    }

    #[test]
    fn printed_defaults_load_back() {
        let text = config::to_text(&SimConfig::default());
        let config: SimConfig =
            parse_toml(Path::new("sim.toml"), &text).expect("parse what `presets` prints");
        assert_eq!(config, SimConfig::default());
    }

    /// Every mistake is reported with the file, the line and the key.
    #[test]
    fn mistakes_in_a_config_file_are_reported() {
        let cases = [
            ("seed = 1\nwall_height = \"high\"", "line 2 column 15, `wall_height`: expected a finite number"),
            ("[ball]\nvelocity_gain = 1.0", "line 2 column 1, `ball.velocity_gain`: there is no such"),
            ("initial_robots_per_team = 17", "`initial_robots_per_team`: 17 is not within 0 to 16"),
            (
                "[blue_specs.drive]\nmodel = \"Wheels\"",
                "`blue_specs.drive.model`: expected one of \"wheels\"",
            ),
            ("[[vision.cameras]]\nid = 1", "line 1 column 1, `vision.cameras[0]`: `position` is missing"),
            ("vision.outages = [{ start = 1.0 }]", "`vision.outages[0]`: `duration` is missing"),
            ("seed = = 1", "line 1 column 8"),
        ];
        for (text, expected) in cases {
            let error = parse_toml::<SimConfig>(Path::new("my.toml"), text).expect_err(text).to_string();
            assert!(error.contains("my.toml") && error.contains(expected), "{text}: {error}");
        }
        let error = parse_toml::<Realism>(Path::new("r.toml"), "seed = 1\nvision_delay = true")
            .expect_err("two mistakes")
            .to_string();
        assert!(error.contains("`seed`") && error.contains("`vision_delay`"), "{error}");
    }

    /// The names and layouts in the file that the Rust types do not show.
    #[test]
    fn enums_cameras_and_outages_keep_their_toml_form() {
        let text = "[yellow_specs]\ninertia_z = 0.01\n[yellow_specs.drive]\nmodel = \"ideal\"\n\
            [vision]\ncamera_phase = \"free_running\"\nphase_offsets = [0, 0.001]\n\
            [[vision.cameras]]\nid = 3\nposition = [2.4, 0, 6.4]\n\
            [[vision.outages]]\nstart = 1.5\nduration = 3";
        let config: SimConfig = parse_toml(Path::new("sim.toml"), text).expect("valid");
        assert_eq!(config.yellow_specs.inertia_z, Some(0.01));
        assert_eq!(config.yellow_specs.drive.model, DriveModel::Ideal);
        assert_eq!(config.vision.camera_phase, CameraPhase::FreeRunning);
        assert_eq!(config.vision.phase_offsets.as_slice(), [0.0, 0.001]);
        let camera = config.vision.cameras[0];
        assert_eq!((camera.id, camera.position.to_array()), (3, [2.4, 0.0, 6.4]));
        assert_eq!((config.vision.outages[0].start, config.vision.outages[0].duration), (1.5, 3.0));

        let printed = config::to_text(&config);
        assert_eq!(parse_toml::<SimConfig>(Path::new("sim.toml"), &printed).expect("valid"), config);
    }
}
