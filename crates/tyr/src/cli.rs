//! The command line.

use std::ffi::OsString;
use std::fmt;
use std::path::PathBuf;

use base::Vec2;
use base::time::Duration;

use crate::modules::Modules;
use crate::shell_cfg::Teams;
use crate::tryout::MOST_ROBOTS;

pub const USAGE: &str = "\
Usage: tyr [CONFIG] [options]
       tyr replay <RECORDING> [options]
       tyr try [CONFIG] --play <name> [options]

Plays live:

  CONFIG              the project's configuration file (default: data/config.toml)
  --user <file>       the configuration of this machine (default: user.toml)
  --team <team>       play as yellow, blue or both, whatever the configuration says
  --record <dir>      record to a new session in this directory
  --no-record         do not record
  --control-port <n>  take the orders of the GUI on this TCP port

Runs a recording again and compares the results:

  RECORDING           the directory of a session, or a league log, gzipped or not
  --config <file>     use this configuration instead of the recorded one
  --user <file>       with --config: the configuration of this machine, on top of it
  --team <team>       run only yellow or blue; for a league log, which teams play
  --from <seconds>    start with the last snapshot before this time in the session
  --to <seconds>      end at this time in the session
  --record <dir>      record the results to a new session in this directory
  --check             fail unless everything is there and comes out the same
  --watch             run it again each time the AI is built (needs the feature hot-reload)

Takes one free kick with a play in the simulator:

  CONFIG              as for playing live
  --user <file>       as for playing live
  --play <name>       a play in the configuration
  --play-file <file>  a play in a file of its own, as the GUI writes it
  --ball <x,y>        where the free kick is, in mm (default: the middle of the play's area)
  --opponents <n>     how many robots play against it (default: 11)
  --seed <n>          where all random numbers start (default: 1)
  --record <dir>      record to a new session in this directory

  --help, -h          show this text
  --version           show the version
";

/// The files that are read when nobody names others.
const CONFIG: &str = "data/config.toml";
const USER: &str = "user.toml";

#[derive(Clone, PartialEq, Debug)]
pub enum Command {
    Run(Args),
    Replay(ReplayArgs),
    Try(TryArgs),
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
    /// `None` leaves it to the configuration.
    pub control_port: Option<u16>,
    /// There is no option for it: only tests play with stand-ins.
    pub modules: Modules,
    /// The library with the AI, to go on with whenever it is built. Only a build with the
    /// `hot-reload` feature looks at it, and there is no option for it either.
    pub library: Option<PathBuf>,
}

#[derive(Clone, PartialEq, Debug)]
pub struct ReplayArgs {
    /// A session's directory or a league log.
    pub recording: PathBuf,
    /// Instead of the recorded configuration.
    pub config: Option<PathBuf>,
    /// On top of `config`.
    pub user: Option<PathBuf>,
    pub teams: Option<Teams>,
    /// Since the start of the session.
    pub from: Option<Duration>,
    pub to: Option<Duration>,
    pub record: Option<PathBuf>,
    pub check: bool,
    /// Runs again with each new build of the AI.
    pub watch: bool,
}

#[derive(Clone, PartialEq, Debug)]
pub struct TryArgs {
    pub config: PathBuf,
    pub user: PathBuf,
    pub play: PlaySource,
    /// In mm.
    pub ball: Option<Vec2>,
    pub opponents: u8,
    pub seed: u32,
    pub record: Option<PathBuf>,
}

#[derive(Clone, PartialEq, Debug)]
pub enum PlaySource {
    /// In the configuration.
    Named(String),
    File(PathBuf),
}

#[derive(Clone, PartialEq, Debug)]
pub enum Record {
    AsConfigured,
    To(PathBuf),
    Off,
}

#[derive(Clone, PartialEq, Debug)]
pub enum Error {
    UnknownOption(String),
    MissingValue(&'static str),
    /// Given twice, or together with an option that says the opposite.
    Conflict(&'static str),
    UnknownTeam(String),
    NotAPort(String),
    ExtraArgument(String),
    NotAPlace(String),
    NotACount(String),
    NotATime(String),
    /// `replay` alone.
    NoRecording,
    /// `try` alone.
    NoPlay,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownOption(option) => write!(f, "unknown option `{option}`"),
            Self::MissingValue(option) => write!(f, "`{option}` needs a value"),
            Self::Conflict(option) => write!(f, "`{option}` is given twice or contradicts another option"),
            Self::UnknownTeam(team) => write!(f, "`{team}` is not a team: use yellow, blue or both"),
            Self::NotAPort(port) => write!(f, "`{port}` is not a port: use a number from 1 to 65535"),
            Self::ExtraArgument(argument) => write!(f, "unexpected argument `{argument}`"),
            Self::NotAPlace(place) => write!(f, "`{place}` is not a place: use two numbers, as in 1500,-800"),
            Self::NotACount(count) => write!(f, "`{count}` is not a number that fits here"),
            Self::NotATime(time) => write!(f, "`{time}` is not a time: use seconds, as in 63.5"),
            Self::NoPlay => write!(f, "`try` needs `--play` or `--play-file`"),
            Self::NoRecording => write!(f, "`replay` needs a session or a league log"),
        }
    }
}

/// Reads the arguments after the program's name. `--help` and `--version` win over whatever
/// follows them.
pub fn parse(args: impl IntoIterator<Item = OsString>) -> Result<Command, Error> {
    let mut args = args.into_iter().peekable();
    // A configuration file of that name is `./replay`.
    if args.next_if(|first| first == "replay").is_some() {
        return parse_replay(args);
    }
    if args.next_if(|first| first == "try").is_some() {
        return parse_try(args);
    }
    let (mut config, mut user, mut teams, mut record, mut control) = (None, None, None, None, None);
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--help" | "-h") => return Ok(Command::Help),
            Some("--version") => return Ok(Command::Version),
            Some("--user") => set(&mut user, "--user", value(&mut args, "--user")?.into())?,
            Some("--record") => {
                set(&mut record, "--record", Record::To(value(&mut args, "--record")?.into()))?;
            }
            Some("--no-record") => set(&mut record, "--no-record", Record::Off)?,
            Some("--team") => set(&mut teams, "--team", team(&value(&mut args, "--team")?)?)?,
            Some("--control-port") => {
                let number = port(&value(&mut args, "--control-port")?)?;
                set(&mut control, "--control-port", number)?;
            }
            _ if is_option(&arg) => return Err(Error::UnknownOption(arg.to_string_lossy().into())),
            _ if config.is_none() && !arg.is_empty() => config = Some(PathBuf::from(arg)),
            _ => return Err(Error::ExtraArgument(arg.to_string_lossy().into())),
        }
    }
    Ok(Command::Run(Args {
        config: config.unwrap_or_else(|| CONFIG.into()),
        user: user.unwrap_or_else(|| USER.into()),
        teams,
        record: record.unwrap_or(Record::AsConfigured),
        control_port: control,
        modules: Modules::Real,
        library: None,
    }))
}

