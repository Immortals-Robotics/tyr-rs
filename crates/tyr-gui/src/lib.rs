//! The GUI of the Immortals stack.
//!
//! It is to the stack what a profiler's viewer is to a game: a separate process that reads
//! the recording the stack writes, live or finished, and shows it. It links no module crate.
//! Everything it knows about the world it decodes from the recording by the schema stored
//! there, so an old recording stays readable and a crash here cannot touch the robots.
//!
//! What it tells a running stack goes over the stack's control socket, and what the stack
//! made of it comes back through the recording like everything else.
//!
//! - [`source`] opens a session and indexes it on a worker thread ([`index`]).
//! - [`transport`] is the one time cursor; every pane shows the session at that moment.
//! - [`link`] is the connection to the stack; [`controls`] is what the window always shows
//!   of it: the emergency stop, the teams' switches, the robots held by hand.
//! - [`gamepad`] reads the gamepad that drives a robot on the bench, and stops everything.
//! - [`ops`] is what the shell recorded about people and robots: owners, halts, reports.
//! - [`panes`] are the docked views; [`widgets`] is what they share.
//! - [`tyr`] runs the stack's program; [`replay`] runs the recorded game again with it, from the
//!   cursor on, and switches between the original and what came out.
//! - [`simulator`] and [`gc`] are the connections to a simulator and to a game controller; [`service`]
//!   is a program that this window runs.
//! - [`demo`] writes a made-up session and plays a stack, for trying the GUI without one.
//!
//! Unlike the rest of the workspace this crate calls the maths functions of `f32` and `f64`
//! directly: nothing it computes is replayed or compared across machines.

pub mod app;
pub mod cfg;
pub mod controls;
pub mod demo;
pub mod dock;
pub mod gamepad;
pub mod gc;
pub mod index;
pub mod layout;
pub mod link;
pub mod numfmt;
pub mod ops;
pub mod panes;
pub mod replay;
pub mod service;
pub mod settings;
pub mod simulator;
pub mod sites;
pub mod source;
#[cfg(test)]
mod testing;
pub mod theme;
pub mod timefmt;
pub mod timeline;
pub mod transport;
pub mod tyr;
pub mod widgets;

use std::io::Write as _;
use std::path::PathBuf;
use std::pin::pin;
use std::process::ExitCode;
use std::sync::Arc;
use std::task::{Context, Poll, Wake, Waker};
use std::thread::Thread;

use app::{App, Start};

const USAGE: &str = "\
Usage: tyr-gui [PATH] [options]

  PATH          a recorded session, or a directory of sessions (default: sessions)
  --demo        show a made-up session that keeps growing, with a made-up stack to control
  --port N      the control port of the stack on this machine (default: 5680)
  --write-demo DIR
                write two minutes of the made-up session into the new directory DIR
  --help, -h    show this text
  --version     show the version
";

fn has_x11() -> bool {
    std::env::var_os("DISPLAY").is_some_and(|display| !display.is_empty())
}

/// Whether the windows are Wayland's own. X11 is taken where there is one, which is nearly
/// everywhere. Wayland says to no program where its windows are, so no tab could be dragged from
/// one to another. And it stops asking for frames of the main window when that is covered, and all
/// windows would freeze with it, STOP too.
fn on_wayland() -> bool {
    cfg!(target_os = "linux") && !has_x11()
}

/// Runs the viewer with the arguments of the command line, the program name left out.
pub fn run(args: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    let mut start = Start::Nothing;
    let mut port = base::msg::control::PORT;
    let mut args = args;
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--help" | "-h") => return say(USAGE.trim_end(), ExitCode::SUCCESS),
            Some("--version") => {
                return say(concat!("tyr-gui ", env!("CARGO_PKG_VERSION")), ExitCode::SUCCESS);
            }
            Some("--demo") => start = Start::Demo,
            Some("--port") => {
                let given = args.next().and_then(|port| port.to_str()?.parse().ok());
                let Some(given) = given.filter(|port| *port != 0) else {
                    return say("tyr-gui: --port needs a number from 1 to 65535", ExitCode::from(2));
                };
                port = given;
            }
            Some("--write-demo") => {
                let Some(dir) = args.next().map(PathBuf::from) else {
                    return say("tyr-gui: --write-demo needs a directory", ExitCode::from(2));
                };
                return match demo::write(&dir, demo::now(), 120.0) {
                    Ok(()) => say(&format!("wrote {}", dir.display()), ExitCode::SUCCESS),
                    Err(error) => {
                        say(&format!("tyr-gui: cannot write {}: {error}", dir.display()), ExitCode::FAILURE)
                    }
                };
            }
            Some(option) if option.starts_with('-') => {
                return say(
                    &format!("tyr-gui: unknown option {option}\n\n{}", USAGE.trim_end()),
                    ExitCode::from(2),
                );
            }
            _ => start = Start::Path(PathBuf::from(arg)),
        }
    }

    // The window and GL crates report through `log`; without this their complaints are lost.
    // A second call cannot happen, and a logger that is already set is as good.
    let _ = log::set_logger(&Stderr);
    log::set_max_level(log::LevelFilter::Warn);

    let options = eframe::NativeOptions {
        event_loop_builder: Some(Box::new(|_builder| {
            #[cfg(target_os = "linux")]
            if has_x11() {
                use winit::platform::x11::EventLoopBuilderExtX11 as _;
                _builder.with_x11();
            }
        })),
        viewport: egui::ViewportBuilder::default().with_title("Tyr").with_inner_size([1600.0, 900.0]),
        renderer: eframe::Renderer::Glow,
        // `app::Pace` does it for all windows at once.
        glow_options: eframe::egui_glow::GlowConfiguration { vsync: false, ..Default::default() },
        ..Default::default()
    };
    match eframe::run_native(NAME, options, Box::new(|cc| Ok(Box::new(App::new(cc, start, port))))) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => say(&format!("tyr-gui: cannot open a window: {error}"), ExitCode::FAILURE),
    }
}

/// By this name the system knows the window, and what it stores for it.
pub(crate) const NAME: &str = "tyr-gui";

/// Writes a line to the terminal: stdout for an answer, stderr for a complaint.
fn say(text: &str, code: ExitCode) -> ExitCode {
    // A closed pipe is nobody left to tell.
    if code == ExitCode::SUCCESS {
        let _ = writeln!(std::io::stdout(), "{text}");
    } else {
        let _ = writeln!(std::io::stderr(), "{text}");
    }
    code
}

/// Sends the warnings and errors of the libraries under the window to stderr.
struct Stderr;

impl log::Log for Stderr {
    fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
        metadata.level() <= log::Level::Warn
    }

    fn log(&self, record: &log::Record<'_>) {
        if self.enabled(record.metadata()) {
            let level = record.level().as_str().to_ascii_lowercase();
            let _ = writeln!(std::io::stderr(), "tyr-gui: {level}: {}: {}", record.target(), record.args());
        }
    }

    fn flush(&self) {}
}

/// Runs a future to its end on this thread, sleeping while it waits.
pub fn block_on<F: Future>(future: F) -> F::Output {
    struct Unpark(Thread);
    impl Wake for Unpark {
        fn wake(self: Arc<Self>) {
            self.0.unpark();
        }
    }
    let waker = Waker::from(Arc::new(Unpark(std::thread::current())));
    let mut context = Context::from_waker(&waker);
    let mut future = pin!(future);
    loop {
        match future.as_mut().poll(&mut context) {
            Poll::Ready(output) => return output,
            // A wake-up that came before this is kept as a token, so none is missed.
            Poll::Pending => std::thread::park(),
        }
    }
}
