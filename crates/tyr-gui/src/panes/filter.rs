//! The tree of call sites, to choose which ones the viewer shows.
//!
//! A call site emits exactly one kind of thing, so draws, plots and logs are switched
//! separately. The switches are the viewer's own ([`SiteFilter`]): they work on any
//! recording and do not reach the stack. Whether the stack emits a site at all is decided
//! there, so the layers, which are switches of the stack, are listed but cannot be changed.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use base::Timestamp;
use egui::{Align2, Checkbox, Color32, FontId, RichText, Sense, Stroke, TextStyle, Ui, pos2, vec2};
use record::item::SiteKind;
use record::reader::Reader;
use toml_edit::{Array, Table, value};

use super::{Cx, Session};
use crate::index::Index;
use crate::settings;
use crate::sites::{SiteFilter, split_file};
use crate::timefmt;
use crate::widgets::search::{self, Query};
use crate::widgets::table::{self, Column, Row, TableState};
use crate::widgets::{level_color, level_name};

/// The least time between two rebuilds of the tree, in seconds. A live session has new
/// counts every frame, and nobody reads them that fast.
const REBUILD: f64 = 0.3;
/// How long a revealed site stays highlighted, in seconds.
const FLASH: f64 = 2.5;
const IN_THE_STACK: &str = "Switched in the stack: a layer that is off emits nothing. \
     Switching it from here comes with the live controls.";
const NEVER_USED: &str = "Never used in this recording: its layer or level is off in the stack, or \
     its code did not run. Switching it on from here comes with the live controls.";

pub struct State {
    search: String,
    /// Crates start open and files closed, so these are the ones the user changed.
    closed_crates: BTreeSet<String>,
    open_files: BTreeSet<String>,
    /// A site to bring into view when the pane is shown.
    reveal: Option<u32>,
    /// The revealed site, and when its highlight ends.
    flash: Option<(u32, f64)>,

