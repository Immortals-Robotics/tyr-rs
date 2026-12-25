//! The tree of call sites, to choose which ones the viewer shows.
//!
//! A call site emits exactly one kind of thing, so draws, plots and logs are switched
//! separately. The checkboxes are the viewer's own ([`SiteFilter`]): they work on any
//! recording and do not reach the stack.
//!
//! The column "Recorded" is something else: whether the stack that is running emits a site at
//! all. What is not recorded is nowhere, whatever the checkboxes say. A layer is only that:
//! the viewer has nothing of it to hide.

use std::collections::{BTreeMap, BTreeSet};

use base::Timestamp;
use egui::containers::menu::MenuButton;
use egui::{Align2, Checkbox, Color32, FontId, RichText, Sense, TextStyle, Ui, vec2};
use record::item::SiteKind;
use record::reader::Reader;
use toml_edit::{Array, Table, value};

use super::config::why_not_live;
use super::{Cx, Session};
use crate::index::Index;
use crate::settings;
use crate::sites::{self, SiteFilter, Switched, split_file};
use crate::timefmt;
use crate::widgets::search::{self, Query};
use crate::widgets::table::{self, Column, Row, Spec, TableState};
use crate::widgets::{centred_note, level_color, level_name, tree_indent};

/// The least time between two rebuilds of the tree, in seconds. A live session has new
/// counts every frame, and nobody reads them that fast.
const REBUILD: f64 = 0.3;
/// How long a revealed site stays highlighted, in seconds.
const FLASH: f64 = 2.5;
const IN_THE_STACK: &str = "A layer is a switch of the stack: while it is off, nothing in it is \
     recorded. The column Recorded switches it.";
const NEVER_USED: &str = "Never used in this recording: its layer or level is off in the stack, or \
     its code did not run. The column Recorded switches it on in a running stack.";
/// Told apart from the colours of the kinds and levels beside it.
const FORCED_ON: Color32 = Color32::from_rgb(0x4a, 0xde, 0x80);
const FORCED_OFF: Color32 = Color32::from_rgb(0xf4, 0x72, 0xb6);

pub struct State {
    search: String,
    /// Crates start open and files closed, so these are the ones the user changed.
    closed_crates: BTreeSet<String>,
    open_files: BTreeSet<String>,
    /// A site to bring into view when the pane is shown.
    reveal: Option<u32>,
    /// The revealed site, and when its highlight ends.
    flash: Option<(u32, f64)>,

    /// The serial number of the session the tree is of.
    session: u64,
    tree: Tree,
    /// [`Index::generation`] when the tree was built, and when that was.
    built: Option<(u64, f64)>,
}

impl Default for State {
    fn default() -> Self {
        load(&Table::new())
    }
}

pub fn save(state: &State, out: &mut Table) {
    out["search"] = value(state.search.as_str());
    out["closed_crates"] = value(Array::from_iter(state.closed_crates.iter().map(String::as_str)));
    out["open_files"] = value(Array::from_iter(state.open_files.iter().map(String::as_str)));
}

pub fn load(table: &Table) -> State {
    let set = |key: &str| settings::get_strs(table, key).map(String::from).collect();
    State {
        search: settings::get_str(table, "search").unwrap_or_default().to_string(),
        closed_crates: set("closed_crates"),
        open_files: set("open_files"),
        reveal: None,
        flash: None,
        session: 0,
        tree: Tree::default(),
        built: None,
    }
}

/// Brings a call site into view the next time the pane is shown.
pub fn reveal(state: &mut State, site: u32) {
    state.reveal = Some(site);
}

/// What the viewer can switch as a whole.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Draw,
    Plot,
    Log,
}

impl Kind {
    const ALL: [Self; 3] = [Self::Draw, Self::Plot, Self::Log];

    /// `None` for a layer, which is not the viewer's to switch.
    pub fn of(kind: SiteKind) -> Option<Self> {
        match kind {
            SiteKind::Layer => None,
            SiteKind::Draw => Some(Self::Draw),
            SiteKind::Plot => Some(Self::Plot),
            SiteKind::Log(_) => Some(Self::Log),
        }
    }

    fn plural(self) -> &'static str {
        match self {
            Self::Draw => "draws",
            Self::Plot => "plots",
            Self::Log => "logs",
        }
    }
}

/// Shows `chosen` and nothing else of their kinds. `all` is every site of the session; the
/// kinds that `chosen` has none of are left as they are.
pub fn solo(filter: &mut SiteFilter, chosen: &[(u32, SiteKind)], all: impl Iterator<Item = (u32, SiteKind)>) {
    let kinds: Vec<Kind> = chosen.iter().filter_map(|(_, kind)| Kind::of(*kind)).collect();
    let chosen: Vec<u32> = chosen.iter().map(|(site, _)| *site).collect();
    let same = all.filter(|(_, kind)| Kind::of(*kind).is_some_and(|kind| kinds.contains(&kind)));
    filter.solo(&chosen, same.map(|(site, _)| site));
}

