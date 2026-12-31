//! The recorded sessions of one directory, to open one of them.
//!
//! The directory is read by a short-lived thread, every couple of seconds while the pane is
//! in view, so that a session a stack has just begun appears by itself and a slow disk never
//! stops a frame.

use std::cmp::Ordering;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant};

use egui::{Button, RichText, TextStyle, Ui};
use record::sessions::Session;
use record::store::can_read;
use toml_edit::Table;

use super::{Action, Cx};
use crate::widgets::search::{self, Query};
use crate::widgets::table::{self, Column, Spec, TableState};
use crate::widgets::{centred_note, icons};
use crate::{settings, timefmt};

const REFRESH: Duration = Duration::from_secs(2);

fn is_readable(session: &Session) -> bool {
    session.version.is_some_and(can_read)
}

const COLUMNS: [Column; 4] = [
    Column { title: "Name", width: 230.0 },
    Column { title: "Created (UTC)", width: 125.0 },
    Column { title: "Size", width: 70.0 },
    Column { title: "State", width: 130.0 },
];
const CREATED: usize = 1;

#[derive(Default)]
pub struct State {
    search: String,
    table: TableState,
    selected: Option<PathBuf>,
    listing: Option<Listing>,
    /// The listing that is under way, and the directory it is of.
    pending: Option<(PathBuf, Receiver<Listing>)>,
    /// When the last listing was asked for.
    asked: Option<Instant>,
}

/// What a directory held.
struct Listing {
    root: PathBuf,
    sessions: Result<Vec<Session>, String>,
    /// There is no such directory.
    missing: bool,
}

pub fn ui(ui: &mut Ui, cx: &mut Cx<'_>, state: &mut State) {
    let root = absolute(cx.root);
    refresh(ui, state, &root);

    ui.horizontal(|ui| {
        if ui
            .button(icons::with(icons::OPEN, "Change..."))
            .on_hover_text("Pick a session or another directory of sessions")
            .clicked()
        {
            cx.actions.push(Action::PickFolder);
        }
        if icons::button(ui, icons::REFRESH, "Read the directory again").clicked() {
            ask(ui, state, &root);
        }
        let text = root.display().to_string();
        ui.add(egui::Label::new(RichText::new(&text).monospace()).truncate()).on_hover_text(&text);
    });

    let Some(listing) = state.listing.as_ref().filter(|listing| listing.root == root) else {
        ui.weak("Reading the directory...");
        return;
    };
    let sessions = match &listing.sessions {
        Ok(sessions) => sessions,
        Err(problem) => {
            ui.colored_label(ui.visuals().warn_fg_color, problem);
            return;
        }
    };
    if sessions.is_empty() {
        ui.weak(if listing.missing {
            format!("{} does not exist. A stack that records there makes it.", root.display())
        } else {
            format!("There are no recorded sessions in {}.", root.display())
        });
        return;
    }

    let shown = rows(sessions, &Query::parse(&state.search), state.table.sort);
    search::bar(ui, &mut state.search, "Search name or state", Some((shown.len(), sessions.len())));

    let open = cx.session.map(|session| absolute(session.dir));
    let selected = state.selected.as_ref().and_then(|path| sessions.iter().find(|s| s.path == *path));
    ui.horizontal(|ui| {
        let can_open = selected.is_some_and(|s| is_readable(s) && open.as_ref() != Some(&s.path));
        let button = ui.add_enabled(can_open, Button::new("Open"));
        let why_not = match selected {
            None => "Select a session first",
            Some(session) if !is_readable(session) => "This build cannot read its format",
            Some(_) => "It is open already",
        };
        let button = button.on_hover_text("Open the selected session").on_disabled_hover_text(why_not);
        if let (true, Some(session)) = (button.clicked(), selected) {
            cx.actions.push(Action::Open(session.path.clone()));
        }
        let button = ui.add_enabled(open.is_some(), Button::new("Close"));
        if button.on_hover_text("Close the open session").clicked() {
            cx.actions.push(Action::Close);
        }
    });

    let font = TextStyle::Body.resolve(ui.style());
    let height = ui.text_style_height(&TextStyle::Body) + 4.0;
    let (strong, normal, weak) =
        (ui.visuals().strong_text_color(), ui.visuals().text_color(), ui.visuals().weak_text_color());
    let (selection, open_mark) = (ui.visuals().selection.bg_fill, ui.visuals().selection.stroke.color);
    let painter = ui.painter().clone();
    let mut select = None;
    let spec = Spec {
        id: ui.scope_id().with("table"),
        columns: &COLUMNS,
        rows: shown.len(),
        row_height: height,
        sortable: true,
        scroll_to: None,
    };
    table::show(ui, spec, &mut state.table, |row, at| {
        let session = &sessions[shown[at]];
        let is_open = open.as_ref() == Some(&session.path);
        let response = row.response.clone();
        let is_selected = state.selected.as_ref() == Some(&session.path);
        if is_selected {
            row.mark(selection);
        } else if is_open {
            row.mark(selection.gamma_multiply(0.4));
        }
        if is_open {
            let painter = painter.with_clip_rect(response.interact_rect);
            painter.rect_filled(response.rect.with_max_x(response.rect.left() + 3.0), 0.0, open_mark);
        }
        let color = match (is_readable(session), is_open || is_selected) {
            (_, true) => strong,
            (true, false) => normal,
            (false, false) => weak,
        };
        row.text(&name(session), font.clone(), color);
        row.text(&timefmt::date(session.created), font.clone(), color);
        row.text(&timefmt::bytes(session.bytes), font.clone(), color);
        row.text(&state_text(session), font.clone(), color);
        if response.clicked() {
            select = Some(session.path.clone());
        }
        if response.double_clicked() && is_readable(session) && !is_open {
            cx.actions.push(Action::Open(session.path.clone()));
        }
        response.on_hover_text(hint(session, is_open));
    });
    if select.is_some() {
        state.selected = select;
    }
    if shown.is_empty() {
        centred_note(ui, ui.min_rect(), "No session matches the search.");
    }
}

