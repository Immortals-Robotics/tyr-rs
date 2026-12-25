//! The terminal: the shell's own log lines, and a copy of what the modules log.
//!
//! A thread of its own does the writing. A terminal can block for as long as it likes (a
//! click into a Windows console, Ctrl+S, a stalled ssh connection), and no thread that robots
//! wait for may hang on that. The other threads only put lines into a queue; if it is full,
//! lines are lost and counted.

use std::fmt::{self, Write as _};
use std::io::{self, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};

use base::containers::FixedStr;
use base::ids::Module;
use base::time::Duration;
use record::item::Sites;
use record::log::{Level, MAX_LINE, write_lines};
use record::sink::Context;

use crate::clock::Clock;
use crate::sync::{Receiver, RecvTimeoutError, Sender, queue};

/// Lines. Enough for a burst.
const ROOM: usize = 1024;

/// One line without its end, cut to fit. `record`'s longest text and what stands before it have
/// room. It has a fixed size so that logging is a copy and allocates nothing.
type Line = FixedStr<{ MAX_LINE + 200 }>;

/// Clone one for every thread. Logging never waits and does not allocate.
#[derive(Clone)]
pub struct Log {
    lines: Sender<Line>,
    clock: Clock,
    least: Level,
}

impl Log {
    pub fn error(&self, text: fmt::Arguments<'_>) {
        self.line(Level::Error, "ERROR", text);
    }
    pub fn warn(&self, text: fmt::Arguments<'_>) {
        self.line(Level::Warn, "WARN", text);
    }
    pub fn info(&self, text: fmt::Arguments<'_>) {
        self.line(Level::Info, "INFO", text);
    }

    /// In the form that `write_lines` gives to a module's lines.
    fn line(&self, level: Level, name: &str, text: fmt::Arguments<'_>) {
        if level <= self.least {
            let mut line = Line::new();
            // Writing to a `FixedStr` cannot fail.
            let _ = write!(line, "{} {name} {} {text}", self.clock.now(), Module::Shell);
            self.lines.push(line);
        }
    }

    /// Copies the log lines among the debug bytes of one tick to the terminal. `sites` is the
    /// table of the thread that emitted them, with the tick's new sites already added.
    ///
    /// It decodes everything the tick emitted, so it belongs on the recorder's or the
    /// housekeeping thread, and not on the one that ticks.
    pub fn module_lines(&self, debug: &[u8], sites: &Sites, module: Module, ctx: &Context) {
        let mut out = Lines { queue: &self.lines, line: Line::new() };
        // Nor can writing to a queue.
        let _ = write_lines(&mut out, debug, sites, module.name(), ctx, self.least);
    }
}

/// Puts each line written to it into the queue.
struct Lines<'a> {
    queue: &'a Sender<Line>,
    line: Line,
}

impl Write for Lines<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let (part, end) = match bytes.iter().position(|&byte| byte == b'\n') {
            Some(end) => (&bytes[..end], true),
            None => (bytes, false),
        };
        // `write!` hands over whole `str`s, and a line break never splits a character.
        let _ = self.line.push_str(str::from_utf8(part).unwrap_or("?"));
        if end {
            self.queue.push(std::mem::take(&mut self.line));
        }
        Ok(part.len() + usize::from(end))
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// The thread that writes.
pub struct Printer {
    thread: JoinHandle<()>,
    stop: Arc<AtomicBool>,
}

/// Starts logging to stderr, leaving out lines less severe than `least`.
pub fn start(clock: Clock, least: Level) -> io::Result<(Log, Printer)> {
    start_to(clock, least, io::stderr())
}

/// [`start`] with somewhere else to write to.
pub fn start_to(clock: Clock, least: Level, out: impl Write + Send + 'static) -> io::Result<(Log, Printer)> {
    let (lines, queue) = queue(ROOM);
    let stop = Arc::new(AtomicBool::new(false));
    let thread = thread::Builder::new().name("log".into()).spawn({
        let stop = stop.clone();
        move || print(&queue, &stop, out)
    })?;
    Ok((Log { lines, clock, least }, Printer { thread, stop }))
}

fn print(queue: &Receiver<Line>, stop: &AtomicBool, mut out: impl Write) {
    let mut reported = 0;
    loop {
        // Read before the queue, so that what was logged before the stop is still written.
        let stopping = stop.load(Ordering::Acquire);
        let wait = if stopping { Duration::ZERO } else { Duration::from_millis(100) };
        // Errors are ignored: a terminal that is gone must not end the stack.
        match queue.pop(wait) {
            Ok(line) => _ = writeln!(out, "{line}"),
            Err(RecvTimeoutError::Timeout) if !stopping => {}
            Err(_) => break,
        }
        let dropped = queue.dropped();
        if dropped != reported {
            let _ = writeln!(out, "{} log messages were lost here or a little later", dropped - reported);
            reported = dropped;
        }
    }
    let _ = out.flush();
}

