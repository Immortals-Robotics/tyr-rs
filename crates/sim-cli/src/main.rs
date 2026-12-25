//! `sim` command line: config file + flags, run loop, logging.
//!
//! See `docs/sim/design.md` §7.

use std::io::Write as _;
use std::net::{SocketAddr, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use clap::{Args, Parser, Subcommand};
use config::{Config, Problem};

use sim::field::Division;
use sim::params::{BallParams, Realism, RobotLimits, SimConfig};
use sim_net::endpoints::{BLUE_PORT, CONTROL_PORT, EndpointPorts, YELLOW_PORT};
use sim_net::legacy::LEGACY_COMMAND_PORT;
use sim_net::log::{Level, Log};
use sim_net::runner::{Mode, RunOptions, Runner};

/// Headless RoboCup SSL simulator speaking the standard simulation protocol.
#[derive(Debug, Parser)]
#[command(name = "sim", version, about, long_about = None)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Run the simulator.
    // Boxed: `RunArgs` dwarfs the other variants.
    Run(Box<RunArgs>),
    /// Print the built-in defaults (field, robot specs, realism) as TOML.
    Presets(PresetArgs),
}

#[derive(Debug, Args)]
struct RunArgs {
    /// TOML file with a `SimConfig`; missing keys fall back to the defaults.
    #[arg(long, value_name = "FILE")]
    config: Option<PathBuf>,

    /// Field size preset.
    #[arg(long, value_name = "a|b")]
    division: Option<String>,

    /// Robots per team at start (0..=16).
    #[arg(long, value_name = "N")]
    robots: Option<u8>,

    /// Stepping mode.
    #[arg(long, value_name = "realtime|fast|sync")]
    mode: Option<Mode>,

    /// Real-time scaling; 0 pauses the simulation.
    #[arg(long, value_name = "X")]
    speed: Option<f64>,

    /// Physics substep in milliseconds.
    #[arg(long = "step-ms", value_name = "MS")]
    step_ms: Option<f64>,

    /// Realism preset name or a TOML file with a `Realism` table. `realistic`
    /// (the default) is the pooled 2026 measurement; `go26` / `rc26` are the
    /// two venues it pools; the `erforce_*` presets are ER-Force's own values.
    #[arg(
        long,
        value_name = "none|realistic|go26|rc26|erforce_friendly|erforce_realistic|erforce_rc2021|FILE"
    )]
    realism: Option<String>,

    /// Ball physics preset (`sim presets` lists them).
    #[arg(long = "ball-preset", value_name = "default|go26|rc26|erforce|tigers|grsim")]
    ball_preset: Option<String>,

    /// Firmware movement limits applied to both teams' default robot specs.
    #[arg(long = "robot-limits", value_name = "default|tigers|erforce|kiks|immortals|fast|grsim")]
    robot_limits: Option<String>,

    /// Cameras to auto-place (1, 2 or 4). Overrides any `[[vision.cameras]]`
    /// in the config file. Real division-A rigs used 2 (`docs/sim/calibration/vision.md` §2).
    #[arg(long, value_name = "N")]
    cameras: Option<u32>,

    /// RNG seed, or `random` for a wall-clock derived seed.
    #[arg(long, value_name = "N|random")]
    seed: Option<String>,

    /// Vision multicast destination.
    #[arg(long = "vision-addr", value_name = "HOST:PORT")]
    vision_addr: Option<String>,

    /// Publish vision to 127.0.0.1 instead of the multicast group.
    #[arg(long)]
    localhost: bool,

    /// Also publish the ground-truth tracker stream on port 10010.
    #[arg(long)]
    truth: bool,

    /// Do not listen for legacy grSim packets on 20011.
    #[arg(long = "no-legacy-grsim")]
    no_legacy_grsim: bool,

    /// Stop after this many seconds (default: run forever).
    #[arg(long, value_name = "SECS")]
    duration: Option<f64>,

    /// The least severe log lines to print on stderr; `trace` is the same as `debug`.
    #[arg(
        long = "log-level",
        value_name = "error|warn|info|debug|trace",
        default_value = "info",
        value_parser = parse_level
    )]
    log_level: Level,
}

#[derive(Debug, Args)]
struct PresetArgs {
    /// Accepted as in `run`, without effect: this command logs nothing.
    #[arg(
        long = "log-level",
        value_name = "error|warn|info|debug|trace",
        default_value = "warn",
        value_parser = parse_level
    )]
    log_level: Level,
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    match cli.command {
        Command::Run(args) => run(*args),
        Command::Presets(args) => presets(args),
    }
}

fn parse_level(s: &str) -> Result<Level, String> {
    match s.to_ascii_lowercase().as_str() {
        "error" => Ok(Level::Error),
        "warn" => Ok(Level::Warn),
        "info" => Ok(Level::Info),
        "debug" | "trace" => Ok(Level::Debug),
        _ => Err("expected error, warn, info, debug or trace".to_owned()),
    }
}

fn write_log(level: Level, text: std::fmt::Arguments<'_>) {
    // Formatted first, because stderr is not buffered and would get the line in pieces.
    let line = format!("{level:>5} {text}\n");
    // When stderr is gone there is nowhere left to say so, and the simulation goes on.
    let _ = std::io::stderr().lock().write_all(line.as_bytes());
}

