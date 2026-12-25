//! A table that lays out only the rows in view, with columns that can be resized and a
//! header that can be clicked to sort.

use egui::{Align2, Color32, CursorIcon, FontId, Id, Rect, Response, ScrollArea, Sense, Ui, pos2, vec2};
use toml_edit::{Array, Table, value};

use super::icons;
use crate::settings;

pub struct Column {
    pub title: &'static str,
    /// The width it starts with. The last column takes what is left.
    pub width: f32,
}

/// What the user did to a table: column widths and the sort order. Plain data, kept by the
/// pane and saved with it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TableState {
    /// Empty until the table is first shown.
    pub widths: Vec<f32>,
    /// The column sorted by, and whether descending. `None` is the order of the data.
    pub sort: Option<(usize, bool)>,
}

impl TableState {
    pub fn save(&self, out: &mut Table) {
        out["widths"] = value(Array::from_iter(self.widths.iter().map(|width| f64::from(*width))));
        if let Some((column, descending)) = self.sort {
            out["sort"] = value(column as i64);
            out["descending"] = value(descending);
        }
    }

    pub fn load(table: &Table) -> Self {
        let column = settings::get_i64(table, "sort").and_then(|column| usize::try_from(column).ok());
        let descending = settings::get_bool(table, "descending").unwrap_or(false);
        Self {
            widths: settings::get_f32s(table, "widths").collect(),
            sort: column.map(|column| (column, descending)),
        }
    }
}

const MIN_WIDTH: f32 = 24.0;
const PADDING: f32 = 4.0;

/// One row while it is being laid out. Call [`Self::text`] or [`Self::cell`] once per
/// column, left to right.
pub struct Row<'a> {
    ui: &'a mut Ui,
    rect: Rect,
    widths: &'a [f32],
    column: usize,
    x: f32,
    /// Of the whole row: clicks, hover, and the place to hang a context menu.
    pub response: Response,
}

impl Row<'_> {
    fn next_rect(&mut self) -> Rect {
        let last = self.column + 1 >= self.widths.len();
        let width = self.widths.get(self.column).copied().unwrap_or(0.0);
        let right = if last { self.rect.right() } else { self.x + width };
        let rect = Rect::from_min_max(pos2(self.x, self.rect.top()), pos2(right, self.rect.bottom()));
        self.x += width;
        self.column += 1;
        rect.shrink2(vec2(PADDING, 0.0))
    }

    /// Paints the whole row's background, behind the cells that were and will be added.
    pub fn mark(&self, color: Color32) {
        let painter = self.response.ctx.layer_painter(self.response.layer_id);
        painter.with_clip_rect(self.response.interact_rect).rect_filled(self.rect, 0.0, color);
    }

    /// A cell of plain text on one line, cut to its column with a mark that it was: a number
    /// or a unit that just ends at the edge reads as another one. This is the cheap path,
    /// for tables with many rows in view.
    pub fn text(&mut self, text: &str, font: FontId, color: Color32) {
        let rect = self.next_rect();
        if rect.width() <= 0.0 {
            return;
        }
        let painter = self.ui.painter().with_clip_rect(rect);
        let mut galley = painter.layout_no_wrap(text.to_string(), font.clone(), color);
        if galley.rect.width() > rect.width() {
            let mut job = egui::text::LayoutJob::simple_singleline(text.to_string(), font, color);
            job.wrap = egui::text::TextWrapping::truncate_at_width(rect.width());
            galley = painter.layout_job(job);
        }
        let at = Align2::LEFT_CENTER.anchor_size(rect.left_center(), galley.size()).min;
        painter.galley(at, galley, color);
    }

    /// A cell with any widgets in it.
    pub fn cell(&mut self, add: impl FnOnce(&mut Ui)) {
        let rect = self.next_rect();
        let mut child = self.ui.new_child(
            egui::UiBuilder::new().max_rect(rect).layout(egui::Layout::left_to_right(egui::Align::Center)),
        );
        child.set_clip_rect(rect.intersect(self.ui.clip_rect()));
        add(&mut child);
    }
}

pub struct Shown {
    /// The sort order was changed by a click on the header.
    pub sort_changed: bool,
}

/// What a table shows in this frame.
pub struct Spec<'a> {
    pub id: Id,
    pub columns: &'a [Column],
    pub rows: usize,
    pub row_height: f32,
    /// A click on a title sorts by its column. Off for a table whose order is its meaning.
    pub sortable: bool,
    /// A row to bring into the middle of the view.
    pub scroll_to: Option<usize>,
}

/// A row the view is on its way to, and how many rows there were when it was last asked for.
#[derive(Clone, Copy)]
struct Target {
    row: usize,
    rows: usize,
}

