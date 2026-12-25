//! One plot: its chart, and beside it the list of its lines with their values at the cursor.

use base::{Duration, TeamColor, Timestamp};
use egui::{
    Align2, Color32, CornerRadius, FontId, Pos2, Rect, Response, ScrollArea, Sense, Stroke, TextStyle, Ui,
    UiBuilder, Vec2, pos2, vec2,
};
use egui_plot::{HoverPosition, LineStyle, PlotBounds, VLine};

use super::window::{self, Window};
use super::{Plot, PlotSeries, TEAM_SLOT};
use crate::index::{Index, Samples};
use crate::panes::{STALE, Session};
use crate::sites::SiteFilter;
use crate::{timefmt, widgets};

/// Colours of the lines, for the dark theme. Blue and yellow are missing: they stand for the
/// teams. The order keeps neighbours apart for colour-blind eyes too. There are no more
/// colours that can be told apart, so the lines after the sixth are dashed.
const COLORS: [Color32; 6] = [
    Color32::from_rgb(0x00, 0xa8, 0x88),
    Color32::from_rgb(0xe7, 0x66, 0x24),
    Color32::from_rgb(0x98, 0x87, 0xef),
    Color32::from_rgb(0x0a, 0xac, 0x23),
    Color32::from_rgb(0xe2, 0x4d, 0x8b),
    Color32::from_rgb(0xeb, 0x62, 0x63),
];

pub(super) const LEGEND_WIDTH: f32 = 200.0;
const ROW: f32 = 16.0;
/// Space for the numbers of the value axis. The same in every plot, so that a moment is at
/// the same place in all of them.
const AXIS_WIDTH: f32 = 54.0;
pub(super) const TIME_AXIS_HEIGHT: f32 = 18.0;

/// What all plots of the pane have in common in one frame.
pub(super) struct Frame<'a> {
    pub(super) session: Session<'a>,
    pub(super) sites: &'a SiteFilter,
    pub(super) cursor: Timestamp,
    /// The time window in session seconds.
    pub(super) window: (f64, f64),
}

/// What the user did to a plot.
#[derive(Default)]
pub(super) struct Outcome {
    /// Put the cursor at this many session seconds.
    pub(super) seek: Option<f64>,
    /// Move the window by this many seconds.
    pub(super) pan: f64,
    /// Show this many times less time, keeping the moment in place.
    pub(super) zoom: Option<(f64, f64)>,
    pub(super) select: bool,
    pub(super) close: bool,
}

fn line_look(id: &super::SeriesId, slot: u8) -> (Color32, LineStyle) {
    match id.team {
        Some(team) if slot == TEAM_SLOT => (widgets::team_color(team), LineStyle::Solid),
        _ => {
            let slot = usize::from(slot);
            let dashed = (slot / COLORS.len()) % 2 == 1;
            let style = if dashed { LineStyle::dashed_dense() } else { LineStyle::Solid };
            (COLORS[slot % COLORS.len()], style)
        }
    }
}

