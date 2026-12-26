//! The command line.

use std::ffi::{OsStr, OsString};
use std::fmt;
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
  --loopback                send multicast over the loopback interface alone, so that it does
                            not leave this machine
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
    pub localhost: Option<()>,
    pub loopback: Option<()>,
    pub truth: Option<()>,
    pub no_legacy_grsim: Option<()>,
    pub duration: Option<f64>,
    pub log_level: Option<Level>,
}

/// A mistake on the command line.
#[derive(Debug, PartialEq)]
pub(crate) enum Error {
    NoCommand,
    UnknownCommand(String),
    UnknownOption(String),
    /// A word that is no option, where none is expected.
    ExtraArgument(String),
    MissingValue(String),
    /// A value for a switch.
    ExtraValue(String),
    Twice(String),
    BadValue {
        option: &'static str,
        value: String,
        /// What the option takes, to end the sentence "it takes ...".
        takes: String,
    },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::NoCommand => f.write_str("no command given: use run, presets or help"),
            Error::UnknownCommand(command) => {
                write!(f, "unknown command `{command}`: use run, presets or help")
            }
            Error::UnknownOption(option) => write!(f, "unknown option `{option}`, try `--help`"),
            Error::ExtraArgument(argument) => write!(f, "unexpected argument `{argument}`"),
            Error::MissingValue(option) => write!(f, "`{option}` needs a value"),
            Error::ExtraValue(option) => write!(f, "`{option}` takes no value"),
            Error::Twice(option) => write!(f, "`{option}` is given twice"),
            Error::BadValue { option, value, takes } => {
                write!(f, "`{value}` is not a value for `{option}`: it takes {takes}")
            }
        }
    }
}

/// The arguments after the program's name.
pub(crate) fn parse(args: impl IntoIterator<Item = OsString>) -> Result<Command, Error> {
    let mut args = args.into_iter();
    let command = args.next().ok_or(Error::NoCommand)?;
    match command.to_str() {
        Some("run") => run(&mut args),
        Some("presets") => presets(&mut args),
        Some("help") => match args.next() {
            None => Ok(Command::Help(USAGE)),
            Some(command) => match command.to_str() {
                Some("run") => Ok(Command::Help(RUN_USAGE)),
                Some("presets") => Ok(Command::Help(PRESETS_USAGE)),
                _ => Err(Error::UnknownCommand(lossy(&command))),
            },
        },
        Some("-h" | "--help") => Ok(Command::Help(USAGE)),
        Some("-V" | "--version") => Ok(Command::Version),
        _ => Err(Error::UnknownCommand(lossy(&command))),
    }
}

fn run(words: &mut impl Iterator<Item = OsString>) -> Result<Command, Error> {
    let mut args = RunArgs::default();
    while let Some(word) = words.next() {
        let (name, inline) = option(&word)?;
        match name {
            "--config" => once(&mut args.config, name, PathBuf::from(value(words, name, inline)?))?,
            "--division" => once(&mut args.division, name, text(words, name, inline)?)?,
            "--robots" => {
                let robots = parsed(words, "--robots", inline, "a whole number from 0 to 16")?;
                once(&mut args.robots, name, robots)?;
            }
            "--mode" => {
                once(&mut args.mode, name, parsed(words, "--mode", inline, "realtime, fast or sync")?)?
            }
            "--speed" => once(&mut args.speed, name, parsed(words, "--speed", inline, "a number")?)?,
            "--step-ms" => once(&mut args.step_ms, name, parsed(words, "--step-ms", inline, "a number")?)?,
            "--realism" => once(&mut args.realism, name, text(words, name, inline)?)?,
            "--ball-preset" => once(&mut args.ball_preset, name, text(words, name, inline)?)?,
            "--robot-limits" => once(&mut args.robot_limits, name, text(words, name, inline)?)?,
            "--cameras" => once(&mut args.cameras, name, parsed(words, "--cameras", inline, "1, 2 or 4")?)?,
            "--seed" => once(&mut args.seed, name, text(words, name, inline)?)?,
            "--vision-addr" => once(&mut args.vision_addr, name, text(words, name, inline)?)?,
            "--localhost" => once(&mut args.localhost, name, switch(name, inline)?)?,
            "--loopback" => once(&mut args.loopback, name, switch(name, inline)?)?,
            "--truth" => once(&mut args.truth, name, switch(name, inline)?)?,
            "--no-legacy-grsim" => once(&mut args.no_legacy_grsim, name, switch(name, inline)?)?,
            "--duration" => once(&mut args.duration, name, parsed(words, "--duration", inline, "a number")?)?,
            "--log-level" => once(&mut args.log_level, name, level(&text(words, name, inline)?)?)?,
            "-h" | "--help" => return Ok(Command::Help(RUN_USAGE)),
            _ => return Err(unknown(&word)),
        }
    }
    Ok(Command::Run(Box::new(args)))
}