/// Shows or hides every site of a kind.
pub fn set_kind(filter: &mut SiteFilter, reader: &Reader, kind: Kind, visible: bool) {
    for (id, _) in reader.sites().iter().filter(|(_, site)| Kind::of(site.kind) == Some(kind)) {
        filter.set_visible(id, visible);
    }
}

/// The call sites of a session by crate and file, everything sorted.
#[derive(Default, Debug, PartialEq)]
struct Tree {
    crates: Vec<Crate>,
}

#[derive(Debug, PartialEq)]
struct Crate {
    name: String,
    files: Vec<File>,
}

#[derive(Debug, PartialEq)]
struct File {
    /// As recorded, which is unique.
    path: String,
    /// Within its crate.
    name: String,
    leaves: Vec<Leaf>,
}

/// A call site.
#[derive(Clone, Debug, PartialEq)]
struct Leaf {
    id: u32,
    kind: SiteKind,
    name: String,
    line: u32,
    count: u64,
    last: Timestamp,
}

/// Draws, plots, logs from the most severe, then layers.
fn kind_order(kind: SiteKind) -> (u8, u8) {
    match kind {
        SiteKind::Draw => (0, 0),
        SiteKind::Plot => (1, 0),
        SiteKind::Log(level) => (2, level as u8),
        SiteKind::Layer => (3, 0),
    }
}

fn kind_name(kind: SiteKind) -> &'static str {
    match kind {
        SiteKind::Layer => "layer",
        SiteKind::Draw => "draw",
        SiteKind::Plot => "plot",
        SiteKind::Log(level) => level_name(level),
    }
}

impl Tree {
    fn build(reader: &Reader, index: &Index) -> Self {
        let mut files: BTreeMap<(&str, &str), (&str, Vec<Leaf>)> = BTreeMap::new();
        for (id, site) in reader.sites().iter() {
            let used = index.site_use.get(&id).copied().unwrap_or_default();
            let leaf = Leaf {
                id,
                kind: site.kind,
                name: site.name.to_string(),
                line: site.line,
                count: used.count,
                last: used.last,
            };
            files.entry(split_file(site.file)).or_insert((site.file, Vec::new())).1.push(leaf);
        }
        let mut crates: Vec<Crate> = Vec::new();
        for ((name, file), (path, mut leaves)) in files {
            leaves.sort_unstable_by(|a, b| {
                (kind_order(a.kind), &a.name, a.id).cmp(&(kind_order(b.kind), &b.name, b.id))
            });
            if crates.last().is_none_or(|last| last.name != name) {
                crates.push(Crate { name: name.to_string(), files: Vec::new() });
            }
            if let Some(last) = crates.last_mut() {
                last.files.push(File { path: path.to_string(), name: file.to_string(), leaves });
            }
        }
        Self { crates }
    }

    fn leaves(&self) -> impl Iterator<Item = (&Crate, &File, &Leaf)> {
        self.crates.iter().flat_map(|krate| {
            krate.files.iter().flat_map(move |file| file.leaves.iter().map(move |leaf| (krate, file, leaf)))
        })
    }
}

/// What a checkbox over many sites shows.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Tri {
    /// There is nothing the viewer can switch.
    Empty,
    None,
    Some,
    All,
}

impl Tri {
    fn of<'a>(leaves: impl Iterator<Item = &'a Leaf>, filter: &SiteFilter) -> Self {
        let (mut on, mut off) = (false, false);
        for leaf in leaves.filter(|leaf| Kind::of(leaf.kind).is_some()) {
            if filter.is_visible(leaf.id) { on = true } else { off = true }
        }
        match (on, off) {
            (false, false) => Self::Empty,
            (false, true) => Self::None,
            (true, true) => Self::Some,
            (true, false) => Self::All,
        }
    }
}

/// A row of the tree as it is shown. A branch holds only the sites below it that pass the
/// search, so that its checkbox never changes something out of view.
struct Line<'a> {
    what: What<'a>,
    open: bool,
    leaves: Vec<&'a Leaf>,
}

impl Line<'_> {
    /// The sites below that the viewer can switch.
    fn switchable(&self) -> Vec<(u32, SiteKind)> {
        let sites = self.leaves.iter().map(|leaf| (leaf.id, leaf.kind));
        sites.filter(|(_, kind)| Kind::of(*kind).is_some()).collect()
    }
}