/// Why a series of an open plot has no lines right now.
fn missing(frame: &Frame<'_>, series: &PlotSeries) -> Option<&'static str> {
    if !frame.sites.is_visible(series.id.site) {
        Some("hidden")
    } else if series.at.is_none() {
        Some("waiting")
    } else {
        None
    }
}

/// How many pixels of a pane this wide the chart gets.
pub(super) fn chart_pixels(width: f32) -> usize {
    (width - LEGEND_WIDTH - AXIS_WIDTH).max(1.0) as usize
}

pub(super) fn ui(
    ui: &mut Ui,
    frame: &Frame<'_>,
    plot: &mut Plot,
    height: f32,
    selected: bool,
    last: bool,
) -> Outcome {
    let mut outcome = Outcome::default();
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::hover());
    let split = (rect.right() - LEGEND_WIDTH).max(rect.left() + 80.0);
    let chart_rect = Rect::from_min_max(rect.min, pos2(split, rect.bottom()));
    let bottom = rect.bottom() - if last { TIME_AXIS_HEIGHT } else { 0.0 };
    let legend_rect = Rect::from_min_max(pos2(split + 4.0, rect.top()), pos2(rect.right(), bottom));

    let mut child = ui.new_child(UiBuilder::new().max_rect(chart_rect).id_salt("chart"));
    chart(&mut child, frame, plot, last, &mut outcome);

    if selected {
        ui.painter().rect_filled(legend_rect, 2.0, ui.visuals().faint_bg_color);
        let edge = Rect::from_min_max(legend_rect.min, pos2(legend_rect.left() + 2.0, legend_rect.bottom()));
        ui.painter().rect_filled(edge, CornerRadius::ZERO, ui.visuals().selection.stroke.color);
    }
    let inside = legend_rect.with_min_x(legend_rect.left() + 6.0);
    let mut child = ui.new_child(UiBuilder::new().max_rect(inside).id_salt("legend"));
    child.set_clip_rect(legend_rect.intersect(ui.clip_rect()));
    legend(&mut child, frame, plot, &mut outcome);
    outcome
}

fn chart(ui: &mut Ui, frame: &Frame<'_>, plot: &mut Plot, last: bool, outcome: &mut Outcome) {
    let (from, to) = frame.window;
    let start = frame.session.range.0;
    let values = plot.values.unwrap_or_else(|| {
        let shown = plot.series.iter().filter(|series| missing(frame, series).is_none());
        let lines = shown.flat_map(|series| series.lines.iter().zip(series.hidden));
        let extents =
            lines.filter(|(_, hidden)| !hidden).filter_map(|(line, _)| line.points.extent(from, to));
        let all = extents.reduce(|a, b| (a.0.min(b.0), a.1.max(b.1)));
        all.map_or((0.0, 1.0), |(low, high)| window::fit(low, high))
    });
    plot.shown = values;

    let label = |position: &HoverPosition<'_>| {
        let moment = |x: f64| timefmt::session(start + Duration::from_secs_f64(x), start);
        Some(match position {
            HoverPosition::NearDataPoint { plot_name, position, .. } => {
                format!("{plot_name}\n{}\n{}", number(position.y), moment(position.x))
            }
            HoverPosition::Elsewhere { position } => {
                format!("{}\n{}", number(position.y), moment(position.x))
            }
        })
    };
    let chart = egui_plot::Plot::new("plot")
        .show_axes([last, true])
        // The window is moved by `interact`, the same one for all plots.
        .allow_zoom(false)
        .allow_scroll(false)
        .allow_drag(false)
        .allow_boxed_zoom(false)
        .allow_axis_zoom_drag(false)
        .allow_double_click_reset(false)
        .set_margin_fraction(Vec2::ZERO)
        .y_axis_min_width(AXIS_WIDTH)
        .grid_spacing(20.0..=160.0)
        .x_grid_spacer(egui_plot::uniform_grid_spacer(|input| window::time_grid(input.base_step_size)))
        .y_grid_spacer(egui_plot::uniform_grid_spacer(|input| window::value_grid(input.base_step_size)))
        .x_axis_formatter(move |mark, _| timefmt::session(start + Duration::from_secs_f64(mark.value), start))
        .y_axis_formatter(|mark, _| axis_number(mark.value, mark.step_size))
        // Fainter than the time cursor, which must stand out.
        .cursor_color(ui.visuals().weak_text_color().gamma_multiply(0.6))
        .link_cursor(egui::Id::unique("plots cursor"), [true, false])
        .label_formatter(label);
    let cursor = (frame.cursor - start).as_secs_f64();
    let strong = ui.visuals().strong_text_color();
    let hot = plot.hot;
    let series = &plot.series;
    let shown = chart.show(ui, |plot| {
        plot.set_plot_bounds_x(from..=to);
        plot.set_plot_bounds_y(values.0..=values.1);
        for (s, series) in series.iter().enumerate() {
            let Some(index) = series.at.filter(|_| missing(frame, series).is_none()) else { continue };
            let parts = frame.session.index.series[index as usize].samples.components();
            for (c, part) in parts.iter().enumerate().filter(|(c, _)| !series.hidden[*c]) {
                let (color, style) = line_look(&series.id, series.slots[c]);
                let is_hot = hot.is_some_and(|(hot_s, hot_c)| hot_s == s && hot_c.is_none_or(|hot| hot == c));
                let name = full_name(series, part);
                for stretch in series.lines[c].points.stretches() {
                    let line = egui_plot::Line::new(name.as_str(), stretch);
                    plot.line(line.color(color).style(style).highlight(is_hot));
                }
            }
        }
        plot.vline(VLine::new("", cursor).color(strong).width(1.5).allow_hover(false));
    });
    if plot.series.is_empty() {
        let text = "Empty. Click a series in the list to add it.";
        let center = shown.transform.frame().center();
        let font = TextStyle::Body.resolve(ui.style());
        ui.painter().text(center, Align2::CENTER_CENTER, text, font, ui.visuals().weak_text_color());
    }
    interact(ui, plot, &shown.response, shown.transform.bounds(), values, outcome);
}