impl Printer {
    /// Writes what was logged so far and ends the thread. Gives up after half a second, so
    /// that a blocked terminal cannot keep the process alive.
    pub fn finish(self) {
        self.stop.store(true, Ordering::Release);
        for _ in 0..100 {
            if self.thread.is_finished() {
                break;
            }
            thread::sleep(std::time::Duration::from_millis(5));
        }
    }
}

/// Prints what the user asked for, such as the usage text.
pub fn print_answer(text: fmt::Arguments<'_>) {
    let _ = writeln!(io::stdout(), "{text}");
}

/// Prints an error from before there is a [`Log`].
pub fn print_error(text: fmt::Arguments<'_>) {
    let _ = writeln!(io::stderr(), "{text}");
}

#[cfg(test)]
mod tests {
    use super::*;
    use base::ids::TeamColor;
    use base::time::Timestamp;
    use record::buffer::Buffer;
    use std::sync::Mutex;

    #[derive(Clone, Default)]
    struct Page(Arc<Mutex<Vec<u8>>>);

    impl Write for Page {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().write(bytes)
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl Page {
        fn text(&self) -> String {
            String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
        }
    }

    #[test]
    fn lines_have_a_time_and_a_level() {
        let page = Page::default();
        let (log, printer) = start_to(Clock::start(), Level::Warn, page.clone()).unwrap();
        log.error(format_args!("disk {}", "full"));
        log.warn(format_args!("late"));
        log.info(format_args!("nobody needs this"));
        printer.finish();
        let text = page.text();
        let lines: Vec<_> = text.lines().map(|line| line.split_once("s ").unwrap()).collect();
        assert_eq!(
            lines.iter().map(|line| line.1).collect::<Vec<_>>(),
            ["ERROR shell disk full", "WARN shell late"]
        );
        assert!(lines[0].0.parse::<f64>().unwrap() > 1.7e9);
    }

    #[test]
    fn module_lines_are_copied() {
        let page = Page::default();
        let (log, printer) = start_to(Clock::start(), Level::Info, page.clone()).unwrap();
        let time = Timestamp::from_nanos(12_500_000_000);
        let ctx = Context { module: 4, team: Some(TeamColor::Blue), tick: 7, time, mirror: false };
        let mut buffer = Buffer::new(4096);
        let mut sites = Sites::default();
        log.module_lines(buffer.as_bytes(), &sites, Module::Soccer, &ctx);
        {
            let _sink = record::sink::install(&mut buffer, ctx);
            record::log::info!("role {} unfilled", 3);
            record::log::debug!("off");
            record::log::warn!("{}", "é".repeat(MAX_LINE));
        }
        sites.add(buffer.sites());
        log.module_lines(buffer.as_bytes(), &sites, Module::Soccer, &ctx);
        printer.finish();
        let text = page.text();
        assert!(
            text.starts_with("12.500000s INFO soccer blue ") && text.contains(": role 3 unfilled\n"),
            "{text}"
        );
        assert_eq!(text.lines().count(), 2);
        assert!(text.ends_with("éé…\n"), "the longest line has room: {text}");
    }

    #[test]
    fn a_line_that_is_too_long_is_cut() {
        let page = Page::default();
        let (log, printer) = start_to(Clock::start(), Level::Info, page.clone()).unwrap();
        log.info(format_args!("{}", "é".repeat(Line::CAPACITY)));
        log.info(format_args!("next"));
        printer.finish();
        let text = page.text();
        let lengths: Vec<_> = text.lines().map(str::len).collect();
        assert!(lengths[0] > Line::CAPACITY - 2 && lengths[0] <= Line::CAPACITY, "{lengths:?}");
        assert!(text.ends_with(" INFO shell next\n"));
    }

    #[test]
    fn a_blocked_terminal_blocks_nobody() {
        struct Stuck(Arc<Mutex<()>>, Page);
        impl Write for Stuck {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                drop(self.0.lock().unwrap());
                self.1.write(bytes)
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let (gate, page) = (Arc::new(Mutex::new(())), Page::default());
        let closed = gate.lock().unwrap();
        let out = Stuck(gate.clone(), page.clone());
        let (log, printer) = start_to(Clock::start(), Level::Info, out).unwrap();
        // This returns although nothing can be written.
        for i in 0..ROOM + 10 {
            log.info(format_args!("{i}"));
        }
        drop(closed);
        printer.finish();
        let text = page.text();
        assert!(text.contains(" shell 0\n") && text.contains("log messages were lost"), "{text}");
    }
}
