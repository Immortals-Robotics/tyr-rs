//! Which call sites the viewer shows, and how it names where an item came from.
//!
//! That is the viewer's own choice of what to look at, and it works on any recording. It is
//! not the switch that makes the stack emit a site or not. That one is in the stack, and
//! [`Switched`] is how the session says it was set.

use std::collections::{HashMap, HashSet};

use base::{Module, TeamColor, Timestamp};
use record::schema::Value;
use toml_edit::{Array, Table, value};

use crate::ops;
use crate::panes::Session;

/// The call sites hidden in the viewer. A site id is a hash of the file, kind and name of
/// the site (see `record::sink`), so the choice survives edits to the code and carries over
/// to recordings from other machines.
#[derive(Default)]
pub struct SiteFilter {
    hidden: HashSet<u32>,
    /// Counts the changes, so a pane can tell that what it prepared is stale.
    pub generation: u64,
}

impl SiteFilter {
    pub fn is_visible(&self, site: u32) -> bool {
        !self.hidden.contains(&site)
    }

    pub fn set_visible(&mut self, site: u32, visible: bool) {
        let changed = if visible { self.hidden.remove(&site) } else { self.hidden.insert(site) };
        self.generation += u64::from(changed);
    }

    /// Shows `sites` and nothing else of `all`.
    pub fn solo(&mut self, sites: &[u32], all: impl Iterator<Item = u32>) {
        for site in all {
            self.set_visible(site, sites.contains(&site));
        }
    }

    pub fn hidden_count(&self) -> usize {
        self.hidden.len()
    }

    pub fn save(&self, out: &mut Table) {
        let mut hidden: Vec<i64> = self.hidden.iter().map(|site| i64::from(*site)).collect();
        hidden.sort_unstable();
        out["hidden"] = value(Array::from_iter(hidden));
    }

    pub fn load(table: &Table) -> Self {
        let hidden = table.get("hidden").and_then(|hidden| hidden.as_array());
        let sites = hidden.into_iter().flatten().filter_map(|site| u32::try_from(site.as_integer()?).ok());
        Self { hidden: sites.collect(), generation: 0 }
    }
}

/// The call sites that the stack records or leaves out against what their emitters declare,
/// at the cursor.
///
/// It is read from the session: the stack records the whole set whenever it changes, in a
/// message called `Sites`. So the newest record says all, no record means that nothing is
/// switched, and what another window or an earlier one switched is known here too.
#[derive(Debug, Default)]
pub struct Switched {
    /// The session's serial number and the record that `forced` was read from.
    seen: Option<(u64, Option<u64>)>,
    forced: HashMap<u32, bool>,
}

impl Switched {
    /// Brings it up to date with `session` at the moment `at`.
    pub fn update(&mut self, session: Option<&Session<'_>>, at: Timestamp) {
        let Some(session) = session else {
            *self = Self::default();
            return;
        };
        let record = ops::message_at(session.reader, None, "Sites", at);
        if self.seen == Some((session.serial, record)) {
            return;
        }
        self.seen = Some((session.serial, record));
        self.forced.clear();
        let Some((_, value)) = ops::message(session.reader, record) else { return };
        let Some(Value::List(switched)) = value.field("switched") else { return };
        for entry in switched {
            let site = match entry.field("site") {
                Some(Value::Uint(site)) => u32::try_from(*site).ok(),
                _ => None,
            };
            if let Some((site, enabled)) = site.zip(entry.field("enabled").and_then(ops::boolean)) {
                self.forced.insert(site, enabled);
            }
        }
    }

    /// Whether the site is forced on or off. `None` for one that is left as declared.
    pub fn forced(&self, site: u32) -> Option<bool> {
        self.forced.get(&site).copied()
    }
}

/// `soccer`, or `module 9` for a number this build does not know.
pub fn module_name(module: u8) -> String {
    Module::from_u8(module).map_or_else(|| format!("module {module}"), |module| module.name().to_string())
}

/// `soccer blue`, `vision`: a module and the team it ticks for.
pub fn stream_name(module: u8, team: Option<TeamColor>) -> String {
    match team {
        Some(team) => format!("{} {team}", module_name(module)),
        None => module_name(module),
    }
}

