//! The stack binary.

use std::fs;
#[cfg(feature = "hot-reload")]
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use base::time::Timestamp;
use config::ProblemKind;
use jobs::Jobs;
use record::log::Level;
use tyr::cli::{self, Args, Command, ReplayArgs};
use tyr::clock::Clock;
use tyr::logging::{self, Log};
use tyr::modules::Modules;
#[cfg(feature = "hot-reload")]
use tyr::reload;
use tyr::shell_cfg::Cfg;
use tyr::{live, os, replay};

fn main() -> ExitCode {
    let command = match cli::parse(std::env::args_os().skip(1)) {
        Ok(command @ (Command::Run(_) | Command::Replay(_))) => command,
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
        // Ctrl+C just ends it: there are no robots to halt.
        Command::Replay(args) if args.watch => replay_again_and_again(args, clock, &log),
        Command::Replay(args) => run_replay(args, clock.now(), &log, Modules::Real),
        Command::Help | Command::Version => true,
    };
    printer.finish();
    if done { ExitCode::SUCCESS } else { ExitCode::FAILURE }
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

/// Returns whether the replay ran, and with `--check` whether it also passed.
fn run_replay(args: &ReplayArgs, now: Timestamp, log: &Log, modules: Modules) -> bool {
    let mut cfg = None;
    if let Some(path) = &args.config {
        let text = match fs::read_to_string(path) {
            Ok(text) => text,
            Err(error) => {
                log.error(format_args!("{}: {error}", path.display()));
                return false;
            }
        };
        let (value, problems) = config::from_text::<Cfg>(&text);
        problems.iter().for_each(|problem| log.warn(format_args!("{problem}")));
        if problems.iter().any(|problem| matches!(problem.kind, ProblemKind::File | ProblemKind::Syntax)) {
            log.error(format_args!("{} cannot be used", path.display()));
            return false;
        }
        cfg = Some(value);
    }
    let options =
        replay::Options { cfg, teams: args.teams, record: args.record.clone(), created: now, modules };
    // The replaying thread is one more.
    let workers = std::thread::available_parallelism().map_or(0, |cores| cores.get().min(8) - 1);
    let jobs = Jobs::new(workers, "worker", Some(|_| guard::guard_worker()));
    match replay::run(&args.recording, &options, jobs) {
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