fn parse_replay(mut args: impl Iterator<Item = OsString>) -> Result<Command, Error> {
    let (mut recording, mut config, mut user, mut teams, mut record) = (None, None, None, None, None);
    let (mut from, mut to, mut check, mut watch) = (None, None, None, None);
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--help" | "-h") => return Ok(Command::Help),
            Some("--version") => return Ok(Command::Version),
            Some("--config") => set(&mut config, "--config", value(&mut args, "--config")?.into())?,
            Some("--user") => set(&mut user, "--user", value(&mut args, "--user")?.into())?,
            Some("--record") => set(&mut record, "--record", value(&mut args, "--record")?.into())?,
            Some("--team") => set(&mut teams, "--team", team(&value(&mut args, "--team")?)?)?,
            Some("--from") => set(&mut from, "--from", seconds(&value(&mut args, "--from")?)?)?,
            Some("--to") => set(&mut to, "--to", seconds(&value(&mut args, "--to")?)?)?,
            Some("--check") => set(&mut check, "--check", ())?,
            Some("--watch") => set(&mut watch, "--watch", ())?,
            _ if is_option(&arg) => return Err(Error::UnknownOption(arg.to_string_lossy().into())),
            _ if recording.is_none() && !arg.is_empty() => recording = Some(PathBuf::from(arg)),
            _ => return Err(Error::ExtraArgument(arg.to_string_lossy().into())),
        }
    }
    if check.is_some() && config.is_some() {
        // With other values the results are meant to differ.
        return Err(Error::Conflict("--check"));
    }
    if user.is_some() && config.is_none() {
        // The recorded configuration has the values of its machine already.
        return Err(Error::Conflict("--user"));
    }
    if check.is_some() && watch.is_some() {
        // One answers with its exit code and the other does not end.
        return Err(Error::Conflict("--watch"));
    }
    if to.is_some_and(|to| from.is_some_and(|from| to < from)) {
        return Err(Error::Conflict("--to"));
    }
    let recording = recording.ok_or(Error::NoRecording)?;
    let (check, watch) = (check.is_some(), watch.is_some());
    Ok(Command::Replay(ReplayArgs { recording, config, user, teams, from, to, record, check, watch }))
}