fn presets(words: &mut impl Iterator<Item = OsString>) -> Result<Command, Error> {
    match words.next() {
        None => Ok(Command::Presets),
        Some(word) => match option(&word)?.0 {
            "-h" | "--help" => Ok(Command::Help(PRESETS_USAGE)),
            _ => Err(unknown(&word)),
        },
    }
}

/// `trace` is accepted as another name for `debug`.
fn level(text: &str) -> Result<Level, Error> {
    match text.to_ascii_lowercase().as_str() {
        "error" => Ok(Level::Error),
        "warn" => Ok(Level::Warn),
        "info" => Ok(Level::Info),
        "debug" | "trace" => Ok(Level::Debug),
        _ => Err(Error::BadValue {
            option: "--log-level",
            value: text.into(),
            takes: "error, warn, info or debug".into(),
        }),
    }
}

/// A word as an option: its name, and its value when that came as `--name=value`.
///
/// Every option is ASCII, so a word that is not Unicode is none. A path that is not Unicode
/// has to follow `--config` as a word of its own: std has no safe way to split an `OsString`.
fn option(word: &OsStr) -> Result<(&str, Option<&str>), Error> {
    let text = word.to_str().ok_or_else(|| unknown(word))?;
    Ok(match text.split_once('=') {
        Some((name, value)) if is_option(word) => (name, Some(value)),
        _ => (text, None),
    })
}

fn is_option(word: &OsStr) -> bool {
    word.len() > 1 && word.as_encoded_bytes().starts_with(b"-")
}

fn unknown(word: &OsStr) -> Error {
    if is_option(word) { Error::UnknownOption(lossy(word)) } else { Error::ExtraArgument(lossy(word)) }
}

fn lossy(word: &OsStr) -> String {
    word.to_string_lossy().into_owned()
}

fn switch(name: &str, inline: Option<&str>) -> Result<(), Error> {
    if inline.is_some() { Err(Error::ExtraValue(name.into())) } else { Ok(()) }
}

fn once<T>(slot: &mut Option<T>, name: &str, value: T) -> Result<(), Error> {
    if slot.replace(value).is_some() { Err(Error::Twice(name.into())) } else { Ok(()) }
}

/// The value of an option: what followed its `=`, or the next word unless that looks like an
/// option, which is a forgotten value.
fn value(
    words: &mut impl Iterator<Item = OsString>,
    name: &str,
    inline: Option<&str>,
) -> Result<OsString, Error> {
    match inline {
        Some(value) => Ok(value.into()),
        None => {
            words.next().filter(|value| !is_option(value)).ok_or_else(|| Error::MissingValue(name.into()))
        }
    }
}

/// A value that is not a path, and so has to be Unicode.
fn text(
    words: &mut impl Iterator<Item = OsString>,
    name: &str,
    inline: Option<&str>,
) -> Result<String, Error> {
    let value = value(words, name, inline)?;
    value.into_string().map_err(|value| unknown(&value))
}