#[derive(Clone, Copy)]
enum What<'a> {
    Crate(&'a Crate),
    File(&'a File),
    Site(&'a File, &'a Leaf),
}

/// The rows in view order, and how many sites pass the search. While something is searched
/// for, the branches with a match are open and the others are left out.
fn lines<'a>(
    tree: &'a Tree,
    query: &Query,
    closed_crates: &BTreeSet<String>,
    open_files: &BTreeSet<String>,
) -> (Vec<Line<'a>>, usize) {
    let searching = !query.is_empty();
    let mut lines = Vec::new();
    let mut passing = 0;
    for krate in &tree.crates {
        let crate_open = searching || !closed_crates.contains(&krate.name);
        let at = lines.len();
        let mut below = Vec::new();
        lines.push(Line { what: What::Crate(krate), open: crate_open, leaves: Vec::new() });
        for file in &krate.files {
            let matches = |leaf: &&Leaf| {
                let word = if Kind::of(leaf.kind) == Some(Kind::Log) { "log" } else { "" };
                query.matches(&[&leaf.name, &file.path, kind_name(leaf.kind), word])
            };
            let leaves: Vec<&Leaf> = file.leaves.iter().filter(matches).collect();
            if leaves.is_empty() {
                continue;
            }
            below.extend(&leaves);
            if !crate_open {
                continue;
            }
            let open = searching || open_files.contains(&file.path);
            let sites = if open { leaves.clone() } else { Vec::new() };
            lines.push(Line { what: What::File(file), open, leaves });
            lines.extend(sites.into_iter().map(|leaf| Line {
                what: What::Site(file, leaf),
                open: false,
                leaves: vec![leaf],
            }));
        }
        passing += below.len();
        if below.is_empty() {
            lines.truncate(at);
        } else {
            lines[at].leaves = below;
        }
    }
    (lines, passing)
}

/// Opens the branches of a site, and drops a search that would leave it out. Returns whether
/// the tree has the site.
fn open_to(state: &mut State, site: u32) -> bool {
    let Some((krate, file, _)) = state.tree.leaves().find(|(_, _, leaf)| leaf.id == site) else {
        return false;
    };
    state.closed_crates.remove(&krate.name);
    state.open_files.insert(file.path.clone());
    state.search.clear();
    true
}

/// What was clicked in the tree. Done after it is drawn.
enum Click {
    ToggleCrate(String),
    ToggleFile(String),
    Set(Vec<(u32, SiteKind)>, bool),
    Solo(Vec<(u32, SiteKind)>),
    /// Has the stack record these or not, or leaves them as declared.
    Record(Vec<u32>, Option<bool>),
}

/// The switch in the stack, as the rows see it.
struct Recording<'a> {
    switched: &'a Switched,
    /// Why nothing can be switched now.
    locked: Option<&'static str>,
    /// What is shown is a session of the stack whose switches are remembered.
    known: bool,
}

/// What the stack was told about a site or about all sites of a branch.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Told {
    /// Nothing, and whether they are recorded then. `None` when some are and some are not.
    Declared(Option<bool>),
    Forced(bool),
    Mixed,
}

impl Told {
    fn of<'a>(mut leaves: impl Iterator<Item = &'a Leaf>, forced: impl Fn(u32) -> Option<bool>) -> Self {
        let one = |leaf: &Leaf| match forced(leaf.id) {
            Some(on) => Self::Forced(on),
            None => Self::Declared(Some(leaf.kind.on_by_default())),
        };
        let Some(first) = leaves.next().map(one) else { return Self::Declared(None) };
        leaves.map(one).fold(first, |all, next| match (all, next) {
            _ if all == next => all,
            (Self::Declared(_), Self::Declared(_)) => Self::Declared(None),
            _ => Self::Mixed,
        })
    }
}

