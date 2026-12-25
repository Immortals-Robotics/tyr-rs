//! Which call sites the viewer shows, and how it names where an item came from.
//!
//! That is the viewer's own choice of what to look at, and it works on any recording. It is
//! not the switch that makes the stack emit a site or not. That one is in the stack, and
//! [`Switched`] remembers how this window set it.

use std::collections::{HashMap, HashSet};

use base::msg::control::Request;
use base::{Module, TeamColor};
use toml_edit::{Array, Table, value};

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

/// The call sites that this window told the stack to record or not, against what their
/// emitters declare.
///
/// It is what was sent and not what is so, because the stack does not report its switches:
/// one that somebody else set is not known here. The demo is such a case. Its stack switches
/// on the sites that are off by default by itself, so that there is something to see, and
/// they show as declared here until somebody switches them. Giving one back to what is
/// declared then really switches it off.
#[derive(Debug, Default)]
pub struct Switched {
    /// The directory of the stack's recording. Another one is another run, with no switches.
    session: String,
    forced: HashMap<u32, bool>,
}

impl Switched {
    /// Forgets everything unless the stack is still recording the same session.
    pub fn follow(&mut self, session: &str) {
        if self.session != session {
            self.session = session.to_string();
            self.forced.clear();
        }
    }

    /// Whether the site is forced on or off. `None` for one that is left as declared.
    pub fn forced(&self, site: u32) -> Option<bool> {
        self.forced.get(&site).copied()
    }

    /// Remembers a switch, and returns the request that makes it. `None` leaves the site as
    /// its emitter declared it.
    pub fn switch(&mut self, site: u32, on: Option<bool>) -> Request {
        match on {
            Some(on) => _ = self.forced.insert(site, on),
            None => _ = self.forced.remove(&site),
        }
        Request::Site { id: site, on }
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
    fn a_switch_is_remembered_until_it_is_given_back() {
        let mut switched = Switched::default();
        switched.follow("a");
        assert_eq!(switched.forced(7), None);
        assert_eq!(switched.switch(7, Some(false)), Request::Site { id: 7, on: Some(false) });
        switched.switch(8, Some(true));
        switched.follow("a");
        assert_eq!((switched.forced(7), switched.forced(8)), (Some(false), Some(true)));
        // Also for a site that is not remembered: somebody else may have switched it.
        assert_eq!(switched.switch(9, None), Request::Site { id: 9, on: None });
        switched.switch(7, None);
        assert_eq!((switched.forced(7), switched.forced(8)), (None, Some(true)));
    }

    #[test]
    fn the_switches_of_one_run_of_the_stack_are_not_those_of_the_next() {
        let mut switched = Switched::default();
        switched.follow("a");
        switched.switch(7, Some(true));
        switched.follow("b");
        assert_eq!(switched.forced(7), None);
        switched.follow("a");
        assert_eq!(switched.forced(7), None);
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
