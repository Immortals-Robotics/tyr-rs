//! Starting a recording, and the configuration in it.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use base::time::{Timestamp, civil_from_days};
use config::{Change, changes_toml, schema_toml};
use record::recorder::{self, Producer, Recorder, Room};
use record::sessions::{Pruned, prune};
use record::store::{ConfigPart, Error, SegmentSize, Writer};

use crate::os::{self, Priority};
use crate::shell_cfg::{Cfg, Live, RecordingCfg};

/// Written to the session as the build that made it.
const BUILD: &str = concat!("tyr ", env!("CARGO_PKG_VERSION"));

pub struct Session<const N: usize> {
    /// The session's own directory.
    pub dir: PathBuf,
    pub recorder: Recorder,
    /// One per entry of `rooms`, in that order.
    pub producers: [Producer; N],
    /// What the retention limits cost. An `Err` means only that nothing was deleted.
    pub pruned: io::Result<Pruned>,
}

/// Starts the recording of a live run: deletes old sessions in `root` beyond the limits of `cfg`,
/// then does what [`begin`] does, with the configuration that `live` has in force. The driver
/// records later changes with [`record_config`].
pub fn start<const N: usize>(
    root: &Path,
    cfg: &RecordingCfg,
    live: &Live,
    now: Timestamp,
    rooms: [Room; N],
    size: SegmentSize,
) -> Result<Session<N>, Error> {
    fs::create_dir_all(root)?;
    // Leaves room for the new one.
    let keep = cfg.max_sessions.saturating_sub(1) as usize;
    let pruned = prune(root, keep, u64::from(cfg.max_size) * 1_000_000_000);
    let session = begin(root, &live.store().running(), live.version(), now, now, rooms, size)?;
    Ok(Session { pruned, ..session })
}

/// Creates a session in `root`, named by its creation, with `cfg` in it as `version`, and
/// starts the recorder thread, which has low priority. Deletes nothing.
///
/// `created` is the wall clock's time and `started` the first time on the clock of the run,
/// which differ in a replay and a simulation.
pub fn begin<const N: usize>(
    root: &Path,
    cfg: &Cfg,
    version: u64,
    created: Timestamp,
    started: Timestamp,
    rooms: [Room; N],
    size: SegmentSize,
) -> Result<Session<N>, Error> {
    let mut writer = create(root, created, started, size)?;
    writer.config(ConfigPart::Schema, version, started, schema_toml(&config::schema::<Cfg>()).as_bytes())?;
    writer.config(ConfigPart::Values, version, started, config::to_text(cfg).as_bytes())?;
    let dir = writer.dir().to_path_buf();
    // A recorder at normal priority is still a recorder, and there is nobody to tell here.
    let (recorder, producers) = recorder::start(writer, rooms, || _ = os::set_priority(Priority::Low))?;
    Ok(Session { dir, recorder, producers, pruned: Ok(Pruned::default()) })
}

/// Records that `cfg` is in force as `version` from `now` on. The thread that publishes a
/// configuration calls it for every version, with the value it published
/// (`Store::running`, not `Store::value`) and the [`Room`] of
/// [`CONFIG_ROOM`](crate::streams::CONFIG_ROOM).
///
/// The values are written in full, for replay, and `changes` beside them, for people.
pub fn record_config(rec: &mut Producer, version: u64, now: Timestamp, cfg: &Cfg, changes: &[Change]) {
    rec.config(ConfigPart::Values, version, now, config::to_text(cfg).as_bytes());
    if !changes.is_empty() {
        rec.config(ConfigPart::Change, version, now, changes_toml(changes).as_bytes());
    }
}

/// The most sessions that can begin in one second.
const MAX_IN_ONE_SECOND: u32 = 100;

/// The name says when the session began; a second one in the same second gets a number.
fn create(root: &Path, created: Timestamp, started: Timestamp, size: SegmentSize) -> Result<Writer, Error> {
    let name = dir_name(created);
    for number in 1..=MAX_IN_ONE_SECOND {
        let dir = if number == 1 { root.join(&name) } else { root.join(format!("{name}-{number}")) };
        match Writer::create(&dir, created, started, BUILD, size) {
            Err(Error::Io(error)) if error.kind() == io::ErrorKind::AlreadyExists => {}
            result => return result,
        }
    }
    let error = format!("{MAX_IN_ONE_SECOND} sessions named {name} exist already in {}", root.display());
    Err(io::Error::new(io::ErrorKind::AlreadyExists, error).into())
}

/// `2026-12-25_08-24-02`, in UTC. The names sort by time, and Windows accepts them.
pub fn dir_name(time: Timestamp) -> String {
    const DAY: i64 = 86_400;
    let seconds = time.as_nanos().div_euclid(1_000_000_000);
    let (year, month, day) = civil_from_days(seconds.div_euclid(DAY) as i32);
    let second = seconds.rem_euclid(DAY);
    let (hour, minute, second) = (second / 3600, second / 60 % 60, second % 60);
    format!("{year:04}-{month:02}-{day:02}_{hour:02}-{minute:02}-{second:02}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_of_known_moments() {
        // Checked with `date -u -d @<seconds>`.
        for (seconds, name) in [
            (0, "1970-01-01_00-00-00"),
            (951_782_399, "2000-02-28_23-59-59"),
            (951_782_400, "2000-02-29_00-00-00"),
            (951_868_800, "2000-03-01_00-00-00"),
            (1_709_208_000, "2024-02-29_12-00-00"),
            (1_735_689_599, "2024-12-31_23-59-59"),
            (1_735_689_600, "2025-01-01_00-00-00"),
            (1_740_787_199, "2025-02-28_23-59-59"),
            (1_740_787_200, "2025-03-01_00-00-00"),
            (4_107_542_399, "2100-02-28_23-59-59"),
            (4_107_542_400, "2100-03-01_00-00-00"),
            (-1, "1969-12-31_23-59-59"),
        ] {
            assert_eq!(dir_name(Timestamp::from_nanos(seconds * 1_000_000_000)), name);
        }
        assert_eq!(dir_name(Timestamp::from_nanos(-1)), "1969-12-31_23-59-59");
        assert_eq!(dir_name(Timestamp::from_nanos(i64::MIN)), "1677-09-21_00-12-43");
        assert_eq!(dir_name(Timestamp::MAX), "2262-04-11_23-47-16");
    }
}
