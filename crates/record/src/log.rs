//! Log lines.
//!
//! ```
//! use record::log;
//!
//! log::warn!("required role {} unfilled", 3);
//! ```
//!
//! `error!`, `warn!` and `info!` are on by default, `debug!` and `trace!` off until their
//! call site is switched on. A line that is off is neither formatted nor are its arguments
//! evaluated, so these must be free of side effects. The first argument is a format string
//! literal; lines of one level in one file that share it share their switch. Lines go to the installed buffer like every other debug item, and there is no
//! global logger: a binary that wants them on stderr calls [`write_lines`].

use core::fmt;
use std::io;

pub use crate::item::Level;
use crate::item::{Body, KIND_LOG, SiteKind, decode};
use crate::sink::{self, Context, Token};

pub use crate::{__debug as debug, __error as error, __info as info, __trace as trace, __warn as warn};

/// Longer lines are cut and end in an ellipsis.
pub const MAX_LINE: usize = 400;

#[doc(hidden)]
#[macro_export]
macro_rules! __log {
    ($level:ident, $format:literal $($arg:tt)*) => {
        if let Some(site) = $crate::log::site($crate::log::Level::$level, $format) {
            $crate::log::line(site, $crate::log::Level::$level, format_args!($format $($arg)*));
        }
    };
}
#[doc(hidden)]
#[macro_export]
macro_rules! __error {
    ($($arg:tt)+) => { $crate::__log!(Error, $($arg)+) };
}
#[doc(hidden)]
#[macro_export]
macro_rules! __warn {
    ($($arg:tt)+) => { $crate::__log!(Warn, $($arg)+) };
}
#[doc(hidden)]
#[macro_export]
macro_rules! __info {
    ($($arg:tt)+) => { $crate::__log!(Info, $($arg)+) };
}
#[doc(hidden)]
#[macro_export]
macro_rules! __debug {
    ($($arg:tt)+) => { $crate::__log!(Debug, $($arg)+) };
}
#[doc(hidden)]
#[macro_export]
macro_rules! __trace {
    ($($arg:tt)+) => { $crate::__log!(Trace, $($arg)+) };
}

#[doc(hidden)]
#[inline]
#[track_caller]
pub fn site(level: Level, format: &'static str) -> Option<Token> {
    sink::site(SiteKind::Log(level), format)
}

#[doc(hidden)]
#[cold]
pub fn line(site: Token, level: Level, text: fmt::Arguments<'_>) {
    // Formatted before the sink is touched, so a `Display` impl may itself draw or log.
    let line = Line::<MAX_LINE>::format(text);
    sink::push(KIND_LOG, level as u8, site, |out| out.bytes(line.as_str().as_bytes()));
}

/// Writes the log lines of a buffer's bytes as text, one per line, leaving out those less
/// severe than `least`. `module` is the name behind [`Context::module`].
///
/// `12.500000s WARN soccer blue crates/soccer/src/assign.rs:42: required role unfilled`
pub fn write_lines(
    out: &mut impl io::Write,
    bytes: &[u8],
    module: &str,
    ctx: &Context,
    least: Level,
) -> io::Result<()> {
    for item in decode(bytes) {
        let Body::Log { level, text } = item.body else { continue };
        if level > least {
            continue;
        }
        let level = match level {
            Level::Error => "ERROR",
            Level::Warn => "WARN",
            Level::Info => "INFO",
            Level::Debug => "DEBUG",
            Level::Trace => "TRACE",
        };
        write!(out, "{} {level} {module} ", ctx.time)?;
        if let Some(team) = ctx.team {
            write!(out, "{team} ")?;
        }
        // Log lines are rare next to the size of a buffer, so a scan beats keeping a table.
        let place = decode(bytes).find_map(|other| match other.body {
            Body::Site(place) if other.site == item.site => Some(place),
            _ => None,
        });
        if let Some(place) = place {
            write!(out, "{}:{}: ", place.file, place.line)?;
        }
        writeln!(out, "{text}")?;
    }
    Ok(())
}

const ELLIPSIS: &str = "…";

/// Formatted text of at most `N` bytes on the stack.
pub(crate) struct Line<const N: usize> {
    bytes: [u8; N],
    len: usize,
    cut: bool,
}

impl<const N: usize> Line<N> {
    pub(crate) fn format(text: fmt::Arguments<'_>) -> Self {
        let mut line = Self { bytes: [0; N], len: 0, cut: false };
        // The only errors are our own, to stop at the cut, or a `Display` that gave up; what
        // was written before it is still worth showing.
        let _ = fmt::write(&mut line, text);
        line
    }

    pub(crate) fn as_str(&self) -> &str {
        // Only whole characters are written, so this cannot fail.
        str::from_utf8(&self.bytes[..self.len]).unwrap_or("")
    }

    fn append(&mut self, text: &str) {
        self.bytes[self.len..self.len + text.len()].copy_from_slice(text.as_bytes());
        self.len += text.len();
    }
}

impl<const N: usize> fmt::Write for Line<N> {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        if self.cut {
            return Err(fmt::Error);
        }
        // Keeps room for the ellipsis, so a line can be cut at any later write.
        let room = N - ELLIPSIS.len() - self.len;
        if text.len() <= room {
            self.append(text);
            return Ok(());
        }
        self.append(&text[..text.floor_char_boundary(room)]);
        self.append(ELLIPSIS);
        self.cut = true;
        Err(fmt::Error)
    }
}
