//! What ends the program early.

use std::fmt;
use std::path::PathBuf;

use io::gamelog;

use crate::args;

#[derive(Debug)]
pub(crate) enum Error {
    Usage(args::Error),
    /// The analysis has nothing to work on.
    NoLogFiles,
    Open(PathBuf, gamelog::Error),
    /// The log cannot be read past its first `after` messages.
    Read {
        path: PathBuf,
        after: u64,
        error: gamelog::Error,
    },
    CreateDir(PathBuf, std::io::Error),
    Write(PathBuf, std::io::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Usage(error) => write!(f, "{error}"),
            Self::NoLogFiles => write!(f, "no log files given"),
            Self::Open(path, error) => write!(f, "open {}: {error}", path.display()),
            Self::Read { path, after, error } => {
                write!(f, "read {}, the message after {after}: {error}", path.display())
            }
            Self::CreateDir(path, error) => write!(f, "create {}: {error}", path.display()),
            Self::Write(path, error) => write!(f, "write {}: {error}", path.display()),
        }
    }
}

impl core::error::Error for Error {}