/// Click: put the cursor there. Drag: move the window. Wheel: zoom in time. With Ctrl the
/// wheel zooms the values, which switches the automatic fit off.
fn interact(
    ui: &Ui,
    plot: &mut Plot,
    response: &Response,
    bounds: &PlotBounds,
    values: (f64, f64),
    outcome: &mut Outcome,
) {
    let size = response.rect.size();
    if size.x < 1.0 || size.y < 1.0 {
        return;
    }
    let (width, height) = (bounds.width(), bounds.height());
    let moment = |x: f32| bounds.min()[0] + f64::from((x - response.rect.left()) / size.x) * width;
    if response.clicked() {
        outcome.seek = response.interact_pointer_pos().map(|pos| moment(pos.x));
        outcome.select = true;
    }
    if response.dragged() {
        let delta = response.drag_delta();
        outcome.pan -= f64::from(delta.x / size.x) * width;
        if let Some((low, high)) = &mut plot.values {
            let by = f64::from(delta.y / size.y) * height;
            (*low, *high) = (*low + by, *high + by);
        }
    }
    let Some(pointer) = response.hover_pos() else { return };
    let (scroll, pinch) = ui.input(|input| (input.smooth_scroll_delta(), input.zoom_delta()));
    if scroll != Vec2::ZERO {
        // Or the list of plots would scroll as well.
        ui.input_mut(|input| input.smooth_scroll_delta = Vec2::ZERO);
        outcome.pan -= f64::from(scroll.x / size.x) * width;
        if scroll.y != 0.0 {
            outcome.zoom = Some((f64::from(scroll.y / 200.0).exp(), moment(pointer.x)));
        }
    }
    if pinch != 1.0 {
        let around = values.1 - f64::from((pointer.y - response.rect.top()) / size.y) * height;
        plot.values = Some(zoom_values(values, f64::from(pinch), around));
    }
}

/// `factor` times less of the values, keeping `around` in place. Not so close that numbers
/// next to each other can no longer be told apart, and not so far that they overflow.
fn zoom_values((low, high): (f64, f64), factor: f64, around: f64) -> (f64, f64) {
    let zoomed = (around - (around - low) / factor, around + (high - around) / factor);
    let height = zoomed.1 - zoomed.0;
    let smallest = low.abs().max(high.abs()).max(1e-20) * 1e-10;
    if height > smallest && height < 1e32 { zoomed } else { (low, high) }
}

/// `robot speed[3] blue`, with the component of a vector.
fn full_name(series: &PlotSeries, part: &str) -> String {
    let mut name = series.name.clone();
    if !part.is_empty() {
        name = format!("{name} {part}");
    }
    match series.id.team {
        Some(team) => format!("{name} {team}"),
        None => name,
    }
}