/// The crate a source file belongs to and the path within it: `crates/soccer/src/plays/kickoff.rs`
/// gives `("soccer", "plays/kickoff.rs")`. A path of another shape is returned whole.
pub fn split_file(file: &str) -> (&str, &str) {
    let inside = file.strip_prefix("crates/").and_then(|rest| rest.split_once('/'));
    match inside {
        Some((name, rest)) => (name, rest.strip_prefix("src/").unwrap_or(rest)),
        None => ("", file),
    }
}

/// `soccer/plays/kickoff.rs:41`: where a call site is, by crate and path within it.
pub fn place(file: &str, line: u32) -> String {
    match split_file(file) {
        ("", file) => format!("{file}:{line}"),
        (name, file) => format!("{name}/{file}:{line}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::demo;
    use crate::testing::{Recording, TempDir, at};

    #[test]
    fn only_a_change_of_the_filter_counts_as_one() {
        let mut filter = SiteFilter::default();
        assert!(filter.is_visible(7));
        filter.set_visible(7, false);
        filter.set_visible(7, false);
        assert!(!filter.is_visible(7));
        assert_eq!(filter.generation, 1);
    }

    #[test]
    fn solo_shows_the_chosen_sites_and_no_other_of_those_given() {
        let mut filter = SiteFilter::default();
        filter.set_visible(7, false);
        filter.solo(&[2], [1, 2, 3].into_iter());
        assert_eq!([1, 2, 3, 7].map(|site| filter.is_visible(site)), [false, true, false, false]);
    }

    #[test]
    fn the_choice_survives_a_restart() {
        let mut filter = SiteFilter::default();
        filter.set_visible(u32::MAX, false);
        filter.set_visible(3, false);
        let mut table = Table::new();
        filter.save(&mut table);
        let loaded = SiteFilter::load(&table);
        assert!(!loaded.is_visible(u32::MAX) && !loaded.is_visible(3) && loaded.is_visible(4));
    }

    #[test]
    fn the_switched_sites_are_those_the_session_recorded_last_before_the_cursor() {
        let dir = TempDir::new("switched");
        // A stack in which somebody switches site 7 off after one second, then 8 on, then
        // gives 7 back.
        demo::write_with(dir.path(), at(0.0), 4.0, |stack, seconds, _| {
            if seconds == 1.0 {
                stack.switch_site(7, Some(false));
            } else if seconds == 2.0 {
                stack.switch_site(8, Some(true));
            } else if seconds == 3.0 {
                stack.switch_site(7, None);
            }
        })
        .unwrap();
        let recording = Recording::open(dir);
        let index = recording.index();
        let session = recording.session(&index);
        let mut switched = Switched::default();
        let mut forced = |seconds| {
            switched.update(Some(&session), at(seconds));
            [7, 8, 9].map(|site| switched.forced(site))
        };
        assert_eq!(forced(0.5), [None; 3], "before anybody switched one, every site is as declared");
        assert_eq!(forced(1.5), [Some(false), None, None]);
        assert_eq!(forced(2.5), [Some(false), Some(true), None]);
        assert_eq!(forced(3.5), [None, Some(true), None]);
        // And back, as a cursor that is dragged.
        assert_eq!(forced(1.5), [Some(false), None, None]);
        switched.update(None, at(1.5));
        assert_eq!(switched.forced(7), None, "no session");
    }

    #[test]
    fn a_file_is_named_by_its_crate_and_the_path_within() {
        assert_eq!(split_file("crates/soccer/src/plays/kickoff.rs"), ("soccer", "plays/kickoff.rs"));
        assert_eq!(split_file("crates/record/tests/emit.rs"), ("record", "tests/emit.rs"));
        assert_eq!(split_file("build.rs"), ("", "build.rs"));
        assert_eq!(place("crates/soccer/src/plays/kickoff.rs", 41), "soccer/plays/kickoff.rs:41");
        assert_eq!(place("build.rs", 7), "build.rs:7");
    }

    #[test]
    fn a_stream_is_named_by_its_module_and_team() {
        assert_eq!(stream_name(4, Some(TeamColor::Blue)), "soccer blue");
        assert_eq!(stream_name(9, None), "module 9");
    }
}