pub fn ui(ui: &mut Ui, cx: &mut Cx<'_>, state: &mut State) {
    let Some(session) = cx.session else { return super::no_session(ui) };
    let now = ui.input(|input| input.time);
    rebuild(ui, state, &session, now);

    let mut scroll_to_site = None;
    if let Some(site) = state.reveal
        && open_to(state, site)
    {
        state.reveal = None;
        state.flash = Some((site, now + FLASH));
        scroll_to_site = Some(site);
    }

    quick(ui, cx, &state.tree);
    let query = Query::parse(&state.search);
    let (lines, passing) = lines(&state.tree, &query, &state.closed_crates, &state.open_files);
    let total = state.tree.leaves().count();
    let area = ui.available_rect_before_wrap();
    search::bar(ui, &mut state.search, "Search, -word to exclude", Some((passing, total))).on_hover_text(
        "Words that must occur in the name, the file or the kind (draw, plot, log, warn, ...)",
    );
    if lines.is_empty() {
        let text = if total == 0 { "No call site is described yet." } else { "No call site matches." };
        centred_note(ui, area, text);
        return;
    }

    let is_site = |line: &Line<'_>, site: u32| matches!(line.what, What::Site(_, leaf) if leaf.id == site);
    let scroll_to = scroll_to_site.and_then(|site| lines.iter().position(|line| is_site(line, site)));
    let flash = state.flash.filter(|(_, until)| now < *until);
    if let Some((_, until)) = flash {
        ui.ctx().request_repaint_after_secs((until - now) as f32);
    }

    // The names get the width that the narrow columns leave, whatever the pane's size.
    const COLUMNS: [Column; 4] = [
        Column { title: "Shown in this viewer", width: 0.0 },
        Column { title: "Recorded", width: RECORDED },
        Column { title: "Used", width: USED },
        Column { title: "", width: ONLY },
    ];
    const RECORDED: f32 = 96.0;
    const USED: f32 = 66.0;
    const ONLY: f32 = 56.0;
    let names = (ui.available_width() - RECORDED - USED - ONLY).max(100.0);
    let mut table_state = TableState { widths: vec![names, RECORDED, USED, ONLY], sort: None };
    let id = ui.scope_id().with("tree");
    let mut click = None;
    let stack_session = cx.stack.status.map(|status| status.session);
    if let Some(stack_session) = &stack_session {
        cx.switched.follow(stack_session.as_str());
    }
    let recording = Recording {
        switched: cx.switched,
        locked: (!cx.stack.live).then(|| why_not_live(cx, &session)),
        // A paused view is still of the stack's session, by the name the stack gave it.
        known: cx.stack.live
            || stack_session.is_some_and(|stack| std::path::Path::new(stack.as_str()) == session.dir),
    };
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        let height = ui.spacing().interact_size.y + 1.0;
        let spec =
            Spec { id, columns: &COLUMNS, rows: lines.len(), row_height: height, sortable: false, scroll_to };
        table::show(ui, spec, &mut table_state, |row, number| {
            let line = &lines[number];
            if flash.is_some_and(|(site, _)| is_site(line, site)) {
                row.mark(Color32::from_rgb(0xf5, 0x9e, 0x0b).gamma_multiply(0.35));
            }
            if let Some(clicked) = tree_row(row, line, cx.sites, &recording, &session) {
                click = Some(clicked);
            }
        });
    });

    match click {
        None => {}
        // A search decides by itself what is open.
        Some(Click::ToggleCrate(_) | Click::ToggleFile(_)) if !query.is_empty() => {}
        Some(Click::ToggleCrate(name)) => toggle(&mut state.closed_crates, name),
        Some(Click::ToggleFile(path)) => toggle(&mut state.open_files, path),
        Some(Click::Set(sites, visible)) => {
            sites.into_iter().for_each(|(site, _)| cx.sites.set_visible(site, visible));
        }
        Some(Click::Solo(chosen)) => {
            let all = state.tree.leaves().map(|(_, _, leaf)| (leaf.id, leaf.kind));
            solo(cx.sites, &chosen, all);
        }
        Some(Click::Record(..)) if !cx.stack.live => {}
        Some(Click::Record(sites, on)) => {
            sites.into_iter().for_each(|site| cx.stack.send(cx.switched.switch(site, on)));
        }
    }
}

fn toggle(set: &mut BTreeSet<String>, key: String) {
    if !set.remove(&key) {
        set.insert(key);
    }
}

/// Builds the tree again when the session has more to show, but not every frame.
fn rebuild(ui: &Ui, state: &mut State, session: &Session<'_>, now: f64) {
    let generation = session.index.generation;
    if state.session != session.serial {
        state.session = session.serial;
        state.built = None;
    }
    if let Some((built, at)) = state.built {
        if built == generation {
            return;
        }
        let wait = at + REBUILD - now;
        if wait > 0.0 && built < generation {
            ui.ctx().request_repaint_after_secs(wait as f32);
            return;
        }
    }
    state.tree = Tree::build(session.reader, session.index);
    state.built = Some((generation, now));
}