pub fn save(state: &State, out: &mut Table) {
    out["search"] = toml_edit::value(state.search.as_str());
    state.table.save(out);
}

pub fn load(table: &Table) -> State {
    let mut state = State {
        search: settings::get_str(table, "search").unwrap_or_default().to_string(),
        table: TableState::load(table),
        ..State::default()
    };
    state.table.sort.get_or_insert((CREATED, true));
    state
}

/// Without looking at the disk, so that paths that were given in different ways compare.
fn absolute(path: &Path) -> PathBuf {
    std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf())
}

/// Takes in a listing that has arrived and asks for the next one when it is due.
fn refresh(ui: &Ui, state: &mut State, root: &Path) {
    if let Some((_, receiver)) = &state.pending {
        match receiver.try_recv() {
            Ok(listing) => {
                state.listing = Some(listing);
                state.pending = None;
            }
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => state.pending = None,
        }
    }
    let of_root = |other: &Path| other == root;
    let known = state.listing.as_ref().is_some_and(|listing| of_root(&listing.root));
    match &state.pending {
        // A directory that hangs, as one on a network can, must not collect threads.
        Some((pending, _)) if of_root(pending) => {}
        Some(_) => ask(ui, state, root),
        None => {
            if !known || state.asked.is_none_or(|asked| asked.elapsed() >= REFRESH) {
                ask(ui, state, root);
            }
        }
    }
    ui.ctx().request_repaint_after(REFRESH);
}

/// Reads the directory on a thread of its own. An older answer still under way is dropped.
fn ask(ui: &Ui, state: &mut State, root: &Path) {
    let (sender, receiver) = mpsc::channel();
    let (ctx, dir) = (ui.ctx().clone(), root.to_path_buf());
    state.asked = Some(Instant::now());
    let spawned = std::thread::Builder::new().name("sessions".into()).spawn(move || {
        // Nobody may be waiting any more; then the answer is of no use.
        let _ = sender.send(list(dir));
        ctx.request_repaint();
    });
    match spawned {
        Ok(_) => state.pending = Some((root.to_path_buf(), receiver)),
        Err(error) => {
            let problem = format!("Cannot start a thread to read {}: {error}", root.display());
            state.listing =
                Some(Listing { root: root.to_path_buf(), sessions: Err(problem), missing: false });
            state.pending = None;
        }
    }
}

fn list(root: PathBuf) -> Listing {
    let (sessions, missing) = match record::sessions::list(&root) {
        Ok(sessions) => (Ok(sessions), false),
        // As before the first recording, so it is no error.
        Err(error) if error.kind() == io::ErrorKind::NotFound && !root.exists() => (Ok(Vec::new()), true),
        Err(error) => (Err(format!("Cannot read {}: {error}", root.display())), false),
    };
    Listing { root, sessions, missing }
}

fn name(session: &Session) -> String {
    session.path.file_name().unwrap_or(session.path.as_os_str()).display().to_string()
}

fn state_text(session: &Session) -> String {
    match (is_readable(session), session.live) {
        (false, _) => match session.version {
            Some(version) => format!("format {version}, not readable"),
            None => "damaged header, not readable".to_string(),
        },
        (true, true) => "live".to_string(),
        (true, false) => "closed".to_string(),
    }
}

fn hint(session: &Session, is_open: bool) -> String {
    let what = match (is_readable(session), is_open, session.live) {
        (false, ..) => "Written in a format this build does not read.",
        (_, true, _) => "Open now.",
        (_, _, true) => "A stack is writing it. Double-click to follow it.",
        _ => "Double-click to open.",
    };
    format!("{}\n{what}", session.path.display())
}