fn legend(ui: &mut Ui, frame: &Frame<'_>, plot: &mut Plot, outcome: &mut Outcome) {
    let area = ui.interact(ui.max_rect(), ui.scope_id().with("background"), Sense::click());
    outcome.select |= area.clicked();
    ui.spacing_mut().item_spacing.y = 0.0;
    ui.horizontal(|ui| {
        ui.spacing_mut().interact_size.y = ROW;
        ui.spacing_mut().button_padding.y = 0.0;
        let mut fits = plot.values.is_none();
        let help = "Fit the values to what is in view.\nCtrl+wheel over the plot zooms the values and switches this off.";
        if ui.checkbox(&mut fits, "Fit values").on_hover_text(help).changed() {
            plot.values = if fits { None } else { Some(plot.shown) };
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.add_space(4.0);
            let (rect, response) = ui.allocate_exact_size(vec2(14.0, ROW), Sense::click());
            cross(ui, rect.center(), response.hovered());
            outcome.close = response.on_hover_text("Close the plot").clicked();
        });
    });

    let mut hot = None;
    let mut removed = None;
    let cursor = frame.cursor;
    ScrollArea::vertical().id_salt("lines").auto_shrink(false).show(ui, |ui| {
        for (s, series) in plot.series.iter_mut().enumerate() {
            let missing = missing(frame, series);
            let found = series.at.filter(|_| missing.is_none());
            let found = found.map(|at| &frame.session.index.series[at as usize]);
            let sample = found.and_then(|found| {
                let at = frame.session.index.sample_range(found, Timestamp::from_nanos(i64::MIN), cursor).end;
                let at = at.checked_sub(1)?;
                Some((at, cursor - frame.session.index.sample_time(found, at) > STALE))
            });
            let value = |component: usize| {
                let (found, (at, old)) = found.zip(sample)?;
                Some((number(found.samples.get(at, component)), old))
            };
            let parts = found.map_or(&[][..], |found| found.samples.components());
            let scalar = found.is_none_or(|found| matches!(found.samples, Samples::Number(_)));
            // The first row names the series. For a number it is also its line.
            let row = Row {
                line: scalar.then(|| (line_look(&series.id, series.slots[0]), series.hidden[0])),
                name: &series.name,
                team: series.id.team,
                value: match missing {
                    Some(why) => Some((why.to_string(), true)),
                    None => scalar.then(|| value(0)).flatten(),
                },
                indent: 0.0,
                remove: true,
            };
            let shown = row.ui(ui);
            let hover = shown.response.on_hover_ui(|ui| describe(ui, frame, series, missing));
            if hover.hovered() {
                hot = Some((s, None));
            }
            if hover.clicked() {
                outcome.select = true;
                // The title of a vector stands for all of its lines.
                let hide = !series.hidden[..parts.len().max(1)].iter().all(|hidden| *hidden);
                series.hidden = [hide; 4];
            }
            if shown.remove {
                removed = Some(s);
            }
            if scalar {
                continue;
            }
            for (c, part) in parts.iter().enumerate() {
                let row = Row {
                    line: Some((line_look(&series.id, series.slots[c]), series.hidden[c])),
                    name: part,
                    team: None,
                    value: value(c),
                    indent: 10.0,
                    remove: false,
                };
                let response = row.ui(ui).response.on_hover_text("Click to show or hide the line.");
                if response.hovered() {
                    hot = Some((s, Some(c)));
                }
                if response.clicked() {
                    outcome.select = true;
                    series.hidden[c] ^= true;
                }
            }
        }
    });
    if hot != plot.hot {
        plot.hot = hot;
        ui.ctx().request_repaint();
    }
    if let Some(removed) = removed {
        plot.series.remove(removed);
        plot.hot = None;
    }
}