fn parse_try(mut args: impl Iterator<Item = OsString>) -> Result<Command, Error> {
    let (mut config, mut user, mut play, mut ball) = (None, None, None, None);
    let (mut opponents, mut seed, mut record) = (None, None, None);
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--help" | "-h") => return Ok(Command::Help),
            Some("--version") => return Ok(Command::Version),
            Some("--user") => set(&mut user, "--user", value(&mut args, "--user")?.into())?,
            Some("--play") => {
                let name = value(&mut args, "--play")?.to_string_lossy().into();
                set(&mut play, "--play", PlaySource::Named(name))?;
            }
            Some("--play-file") => {
                let file = value(&mut args, "--play-file")?.into();
                set(&mut play, "--play-file", PlaySource::File(file))?;
            }
            // Its value may begin with a minus.
            Some("--ball") => {
                set(&mut ball, "--ball", place(&args.next().ok_or(Error::MissingValue("--ball"))?)?)?;
            }
            Some("--opponents") => {
                let count = value(&mut args, "--opponents")?;
                set(&mut opponents, "--opponents", number(&count, MOST_ROBOTS.into())? as u8)?;
            }
            Some("--seed") => set(&mut seed, "--seed", number(&value(&mut args, "--seed")?, u32::MAX)?)?,
            Some("--record") => set(&mut record, "--record", value(&mut args, "--record")?.into())?,
            _ if is_option(&arg) => return Err(Error::UnknownOption(arg.to_string_lossy().into())),
            _ if config.is_none() && !arg.is_empty() => config = Some(PathBuf::from(arg)),
            _ => return Err(Error::ExtraArgument(arg.to_string_lossy().into())),
        }
    }
    Ok(Command::Try(TryArgs {
        config: config.unwrap_or_else(|| CONFIG.into()),
        user: user.unwrap_or_else(|| USER.into()),
        play: play.ok_or(Error::NoPlay)?,
        ball,
        opponents: opponents.unwrap_or(MOST_ROBOTS),
        seed: seed.unwrap_or(1),
        record,
    }))
}

/// The value after `option`. One that looks like an option is a forgotten value.
fn value(args: &mut impl Iterator<Item = OsString>, option: &'static str) -> Result<OsString, Error> {
    let value = args.next().filter(|value| !value.is_empty() && !is_option(value));
    value.ok_or(Error::MissingValue(option))
}

fn team(name: &OsString) -> Result<Teams, Error> {
    match name.to_str() {
        Some("yellow") => Ok(Teams::Yellow),
        Some("blue") => Ok(Teams::Blue),
        Some("both") => Ok(Teams::Both),
        _ => Err(Error::UnknownTeam(name.to_string_lossy().into())),
    }
}

fn port(number: &OsString) -> Result<u16, Error> {
    let port = number.to_str().and_then(|number| number.parse().ok()).filter(|&port| port != 0);
    port.ok_or_else(|| Error::NotAPort(number.to_string_lossy().into()))
}

fn number(text: &OsString, most: u32) -> Result<u32, Error> {
    let number = text.to_str().and_then(|text| text.parse().ok()).filter(|&number| number <= most);
    number.ok_or_else(|| Error::NotACount(text.to_string_lossy().into()))
}

fn seconds(text: &OsString) -> Result<Duration, Error> {
    let seconds = text.to_str().and_then(|text| text.parse().ok()).filter(|time| (0.0..1e9).contains(time));
    seconds.map(Duration::from_secs_f64).ok_or_else(|| Error::NotATime(text.to_string_lossy().into()))
}

