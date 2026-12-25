//! The command line.

use std::ffi::OsString;
use std::fmt;
use std::path::PathBuf;

use crate::shell_cfg::Teams;

pub const USAGE: &str = "\
Usage: tyr [CONFIG] [options]

  CONFIG              the project's configuration file (default: data/config.toml)
  --user <file>       the configuration of this machine (default: user.toml)
  --team <team>       play as yellow, blue or both, whatever the configuration says
  --record <dir>      record to a new session in this directory
  --no-record         do not record
  --replay <session>  run a recorded session again instead of playing live
  --help, -h          show this text
  --version           show the version
";

#[derive(Clone, PartialEq, Debug)]
pub enum Command {
    Run(Args),
    Help,
    Version,
}

#[derive(Clone, PartialEq, Debug)]
pub struct Args {
    pub config: PathBuf,
    pub user: PathBuf,
    /// `None` leaves it to the configuration.
    pub teams: Option<Teams>,
    pub record: Record,
    pub driver: Driver,
}

#[derive(Clone, PartialEq, Debug)]
pub enum Record {
    AsConfigured,
    To(PathBuf),
    Off,
}

/// Where the inputs and the time come from.
#[derive(Clone, PartialEq, Debug)]
pub enum Driver {
    Live,
    Replay(PathBuf),
}

#[derive(Clone, PartialEq, Debug)]
pub enum Error {
    UnknownOption(String),
    MissingValue(&'static str),
    /// Given twice, or together with an option that says the opposite.
    Conflict(&'static str),
    UnknownTeam(String),
    ExtraArgument(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownOption(option) => write!(f, "unknown option `{option}`"),
            Self::MissingValue(option) => write!(f, "`{option}` needs a value"),
            Self::Conflict(option) => write!(f, "`{option}` is given twice or contradicts another option"),
            Self::UnknownTeam(team) => write!(f, "`{team}` is not a team: use yellow, blue or both"),
            Self::ExtraArgument(argument) => write!(f, "unexpected argument `{argument}`"),
        }
    }
}

/// Reads the arguments after the program's name. `--help` and `--version` win over whatever
/// follows them.
pub fn parse(args: impl IntoIterator<Item = OsString>) -> Result<Command, Error> {
    let mut args = args.into_iter();
    let (mut config, mut user, mut teams, mut record, mut replay) = (None, None, None, None, None);
    while let Some(arg) = args.next() {
        // A value that looks like an option is a forgotten value.
        let mut value = |option| {
            let value = args.next().filter(|value| !value.is_empty() && !is_option(value));
            value.ok_or(Error::MissingValue(option))
        };
        match arg.to_str() {
            Some("--help" | "-h") => return Ok(Command::Help),
            Some("--version") => return Ok(Command::Version),
            Some("--user") => set(&mut user, "--user", value("--user")?.into())?,
            Some("--replay") => set(&mut replay, "--replay", value("--replay")?.into())?,
            Some("--record") => set(&mut record, "--record", Record::To(value("--record")?.into()))?,
            Some("--no-record") => set(&mut record, "--no-record", Record::Off)?,
            Some("--team") => {
                let name = value("--team")?;
                let team = match name.to_str() {
                    Some("yellow") => Teams::Yellow,
                    Some("blue") => Teams::Blue,
                    Some("both") => Teams::Both,
                    _ => return Err(Error::UnknownTeam(name.to_string_lossy().into())),
                };
                set(&mut teams, "--team", team)?;
            }
            _ if is_option(&arg) => return Err(Error::UnknownOption(arg.to_string_lossy().into())),
            _ if config.is_none() && !arg.is_empty() => config = Some(PathBuf::from(arg)),
            _ => return Err(Error::ExtraArgument(arg.to_string_lossy().into())),
        }
    }
    Ok(Command::Run(Args {
        config: config.unwrap_or_else(|| "data/config.toml".into()),
        user: user.unwrap_or_else(|| "user.toml".into()),
        teams,
        record: record.unwrap_or(Record::AsConfigured),
        driver: replay.map_or(Driver::Live, Driver::Replay),
    }))
}

fn is_option(arg: &OsString) -> bool {
    arg.as_encoded_bytes().starts_with(b"-")
}

fn set<T>(slot: &mut Option<T>, option: &'static str, value: T) -> Result<(), Error> {
    if slot.is_some() {
        return Err(Error::Conflict(option));
    }
    *slot = Some(value);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_line(line: &str) -> Result<Command, Error> {
        parse(line.split_whitespace().map(OsString::from))
    }

    fn args(line: &str) -> Args {
        match parse_line(line) {
            Ok(Command::Run(args)) => args,
            other => panic!("{line}: {other:?}"),
        }
    }

    #[test]
    fn nothing_is_required() {
        let expected = Args {
            config: "data/config.toml".into(),
            user: "user.toml".into(),
            teams: None,
            record: Record::AsConfigured,
            driver: Driver::Live,
        };
        assert_eq!(args(""), expected);
    }

    #[test]
    fn every_option() {
        let all = args("--team blue --user me.toml my.toml --record /tmp/rec --replay old/session");
        let expected = Args {
            config: "my.toml".into(),
            user: "me.toml".into(),
            teams: Some(Teams::Blue),
            record: Record::To("/tmp/rec".into()),
            driver: Driver::Replay("old/session".into()),
        };
        assert_eq!(all, expected);
        assert_eq!(args("--team yellow").teams, Some(Teams::Yellow));
        assert_eq!(args("--team both").teams, Some(Teams::Both));
        assert_eq!(args("--no-record").record, Record::Off);
    }

    #[test]
    fn help_and_version() {
        assert_eq!(parse_line("--help"), Ok(Command::Help));
        assert_eq!(parse_line("my.toml -h --nonsense"), Ok(Command::Help));
        assert_eq!(parse_line("--version"), Ok(Command::Version));
        for option in ["--user", "--team", "--record", "--no-record", "--replay", "--help", "--version"] {
            assert!(USAGE.contains(option), "{option}");
        }
    }

    #[test]
    fn mistakes_are_errors() {
        for (line, error) in [
            ("--recrod x", Error::UnknownOption("--recrod".into())),
            ("--record=x", Error::UnknownOption("--record=x".into())),
            ("-v", Error::UnknownOption("-v".into())),
            ("--record", Error::MissingValue("--record")),
            ("--record --no-record", Error::MissingValue("--record")),
            ("--replay", Error::MissingValue("--replay")),
            ("--user", Error::MissingValue("--user")),
            ("--team", Error::MissingValue("--team")),
            ("--team Yellow", Error::UnknownTeam("Yellow".into())),
            ("--record x --no-record", Error::Conflict("--no-record")),
            ("--no-record --record x", Error::Conflict("--record")),
            ("--team blue --team yellow", Error::Conflict("--team")),
            ("a.toml b.toml", Error::ExtraArgument("b.toml".into())),
        ] {
            assert_eq!(parse_line(line), Err(error), "{line}");
        }
        let empty = parse(["--user".into(), OsString::new()]);
        assert_eq!(empty, Err(Error::MissingValue("--user")), "an unset shell variable in quotes");
        assert_eq!(parse([OsString::new()]), Err(Error::ExtraArgument(String::new())));
    }

    #[cfg(unix)]
    #[test]
    fn a_path_need_not_be_unicode() {
        use std::os::unix::ffi::OsStringExt;
        let path = OsString::from_vec(vec![b'a', 0xff]);
        let Ok(Command::Run(args)) = parse([path.clone()]) else { panic!() };
        assert_eq!(args.config, PathBuf::from(path));
    }
}
