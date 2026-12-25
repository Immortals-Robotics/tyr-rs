//! `sim-logtool`: analyse recorded SSL game logs to calibrate the simulator.
//!
//! One subcommand per analysis; `inventory` only says what is in a log.

#![forbid(unsafe_code)]

mod args;
mod dynamics;
mod error;
mod json;
mod output;
mod reader;
mod vision;

use std::collections::BTreeMap;
use std::process::ExitCode;

use args::Command;
use error::Error;
use output::{progress, report};
use reader::{LogReader, Record};

fn main() -> ExitCode {
    let Err(error) = run() else { return ExitCode::SUCCESS };
    progress(format_args!("Error: {error}"));
    if matches!(error, Error::Usage(_)) { ExitCode::from(2) } else { ExitCode::FAILURE }
}

fn run() -> Result<(), Error> {
    match args::parse(std::env::args_os().skip(1)).map_err(Error::Usage)? {
        Command::Inventory { files, limit } => files.iter().try_for_each(|file| inventory(file, limit)),
        Command::Vision(args) => vision::run(args),
        Command::Dynamics(args) => dynamics::run(args),
        Command::Help(usage) => {
            report(format_args!("{}", usage.trim_end()));
            Ok(())
        }
    }
}

fn inventory(path: &std::path::Path, limit: u64) -> Result<(), Error> {
    let mut reader = LogReader::open(path)?;
    let mut kinds: BTreeMap<&'static str, u64> = BTreeMap::new();
    let mut per_camera: BTreeMap<u32, (u64, f64, f64)> = BTreeMap::new(); // frames, first, last t_capture
    let mut geometry = 0u64;
    let mut first_ns = None;
    let mut last_ns = 0i64;
    let mut ref_commands: BTreeMap<i32, u64> = BTreeMap::new();
    while let Some(entry) = reader.next_entry()? {
        first_ns.get_or_insert(entry.time_ns);
        last_ns = entry.time_ns;
        let name = match &entry.record {
            Record::Vision(p) => {
                if let Some(d) = &p.detection {
                    let e = per_camera.entry(d.camera_id).or_insert((0, d.t_capture, d.t_capture));
                    e.0 += 1;
                    e.2 = d.t_capture;
                }
                if p.geometry.is_some() {
                    geometry += 1;
                }
                "vision"
            }
            Record::Referee(r) => {
                *ref_commands.entry(r.command).or_default() += 1;
                "referee"
            }
            Record::Tracker(_) => "tracker",
            Record::Other => "other",
        };
        *kinds.entry(name).or_default() += 1;
        if limit > 0 && reader.count >= limit {
            break;
        }
    }
    let span = (last_ns - first_ns.unwrap_or(last_ns)) as f64 * 1e-9;
    report(format_args!("{}", path.display()));
    report(format_args!(
        "  records {} span {:.1} s decode_errors {} kinds {:?}",
        reader.count, span, reader.decode_errors, kinds
    ));
    report(format_args!("  geometry packets {}", geometry));
    for (cam, (n, t0, t1)) in &per_camera {
        let dt = t1 - t0;
        let hz = if dt > 0.0 { (*n as f64 - 1.0) / dt } else { 0.0 };
        report(format_args!("  camera {cam}: {n} frames, {hz:.2} Hz over {dt:.1} s"));
    }
    report(format_args!("  referee commands {:?}", ref_commands));
    Ok(())
}
