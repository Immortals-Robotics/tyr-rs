//! The command line.

use std::ffi::OsString;
use std::path::PathBuf;
use std::str::FromStr;

use sim_net::log::Level;
use sim_net::runner::Mode;

pub(crate) const USAGE: &str = "\
Headless RoboCup SSL simulator speaking the standard simulation protocol

Usage: sim <command> [options]

  run       run the simulator
  presets   print the built-in defaults (field, robot specs, realism) as TOML
  help      show this text, or the one of the command after it

  --help, -h      show this text
  --version, -V   show the version

`sim <command> --help` lists the options of a command.
";

pub(crate) const RUN_USAGE: &str = "\
Run the simulator

Usage: sim run [options]

  --config <file>           TOML file with the settings; what it leaves out keeps its default
  --division <a|b>          field size (default: a)
  --robots <n>              robots per team at start, 0 to 16
  --mode <realtime|fast|sync>
                            stepping mode (default: realtime)
  --speed <x>               real-time scaling, 0 pauses the simulation (default: 1)
  --step-ms <ms>            physics substep in milliseconds
  --realism <preset|file>   none, realistic (the default: the pooled 2026 measurement), go26,
                            rc26 (the two venues it pools), erforce_friendly,
                            erforce_realistic, erforce_rc2021 (ER-Force's own values), or a
                            TOML file with the realism settings
  --ball-preset <name>      default, go26, rc26, erforce, tigers or grsim
  --robot-limits <name>     firmware movement limits of both teams: default, tigers, erforce,
                            kiks, immortals, fast or grsim
  --cameras <n>             cameras to place, 1, 2 or 4; replaces the cameras of the settings
                            file. Real division A rigs used 2
  --seed <n|random>         seed of the random numbers; `random` takes one from the clock
  --vision-addr <host:port> where vision goes (default: the league's multicast group)
  --localhost               send vision to 127.0.0.1 instead of the multicast group
  --truth                   also send the ground-truth tracker stream, on port 10010
  --no-legacy-grsim         do not listen for grSim's own packets on 20011
  --duration <seconds>      stop after this long (default: run until stopped)
  --log-level <level>       the least severe lines to print on stderr: error, warn, info or
                            debug (default: info)
  --help, -h                show this text

`sim presets` lists the presets.
";

pub(crate) const PRESETS_USAGE: &str = "\
Print the built-in defaults (field, robot specs, realism) as TOML

Usage: sim presets

  --help, -h   show this text
";

#[derive(Debug, PartialEq)]
pub(crate) enum Command {
    // Boxed: the options dwarf the other variants.
    Run(Box<RunArgs>),
    Presets,
    /// Print this text.
    Help(&'static str),
    Version,
}

/// The options of `run` as written. What they name (a preset, an address) is looked up later.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct RunArgs {
    pub config: Option<PathBuf>,
    pub division: Option<String>,
    pub robots: Option<u8>,
    pub mode: Option<Mode>,
    pub speed: Option<f64>,
    pub step_ms: Option<f64>,
    pub realism: Option<String>,
    pub ball_preset: Option<String>,
    pub robot_limits: Option<String>,
    pub cameras: Option<u32>,
    pub seed: Option<String>,
    pub vision_addr: Option<String>,
    pub localhost: bool,
    pub truth: bool,
    pub no_legacy_grsim: bool,
    pub duration: Option<f64>,
    pub log_level: Option<Level>,
}

/// The arguments after the program's name. The error is one line for the user.
pub(crate) fn parse(args: impl IntoIterator<Item = OsString>) -> Result<Command, String> {
    let mut words = Words { rest: args.into_iter() };
    let Some(command) = words.rest.next() else {
        return Err("no command given: use run, presets or help".to_owned());
    };
    match command.to_str() {
        Some("run") => run(words),
        Some("presets") => presets(words),
        Some("help") => Ok(Command::Help(match words.rest.next().as_ref().and_then(|word| word.to_str()) {
            Some("run") => RUN_USAGE,
            Some("presets") => PRESETS_USAGE,
            _ => USAGE,
        })),
        Some("-h" | "--help") => Ok(Command::Help(USAGE)),
        Some("-V" | "--version") => Ok(Command::Version),
        _ => Err(format!("unknown command `{}`: use run, presets or help", command.display())),
    }
}

fn run<I: Iterator<Item = OsString>>(mut words: Words<I>) -> Result<Command, String> {
    let mut args = RunArgs::default();
    while let Some(word) = words.rest.next() {
        let (name, inline) = option(&word)?;
        match name {
            "--config" => once(&mut args.config, name, PathBuf::from(words.value(name, inline)?))?,
            "--division" => once(&mut args.division, name, words.text(name, inline)?)?,
            "--robots" => {
                once(&mut args.robots, name, words.parsed(name, inline, "a whole number from 0 to 16")?)?;
            }
            "--mode" => once(&mut args.mode, name, words.parsed(name, inline, "realtime, fast or sync")?)?,
            "--speed" => once(&mut args.speed, name, words.parsed(name, inline, "a number")?)?,
            "--step-ms" => once(&mut args.step_ms, name, words.parsed(name, inline, "a number")?)?,
            "--realism" => once(&mut args.realism, name, words.text(name, inline)?)?,
            "--ball-preset" => once(&mut args.ball_preset, name, words.text(name, inline)?)?,
            "--robot-limits" => once(&mut args.robot_limits, name, words.text(name, inline)?)?,
            "--cameras" => once(&mut args.cameras, name, words.parsed(name, inline, "1, 2 or 4")?)?,
            "--seed" => once(&mut args.seed, name, words.text(name, inline)?)?,
            "--vision-addr" => once(&mut args.vision_addr, name, words.text(name, inline)?)?,
            "--localhost" => args.localhost = flag(name, inline)?,
            "--truth" => args.truth = flag(name, inline)?,
            "--no-legacy-grsim" => args.no_legacy_grsim = flag(name, inline)?,
            "--duration" => once(&mut args.duration, name, words.parsed(name, inline, "a number")?)?,
            "--log-level" => once(&mut args.log_level, name, level(&words.text(name, inline)?)?)?,
            "-h" | "--help" => return Ok(Command::Help(RUN_USAGE)),
            _ => return Err(format!("unknown option `{name}`, try `sim run --help`")),
        }
    }
    Ok(Command::Run(Box::new(args)))
}

fn presets<I: Iterator<Item = OsString>>(mut words: Words<I>) -> Result<Command, String> {
    while let Some(word) = words.rest.next() {
        let (name, inline) = option(&word)?;
        match name {
            // As in `run`, and without effect: this command logs nothing.
            "--log-level" => drop(level(&words.text(name, inline)?)?),
            "-h" | "--help" => return Ok(Command::Help(PRESETS_USAGE)),
            _ => return Err(format!("unknown option `{name}`, try `sim presets --help`")),
        }
    }
    Ok(Command::Presets)
}

/// `trace` is from when the log had such a level, and is the same as `debug`.
fn level(text: &str) -> Result<Level, String> {
    match text.to_ascii_lowercase().as_str() {
        "error" => Ok(Level::Error),
        "warn" => Ok(Level::Warn),
        "info" => Ok(Level::Info),
        "debug" | "trace" => Ok(Level::Debug),
        _ => Err(format!("`{text}` is not a value for `--log-level`: it takes error, warn, info or debug")),
    }
}

/// An option as written: its name, and its value when that came as `--name=value`.
fn option(word: &OsString) -> Result<(&str, Option<&str>), String> {
    let Some(text) = word.to_str() else {
        return Err(format!("unexpected argument `{}`", word.display()));
    };
    Ok(match text.split_once('=') {
        Some((name, value)) if name.starts_with("--") => (name, Some(value)),
        _ => (text, None),
    })
}

/// A switch that was given. It takes no value.
fn flag(name: &str, inline: Option<&str>) -> Result<bool, String> {
    match inline {
        None => Ok(true),
        Some(_) => Err(format!("`{name}` takes no value")),
    }
}

fn once<T>(slot: &mut Option<T>, name: &str, value: T) -> Result<(), String> {
    match slot.replace(value) {
        None => Ok(()),
        Some(_) => Err(format!("`{name}` is given twice")),
    }
}

struct Words<I> {
    rest: I,
}

impl<I: Iterator<Item = OsString>> Words<I> {
    /// The value of an option: what followed its `=`, or the next word. A path need not be
    /// Unicode, so this is what `--config` takes.
    fn value(&mut self, name: &str, inline: Option<&str>) -> Result<OsString, String> {
        match inline {
            Some(value) => Ok(value.into()),
            None => self.rest.next().ok_or_else(|| format!("`{name}` needs a value")),
        }
    }

    fn text(&mut self, name: &str, inline: Option<&str>) -> Result<String, String> {
        let value = self.value(name, inline)?;
        value.into_string().map_err(|value| format!("`{}` is not a value for `{name}`", value.display()))
    }

    fn parsed<T: FromStr>(&mut self, name: &str, inline: Option<&str>, takes: &str) -> Result<T, String> {
        let text = self.text(name, inline)?;
        text.parse().map_err(|_| format!("`{text}` is not a value for `{name}`: it takes {takes}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(words: &[&str]) -> Result<Command, String> {
        super::parse(words.iter().map(OsString::from))
    }

    fn run(words: &[&str]) -> Result<RunArgs, String> {
        match parse(words)? {
            Command::Run(args) => Ok(*args),
            other => panic!("not a run: {other:?}"),
        }
    }

    #[test]
    fn commands() {
        assert_eq!(parse(&["presets"]), Ok(Command::Presets));
        assert_eq!(parse(&["presets", "--log-level", "debug"]), Ok(Command::Presets));
        assert_eq!(run(&["run"]), Ok(RunArgs::default()));
        assert_eq!(parse(&["--version"]), Ok(Command::Version));
        for help in [&["--help"][..], &["-h"], &["help"], &["help", "nonsense"]] {
            assert_eq!(parse(help), Ok(Command::Help(USAGE)));
        }
        for help in [&["run", "--help"][..], &["run", "--truth", "-h"], &["help", "run"]] {
            assert_eq!(parse(help), Ok(Command::Help(RUN_USAGE)));
        }
        assert_eq!(parse(&["presets", "-h"]), Ok(Command::Help(PRESETS_USAGE)));
        assert!(parse(&[]).unwrap_err().contains("no command"));
        assert!(parse(&["walk"]).unwrap_err().contains("`walk`"));
    }

    #[test]
    fn every_option_of_run() {
        let words = [
            "run",
            "--config",
            "my.toml",
            "--division=b",
            "--robots",
            "6",
            "--mode",
            "fast",
            "--speed=2.5",
            "--step-ms",
            "0.5",
            "--realism",
            "none",
            "--ball-preset",
            "grsim",
            "--robot-limits",
            "immortals",
            "--cameras",
            "4",
            "--seed",
            "random",
            "--vision-addr",
            "127.0.0.1:10020",
            "--localhost",
            "--truth",
            "--no-legacy-grsim",
            "--duration",
            "30",
            "--log-level",
            "TRACE",
        ];
        let text = |text: &str| Some(text.to_owned());
        let expected = RunArgs {
            config: Some("my.toml".into()),
            division: text("b"),
            robots: Some(6),
            mode: Some(Mode::Fast),
            speed: Some(2.5),
            step_ms: Some(0.5),
            realism: text("none"),
            ball_preset: text("grsim"),
            robot_limits: text("immortals"),
            cameras: Some(4),
            seed: text("random"),
            vision_addr: text("127.0.0.1:10020"),
            localhost: true,
            truth: true,
            no_legacy_grsim: true,
            duration: Some(30.0),
            log_level: Some(Level::Debug),
        };
        assert_eq!(run(&words), Ok(expected));
        for option in
            words.iter().filter_map(|word| word.split('=').next().filter(|name| name.starts_with("--")))
        {
            assert!(RUN_USAGE.contains(&format!("  {option} ")), "{option} is not in the usage text");
        }
    }

    #[test]
    fn mistakes() {
        let cases = [
            (&["run", "--bogus"][..], "unknown option `--bogus`"),
            (&["run", "extra"], "unknown option `extra`"),
            (&["run", "--robots"], "`--robots` needs a value"),
            (&["run", "--robots", "x"], "`x` is not a value for `--robots`: it takes a whole number"),
            (&["run", "--robots", "300"], "`300` is not a value for `--robots`"),
            (
                &["run", "--mode", "slow"],
                "`slow` is not a value for `--mode`: it takes realtime, fast or sync",
            ),
            (&["run", "--cameras=two"], "`two` is not a value for `--cameras`"),
            (&["run", "--truth=yes"], "`--truth` takes no value"),
            (&["run", "--seed", "1", "--seed", "2"], "`--seed` is given twice"),
            (&["run", "--log-level", "sim_net=debug"], "`sim_net=debug` is not a value for `--log-level`"),
            (&["presets", "--log-level", "loud"], "`loud` is not a value"),
            (&["presets", "--truth"], "unknown option `--truth`"),
        ];
        for (words, expected) in cases {
            let error = parse(words).expect_err(expected);
            assert!(error.contains(expected), "{words:?}: {error}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_path_need_not_be_unicode() {
        use std::os::unix::ffi::OsStringExt as _;
        let path = OsString::from_vec(vec![b'/', 0xff, b'.', b't']);
        let words = [OsString::from("run"), OsString::from("--config"), path.clone()];
        let Ok(Command::Run(args)) = super::parse(words) else { panic!("a run") };
        assert_eq!(args.config, Some(PathBuf::from(path.clone())));
        // Anything else is text.
        let words = [OsString::from("run"), OsString::from("--seed"), path];
        assert!(super::parse(words).is_err());
    }
}