/// The sessions to show, as positions in `sessions`, which is newest first. Sessions that
/// are equal in the sorted column stay newest first.
fn rows(sessions: &[Session], query: &Query, sort: Option<(usize, bool)>) -> Vec<usize> {
    let passes = |at: &usize| {
        let session = &sessions[*at];
        query.matches(&[&name(session), &state_text(session)])
    };
    let mut rows: Vec<usize> = (0..sessions.len()).filter(passes).collect();
    let Some((column, descending)) = sort else { return rows };
    rows.sort_by(|a, b| {
        let (a, b) = (&sessions[*a], &sessions[*b]);
        let order = match column {
            0 => name(a).cmp(&name(b)),
            CREATED => a.created.cmp(&b.created),
            2 => a.bytes.cmp(&b.bytes),
            3 => state_text(a).cmp(&state_text(b)),
            _ => Ordering::Equal,
        };
        if descending { order.reverse() } else { order }
    });
    rows
}

#[cfg(test)]
mod tests {
    use base::Timestamp;
    use record::store::FORMAT_VERSION;

    use super::*;
    use crate::demo;
    use crate::testing::TempDir;

    /// Newest first, as they are listed.
    fn sessions() -> Vec<Session> {
        let readable = Some(FORMAT_VERSION);
        let session = |name: &str, hour: i64, bytes, version, live| Session {
            path: Path::new("/sessions").join(name),
            created: Timestamp::from_nanos(hour * 3_600_000_000_000),
            version,
            live,
            bytes,
        };
        vec![
            session("final", 4, 100, readable, true),
            session("half", 3, 300, readable, false),
            session("Old", 2, 100, Some(FORMAT_VERSION + 1), false),
            session("friendly", 1, 200, readable, false),
        ]
    }

    /// A directory with two sessions and a directory that is none.
    fn two_demos(label: &str) -> (TempDir, Vec<Session>) {
        let dir = TempDir::new(label);
        for (name, start) in [("first", 1_000), ("second", 2_000)] {
            let start = Timestamp::from_nanos(start * 1_000_000_000);
            demo::write(&dir.path().join(name), start, 0.2).unwrap();
        }
        std::fs::create_dir(dir.path().join("not a session")).unwrap();
        let listed = list(dir.path().to_path_buf()).sessions.unwrap();
        (dir, listed)
    }

    #[test]
    fn rows_sort_by_each_column_and_ties_stay_newest_first() {
        let sessions = sessions();
        let sorted = |sort| rows(&sessions, &Query::default(), sort);
        assert_eq!(sorted(None), [0, 1, 2, 3]);
        assert_eq!(sorted(load(&Table::new()).table.sort), [0, 1, 2, 3], "newest first by default");
        assert_eq!(sorted(Some((CREATED, false))), [3, 2, 1, 0]);
        assert_eq!(sorted(Some((0, false))), [2, 0, 3, 1]);
        assert_eq!(sorted(Some((2, false))), [0, 2, 3, 1]);
        assert_eq!(sorted(Some((2, true))), [1, 3, 0, 2]);
        assert_eq!(sorted(Some((3, false))), [1, 3, 2, 0]);
        assert_eq!(sorted(Some((99, true))), [0, 1, 2, 3], "a column that does not exist sorts nothing");
    }

    #[test]
    fn the_search_looks_at_name_and_state() {
        let sessions = sessions();
        let found = |text| rows(&sessions, &Query::parse(text), None);
        assert_eq!(found("FINAL"), [0]);
        assert_eq!(found("closed"), [1, 3]);
        assert_eq!(found("closed -half"), [3]);
        assert_eq!(found("not readable"), [2]);
        assert_eq!(found("nothing"), [0; 0]);
    }

    #[test]
    fn the_state_says_what_can_be_done_with_a_session() {
        let sessions = sessions();
        let texts: Vec<_> = sessions.iter().map(state_text).collect();
        let unreadable = format!("format {}, not readable", FORMAT_VERSION + 1);
        assert_eq!(texts, ["live", "closed", unreadable.as_str(), "closed"]);
        let mut sessions = sessions;
        sessions[1].version = None;
        assert_eq!(state_text(&sessions[1]), "damaged header, not readable");
    }

    #[test]
    fn a_directory_is_listed_with_its_sessions_only() {
        let (dir, listed) = two_demos("list");
        assert_eq!(listed.iter().map(name).collect::<Vec<_>>(), ["second", "first"]);
        assert!(listed.iter().all(|session| is_readable(session) && !session.live && session.bytes > 0));
        std::fs::remove_dir_all(dir.path()).unwrap();
        let gone = list(dir.path().to_path_buf());
        assert!(gone.missing, "a directory that is not there must not look like an empty one");
        assert_eq!(gone.sessions.map(|sessions| sessions.len()), Ok(0));
    }

    #[test]
    fn what_was_set_up_survives_a_restart() {
        let mut state = load(&Table::new());
        state.search = "final -old".into();
        state.table = TableState { widths: vec![100.0, 90.0, 80.0, 70.0], sort: Some((2, false)) };
        let mut table = Table::new();
        save(&state, &mut table);
        let loaded = load(&table);
        assert_eq!((loaded.search, loaded.table), (state.search, state.table));
    }
}
