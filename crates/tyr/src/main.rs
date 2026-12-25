//! The stack binary.

use std::fs;
use std::path::Path;
#[cfg(feature = "hot-reload")]
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use base::time::Timestamp;
use config::{Problem, ProblemKind, Store};
use jobs::Jobs;
use playbook::Play;
use record::log::Level;
use tyr::cli::{self, Args, Command, PlaySource, ReplayArgs, TryArgs};
use tyr::clock::Clock;
use tyr::logging::{self, Log};
use tyr::modules::Modules;
#[cfg(feature = "hot-reload")]
use tyr::reload;
use tyr::shell_cfg::Cfg;
use tyr::{live, os, replay, tryout};

fn main() -> ExitCode {
    let command = match cli::parse(std::env::args_os().skip(1)) {
        Ok(command @ (Command::Run(_) | Command::Replay(_) | Command::Try(_))) => command,
        Ok(Command::Help) => {
            logging::print_answer(format_args!("{}", cli::USAGE.trim_end()));
            return ExitCode::SUCCESS;
        }
        Ok(Command::Version) => {
            logging::print_answer(format_args!("tyr {}", env!("CARGO_PKG_VERSION")));
            return ExitCode::SUCCESS;
        }
        Err(error) => {
            logging::print_error(format_args!("tyr: {error}\n\n{}", cli::USAGE.trim_end()));
            return ExitCode::from(2);
        }
    };

    guard::install_hook();
    let clock = Clock::start();
    let (log, printer) = match logging::start(clock, Level::Info) {
        Ok(started) => started,
        Err(error) => {
            logging::print_error(format_args!("tyr: cannot start the log thread: {error}"));
            return ExitCode::FAILURE;
        }
    };
    let done = match &command {
        Command::Run(args) => run_live(args, clock, &log),
        // Ctrl+C just ends these: there are no robots to halt.
        Command::Replay(args) if args.watch => {
            on_large_stack(&log, || replay_again_and_again(args, clock, &log))
        }
        Command::Replay(args) => on_large_stack(&log, || run_replay(args, clock.now(), &log, Modules::Real)),
        Command::Try(args) => on_large_stack(&log, || run_try(args, clock.now(), &log)),
        Command::Help | Command::Version => true,
    };
    printer.finish();
    if done { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}

/// The main thread of Windows has 1 MB, and a state of 200 kB that is made or read is on the stack more
/// than once.
fn on_large_stack(log: &Log, run: impl FnOnce() -> bool + Send) -> bool {
    std::thread::scope(|scope| {
        let thread = std::thread::Builder::new().name("main".into()).stack_size(8 << 20);
        match thread.spawn_scoped(scope, run) {
            // A panic was printed by its thread.
            Ok(thread) => thread.join().unwrap_or(false),
            Err(error) => {
                log.error(format_args!("cannot start a thread: {error}"));
                false
            }
        }
    })
}

fn run_live(args: &Args, clock: Clock, log: &Log) -> bool {
    #[cfg(feature = "hot-reload")]
    let args = &Args { library: library(log), ..args.clone() };
    if let Err(error) = os::catch_stop_signals() {
        log.warn(format_args!("Ctrl+C will end the process without a final halt: {error}"));
    }
    if let Err(error) = os::prepare_process() {
        log.warn(format_args!("ticks may be late: {error}"));
    }
    match live::run(args, clock, Arc::default(), log) {
        // What failed is in the log already.
        Ok(outcome) => outcome.failure.is_none(),
        Err(error) => {
            log.error(format_args!("cannot play: {error}"));
            false
        }
    }
}

/// Where the AI is built, if that is known.
#[cfg(feature = "hot-reload")]
fn library(log: &Log) -> Option<PathBuf> {
    reload::library()
        .inspect_err(|error| log.warn(format_args!("the AI is not reloaded, its place is unknown: {error}")))
        .ok()
}

/// Replays with the AI that is linked in, and then with each one that is built. Only Ctrl+C ends it.
#[cfg(feature = "hot-reload")]
fn replay_again_and_again(args: &ReplayArgs, clock: Clock, log: &Log) -> bool {
    let Some(library) = library(log) else { return false };
    let mut watcher = reload::Watcher::new(&library);
    let mut modules = Modules::Real;
    loop {
        // What failed may be mended by the next one, or by an edit of the configuration.
        run_replay(args, clock.now(), log, modules);
        log.info(format_args!("this runs again when {} is built", library.display()));
        modules = loop {
            match watcher.poll() {
                Some(Ok(code)) => break Modules::Loaded(code),
                Some(Err(error)) => log.error(format_args!("{error}")),
                None => {}
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        };
    }
}

#[cfg(not(feature = "hot-reload"))]
fn replay_again_and_again(_: &ReplayArgs, _: Clock, log: &Log) -> bool {
    log.error(format_args!("--watch needs a build with the AI in a library: --features hot-reload"));
    false
}

/// The values in a file, or `None` when it cannot be used, which is logged like any problem in it.
fn read<T: config::Config + Default>(path: &Path, log: &Log) -> Option<T> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) => {
            log.error(format_args!("{}: {error}", path.display()));
            return None;
        }
    };
    let (value, problems) = config::from_text::<T>(&text);
    is_usable(&problems, format_args!("{}", path.display()), log).then_some(value)
}