/// Shows a table. `add_row` is called for the rows in view with the row to fill and its
/// number.
pub fn show(
    ui: &mut Ui,
    spec: Spec<'_>,
    state: &mut TableState,
    mut add_row: impl FnMut(&mut Row<'_>, usize),
) -> Shown {
    let Spec { id, columns, rows, row_height, sortable, scroll_to } = spec;
    if state.widths.len() != columns.len() {
        state.widths = columns.iter().map(|column| column.width).collect();
    }
    if !sortable {
        state.sort = None;
    }
    let sort_changed = header(ui, id, columns, state, sortable);
    let widths = &state.widths;

    // With rubber-banding, the scroll area takes an offset past the end it knew in the last
    // frame as overscroll: it springs back and then coasts on, away from the row that was
    // asked for. That is every jump in a frame that also added rows. A table has no use
    // for the effect, and the offset is also given again until a frame in which the table
    // did not grow, unless the user takes over.
    let rubber_band = std::mem::replace(&mut ui.spacing_mut().scroll.kinetic.rubber_band, false);
    let target_id = id.with("scroll target");
    let view = ui.available_rect_before_wrap();
    let took_over = ui.rect_contains_pointer(view)
        && ui.input(|input| input.smooth_scroll_delta.y != 0.0 || input.pointer.any_down());
    let target = match scroll_to {
        Some(row) => Some(Target { row, rows: usize::MAX }),
        None if took_over => None,
        None => ui.data(|data| data.get_temp::<Target>(target_id)),
    };
    let mut area = ScrollArea::vertical().id_salt(id).auto_shrink(false);
    if let Some(target) = target {
        let spacing = ui.spacing().item_spacing.y;
        let middle = (target.row as f32 + 0.5) * (row_height + spacing) - view.height() / 2.0;
        let end = rows as f32 * (row_height + spacing) - spacing - view.height();
        area = area.vertical_scroll_offset(middle.min(end).max(0.0));
    }
    area.show_rows(ui, row_height, rows, |ui, range| {
        for index in range {
            let (rect, response) =
                ui.allocate_exact_size(vec2(ui.available_width(), row_height), Sense::click());
            if response.hovered() {
                ui.painter().rect_filled(rect, 0.0, ui.visuals().widgets.hovered.weak_bg_fill);
            }
            let mut row = Row { ui, rect, widths, column: 0, x: rect.left(), response };
            add_row(&mut row, index);
        }
    });
    ui.spacing_mut().scroll.kinetic.rubber_band = rubber_band;
    match target {
        Some(target) if target.rows != rows => {
            ui.data_mut(|data| data.insert_temp(target_id, Target { rows, ..target }));
            ui.ctx().request_repaint();
        }
        _ => ui.data_mut(|data| data.remove::<Target>(target_id)),
    }
    Shown { sort_changed }
}

/// The titles, with a handle between two columns to resize the left one. Returns whether a
/// click changed the sort order.
fn header(ui: &mut Ui, id: Id, columns: &[Column], state: &mut TableState, sortable: bool) -> bool {
    let height = ui.text_style_height(&egui::TextStyle::Body) + 4.0;
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::hover());
    ui.painter().rect_filled(rect, 0.0, ui.visuals().faint_bg_color);
    let font = egui::TextStyle::Body.resolve(ui.style());
    let mut sort_changed = false;
    let mut x = rect.left();
    for (index, column) in columns.iter().enumerate() {
        let last = index + 1 == columns.len();
        let right = if last { rect.right() } else { x + state.widths[index] };
        let cell = Rect::from_min_max(pos2(x, rect.top()), pos2(right, rect.bottom()));
        let title = ui.interact(cell.shrink2(vec2(PADDING, 0.0)), id.with(("title", index)), Sense::click());
        if sortable && title.clicked() {
            // Ascending, descending, then back to the order of the data.
            state.sort = match state.sort {
                Some((sorted, false)) if sorted == index => Some((index, true)),
                Some((sorted, true)) if sorted == index => None,
                _ => Some((index, false)),
            };
            sort_changed = true;
        }
        let lit = sortable && title.hovered();
        let color = if lit { ui.visuals().strong_text_color() } else { ui.visuals().text_color() };
        let clip = cell.shrink2(vec2(PADDING, 0.0));
        let painter = ui.painter().with_clip_rect(clip);
        let text = painter.text(clip.left_center(), Align2::LEFT_CENTER, column.title, font.clone(), color);
        if let Some((_, descending)) = state.sort.filter(|(sorted, _)| *sorted == index) {
            icons::sort_arrow(&painter, pos2(text.right() + 9.0, clip.center().y), descending, color);
        }
        if !last {
            let handle = Rect::from_center_size(pos2(right, rect.center().y), vec2(6.0, height));
            let drag = ui.interact(handle, id.with(("resize", index)), Sense::drag());
            if drag.hovered() || drag.dragged() {
                ui.set_cursor_icon(CursorIcon::ResizeColumn);
            }
            state.widths[index] = (state.widths[index] + drag.drag_delta().x).max(MIN_WIDTH);
            ui.painter().vline(right, rect.y_range(), ui.visuals().widgets.noninteractive.bg_stroke);
        }
        x = right;
    }
    sort_changed
}
