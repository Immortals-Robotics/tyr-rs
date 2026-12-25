//! The stack binary.

use std::fs;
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
use tyr::shell_cfg::Cfg;
use tyr::{guard, live, os, replay};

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
        Command::Replay(args) => run_replay(args, clock.now(), &log),
        Command::Help | Command::Version => true,
    };
    printer.finish();
    if done { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}

fn run_live(args: &Args, clock: Clock, log: &Log) -> bool {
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

/// Returns whether the replay ran, and with `--check` whether it also passed.
fn run_replay(args: &ReplayArgs, now: Timestamp, log: &Log) -> bool {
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
    let options = replay::Options {
        cfg,
        teams: args.teams,
        record: args.record.clone(),
        created: now,
        modules: Modules::Real,
    };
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
