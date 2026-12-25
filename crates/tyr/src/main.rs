//! The stack binary.

use std::fs;
use std::process::ExitCode;

use base::time::Timestamp;
use config::{ProblemKind, Source};
use jobs::Jobs;
use record::log::Level;
use tyr::cli::{self, Args, Command, Record, ReplayArgs};
use tyr::clock::Clock;
use tyr::logging::{self, Log};
use tyr::shell_cfg::{Cfg, Live};
use tyr::{guard, os, replay};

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
        Command::Run(args) => run_live(args, &log),
        // Ctrl+C just ends it: there are no robots to halt.
        Command::Replay(args) => run_replay(args, clock.now(), &log),
        Command::Help | Command::Version => true,
    };
    printer.finish();
    if done { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}

fn run_live(args: &Args, log: &Log) -> bool {
    if let Err(error) = os::catch_stop_signals() {
        log.warn(format_args!("Ctrl+C will end the process without a final halt: {error}"));
    }
    if let Err(error) = os::prepare_process() {
        log.warn(format_args!("ticks may be late: {error}"));
    }

    let live = Live::open(&args.config, &args.user);
    let usable = report_problems(&live, log);
    if usable {
        describe(args, &live, log);
    }
    usable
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
    let options = replay::Options { cfg, teams: args.teams, record: args.record.clone(), created: now };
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
            passed || !args.check
        }
        Err(error) => {
            log.error(format_args!("cannot replay {}: {error}", args.recording.display()));
            false
        }
    }
}

/// Logs what is wrong with the configuration. False when a file could not be used at all:
/// playing with defaults instead of what the team has tuned is worse than not starting.
fn report_problems(live: &Live, log: &Log) -> bool {
    let mut usable = true;
    for problem in live.store().problems() {
        if matches!(problem.kind, ProblemKind::File | ProblemKind::Syntax) {
            usable = false;
            log.error(format_args!("{problem}"));
        } else {
            log.warn(format_args!("{problem}"));
        }
    }
    let user =
        live.store().schema().iter().enumerate().filter(|(i, _)| live.store().source(*i) == Source::User);
    for (i, entry) in user {
        log.info(format_args!("{} = {} on this machine", entry.path, live.store().texts()[i]));
    }
    usable
}

fn describe(args: &Args, live: &Live, log: &Log) {
    let cfg = &live.store().value().shell;
    let teams = args.teams.unwrap_or(cfg.teams);
    log.info(format_args!(
        "would play live: teams {teams:?}, {} Hz, {} workers, vision {}, referee {}, link {:?}",
        cfg.tick_rate, cfg.workers, cfg.network.vision, cfg.network.referee, cfg.network.link
    ));
    match &args.record {
        Record::To(dir) => log.info(format_args!("would record to {}", dir.display())),
        Record::AsConfigured if cfg.recording.enabled => {
            log.info(format_args!("would record to {}", cfg.recording.dir));
        }
        Record::AsConfigured | Record::Off => log.info(format_args!("would not record")),
    }
}
