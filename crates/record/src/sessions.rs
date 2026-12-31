//! The directory that holds the sessions: listing it and keeping it from filling the disk.

use std::fs;
use std::io::{self, Read as _};
use std::path::{Path, PathBuf};

use base::time::Timestamp;

use crate::pack;
use crate::segment::{self, Header};
use crate::store::{LOCK_FILE, can_read, has_writer};

/// Added to the name of a session just before it is deleted, so that an interrupted
/// deletion does not leave half a session under its old name.
const DOOMED: &str = ".deleting";

pub struct Session {
    pub path: PathBuf,
    /// When it was created, as Unix time. Zero when `version` is `None`.
    pub created: Timestamp,
    /// The format version in its header. [`can_read`] says whether this build reads it.
    /// `None` when there is a first segment, but its header is damaged or cannot be read.
    pub version: Option<u32>,
    /// A writer has it open.
    pub live: bool,
    /// Size on disk.
    pub bytes: u64,
}

/// The sessions in `dir`, newest first. Anything that is not a session is left
/// out, and so is one whose writer has not finished creating it or died doing so.
pub fn list(dir: &Path) -> io::Result<Vec<Session>> {
    let mut sessions = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        // Not following links: a session elsewhere is not this directory's to prune.
        if !entry.file_type()?.is_dir() || is_doomed(&entry.path()) {
            continue;
        }
        let path = entry.path();
        let header = read_header(&path);
        // Asked second: a writer may finish the header at any time.
        if header.is_none() && segment::is_unfinished(&path) {
            continue;
        }
        sessions.push(Session {
            created: header.map_or(Timestamp::ZERO, |header| Timestamp::from_nanos(header.created as i64)),
            version: header.map(|header| header.version),
            live: has_writer(&path),
            bytes: size_of_files(&path),
            path,
        });
    }
    sessions.sort_by_key(|session| std::cmp::Reverse(session.created));
    Ok(sessions)
}

/// Whether `dir` holds a session, readable or not.
pub fn is_session(dir: &Path) -> bool {
    segment::open_file(dir, 0).is_ok()
}

fn read_header(session: &Path) -> Option<Header> {
    let mut bytes = [0; 40];
    segment::open_file(session, 0).ok()?.read_exact(&mut bytes).ok()?;
    Header::decode(&bytes)
}

/// Files that vanish while being counted count as nothing.
fn size_of_files(dir: &Path) -> u64 {
    let Ok(entries) = fs::read_dir(dir) else { return 0 };
    entries.filter_map(|entry| Some(entry.ok()?.metadata().ok()?.len())).sum()
}

/// What is left when a writer died while it was creating the session: its lock, perhaps a first
/// segment without a header, and nothing else.
fn is_orphan(dir: &Path) -> io::Result<bool> {
    let mut locked = false;
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if path == dir.join(LOCK_FILE) {
            locked = true;
        } else if path != segment::path(dir, 0) {
            return Ok(false);
        }
    }
    Ok(locked && !has_writer(dir) && segment::is_unfinished(dir))
}

fn is_doomed(path: &Path) -> bool {
    path.extension().is_some_and(|extension| extension == &DOOMED[1..])
}

#[derive(Debug, Default)]
pub struct Pruned {
    pub deleted: usize,
    pub bytes: u64,
    /// Sessions that should have gone but could not be deleted, for example because
    /// a viewer has them open on Windows.
    pub failed: usize,
}

/// Deletes the oldest sessions in `dir` until at most `max_sessions` are left and they take
/// at most `max_bytes`. Live sessions count towards both but are never deleted. Nothing
/// else calls this: a session is only ever deleted by asking for it. One without a readable header
/// stays and does not count, since nobody knows how old it is or whether it is ours.
///
/// Also deletes what is left of sessions whose writer died while creating them, which
/// [`list`] does not show, and the files that are left when a writer died while packing. Do not
/// call it while another process may be creating a session: there is a moment in which that
/// looks the same.
pub fn prune(dir: &Path, max_sessions: usize, max_bytes: u64) -> io::Result<Pruned> {
    let mut pruned = Pruned::default();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        // The first is what an interrupted call began.
        if entry.file_type()?.is_dir()
            && (is_doomed(&entry.path()) || is_orphan(&entry.path()).unwrap_or(false))
            && fs::remove_dir_all(entry.path()).is_err()
        {
            pruned.failed += 1;
        }
    }
    // Only a format that is known says which files are not needed.
    let is_ours = |session: &&Session| session.version.is_some_and(can_read) && !session.live;
    for session in list(dir)?.iter().filter(is_ours) {
        // What cannot be deleted now only takes space until the next time.
        let _ = pack::tidy(&session.path);
    }
    let mut sessions = list(dir)?;
    sessions.retain(|session| session.version.is_some());
    let mut count = sessions.len();
    let mut bytes: u64 = sessions.iter().map(|session| session.bytes).sum();
    for session in sessions.iter().rev() {
        if count <= max_sessions && bytes <= max_bytes {
            break;
        }
        // A writer never opens an existing session, so one that is not live stays that way.
        if session.live {
            continue;
        }
        let mut doomed = session.path.clone().into_os_string();
        doomed.push(DOOMED);
        if fs::rename(&session.path, &doomed).and_then(|()| fs::remove_dir_all(&doomed)).is_err() {
            pruned.failed += 1;
            continue;
        }
        count -= 1;
        bytes -= session.bytes;
        pruned.deleted += 1;
        pruned.bytes += session.bytes;
    }
    Ok(pruned)
}