fn describe(ui: &mut Ui, frame: &Frame<'_>, series: &PlotSeries, missing: Option<&str>) {
    let id = &series.id;
    ui.label(format!("{} of {}", series.name, crate::sites::stream_name(id.module, id.team)));
    if let Some((_, source)) = super::browser::site_name(frame.session.reader.sites(), id.site) {
        ui.weak(source);
    }
    match missing {
        Some("hidden") => ui.label("Its call site is hidden in the filter."),
        Some(_) => ui.label("This session has not plotted it so far."),
        None => ui.label("Click to show or hide it."),
    };
}

/// A row of the list of lines.
struct Row<'a> {
    /// How the line looks and whether it is hidden. `None` for the title of a vector.
    line: Option<((Color32, LineStyle), bool)>,
    name: &'a str,
    team: Option<TeamColor>,
    /// The value at the cursor, and whether it is too old to be true any more.
    value: Option<(String, bool)>,
    indent: f32,
    /// Has a button that takes the series out of the plot.
    remove: bool,
}

struct ShownRow {
    response: Response,
    remove: bool,
}

impl Row<'_> {
    fn ui(self, ui: &mut Ui) -> ShownRow {
        let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), ROW), Sense::click());
        let painter = ui.painter().with_clip_rect(rect.intersect(ui.clip_rect()));
        if response.hovered() {
            painter.rect_filled(rect, 2.0, ui.visuals().widgets.hovered.weak_bg_fill);
        }
        let hidden = self.line.is_some_and(|(_, hidden)| hidden);
        let (text, weak) = (ui.visuals().text_color(), ui.visuals().weak_text_color());
        let color = if hidden { weak } else { text };
        let middle = rect.center().y;

        let mut left = rect.left() + self.indent;
        if let Some(((line, style), hidden)) = self.line {
            // A hidden line has an empty swatch.
            let stroke = Stroke::new(if hidden { 0.5 } else { 2.5 }, if hidden { weak } else { line });
            let ends = if style == LineStyle::Solid || hidden {
                &[(0.0, 12.0)][..]
            } else {
                &[(0.0, 5.0), (7.0, 12.0)][..]
            };
            for (from, to) in ends {
                painter.line_segment([pos2(left + from, middle), pos2(left + to, middle)], stroke);
            }
            left += 17.0;
        }

        let mut right = rect.right() - 4.0;
        let mut remove = false;
        if self.remove {
            let button = Rect::from_x_y_ranges(right - 14.0..=right, rect.y_range());
            let button_response = ui.interact(button, response.id.with("remove"), Sense::click());
            cross(ui, button.center(), button_response.hovered());
            remove = button_response.on_hover_text("Take it out of the plot").clicked();
        }
        right -= 18.0;
        if let Some((value, old)) = &self.value {
            let color = if *old { weak } else { color };
            let font = FontId::monospace(12.0);
            let place = painter.text(pos2(right, middle), Align2::RIGHT_CENTER, value, font, color);
            right = place.left() - 6.0;
        }
        if let Some(team) = self.team {
            // Written small, so that the two teams are not told apart by a colour alone.
            let place = painter.text(
                pos2(right, middle),
                Align2::RIGHT_CENTER,
                if team == TeamColor::Yellow { "Y" } else { "B" },
                FontId::proportional(11.0),
                widgets::team_color(team),
            );
            right = place.left() - 4.0;
        }
        // The index of a family is at the end of the name and must stay in sight.
        let (name, index) = match self.name.rfind('[') {
            Some(at) if self.name.ends_with(']') => self.name.split_at(at),
            _ => (self.name, ""),
        };
        let font = FontId::proportional(12.5);
        let index = painter.layout_no_wrap(index.to_string(), font.clone(), color);
        let space = (right - left - index.size().x).max(0.0);
        let mut job = egui::text::LayoutJob::simple_singleline(name.to_string(), font, color);
        job.wrap = egui::text::TextWrapping::truncate_at_width(space);
        let name = painter.layout_job(job);
        let top = middle - name.size().y / 2.0;
        let end = left + name.size().x;
        painter.galley(pos2(left, top), name, color);
        painter.galley(pos2(end, top), index, color);
        ShownRow { response, remove }
    }
}