    dir: PathBuf,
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
        dir: PathBuf::new(),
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
        let color = ui.visuals().weak_text_color();
        ui.painter().text(area.center(), Align2::CENTER_CENTER, text, FontId::proportional(13.0), color);
        return;
    }

    let is_site = |line: &Line<'_>, site: u32| matches!(line.what, What::Site(_, leaf) if leaf.id == site);
    let scroll_to = scroll_to_site.and_then(|site| lines.iter().position(|line| is_site(line, site)));
    let flash = state.flash.filter(|(_, until)| now < *until);
    if let Some((_, until)) = flash {
        ui.ctx().request_repaint_after_secs((until - now) as f32);
    }

    // The names get the width that the two narrow columns leave, whatever the pane's size.
    const COLUMNS: [Column; 3] = [
        Column { title: "Call site", width: 0.0 },
        Column { title: "Used", width: USED },
        Column { title: "", width: ONLY },
    ];
    const USED: f32 = 66.0;
    const ONLY: f32 = 56.0;
    let names = (ui.available_width() - USED - ONLY).max(100.0);
    let mut table_state = TableState { widths: vec![names, USED, ONLY], sort: None };
    let id = ui.scope_id().with("tree");
    let mut click = None;
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        let height = ui.spacing().interact_size.y + 1.0;
        table::show(
            ui,
            id,
            &COLUMNS,
            &mut table_state,
            lines.len(),
            height,
            scroll_to,
            false,
            |row, number| {
                let line = &lines[number];
                if flash.is_some_and(|(site, _)| is_site(line, site)) {
                    let response = &row.response;
                    let painter = response.ctx.layer_painter(response.layer_id);
                    painter.with_clip_rect(response.interact_rect).rect_filled(
                        response.rect,
                        0.0,
                        Color32::from_rgb(0xf5, 0x9e, 0x0b).gamma_multiply(0.35),
                    );
                }
                if let Some(clicked) = tree_row(row, line, cx.sites, &session) {
                    click = Some(clicked);
                }
            },
        );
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
    if state.dir != session.dir {
        state.dir = session.dir.to_path_buf();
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

fn tree_row(row: &mut Row<'_>, line: &Line<'_>, filter: &SiteFilter, session: &Session<'_>) -> Option<Click> {
    let response = row.response.clone();
    let hovered = response.contains_pointer();
    let mut click = None;
    let used: u64 = line.leaves.iter().map(|leaf| leaf.count).sum();

    row.cell(|ui| {
        ui.spacing_mut().item_spacing.x = 5.0;
        match line.what {
            What::Crate(krate) => {
                let name = if krate.name.is_empty() { "(no crate)" } else { &krate.name };
                click = branch(ui, line, 0.0, RichText::new(name).strong(), filter);
                if response.clicked() {
                    click = Some(Click::ToggleCrate(krate.name.clone()));
                }
            }
            What::File(file) => {
                click = branch(ui, line, 14.0, RichText::new(&file.name), filter);
                if response.clicked() {
                    click = Some(Click::ToggleFile(file.path.clone()));
                }
            }
            What::Site(file, leaf) => {
                ui.add_space(42.0);
                let layer = leaf.kind == SiteKind::Layer;
                let mut visible = filter.is_visible(leaf.id);
                let checkbox = ui.add_enabled(!layer, Checkbox::without_text(&mut visible));
                if layer {
                    checkbox.on_disabled_hover_text(IN_THE_STACK);
                } else if checkbox.changed() {
                    click = Some(Click::Set(line.switchable(), visible));
                }
                let weak = leaf.count == 0 || layer || !visible;
                badge(ui, leaf.kind, leaf.count == 0);
                let mut text = RichText::new(&leaf.name).text_style(TextStyle::Monospace);
                if weak {
                    text = text.weak();
                }
                ui.add(egui::Label::new(text).truncate().sense(Sense::hover()))
                    .on_hover_ui(|ui| about(ui, file, leaf, session));
            }
        }
    });
    let count = if used == 0 { "-".to_string() } else { short(used) };
    row.cell(|ui| {
        let label = ui.weak(count);
        if used > 0 {
            label.on_hover_text(format!("{used} in the whole session"));
        }
    });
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
    click
}

/// The part of a branch's row that crates and files share: the triangle, the checkbox and
/// the name.
fn branch(ui: &mut Ui, line: &Line<'_>, indent: f32, name: RichText, filter: &SiteFilter) -> Option<Click> {
    ui.add_space(indent);
    let (rect, _) = ui.allocate_exact_size(vec2(9.0, 9.0), Sense::hover());
    let at = |x: f32, y: f32| pos2(rect.left() + x * rect.width(), rect.top() + y * rect.height());
    let corners = if line.open {
        vec![at(0.0, 0.2), at(1.0, 0.2), at(0.5, 0.9)]
    } else {
        vec![at(0.2, 0.0), at(0.9, 0.5), at(0.2, 1.0)]
    };
    let color = ui.visuals().weak_text_color();
    ui.painter().add(egui::Shape::convex_polygon(corners, color, Stroke::NONE));
    let tri = Tri::of(line.leaves.iter().copied(), filter);
    let hover = match tri {
        Tri::Empty => IN_THE_STACK,
        _ => "Show or hide everything below that passes the search",
    };
    let set = tri_box(ui, tri, "", hover);
    ui.add(egui::Label::new(name).truncate().selectable(false).sense(Sense::hover()));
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
    let font = TextStyle::Small.resolve(ui.style());
    ui.painter().text(rect.left_center(), Align2::LEFT_CENTER, kind_name(kind), font, color);
}

/// All there is to know about a site.
fn about(ui: &mut Ui, file: &File, leaf: &Leaf, session: &Session<'_>) {
    ui.set_max_width(480.0);
    ui.label(RichText::new(&leaf.name).text_style(TextStyle::Monospace));
    ui.weak(format!("{}:{}", file.path, leaf.line));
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
    use crate::demo;
    use crate::index::Ingest;
    use record::item::Level;

    fn demo_tree(name: &str) -> Tree {
        let dir = std::env::temp_dir().join(format!("tyr-gui-filter-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        demo::write(&dir, Timestamp::from_nanos(1_000_000_000_000), 6.5).unwrap();
        let reader = Reader::open(&dir).unwrap();
        let (mut ingest, mut index) = (Ingest::default(), Index::default());
        while !index.complete {
            index.apply(ingest.run(&reader, 4096, true));
        }
        let tree = Tree::build(&reader, &index);
        assert_eq!(tree.leaves().count(), reader.sites().iter().count());
        let used: u64 = index.site_use.values().map(|used| used.count).sum();
        assert_eq!(tree.leaves().map(|(_, _, leaf)| leaf.count).sum::<u64>(), used);
        drop(reader);
        std::fs::remove_dir_all(dir).unwrap();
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
        assert_eq!((file.name.as_str(), file.path.as_str()), ("demo.rs", "crates/tyr-gui/src/demo.rs"));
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