/// The switches for everything of a kind, and what is hidden in all.
fn quick(ui: &mut Ui, cx: &mut Cx<'_>, tree: &Tree) {
    ui.horizontal_wrapped(|ui| {
        for kind in Kind::ALL {
            let of_kind =
                || tree.leaves().map(|(_, _, leaf)| leaf).filter(|leaf| Kind::of(leaf.kind) == Some(kind));
            let hover = format!("Show or hide all {}, in every file", kind.plural());
            if let Some(visible) = tri_box(ui, Tri::of(of_kind(), cx.sites), kind.plural(), &hover) {
                of_kind().for_each(|leaf| cx.sites.set_visible(leaf.id, visible));
            }
        }
        ui.separator();
        let hidden = cx.sites.hidden_count();
        let here = tree.leaves().filter(|(_, _, leaf)| !cx.sites.is_visible(leaf.id)).count();
        let button = ui.add_enabled(hidden > 0, egui::Button::new("show all"));
        if button.on_hover_text("Hide nothing any more, here and in other recordings").clicked() {
            // A new filter also forgets the sites that this session does not have.
            let mut shown = SiteFilter::default();
            shown.generation = cx.sites.generation + 1;
            *cx.sites = shown;
        }
        if hidden > 0 {
            let elsewhere = hidden.saturating_sub(here);
            let label = ui.label(format!("{here} hidden"));
            if elsewhere > 0 {
                label.on_hover_text(format!(
                    "And {elsewhere} hidden call sites that this recording does not have"
                ));
            }
        }
    });
}

/// A checkbox over many sites. Returns what a click asks them to become.
fn tri_box(ui: &mut Ui, tri: Tri, text: &str, hover: &str) -> Option<bool> {
    let mut checked = matches!(tri, Tri::All | Tri::Some);
    let widget = Checkbox::new(&mut checked, text).indeterminate(tri == Tri::Some);
    let response = ui.add_enabled(tri != Tri::Empty, widget).on_hover_text(hover);
    response.clicked().then_some(tri != Tri::All)
}

fn tree_row(
    row: &mut Row<'_>,
    line: &Line<'_>,
    filter: &SiteFilter,
    recording: &Recording<'_>,
    session: &Session<'_>,
) -> Option<Click> {
    let response = row.response.clone();
    let hovered = response.contains_pointer();
    let mut click = None;
    let told = Told::of(line.leaves.iter().copied(), |site| {
        recording.switched.forced(site).filter(|_| recording.known)
    });
    let used: u64 = line.leaves.iter().map(|leaf| leaf.count).sum();

    row.cell(|ui| {
        ui.spacing_mut().item_spacing.x = 5.0;
        match line.what {
            What::Crate(krate) => {
                let name = if krate.name.is_empty() { "(no crate)" } else { &krate.name };
                click = branch(ui, line, 0, RichText::new(name).strong(), filter);
                if response.clicked() {
                    click = Some(Click::ToggleCrate(krate.name.clone()));
                }
            }
            What::File(file) => {
                click = branch(ui, line, 1, RichText::new(&file.name), filter);
                if response.clicked() {
                    click = Some(Click::ToggleFile(file.path.clone()));
                }
            }
            What::Site(_, leaf) => {
                indent(ui, 2, None);
                let layer = leaf.kind == SiteKind::Layer;
                let mut visible = filter.is_visible(leaf.id);
                if layer {
                    // The width of a checkbox, so that the names stay in line.
                    ui.add_space(ui.spacing().icon_width + ui.spacing().item_spacing.x);
                } else if ui
                    .checkbox(&mut visible, "")
                    .on_hover_text("Show this in the viewer. The stack is not touched")
                    .changed()
                {
                    click = Some(Click::Set(line.switchable(), visible));
                }
                let weak = leaf.count == 0 || layer || !visible;
                badge(ui, leaf.kind, leaf.count == 0);
                let mut text = RichText::new(&leaf.name).text_style(TextStyle::Monospace);
                if weak {
                    text = text.weak();
                }
                ui.add(egui::Label::new(text).truncate().show_tooltip_when_elided(false).selectable(false));
                if let Some(note) = why_no_data(leaf, told) {
                    let note = RichText::new(note).weak().italics();
                    ui.add(
                        egui::Label::new(note).truncate().show_tooltip_when_elided(false).selectable(false),
                    );
                }
            }
        }
    });
    row.cell(|ui| {
        if let Some(on) = record_menu(ui, told, recording.locked, line.leaves.len()) {
            click = Some(Click::Record(line.leaves.iter().map(|leaf| leaf.id).collect(), on));
        }
    });
    let count = if used == 0 { "-".to_string() } else { short(used) };
    row.cell(|ui| _ = ui.weak(count));
    row.cell(|ui| {
        if !hovered {
            return;
        }
        let sites = line.switchable();
        if !sites.is_empty() {
            let hover = match line.what {
                What::Site(..) => "Show this and nothing else of its kind",
                _ => "Show what is below and nothing else of the same kinds",
            };
            if ui.small_button("only").on_hover_text(hover).clicked() {
                click = Some(Click::Solo(sites));
            }
        }
    });
    if let What::Site(file, leaf) = line.what {
        response.on_hover_ui_at_pointer(|ui| about(ui, file, leaf, session));
    }
    click
}