/// The sign for taking something away; the default font has none.
fn cross(ui: &Ui, center: Pos2, hovered: bool) {
    let visuals = ui.visuals();
    let color = if hovered { visuals.strong_text_color() } else { visuals.weak_text_color() };
    for corner in [vec2(3.0, 3.0), vec2(3.0, -3.0)] {
        ui.painter().line_segment([center - corner, center + corner], Stroke::new(1.5, color));
    }
}

/// A value in five or so digits: `1234.5`, `0.0312`, `3`, `1.20e7`.
pub(super) fn number(value: f64) -> String {
    let size = value.abs();
    if !value.is_finite() || value == 0.0 {
        return value.to_string();
    }
    match size {
        1e6.. => format!("{value:.3e}"),
        _ if value.fract() == 0.0 => format!("{value:.0}"),
        100.0.. => format!("{value:.1}"),
        10.0.. => format!("{value:.2}"),
        1.0.. => format!("{value:.3}"),
        1e-3.. => format!("{value:.4}"),
        _ => format!("{value:.2e}"),
    }
}

/// A number of the value axis with the decimals that marks `step` apart need.
fn axis_number(value: f64, step: f64) -> String {
    // A mark next to zero is zero with a rounding error.
    let value = if value.abs() < step * 1e-3 { 0.0 } else { value };
    if value.abs() >= 1e6 || step < 1e-4 {
        return if value == 0.0 { "0".to_string() } else { format!("{value:.1e}") };
    }
    let decimals = (-step.log10()).ceil().max(0.0) as usize;
    format!("{value:.decimals$}")
}

/// The points of every line of the plot for the window. Returns whether all of it could be
/// done before `deadline`; what is late keeps the points it had.
pub(super) fn refresh(
    plot: &mut Plot,
    index: &Index,
    view: super::line::View,
    deadline: std::time::Instant,
) -> bool {
    let mut done = true;
    for series in &mut plot.series {
        let Some(data) = series.at.map(|at| &index.series[at as usize]) else { continue };
        for c in (0..data.samples.components().len()).filter(|c| !series.hidden[*c]) {
            if std::time::Instant::now() >= deadline {
                done = false;
            } else {
                series.lines[c].refresh(index, data, c, view);
            }
        }
    }
    done
}

/// Applies what the user did in a plot to the shared window. Returns the time to seek to.
pub(super) fn apply(outcome: &Outcome, window: &mut Window, session: &Session<'_>) -> Option<Timestamp> {
    let (start, end) = session.range;
    if outcome.pan != 0.0 {
        window.pan(outcome.pan);
    }
    if let Some((factor, around)) = outcome.zoom {
        window.zoom(factor, around, (end - start).as_secs_f64());
    }
    let time = (start + Duration::from_secs_f64(outcome.seek?)).clamp(start, end);
    window.hold(time);
    Some(time)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_are_short() {
        let texts = [0.0, 3.0, -1234.56, 0.03125, 1.5, 12_345_678.0, 1e-7, 1e6].map(number);
        assert_eq!(texts, ["0", "3", "-1234.6", "0.0312", "1.500", "1.235e7", "1.00e-7", "1.000e6"]);
        assert_eq!(number(f64::NAN), "NaN");
        assert_eq!(axis_number(0.30000000000000004, 0.1), "0.3");
        assert_eq!(axis_number(-1e-17, 0.1), "0.0");
        assert_eq!(axis_number(2500.0, 500.0), "2500");
        assert_eq!(axis_number(2e7, 1e7), "2.0e7");
    }

    #[test]
    fn values_zoom_around_the_pointer() {
        assert_eq!(zoom_values((0.0, 10.0), 2.0, 5.0), (2.5, 7.5));
        assert_eq!(zoom_values((0.0, 10.0), 1e30, 5.0), (0.0, 10.0));
        assert_eq!(zoom_values((0.0, 10.0), 0.0, 5.0), (0.0, 10.0));
    }
}