fn parsed<T: FromStr>(
    words: &mut impl Iterator<Item = OsString>,
    option: &'static str,
    inline: Option<&str>,
    takes: &str,
) -> Result<T, Error> {
    let value = text(words, option, inline)?;
    value.parse().map_err(|_| Error::BadValue { option, value, takes: takes.into() })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(words: &[&str]) -> Result<Command, Error> {
        super::parse(words.iter().map(OsString::from))
    }

    fn run(words: &[&str]) -> Result<RunArgs, Error> {
        match parse(words)? {
            Command::Run(args) => Ok(*args),
            other => panic!("not a run: {other:?}"),
        }
    }

    #[test]
    fn commands() {
        assert_eq!(parse(&["presets"]), Ok(Command::Presets));
        assert_eq!(run(&["run"]), Ok(RunArgs::default()));
        assert_eq!(parse(&["--version"]), Ok(Command::Version));
        for help in [&["--help"][..], &["-h"], &["help"]] {
            assert_eq!(parse(help), Ok(Command::Help(USAGE)));
        }
        for help in [&["run", "--help"][..], &["run", "--truth", "-h"], &["help", "run"]] {
            assert_eq!(parse(help), Ok(Command::Help(RUN_USAGE)));
        }
        for help in [&["presets", "-h"][..], &["help", "presets"]] {
            assert_eq!(parse(help), Ok(Command::Help(PRESETS_USAGE)));
        }
        assert_eq!(parse(&[]), Err(Error::NoCommand));
        assert_eq!(parse(&["walk"]), Err(Error::UnknownCommand("walk".into())));
        assert_eq!(parse(&["help", "walk"]), Err(Error::UnknownCommand("walk".into())));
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
            "--loopback",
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
            localhost: Some(()),
            loopback: Some(()),
            truth: Some(()),
            no_legacy_grsim: Some(()),
            duration: Some(30.0),
            log_level: Some(Level::Debug),
        };
        assert_eq!(run(&words), Ok(expected));
        let options =
            words.iter().filter_map(|word| word.split('=').next().filter(|name| name.starts_with("--")));
        assert_eq!(options.clone().count(), 18);
        for option in options {
            assert!(RUN_USAGE.contains(&format!("  {option} ")), "{option} is not in the usage text");
        }
    }

    #[test]
    fn mistakes() {
        let bad = |option, value: &str, takes: &str| Error::BadValue {
            option,
            value: value.into(),
            takes: takes.into(),
        };
        let cases = [
            (&["run", "--bogus"][..], Error::UnknownOption("--bogus".into())),
            (&["run", "--bogus=1"], Error::UnknownOption("--bogus=1".into())),
            (&["run", "extra"], Error::ExtraArgument("extra".into())),
            (&["run", "--robots"], Error::MissingValue("--robots".into())),
            // A value that looks like an option is a forgotten value.
            (&["run", "--config", "--truth"], Error::MissingValue("--config".into())),
            (&["run", "--robots", "x"], bad("--robots", "x", "a whole number from 0 to 16")),
            (&["run", "--robots", "300"], bad("--robots", "300", "a whole number from 0 to 16")),
            (&["run", "--mode", "slow"], bad("--mode", "slow", "realtime, fast or sync")),
            (&["run", "--cameras=two"], bad("--cameras", "two", "1, 2 or 4")),
            (&["run", "--truth=yes"], Error::ExtraValue("--truth".into())),
            (&["run", "--truth", "--truth"], Error::Twice("--truth".into())),
            (&["run", "--seed", "1", "--seed=2"], Error::Twice("--seed".into())),
            (
                &["run", "--log-level", "sim_net=debug"],
                bad("--log-level", "sim_net=debug", "error, warn, info or debug"),
            ),
            (&["presets", "--truth"], Error::UnknownOption("--truth".into())),
            (&["presets", "more"], Error::ExtraArgument("more".into())),
        ];
        for (words, expected) in cases {
            assert_eq!(parse(words), Err(expected), "{words:?}");
        }
        let error = bad("--mode", "slow", "realtime, fast or sync").to_string();
        assert_eq!(error, "`slow` is not a value for `--mode`: it takes realtime, fast or sync");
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