/// Why a site has nothing to show, where that is the stack's doing.
fn why_no_data(leaf: &Leaf, told: Told) -> Option<&'static str> {
    let layer = leaf.kind == SiteKind::Layer;
    match told {
        // Only what is inside a layer is counted, so of the layer itself nothing is known.
        Told::Declared(Some(false)) if layer => Some("off by default"),
        Told::Declared(Some(false)) if leaf.count == 0 => Some("off by default, no data"),
        Told::Forced(false) if layer || leaf.count > 0 => Some("no new data"),
        Told::Forced(false) => Some("no data"),
        _ => None,
    }
}

/// The switch of the stack for the sites of a row: what they were told, and a menu to tell
/// them something else. Returns what was chosen.
fn record_menu(ui: &mut Ui, told: Told, locked: Option<&str>, sites: usize) -> Option<Option<bool>> {
    // Not whether that is on or off: somebody else may have switched it.
    let (text, color) = match told {
        Told::Declared(_) => ("as declared", ui.visuals().text_color()),
        Told::Forced(true) => ("forced on", FORCED_ON),
        Told::Forced(false) => ("forced off", FORCED_OFF),
        Told::Mixed => ("mixed", ui.visuals().text_color()),
    };
    let button = egui::Button::new(RichText::new(text).color(color)).small();
    let mut chosen = None;
    ui.add_enabled_ui(locked.is_none(), |ui| {
        let (response, _) = MenuButton::from_button(button).ui(ui, |ui| {
            if sites > 1 {
                ui.weak(format!("The stack is to record these {sites} call sites:"));
            } else {
                ui.weak("The stack is to record this call site:");
            }
            for (on, label) in
                [(None, "as declared in the code"), (Some(true), "forced on"), (Some(false), "forced off")]
            {
                let now = match told {
                    Told::Declared(_) => on.is_none(),
                    Told::Forced(forced) => on == Some(forced),
                    Told::Mixed => false,
                };
                // Not left out when it is so already: somebody else may have switched it since.
                if ui.selectable_label(now, label).clicked() {
                    chosen = Some(on);
                    ui.close();
                }
            }
        });
        let state = match told {
            Told::Declared(_) => {
                "Whether the stack records it: as its code declares, as far as this window knows"
            }
            Told::Forced(_) => "Whether the stack records it: switched from this window",
            Told::Mixed => "Whether the stack records them: some are switched from this window",
        };
        response.on_hover_text(format!("{state}. Click to change it")).on_disabled_hover_text(format!(
            "{state}. It cannot be switched: {}",
            locked.unwrap_or_default()
        ));
    });
    chosen
}

/// Leaves the room of [`tree_indent`] before the widgets of a row.
fn indent(ui: &mut Ui, depth: usize, open: Option<bool>) {
    let rect = ui.max_rect();
    let start = tree_indent(ui, rect, depth, open, ui.visuals().weak_text_color());
    ui.add_space(start - rect.left());
}

/// The part of a branch's row that crates and files share: the triangle, the checkbox and
/// the name.
fn branch(ui: &mut Ui, line: &Line<'_>, depth: usize, name: RichText, filter: &SiteFilter) -> Option<Click> {
    indent(ui, depth, Some(line.open));
    let tri = Tri::of(line.leaves.iter().copied(), filter);
    let hover = match tri {
        Tri::Empty => IN_THE_STACK,
        _ => "Show or hide everything below that passes the search, in this viewer",
    };
    let set = tri_box(ui, tri, "", hover);
    ui.add(egui::Label::new(name).truncate().selectable(false));
    set.map(|visible| Click::Set(line.switchable(), visible))
}

/// The kind of a site in its colour, in a column of its own.
fn badge(ui: &mut Ui, kind: SiteKind, unused: bool) {
    let color = match kind {
        SiteKind::Layer => ui.visuals().weak_text_color(),
        SiteKind::Draw => Color32::from_rgb(0x5e, 0xea, 0xd4),
        SiteKind::Plot => Color32::from_rgb(0xc4, 0xb5, 0xfd),
        SiteKind::Log(level) => level_color(level),
    };
    let color = if unused { color.gamma_multiply(0.5) } else { color };
    let (rect, _) = ui.allocate_exact_size(vec2(34.0, ui.spacing().interact_size.y), Sense::hover());
    ui.painter().text(
        rect.left_center(),
        Align2::LEFT_CENTER,
        kind_name(kind),
        FontId::proportional(11.0),
        color,
    );
}

/// All there is to know about a site.
fn about(ui: &mut Ui, file: &File, leaf: &Leaf, session: &Session<'_>) {
    ui.set_max_width(480.0);
    ui.label(RichText::new(&leaf.name).text_style(TextStyle::Monospace));
    ui.weak(sites::place(&file.path, leaf.line));
    if leaf.kind == SiteKind::Layer {
        ui.label(IN_THE_STACK);
    } else if leaf.count == 0 {
        ui.label(NEVER_USED);
    } else {
        ui.label(format!(
            "{} times, the last at {}",
            leaf.count,
            timefmt::session(leaf.last, session.range.0)
        ));
    }
}