/// The configuration that a stack started with these files has, or `None` when one cannot be used. As
/// for playing live, `user` may be missing.
fn read_both(project: &Path, user: &Path, log: &Log) -> Option<Cfg> {
    let store = Store::<Cfg>::open(project, user);
    let name = format_args!("{} with {} on top", project.display(), user.display());
    is_usable(store.problems(), name, log).then(|| store.running())
}

/// Logs the problems of the configuration that is called `name`. Returns whether all of its text
/// could be read.
fn is_usable(problems: &[Problem], name: std::fmt::Arguments<'_>, log: &Log) -> bool {
    problems.iter().for_each(|problem| log.warn(format_args!("{problem}")));
    let is_usable =
        !problems.iter().any(|problem| matches!(problem.kind, ProblemKind::File | ProblemKind::Syntax));
    if !is_usable {
        log.error(format_args!("{name} cannot be used"));
    }
    is_usable
}

/// For a run that nothing in real time depends on. The thread that asks is one more.
fn workers() -> Jobs {
    let workers = std::thread::available_parallelism().map_or(0, |cores| cores.get().min(8) - 1);
    Jobs::new(workers, "worker", Some(|_| guard::guard_worker()))
}

/// Returns whether the free kick was played, however it went.
fn run_try(args: &TryArgs, now: Timestamp, log: &Log) -> bool {
    let store = Store::<Cfg>::open(&args.config, &args.user);
    store.problems().iter().for_each(|problem| log.warn(format_args!("{problem}")));
    let cfg = store.running();
    let play = match &args.play {
        PlaySource::File(path) => read::<Play>(path, log),
        PlaySource::Named(name) => {
            let play = cfg.soccer.plays.list.iter().find(|play| play.name.as_str() == name);
            if play.is_none() {
                log.error(format_args!("there is no play `{name}` in {}", args.config.display()));
            }
            play.copied()
        }
    };
    let Some(play) = play else { return false };
    let options = tryout::Options {
        cfg,
        play,
        ball: args.ball,
        opponents: args.opponents,
        seed: args.seed,
        record: args.record.clone().map(|root| (root, now)),
    };
    match tryout::run(&options, workers()) {
        Ok(report) => {
            report.to_string().lines().for_each(|line| logging::print_answer(format_args!("{line}")));
            if let Some(session) = &report.session {
                log.info(format_args!("recorded to {}", session.display()));
            }
            true
        }
        Err(error) => {
            log.error(format_args!("{error}"));
            false
        }
    }
}

/// Returns whether the replay ran, and with `--check` whether it also passed.
fn run_replay(args: &ReplayArgs, now: Timestamp, log: &Log, modules: Modules) -> bool {
    let cfg = match (&args.config, &args.user) {
        (None, _) => None,
        (Some(project), None) => Some(read::<Cfg>(project, log)),
        (Some(project), Some(user)) => Some(read_both(project, user, log)),
    };
    let cfg = match cfg {
        None => None,
        Some(Some(cfg)) => Some(cfg),
        Some(None) => return false,
    };
    let options = replay::Options {
        cfg,
        teams: args.teams,
        from: args.from,
        to: args.to,
        record: args.record.clone(),
        created: now,
        modules,
    };
    match replay::run(&args.recording, &options, workers()) {
        Ok(report) => {
            report.to_string().lines().for_each(|line| log.info(format_args!("{line}")));
            let passed = report.passed();
            if args.check && !passed {
                log.error(format_args!("the check failed"));
            }
            // The report says it, and somebody asked for the recording.
            report.record_error.is_none() && (passed || !args.check)
        }
        Err(error) => {
            log.error(format_args!("cannot replay {}: {error}", args.recording.display()));
            false
        }
    }
}