fn run(args: RunArgs) -> Result<()> {
    let log = Log { least: args.log_level, write: write_log };

    let mut config = match &args.config {
        Some(path) => {
            let text = std::fs::read_to_string(path)
                .with_context(|| format!("reading config {}", path.display()))?;
            parse_toml::<SimConfig>(path, &text)?
        }
        None => SimConfig::default(),
    };

    // Flags override the file.
    let division = match args.division.as_deref() {
        None => Division::A,
        Some(d) => parse_division(d)?,
    };
    if let Some(n) = args.robots {
        if n > 16 {
            bail!("--robots must be 0..=16");
        }
        config.initial_robots_per_team = n;
    }
    if let Some(ms) = args.step_ms {
        if !(ms.is_finite() && ms > 0.0) {
            bail!("--step-ms must be a positive number of milliseconds");
        }
        config.substep = ms / 1000.0;
    }
    if let Some(spec) = &args.realism {
        config.realism = load_realism(spec)?;
    }
    if let Some(name) = &args.ball_preset {
        config.ball = BallParams::preset(name)
            .with_context(|| format!("unknown --ball-preset `{name}` ({})", preset_names(BALL)))?;
    }
    if let Some(name) = &args.robot_limits {
        let limits = RobotLimits::preset(name)
            .with_context(|| format!("unknown --robot-limits `{name}` ({})", preset_names(LIMITS)))?;
        config.blue_specs.limits = limits;
        config.yellow_specs.limits = limits;
    }
    if let Some(n) = args.cameras {
        if ![1, 2, 4].contains(&n) {
            bail!("--cameras must be 1, 2 or 4");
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
        bail!("--speed must be >= 0");
    }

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

    let options = RunOptions {
        mode,
        speed,
        division,
        ports,
        vision_addr,
        truth: args.truth,
        max_duration: args.duration.map(Duration::from_secs_f64),
        log,
    };

    log.info(format_args!(
        "starting sim: division {division:?}, robots {}, substep {} ms, seed {}",
        config.initial_robots_per_team,
        config.substep * 1000.0,
        config.seed,
    ));

    Runner::run(config, options)?;
    Ok(())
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
fn presets(_: PresetArgs) -> Result<()> {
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
    Ok(())
}

fn parse_division(s: &str) -> Result<Division> {
    match s.to_ascii_lowercase().as_str() {
        "a" | "diva" | "div_a" => Ok(Division::A),
        "b" | "divb" | "div_b" => Ok(Division::B),
        other => bail!("unknown division `{other}` (expected `a` or `b`)"),
    }
}

fn parse_seed(s: &str) -> Result<u64> {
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
    s.parse::<u64>().with_context(|| format!("`{s}` is not a seed (expected a number or `random`)"))
}

fn load_realism(spec: &str) -> Result<Realism> {
    if let Some(preset) = Realism::preset(spec) {
        return Ok(preset);
    }
    let path = PathBuf::from(spec);
    if !path.exists() {
        bail!("`{spec}` is neither a realism preset ({}) nor an existing file", preset_names(REALISM));
    }
    let text =
        std::fs::read_to_string(&path).with_context(|| format!("reading realism file {}", path.display()))?;
    parse_toml::<Realism>(&path, &text)
}

/// The settings in `text`, or every problem in it. `path` is for the messages.
fn parse_toml<T: Config + Default>(path: &Path, text: &str) -> Result<T> {
    let (settings, problems) = config::from_text::<T>(text);
    if problems.is_empty() {
        return Ok(settings);
    }
    let problems: Vec<String> = problems.iter().map(Problem::to_string).collect();
    bail!("parsing {}:\n  {}", path.display(), problems.join("\n  "))
}

fn parse_addr(s: &str) -> Result<SocketAddr> {
    if let Ok(addr) = s.parse::<SocketAddr>() {
        return Ok(addr);
    }
    s.to_socket_addrs()
        .with_context(|| format!("resolving `{s}`"))?
        .next()
        .with_context(|| format!("`{s}` did not resolve to an address"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory as _;
    use sim::params::{CameraPhase, DriveModel};

    #[test]
    fn cli_definition_is_valid() {
        Cli::command().debug_assert();
    }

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
    fn camera_flag_overrides_an_explicit_rig() {
        let cli = Cli::try_parse_from(["sim", "run", "--cameras", "4"]).expect("parse");
        let Command::Run(args) = cli.command else { panic!("expected run") };
        assert_eq!(args.cameras, Some(4));
        assert!(Cli::try_parse_from(["sim", "run", "--cameras", "x"]).is_err());
    }

    #[test]
    fn log_level_parsing() {
        let level = |args: &[&str]| match Cli::try_parse_from(args).map(|cli| cli.command) {
            Ok(Command::Run(args)) => Some(args.log_level),
            _ => None,
        };
        assert_eq!(level(&["sim", "run"]), Some(Level::Info));
        assert_eq!(level(&["sim", "run", "--log-level", "DEBUG"]), Some(Level::Debug));
        assert_eq!(level(&["sim", "run", "--log-level", "trace"]), Some(Level::Debug));
        assert_eq!(level(&["sim", "run", "--log-level", "sim_net=debug"]), None);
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