/// `950`, `12.3k`, `4.1M`: a count in a narrow column.
fn short(count: u64) -> String {
    match count {
        0..10_000 => count.to_string(),
        10_000..1_000_000 => format!("{:.1}k", count as f64 / 1e3),
        _ => format!("{:.1}M", count as f64 / 1e6),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::Recording;
    use record::item::Level;

    fn demo_tree(name: &str) -> Tree {
        let recording = Recording::demo(name, 6.5);
        let (reader, index) = (&recording.reader, recording.index());
        let tree = Tree::build(reader, &index);
        assert_eq!(tree.leaves().count(), reader.sites().iter().count());
        let used: u64 = index.site_use.values().map(|used| used.count).sum();
        assert_eq!(tree.leaves().map(|(_, _, leaf)| leaf.count).sum::<u64>(), used);
        tree
    }

    fn leaf(id: u32, kind: SiteKind, name: &str) -> Leaf {
        Leaf { id, kind, name: name.into(), line: 1, count: 1, last: Timestamp::default() }
    }

    /// Two crates: `nav` with one file, `soccer` with two.
    fn small() -> Tree {
        let file = |krate: &str, name: &str, leaves| File {
            path: format!("crates/{krate}/src/{name}"),
            name: name.into(),
            leaves,
        };
        let warn = SiteKind::Log(Level::Warn);
        Tree {
            crates: vec![
                Crate {
                    name: "nav".into(),
                    files: vec![file("nav", "plan.rs", vec![leaf(1, SiteKind::Draw, "path")])],
                },
                Crate {
                    name: "soccer".into(),
                    files: vec![
                        file(
                            "soccer",
                            "goalie.rs",
                            vec![
                                leaf(2, SiteKind::Draw, "box"),
                                leaf(3, SiteKind::Plot, "depth"),
                                leaf(4, warn, "ball lost"),
                                leaf(5, SiteKind::Layer, "shots"),
                            ],
                        ),
                        file("soccer", "roles.rs", vec![leaf(6, warn, "no role")]),
                    ],
                },
            ],
        }
    }

    fn names(lines: &[Line<'_>]) -> Vec<String> {
        let name = |line: &Line<'_>| match line.what {
            What::Crate(krate) => krate.name.clone(),
            What::File(file) => format!(" {}", file.name),
            What::Site(_, leaf) => format!("  {}", leaf.name),
        };
        lines.iter().map(name).collect()
    }

    #[test]
    fn the_sites_of_a_session_are_grouped_and_sorted() {
        let tree = demo_tree("tree");
        assert_eq!(tree.crates.len(), 1);
        assert_eq!((tree.crates[0].name.as_str(), tree.crates[0].files.len()), ("tyr-gui", 1));
        let file = &tree.crates[0].files[0];
        assert_eq!(
            (file.name.as_str(), file.path.as_str()),
            ("demo/mod.rs", "crates/tyr-gui/src/demo/mod.rs")
        );
        assert!(file.leaves.is_sorted_by_key(|leaf| kind_order(leaf.kind)));
        for pair in file.leaves.windows(2).filter(|pair| pair[0].kind == pair[1].kind) {
            assert!(pair[0].name <= pair[1].name);
        }
        let speed = file.leaves.iter().find(|leaf| leaf.name == "robot speed").unwrap();
        assert_eq!((speed.kind, speed.count), (SiteKind::Plot, 650 * 12), "six robots of two teams");
    }

    #[test]
    fn only_open_branches_show_what_is_below() {
        let tree = small();
        let (closed, open) = (BTreeSet::from(["nav".into()]), BTreeSet::new());
        let (lines, passing) = lines(&tree, &Query::default(), &closed, &open);
        assert_eq!(names(&lines), ["nav", "soccer", " goalie.rs", " roles.rs"]);
        assert_eq!(passing, 6);
        assert_eq!(lines[1].leaves.len(), 5, "a crate stands for all its sites, open or not");
    }

    #[test]
    fn a_search_opens_the_branches_that_match() {
        let tree = small();
        let closed = BTreeSet::from(["soccer".into(), "nav".into()]);
        let search = |text: &str| {
            let (lines, passing) = lines(&tree, &Query::parse(text), &closed, &BTreeSet::new());
            (names(&lines), passing)
        };
        assert_eq!(search("lost").0, ["soccer", " goalie.rs", "  ball lost"]);
        assert_eq!(search("log -lost").0, ["soccer", " roles.rs", "  no role"], "by kind, with an exclusion");
        assert_eq!(search("draw").0, ["nav", " plan.rs", "  path", "soccer", " goalie.rs", "  box"]);
        assert_eq!(search("goalie.rs").1, 4, "by file");
        assert_eq!(search("nothing"), (vec![], 0));
    }

    #[test]
    fn a_branch_is_ticked_when_all_below_is_shown() {
        let tree = small();
        let of = |filter: &SiteFilter, file: usize| Tri::of(tree.crates[1].files[file].leaves.iter(), filter);
        let mut filter = SiteFilter::default();
        assert_eq!(of(&filter, 0), Tri::All);
        filter.set_visible(3, false);
        assert_eq!((of(&filter, 0), of(&filter, 1)), (Tri::Some, Tri::All));
        filter.set_visible(2, false);
        filter.set_visible(4, false);
        assert_eq!(of(&filter, 0), Tri::None, "a layer is not the viewer's to show or hide");
        assert_eq!(Tri::of([leaf(9, SiteKind::Layer, "x")].iter(), &filter), Tri::Empty);
    }

    #[test]
    fn a_branch_says_what_the_stack_was_told_about_all_below() {
        let tree = small();
        let leaves = || tree.crates[1].files[0].leaves.iter();
        let mut switched = Switched::default();
        let told =
            |switched: &Switched, leaf: usize| Told::of(leaves().skip(leaf), |site| switched.forced(site));
        assert_eq!(told(&switched, 0), Told::Declared(None), "the layer is off, the others on");
        assert_eq!(told(&switched, 3), Told::Declared(Some(false)));
        assert_eq!(Told::of([].iter(), |_| None), Told::Declared(None));
        switched.switch(5, Some(true));
        assert_eq!((told(&switched, 3), told(&switched, 0)), (Told::Forced(true), Told::Mixed));

        // The menu of the branch switches every site below it, layers too.
        leaves().for_each(|leaf| _ = switched.switch(leaf.id, Some(false)));
        assert_eq!(told(&switched, 0), Told::Forced(false));
        assert_eq!(switched.forced(6), None, "in another file");
        leaves().for_each(|leaf| _ = switched.switch(leaf.id, None));
        assert_eq!(told(&switched, 0), Told::Declared(None));
    }

    #[test]
    fn a_site_without_data_says_that_the_stack_leaves_it_out() {
        let debug = Leaf { count: 0, ..leaf(1, SiteKind::Log(Level::Debug), "x") };
        assert_eq!(why_no_data(&debug, Told::Declared(Some(false))), Some("off by default, no data"));
        assert_eq!(why_no_data(&debug, Told::Forced(true)), None, "its code did not run yet");
        let draw = leaf(2, SiteKind::Draw, "x");
        assert_eq!(why_no_data(&draw, Told::Declared(Some(true))), None);
        assert_eq!(why_no_data(&draw, Told::Forced(false)), Some("no new data"));
    }

    #[test]
    fn solo_leaves_the_other_kinds_alone() {
        let tree = small();
        let all = || tree.leaves().map(|(_, _, leaf)| (leaf.id, leaf.kind));
        let visible = |filter: &SiteFilter| -> Vec<u32> {
            all().map(|(id, _)| id).filter(|id| filter.is_visible(*id)).collect()
        };
        let mut filter = SiteFilter::default();
        filter.set_visible(4, false);
        solo(&mut filter, &[(4, SiteKind::Log(Level::Warn))], all());
        assert_eq!(visible(&filter), [1, 2, 3, 4, 5], "the other log is hidden, the hidden one shown");
        solo(&mut filter, &[(1, SiteKind::Draw)], all());
        assert_eq!(visible(&filter), [1, 3, 4, 5]);
    }

    #[test]
    fn revealing_a_site_opens_its_branches() {
        let mut state = State { tree: small(), search: "path".into(), ..State::default() };
        state.closed_crates.insert("soccer".into());
        assert!(open_to(&mut state, 6));
        let (lines, _) =
            lines(&state.tree, &Query::parse(&state.search), &state.closed_crates, &state.open_files);
        assert!(names(&lines).contains(&"  no role".into()));
        assert!(!open_to(&mut state, 99));
    }

    #[test]
    fn the_open_branches_survive_a_restart() {
        let mut state = State { search: "goalie".into(), ..State::default() };
        state.closed_crates.insert("nav".into());
        state.open_files.insert("crates/soccer/src/roles.rs".into());
        let mut table = Table::new();
        save(&state, &mut table);
        let loaded = load(&table.to_string().parse::<toml_edit::DocumentMut>().unwrap());
        assert_eq!(loaded.search, "goalie");
        assert_eq!((loaded.closed_crates, loaded.open_files), (state.closed_crates, state.open_files));
    }
}
