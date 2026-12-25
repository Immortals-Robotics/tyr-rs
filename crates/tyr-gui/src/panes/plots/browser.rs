//! The list of everything that can be plotted: the streams, their plots, and the members of
//! a family of plots such as `"robot speed"[0..6]`.

use std::collections::{BTreeMap, HashSet};

use egui::{Align2, FontId, Rect, ScrollArea, Sense, Shape, TextStyle, Ui, pos2, vec2};
use record::item::Sites;

use super::{SeriesId, series_id};
use crate::index::{Index, PlotKind};
use crate::panes::{Action, Cx};
use crate::sites::{self, SiteFilter};
use crate::widgets::search::{self, Query};

/// The plots of one stream.
pub(super) struct Group {
    pub(super) stream: String,
    pub(super) plots: Vec<PlotEntry>,
}

/// One call site that plots, with one member, or with one for each index it plots.
pub(super) struct PlotEntry {
    pub(super) key: Key,
    pub(super) name: String,
    /// `soccer/plays/kickoff.rs:41`, empty while the site is not described yet.
    pub(super) source: String,
    /// The members have an index.
    pub(super) family: bool,
    pub(super) members: Vec<Member>,
}

/// What tells the entries of the browser apart: stream, site, kind of value, and whether
/// the members have an index.
pub(super) type Key = (u16, u32, PlotKind, bool);

pub(super) struct Member {
    /// Position in [`Index::series`].
    pub(super) series: u32,
    pub(super) id: SeriesId,
    /// `robot speed[3]`
    pub(super) label: String,
}

#[derive(Default)]
pub(super) struct Model {
    pub(super) groups: Vec<Group>,
    /// How many series there are, and whether some of them have no name yet.
    pub(super) total: usize,
    pub(super) unnamed: bool,
}

/// `robot speed[3]`, or the bare name of a plot without an index.
pub(super) fn label(name: &str, index: Option<u16>) -> String {
    index.map_or_else(|| name.to_string(), |index| format!("{name}[{index}]"))
}

/// The name of a site and where it is in the code. The description of a site can arrive
/// after its first items.
pub(super) fn site_name(sites: &Sites, site: u32) -> Option<(String, String)> {
    let site = sites.get(site)?;
    let (name, file) = sites::split_file(site.file);
    let slash = if name.is_empty() { "" } else { "/" };
    Some((site.name.to_string(), format!("{name}{slash}{file}:{}", site.line)))
}

impl Model {
    pub(super) fn build(index: &Index, sites: &Sites, filter: &SiteFilter) -> Self {
        let mut model = Self::default();
        let mut entries: BTreeMap<(u16, u32, u8, bool), PlotEntry> = BTreeMap::new();
        for (at, series) in index.series.iter().enumerate() {
            if !filter.is_visible(series.site) {
                continue;
            }
            let id = series_id(index, series);
            let family = series.index.is_some();
            let entry =
                entries.entry((series.stream, series.site, id.kind as u8, family)).or_insert_with(|| {
                    let described = site_name(sites, series.site);
                    model.unnamed |= described.is_none();
                    let (name, source) =
                        described.unwrap_or_else(|| (format!("site {:08x}", series.site), String::new()));
                    let key = (series.stream, series.site, id.kind, family);
                    PlotEntry { key, name, source, family, members: Vec::new() }
                });
            let label = label(&entry.name, series.index);
            entry.members.push(Member { series: at as u32, id, label });
            model.total += 1;
        }
        let mut streams: Vec<(u16, Group)> = Vec::new();
        for ((stream, ..), mut entry) in entries {
            entry.members.sort_by_key(|member| member.id.index);
            if streams.last().is_none_or(|(last, _)| *last != stream) {
                let from = &index.streams[stream as usize];
                let name = sites::stream_name(from.module, from.team);
                streams.push((stream, Group { stream: name, plots: Vec::new() }));
            }
            if let Some((_, group)) = streams.last_mut() {
                group.plots.push(entry);
            }
        }
        model.groups = streams.into_iter().map(|(_, group)| group).collect();
        model.groups.sort_by(|a, b| a.stream.cmp(&b.stream));
        for group in &mut model.groups {
            group.plots.sort_by(|a, b| (&a.name, &a.source).cmp(&(&b.name, &b.source)));
        }
        model
    }
}