fn place(text: &OsString) -> Result<Vec2, Error> {
    let place = text.to_str().and_then(|text| {
        let (x, y) = text.split_once(',')?;
        Some(Vec2::new(x.trim().parse().ok()?, y.trim().parse().ok()?))
    });
    place.filter(|place| place.is_finite()).ok_or_else(|| Error::NotAPlace(text.to_string_lossy().into()))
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
            control_port: None,
            modules: Modules::Real,
            library: None,
        };
        assert_eq!(args(""), expected);
    }

    #[test]
    fn every_option() {
        let all = args("--team blue --user me.toml my.toml --record /tmp/rec --control-port 5700");
        let expected = Args {
            config: "my.toml".into(),
            user: "me.toml".into(),
            teams: Some(Teams::Blue),
            record: Record::To("/tmp/rec".into()),
            control_port: Some(5700),
            modules: Modules::Real,
            library: None,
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
        assert_eq!(parse_line("replay --help"), Ok(Command::Help));
        assert_eq!(parse_line("try --help"), Ok(Command::Help));
        for option in [
            "replay",
            "try",
            "--play",
            "--play-file",
            "--ball",
            "--opponents",
            "--seed",
            "--user",
            "--team",
            "--record",
            "--no-record",
            "--control-port",
            "--config",
            "--check",
            "--watch",
            "--help",
            "--version",
        ] {
            assert!(USAGE.contains(option), "{option}");
        }
    }

    #[test]
    fn replay_has_its_own_options() {
        let mut expected = ReplayArgs {
            recording: "sessions/a".into(),
            config: None,
            user: None,
            teams: None,
            from: None,
            to: None,
            record: None,
            check: false,
            watch: false,
        };
        let replay = |line: &str| parse_line(line).map_err(|error| panic!("{line}: {error}"));
        assert_eq!(replay("replay sessions/a"), Ok(Command::Replay(expected.clone())));
        expected.check = true;
        assert_eq!(replay("replay --check sessions/a"), Ok(Command::Replay(expected.clone())));
        expected.check = false;
        expected.watch = true;
        assert_eq!(replay("replay sessions/a --watch"), Ok(Command::Replay(expected.clone())));
        expected.watch = false;
        expected.config = Some("my.toml".into());
        expected.teams = Some(Teams::Blue);
        expected.record = Some("out".into());
        let line = "replay sessions/a --team blue --config my.toml --record out";
        assert_eq!(replay(line), Ok(Command::Replay(expected.clone())));
        expected.user = Some("me.toml".into());
        assert_eq!(replay(&format!("{line} --user me.toml")), Ok(Command::Replay(expected)));
        let line = "replay sessions/a --from 63.000000001 --to 70";
        let Ok(Command::Replay(ReplayArgs { from: Some(from), to: Some(to), .. })) = parse_line(line) else {
            panic!("{line}");
        };
        assert_eq!((from.as_nanos(), to), (63_000_000_001, Duration::from_secs(70)));
        assert_eq!(args("./replay").config, PathBuf::from("./replay"));
    }

    #[test]
    fn a_play_is_tried_with_its_own_options() {
        let mut expected = TryArgs {
            config: "data/config.toml".into(),
            user: "user.toml".into(),
            play: PlaySource::Named("shirje".into()),
            ball: None,
            opponents: 11,
            seed: 1,
            record: None,
        };
        assert_eq!(parse_line("try --play shirje"), Ok(Command::Try(expected.clone())));
        expected.config = "my.toml".into();
        expected.user = "me.toml".into();
        expected.play = PlaySource::File("p.toml".into());
        expected.ball = Some(Vec2::new(-1500.0, 800.5));
        (expected.opponents, expected.seed) = (0, 7);
        expected.record = Some("out".into());
        let line = "try my.toml --user me.toml --play-file p.toml --ball -1500,800.5 --opponents 0 \
                    --seed 7 --record out";
        assert_eq!(parse_line(line), Ok(Command::Try(expected)));
        assert_eq!(args("./try").config, PathBuf::from("./try"));
    }

    #[test]
    fn mistakes_are_errors() {
        for (line, error) in [
            ("--recrod x", Error::UnknownOption("--recrod".into())),
            ("--record=x", Error::UnknownOption("--record=x".into())),
            ("-v", Error::UnknownOption("-v".into())),
            ("--record", Error::MissingValue("--record")),
            ("--record --no-record", Error::MissingValue("--record")),
            ("replay", Error::NoRecording),
            ("replay --check", Error::NoRecording),
            ("replay a b", Error::ExtraArgument("b".into())),
            ("replay a --from 6 --to 5", Error::Conflict("--to")),
            ("replay a --from", Error::MissingValue("--from")),
            ("replay a --from 1:30", Error::NotATime("1:30".into())),
            ("replay a --to NaN", Error::NotATime("NaN".into())),
            ("replay a --config", Error::MissingValue("--config")),
            ("replay a --no-record", Error::UnknownOption("--no-record".into())),
            ("replay a --check --check", Error::Conflict("--check")),
            ("replay a --check --config b", Error::Conflict("--check")),
            ("replay a --user b", Error::Conflict("--user")),
            ("replay a --check --watch", Error::Conflict("--watch")),
            ("try", Error::NoPlay),
            ("try --play a --play-file b", Error::Conflict("--play-file")),
            ("try --play a --ball", Error::MissingValue("--ball")),
            ("try --play a --ball 5", Error::NotAPlace("5".into())),
            ("try --play a --ball 5,inf", Error::NotAPlace("5,inf".into())),
            ("try --play a --opponents 12", Error::NotACount("12".into())),
            ("try --play a --seed -1", Error::MissingValue("--seed")),
            ("--check", Error::UnknownOption("--check".into())),
            ("--user", Error::MissingValue("--user")),
            ("--team", Error::MissingValue("--team")),
            ("--team Yellow", Error::UnknownTeam("Yellow".into())),
            ("--control-port", Error::MissingValue("--control-port")),
            ("--control-port 0", Error::NotAPort("0".into())),
            ("--control-port 65536", Error::NotAPort("65536".into())),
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
