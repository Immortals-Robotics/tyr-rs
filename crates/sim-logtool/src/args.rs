//! The command line.

use std::ffi::{OsStr, OsString};
use std::fmt;
use std::path::PathBuf;

use crate::{dynamics, vision};

const USAGE: &str = "\
SSL game log analysis for simulator calibration

Usage: sim-logtool <command> [options] [files]

  inventory  print record counts, duration, cameras and frame rates
  vision     vision imperfection statistics (noise, dropouts, latency, cameras, spurious balls)
  dynamics   ball and robot dynamics fitting (rolling, chips, kicks, collisions, robot accelerations)
  help       show this text, or the one of the command after it

`sim-logtool <command> --help` lists the options of a command.
";

const INVENTORY_USAGE: &str = "\
Print record counts, duration, cameras and frame rates

Usage: sim-logtool inventory [options] [files]

  files              log files (`.log` or `.log.gz`)
  --limit <number>   stop after this many records, 0 for the whole file (default: 0)
  --help, -h         show this text
";

const VISION_USAGE: &str = "\
Vision imperfection statistics (noise, dropouts, latency, cameras, spurious balls)

Usage: sim-logtool vision [options] <files>

  files              log files (`.log` or `.log.gz`)
  --out <file>       write the JSON report here (default: only the summary on stdout)
  --help, -h         show this text
";

const DYNAMICS_USAGE: &str = "\
Ball and robot dynamics fitting (rolling, chips, kicks, collisions, robot accelerations)

Usage: sim-logtool dynamics [options] [files]

  files              log files (`.log` or `.log.gz`)
  --out <file>       write the JSON report here (default: only the summary on stdout)
  --source <text>    prefer the tracker source whose name contains this (default: the one with
                     kick events)
  --probe            only print what data each log holds
  --verbose          print diagnostics for every episode
  --help, -h         show this text
";

