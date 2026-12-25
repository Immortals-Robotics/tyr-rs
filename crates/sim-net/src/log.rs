//! Where the runner's log lines go: a function the caller hands in.

use core::fmt::{self, Arguments};

/// How severe a line is, the most severe first.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Level {
    /// The run cannot go on.
    Error,
    /// Something was lost, but the run goes on.
    Warn,
    /// What an operator wants to see.
    Info,
    /// Every refused or dropped datagram.
    Debug,
}

impl fmt::Display for Level {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(match self {
            Level::Error => "ERROR",
            Level::Warn => "WARN",
            Level::Info => "INFO",
            Level::Debug => "DEBUG",
        })
    }
}

/// A threshold and a function that writes a line.
///
/// `write` is called from the thread of [`Runner::run`](crate::Runner::run) and from the
/// receiver threads of [`Endpoints`](crate::Endpoints).
#[derive(Clone, Copy, Debug)]
pub struct Log {
    /// The least severe level that is still written.
    pub least: Level,
    /// Writes one line; the text has no line break at the end.
    pub write: fn(Level, Arguments<'_>),
}

impl Log {
    /// Drops every line.
    pub fn none() -> Self {
        Self { least: Level::Error, write: |_, _| {} }
    }

    /// Log at [`Level::Warn`].
    pub fn warn(self, text: Arguments<'_>) {
        self.line(Level::Warn, text);
    }

    /// Log at [`Level::Info`].
    pub fn info(self, text: Arguments<'_>) {
        self.line(Level::Info, text);
    }

    /// Log at [`Level::Debug`].
    pub fn debug(self, text: Arguments<'_>) {
        self.line(Level::Debug, text);
    }

    fn line(self, level: Level, text: Arguments<'_>) {
        if level <= self.least {
            (self.write)(level, text);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[test]
    fn only_lines_at_or_above_the_threshold_are_written() {
        // A function pointer captures nothing, so the lines go through a static.
        static LINES: Mutex<Vec<String>> = Mutex::new(Vec::new());
        let log = Log {
            least: Level::Info,
            write: |level, text| LINES.lock().unwrap().push(format!("{level:>5} {text}")),
        };
        log.warn(format_args!("a {}", 1));
        log.info(format_args!("b"));
        log.debug(format_args!("c"));
        assert_eq!(*LINES.lock().unwrap(), [" WARN a 1", " INFO b"]);
    }
}
