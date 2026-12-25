//! The stack binary.

use std::process::ExitCode;

use config::{ProblemKind, Source};
use record::log::Level;
use tyr::cli::{self, Args, Command, Driver, Record};
use tyr::clock::Clock;
use tyr::logging::{self, Log};
use tyr::shell_cfg::Live;
use tyr::{guard, os};

fn main() -> ExitCode {
    let args = match cli::parse(std::env::args_os().skip(1)) {
        Ok(Command::Run(args)) => args,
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
    if let Err(error) = os::catch_stop_signals() {
        log.warn(format_args!("Ctrl+C will end the process without a final halt: {error}"));
    }
    if let Err(error) = os::prepare_process() {
        log.warn(format_args!("ticks may be late: {error}"));
    }

    let live = Live::open(&args.config, &args.user);
    let usable = report_problems(&live, &log);
    if usable {
        describe(&args, &live, &log);
    }
    printer.finish();
    if usable { ExitCode::SUCCESS } else { ExitCode::FAILURE }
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
    match &args.driver {
        Driver::Live => log.info(format_args!(
            "would play live: teams {teams:?}, {} Hz, {} workers, vision {}, referee {}, link {:?}",
            cfg.tick_rate, cfg.workers, cfg.network.vision, cfg.network.referee, cfg.network.link
        )),
        Driver::Replay(session) => log.info(format_args!("would replay {}", session.display())),
    }
    match &args.record {
        Record::To(dir) => log.info(format_args!("would record to {}", dir.display())),
        Record::AsConfigured if cfg.recording.enabled && args.driver == Driver::Live => {
            log.info(format_args!("would record to {}", cfg.recording.dir));
        }
        Record::AsConfigured | Record::Off => log.info(format_args!("would not record")),
    }
}