#[derive(Debug, PartialEq)]
pub(crate) enum Command {
    Inventory {
        files: Vec<PathBuf>,
        /// Stop after this many records, 0 for the whole file.
        limit: u64,
    },
    Vision(vision::Args),
    Dynamics(dynamics::Args),
    /// Show this text.
    Help(&'static str),
}

#[derive(Debug, PartialEq)]
pub(crate) enum Error {
    NoCommand,
    UnknownCommand(String),
    UnknownOption(String),
    MissingValue(&'static str),
    /// A value for an option that takes none.
    ExtraValue(&'static str),
    BadValue {
        option: &'static str,
        value: String,
        expected: &'static str,
    },
    GivenTwice(&'static str),
    EmptyFileName,
    ExtraArgument(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoCommand => write!(f, "no command given\n\n{}", USAGE.trim_end()),
            Self::UnknownCommand(name) => {
                write!(f, "unknown command `{name}`: use inventory, vision, dynamics or help")
            }
            Self::UnknownOption(option) => write!(f, "unknown option `{option}`, try `--help`"),
            Self::MissingValue(option) => write!(f, "`{option}` needs a value"),
            Self::ExtraValue(option) => write!(f, "`{option}` takes no value"),
            Self::BadValue { option, value, expected } => {
                write!(f, "`{value}` is not a value for `{option}`: it takes {expected}")
            }
            Self::GivenTwice(option) => write!(f, "`{option}` is given twice"),
            Self::EmptyFileName => write!(f, "a file name is empty"),
            Self::ExtraArgument(argument) => write!(f, "unexpected argument `{argument}`"),
        }
    }
}

/// Reads the arguments after the program's name.
pub(crate) fn parse(args: impl IntoIterator<Item = OsString>) -> Result<Command, Error> {
    let mut args = args.into_iter();
    let command = args.next().ok_or(Error::NoCommand)?;
    match command.to_str() {
        Some("inventory") => inventory(Words::new(args)),
        Some("vision") => vision(Words::new(args)),
        Some("dynamics") => dynamics(Words::new(args)),
        Some("help") => help(args),
        Some("--help" | "-h") => Ok(Command::Help(USAGE)),
        _ if is_option(&command) => Err(Error::UnknownOption(lossy(&command))),
        _ => Err(Error::UnknownCommand(lossy(&command))),
    }
}

fn help(mut args: impl Iterator<Item = OsString>) -> Result<Command, Error> {
    let Some(command) = args.next() else { return Ok(Command::Help(USAGE)) };
    let usage = match command.to_str() {
        Some("inventory") => INVENTORY_USAGE,
        Some("vision") => VISION_USAGE,
        Some("dynamics") => DYNAMICS_USAGE,
        Some("help") => USAGE,
        _ => return Err(Error::UnknownCommand(lossy(&command))),
    };
    match args.next() {
        Some(extra) => Err(Error::ExtraArgument(lossy(&extra))),
        None => Ok(Command::Help(usage)),
    }
}

fn inventory(mut words: Words<impl Iterator<Item = OsString>>) -> Result<Command, Error> {
    let (mut files, mut limit) = (Vec::new(), None);
    while let Some(word) = words.next()? {
        match word {
            Word::File(file) => files.push(file),
            Word::Option(name, value) => match name.as_str() {
                "--help" | "-h" => return no_value("--help", value).map(|()| Command::Help(INVENTORY_USAGE)),
                "--limit" => {
                    let text = lossy(&words.value("--limit", value)?);
                    let expected = "a whole number, 0 or more";
                    let number = text.parse();
                    let number =
                        number.map_err(|_| Error::BadValue { option: "--limit", value: text, expected })?;
                    set(&mut limit, "--limit", number)?;
                }
                _ => return Err(Error::UnknownOption(name)),
            },
        }
    }
    Ok(Command::Inventory { files, limit: limit.unwrap_or(0) })
}

fn vision(mut words: Words<impl Iterator<Item = OsString>>) -> Result<Command, Error> {
    let (mut files, mut out) = (Vec::new(), None);
    while let Some(word) = words.next()? {
        match word {
            Word::File(file) => files.push(file),
            Word::Option(name, value) => match name.as_str() {
                "--help" | "-h" => return no_value("--help", value).map(|()| Command::Help(VISION_USAGE)),
                "--out" => set(&mut out, "--out", words.path("--out", value)?)?,
                _ => return Err(Error::UnknownOption(name)),
            },
        }
    }
    Ok(Command::Vision(vision::Args { files, out }))
}

fn dynamics(mut words: Words<impl Iterator<Item = OsString>>) -> Result<Command, Error> {
    let (mut files, mut out, mut source) = (Vec::new(), None, None);
    let (mut probe, mut verbose) = (None, None);
    while let Some(word) = words.next()? {
        match word {
            Word::File(file) => files.push(file),
            Word::Option(name, value) => match name.as_str() {
                "--help" | "-h" => return no_value("--help", value).map(|()| Command::Help(DYNAMICS_USAGE)),
                "--out" => set(&mut out, "--out", words.path("--out", value)?)?,
                "--source" => {
                    let text = words.value("--source", value)?.into_string().map_err(|text| {
                        Error::BadValue { option: "--source", value: lossy(&text), expected: "Unicode text" }
                    })?;
                    set(&mut source, "--source", text)?;
                }
                "--probe" => set(&mut probe, "--probe", no_value("--probe", value)?)?,
                "--verbose" => set(&mut verbose, "--verbose", no_value("--verbose", value)?)?,
                _ => return Err(Error::UnknownOption(name)),
            },
        }
    }
    let (probe, verbose) = (probe.is_some(), verbose.is_some());
    Ok(Command::Dynamics(dynamics::Args { files, out, source, probe, verbose }))
}

/// The arguments of a command, told apart into options and files.
struct Words<I> {
    args: I,
    /// After `--` everything is a file.
    only_files: bool,
}

enum Word {
    File(PathBuf),
    /// The name with its dashes, and the value if it is written as `--name=value`.
    Option(String, Option<String>),
}

impl<I: Iterator<Item = OsString>> Words<I> {
    fn new(args: I) -> Self {
        Self { args, only_files: false }
    }

    fn next(&mut self) -> Result<Option<Word>, Error> {
        let Some(mut arg) = self.args.next() else { return Ok(None) };
        if !self.only_files && arg == "--" {
            self.only_files = true;
            match self.args.next() {
                Some(next) => arg = next,
                None => return Ok(None),
            }
        }
        if self.only_files || !is_option(&arg) {
            return if arg.is_empty() { Err(Error::EmptyFileName) } else { Ok(Some(Word::File(arg.into()))) };
        }
        // Every option is ASCII. A file name that is not Unicode has to follow its option as an
        // argument of its own, because std has no safe way to split an `OsString`.
        let arg = arg.into_string().map_err(|arg| Error::UnknownOption(lossy(&arg)))?;
        Ok(Some(match arg.split_once('=') {
            Some((name, value)) => Word::Option(name.to_string(), Some(value.to_string())),
            None => Word::Option(arg, None),
        }))
    }

    /// The value of `option`: `inline`, or the next argument unless that looks like an option,
    /// which is a forgotten value.
    fn value(&mut self, option: &'static str, inline: Option<String>) -> Result<OsString, Error> {
        match inline {
            Some(value) => Ok(value.into()),
            None => self.args.next().filter(|value| !is_option(value)).ok_or(Error::MissingValue(option)),
        }
    }

    fn path(&mut self, option: &'static str, inline: Option<String>) -> Result<PathBuf, Error> {
        let value = self.value(option, inline)?;
        if value.is_empty() { Err(Error::MissingValue(option)) } else { Ok(value.into()) }
    }
}

/// A lone `-` is a file name like any other.
fn is_option(arg: &OsStr) -> bool {
    arg.len() > 1 && arg.as_encoded_bytes().starts_with(b"-")
}

fn no_value(option: &'static str, inline: Option<String>) -> Result<(), Error> {
    if inline.is_some() { Err(Error::ExtraValue(option)) } else { Ok(()) }
}

fn set<T>(slot: &mut Option<T>, option: &'static str, value: T) -> Result<(), Error> {
    if slot.is_some() {
        return Err(Error::GivenTwice(option));
    }
    *slot = Some(value);
    Ok(())
}

fn lossy(arg: &OsStr) -> String {
    arg.to_string_lossy().into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_line(line: &str) -> Result<Command, Error> {
        parse(line.split_whitespace().map(OsString::from))
    }

    fn paths(names: &[&str]) -> Vec<PathBuf> {
        names.iter().map(PathBuf::from).collect()
    }

    #[test]
    fn inventory_options() {
        let command = |files: &[&str], limit| Ok(Command::Inventory { files: paths(files), limit });
        assert_eq!(parse_line("inventory"), command(&[], 0));
        assert_eq!(parse_line("inventory a.log b.log.gz"), command(&["a.log", "b.log.gz"], 0));
        assert_eq!(parse_line("inventory a.log --limit 5 b.log"), command(&["a.log", "b.log"], 5));
        assert_eq!(parse_line("inventory --limit=5 -"), command(&["-"], 5));
        assert_eq!(parse_line("inventory -- --limit -h --"), command(&["--limit", "-h", "--"], 0));
    }

    #[test]
    fn vision_options() {
        let command = |files: &[&str], out: Option<&str>| {
            Ok(Command::Vision(vision::Args { files: paths(files), out: out.map(PathBuf::from) }))
        };
        assert_eq!(parse_line("vision"), command(&[], None));
        assert_eq!(parse_line("vision a.log --out v.json"), command(&["a.log"], Some("v.json")));
        assert_eq!(parse_line("vision --out=-x=y a.log"), command(&["a.log"], Some("-x=y")));
    }

    #[test]
    fn dynamics_options() {
        let plain = dynamics::Args {
            files: paths(&["a.log"]),
            out: None,
            source: None,
            probe: false,
            verbose: false,
        };
        assert_eq!(parse_line("dynamics a.log"), Ok(Command::Dynamics(plain)));
        let all = dynamics::Args {
            files: paths(&["a.log", "b.log"]),
            out: Some("d.json".into()),
            source: Some("TIGERs".into()),
            probe: true,
            verbose: true,
        };
        let line = "dynamics --probe a.log --out d.json --source TIGERs --verbose b.log";
        assert_eq!(parse_line(line), Ok(Command::Dynamics(all)));
        let Ok(Command::Dynamics(args)) = parse_line("dynamics --source=") else { panic!() };
        assert_eq!(args.source, Some(String::new()));
    }

    #[test]
    fn help_names_every_option() {
        for (line, options) in [
            ("--help", &["inventory", "vision", "dynamics", "--help"][..]),
            ("inventory --help", &["--limit", "--help", "-h", "files"]),
            ("vision a.log -h --nonsense", &["--out", "--help", "-h", "files"]),
            ("dynamics --help", &["--out", "--source", "--probe", "--verbose", "--help", "-h", "files"]),
        ] {
            let Ok(Command::Help(usage)) = parse_line(line) else { panic!("{line}") };
            for option in options {
                assert!(usage.contains(option), "{line}: {option}");
            }
        }
        assert_eq!(parse_line("-h"), Ok(Command::Help(USAGE)));
        assert_eq!(parse_line("help"), Ok(Command::Help(USAGE)));
        assert_eq!(parse_line("help help"), Ok(Command::Help(USAGE)));
        assert_eq!(parse_line("help inventory"), Ok(Command::Help(INVENTORY_USAGE)));
        assert_eq!(parse_line("help vision"), Ok(Command::Help(VISION_USAGE)));
        assert_eq!(parse_line("help dynamics"), Ok(Command::Help(DYNAMICS_USAGE)));
    }

    #[test]
    fn mistakes_are_errors() {
        let limit = |value: &str| Error::BadValue {
            option: "--limit",
            value: value.into(),
            expected: "a whole number, 0 or more",
        };
        for (line, error) in [
            ("", Error::NoCommand),
            ("fit", Error::UnknownCommand("fit".into())),
            ("--version", Error::UnknownOption("--version".into())),
            ("--limit 5 inventory", Error::UnknownOption("--limit".into())),
            ("help fit", Error::UnknownCommand("fit".into())),
            ("help vision x", Error::ExtraArgument("x".into())),
            ("inventory --out x", Error::UnknownOption("--out".into())),
            ("inventory --limit", Error::MissingValue("--limit")),
            ("inventory --limit --help", Error::MissingValue("--limit")),
            ("inventory --limit -1", Error::MissingValue("--limit")),
            ("inventory --limit=-1", limit("-1")),
            ("inventory --limit x", limit("x")),
            ("inventory --limit 1.5", limit("1.5")),
            ("inventory --limit 99999999999999999999", limit("99999999999999999999")),
            ("inventory --limit 1 --limit 2", Error::GivenTwice("--limit")),
            ("vision --probe", Error::UnknownOption("--probe".into())),
            ("vision --bogus=1", Error::UnknownOption("--bogus".into())),
            ("vision -x", Error::UnknownOption("-x".into())),
            ("vision --out", Error::MissingValue("--out")),
            ("vision --out=", Error::MissingValue("--out")),
            ("vision --help=x", Error::ExtraValue("--help")),
            ("dynamics --source", Error::MissingValue("--source")),
            ("dynamics --out -- x", Error::MissingValue("--out")),
            ("dynamics --probe=1", Error::ExtraValue("--probe")),
            ("dynamics --verbose --verbose", Error::GivenTwice("--verbose")),
        ] {
            assert_eq!(parse_line(line), Err(error), "{line}");
        }
        assert_eq!(parse(["vision".into(), OsString::new()]), Err(Error::EmptyFileName));
        let empty = parse(["vision".into(), "--out".into(), OsString::new()]);
        assert_eq!(empty, Err(Error::MissingValue("--out")), "an unset shell variable in quotes");
    }

    #[cfg(unix)]
    #[test]
    fn a_path_need_not_be_unicode() {
        use std::os::unix::ffi::OsStringExt;
        let path = OsString::from_vec(vec![b'a', 0xff]);
        let args = ["vision".into(), "--out".into(), path.clone(), path.clone()];
        let expected = vision::Args { files: vec![path.clone().into()], out: Some(path.clone().into()) };
        assert_eq!(parse(args), Ok(Command::Vision(expected)));
        let source = parse(["dynamics".into(), "--source".into(), path]);
        assert!(matches!(source, Err(Error::BadValue { option: "--source", .. })), "{source:?}");
    }
}