/// A line of the browser: positions in [`Model::groups`], in its plots and in their members.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) enum Row {
    Group(usize),
    Plot(usize, usize),
    Member(usize, usize, usize),
}

/// The rows that pass the search, and how many series they stand for. A closed group shows
/// only its title, but not during a search, which is after what is inside. For the same reason
/// a family of which only some members pass is unfolded.
pub(super) fn rows(
    model: &Model,
    query: &Query,
    closed: &HashSet<String>,
    open: &HashSet<Key>,
) -> (Vec<Row>, usize) {
    let mut rows = Vec::new();
    let mut passing = 0;
    for (g, group) in model.groups.iter().enumerate() {
        let title = rows.len();
        rows.push(Row::Group(g));
        let hidden = query.is_empty() && closed.contains(&group.stream);
        for (p, plot) in group.plots.iter().enumerate() {
            let passes = |member: &Member| query.matches(&[&member.label, &group.stream, &plot.source]);
            let count = plot.members.iter().filter(|member| passes(member)).count();
            passing += count;
            if count == 0 || hidden {
                continue;
            }
            rows.push(Row::Plot(g, p));
            if plot.family && (open.contains(&plot.key) || count < plot.members.len()) {
                let members = plot.members.iter().enumerate().filter(|(_, member)| passes(member));
                rows.extend(members.map(|(m, _)| Row::Member(g, p, m)));
            }
        }
        if rows.len() == title + 1 && !hidden {
            rows.pop();
        }
    }
    (rows, passing)
}

/// The browser's own state. `closed` and the search text are saved.
#[derive(Default)]
pub(super) struct State {
    pub(super) search: String,
    /// Names of the streams whose plots are folded away.
    pub(super) closed: HashSet<String>,
    /// The families whose members are listed.
    pub(super) open: HashSet<Key>,
    pub(super) model: Model,
    pub(super) rows: Vec<Row>,
    pub(super) passing: usize,
    /// The rows no longer fit the model, the search or what is folded.
    pub(super) stale: bool,
}

/// Series clicked in the browser, with the names to show for them.
pub(super) struct Picked {
    pub(super) series: Vec<(u32, SeriesId, String)>,
    /// Put them in a plot of their own instead of the selected one.
    pub(super) new_plot: bool,
}

const ROW: f32 = 18.0;
const INDENT: f32 = 14.0;

/// Shows the browser. `is_plotted` says whether the selected plot has a series.
pub(super) fn ui(
    ui: &mut Ui,
    cx: &mut Cx<'_>,
    state: &mut State,
    is_plotted: impl Fn(&SeriesId) -> bool,
) -> Option<Picked> {
    let shown = Some((state.passing, state.model.total));
    state.stale |= search::bar(ui, &mut state.search, "Search plots", shown).changed();
    if state.stale {
        let query = Query::parse(&state.search);
        (state.rows, state.passing) = rows(&state.model, &query, &state.closed, &state.open);
        state.stale = false;
    }
    if state.rows.is_empty() {
        ui.weak(if state.model.total == 0 { "Nothing is plotted here yet." } else { "No plot matches." });
        return None;
    }
    let mut picked = None;
    ui.spacing_mut().item_spacing.y = 0.0;
    let area = ScrollArea::vertical().id_salt("browser").auto_shrink(false);
    area.show_rows(ui, ROW, state.rows.len(), |ui, range| {
        for at in range {
            let row = state.rows[at];
            picked = show_row(ui, cx, state, row, &is_plotted).or(picked.take());
        }
    });
    picked
}

fn show_row(
    ui: &mut Ui,
    cx: &mut Cx<'_>,
    state: &mut State,
    row: Row,
    is_plotted: &impl Fn(&SeriesId) -> bool,
) -> Option<Picked> {
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), ROW), Sense::click());
    let font = TextStyle::Body.resolve(ui.style());
    let (Row::Group(g) | Row::Plot(g, _) | Row::Member(g, ..)) = row;
    let group = &state.model.groups[g];
    let (plot, members) = match row {
        Row::Group(_) => {
            hover(ui, rect, &response, false);
            let closed = state.closed.contains(&group.stream);
            triangle(ui, rect.left() + 7.0, rect.center().y, !closed);
            let at = rect.left_center() + vec2(INDENT + 2.0, 0.0);
            let color = ui.visuals().strong_text_color();
            ui.painter().with_clip_rect(rect).text(at, Align2::LEFT_CENTER, &group.stream, font, color);
            if response.clicked() {
                if !state.closed.remove(&group.stream) {
                    state.closed.insert(group.stream.clone());
                }
                state.stale = true;
            }
            return None;
        }
        Row::Plot(_, p) => (&group.plots[p], &group.plots[p].members[..]),
        Row::Member(_, p, m) => (&group.plots[p], &group.plots[p].members[m..=m]),
    };

    hover(ui, rect, &response, members.iter().all(|member| is_plotted(&member.id)));
    let is_family = plot.family && matches!(row, Row::Plot(..));
    let mut left = rect.left() + if matches!(row, Row::Member(..)) { 3.0 } else { 2.0 } * INDENT;
    if is_family {
        let open = state.open.contains(&plot.key);
        triangle(ui, left - 7.0, rect.center().y, open);
        let button = Rect::from_x_y_ranges(rect.left()..=left, rect.y_range());
        let id = response.id.with("fold");
        if ui.interact(button, id, Sense::click()).on_hover_text("Show the members").clicked() {
            if !state.open.remove(&plot.key) {
                state.open.insert(plot.key);
            }
            state.stale = true;
        }
    }
    left += 2.0;
    let text = match (is_family, members) {
        (true, [first, .., last]) => match (first.id.index, last.id.index) {
            (Some(first), Some(last)) => format!("{}[{first}..={last}]", plot.name),
            _ => plot.name.clone(),
        },
        (_, [member, ..]) => member.label.clone(),
        _ => plot.name.clone(),
    };
    let painter = ui.painter().with_clip_rect(rect.intersect(ui.clip_rect()));
    let color = ui.visuals().text_color();
    let name = painter.text(pos2(left, rect.center().y), Align2::LEFT_CENTER, text, font, color);
    if !matches!(row, Row::Member(..)) {
        let small = FontId::proportional(11.0);
        let at = pos2(name.right() + 8.0, rect.center().y);
        painter.text(at, Align2::LEFT_CENTER, &plot.source, small, ui.visuals().weak_text_color());
    }

    let series = || members.iter().map(|m| (m.series, m.id, m.label.clone())).collect();
    let mut picked = None;
    let response = response.on_hover_text_at_pointer(format!(
        "{} of {}\n{}\nClick to add it to the selected plot or take it out.\nRight-click for more.",
        plot.name, group.stream, plot.source
    ));
    if response.clicked() {
        picked = Some(Picked { series: series(), new_plot: false });
    }
    response.context_menu(|ui| {
        if ui.button("Open in a new plot").clicked() {
            picked = Some(Picked { series: series(), new_plot: true });
        }
        if ui.button("Show in the filter").clicked() {
            cx.actions.push(Action::RevealSite(plot.key.1));
        }
    });
    picked
}

fn hover(ui: &Ui, rect: Rect, response: &egui::Response, selected: bool) {
    let visuals = ui.visuals();
    if selected {
        ui.painter().rect_filled(rect, 2.0, visuals.selection.bg_fill.gamma_multiply(0.6));
    } else if response.hovered() {
        ui.painter().rect_filled(rect, 2.0, visuals.widgets.hovered.weak_bg_fill);
    }
}

/// A folding triangle around a point; the default font has none.
fn triangle(ui: &Ui, x: f32, y: f32, open: bool) {
    let corners = if open {
        [pos2(x - 4.0, y - 2.0), pos2(x + 4.0, y - 2.0), pos2(x, y + 3.0)]
    } else {
        [pos2(x - 2.0, y - 4.0), pos2(x + 3.0, y), pos2(x - 2.0, y + 4.0)]
    };
    let color = ui.visuals().text_color();
    ui.painter().add(Shape::convex_polygon(corners.to_vec(), color, egui::Stroke::NONE));
}
