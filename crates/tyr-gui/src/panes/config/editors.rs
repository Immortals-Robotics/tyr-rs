//! The widgets that change a value, one per kind.
//!
//! An editor changes a TOML value in place and says so; it knows nothing of the stack. It
//! does not check ranges beyond the ends of a drag: the store of the stack does, and says why
//! it refuses a value. A kind with parts has a row of the tree for each of them
//! ([`parts`]), and each part is edited like a value of its own.

use std::cell::RefCell;

use base::{Duration, MAX_ROBOTS};
use config::{Entry, Kind};
use egui::containers::menu::MenuButton;
use egui::{ComboBox, DragValue, EventFilter, Id, Key, Label, TextEdit, Ui};
use toml_edit::{Array, InlineTable, Value};

use super::format::format;
use crate::settings;

/// What a person did to a value in this frame.
#[derive(Debug, Default)]
pub(super) struct Edited {
    pub(super) changed: bool,
    /// The value is still being dragged.
    pub(super) held: bool,
    /// Why what was typed is not a value of this kind. It is dropped.
    pub(super) problem: Option<String>,
}

impl Edited {
    fn changed(changed: bool) -> Self {
        Self { changed, ..Self::default() }
    }

    fn and(self, other: Self) -> Self {
        Self {
            changed: self.changed || other.changed,
            held: self.held || other.held,
            problem: self.problem.or(other.problem),
        }
    }
}

/// The editor of a value, or of what a value with parts has of its own: adding a part.
/// `last_set` is asked what an optional value was when it last had one. A value that is not of
/// its kind is shown and cannot be edited.
pub(super) fn editor(
    ui: &mut Ui,
    entry: &Entry,
    value: &mut Value,
    last_set: &impl Fn() -> Option<Value>,
) -> Edited {
    let edited = match &entry.kind {
        Kind::Bool => value.as_bool().map(|mut on| {
            let name = if on { "true" } else { "false" };
            let changed = ui.checkbox(&mut on, name).changed();
            if changed {
                *value = on.into();
            }
            Edited::changed(changed)
        }),
        Kind::Int { min, max } => value.as_integer().map(|now| integer(ui, entry, (*min, *max), now, value)),
        Kind::Float | Kind::Angle => settings::number(value).map(|now| {
            let degrees = entry.kind == Kind::Angle && entry.unit.is_empty();
            let unit = if degrees { "deg" } else { &entry.unit };
            let (new, edited) = drag(ui, now, &Drag::float(entry, now), unit);
            if edited.changed {
                *value = new.into();
            }
            edited
        }),
        Kind::Duration => value.as_str().and_then(Duration::parse).map(|now| {
            let now = now.as_nanos() as f64;
            let (new, edited) = drag(ui, now, &Drag::duration(entry, now), "");
            if edited.changed {
                *value = duration(new);
            }
            edited
        }),
        Kind::Vec2 => point(value).map(|mut xy| {
            let mut edited = Edited::default();
            for axis in &mut xy {
                let (new, moved) = drag(ui, *axis, &Drag::float(entry, *axis), "");
                *axis = new;
                edited = edited.and(moved);
            }
            if !entry.unit.is_empty() {
                ui.weak(&entry.unit);
            }
            if edited.changed {
                *value = xy.into_iter().collect();
            }
            edited
        }),
        Kind::Address => value.as_str().map(str::to_string).map(|now| {
            let check = |text: &str| match text.parse::<std::net::SocketAddrV4>() {
                Ok(_) => Ok(()),
                Err(_) => Err("not an address such as 224.5.23.2:10006".to_string()),
            };
            text(ui, &now, "", check, value, |text| text.trim().into())
        }),
        Kind::Text { max } => value.as_str().map(str::to_string).map(|now| {
            let check = |text: &str| match max {
                Some(max) if text.len() > *max => {
                    Err(format!("{} bytes long, and at most {max} fit", text.len()))
                }
                _ => Ok(()),
            };
            text(ui, &now, "", check, value, |text| text.into())
        }),
        Kind::Enum(names) => value.as_str().map(str::to_string).map(|now| {
            let mut chosen = now.clone();
            let width = ui.available_width().min(140.0);
            let combo = ComboBox::from_id_salt("variant").selected_text(&now).width(width);
            combo.show_ui(ui, |ui| {
                for name in names {
                    ui.selectable_value(&mut chosen, name.clone(), name);
                }
            });
            let changed = chosen != now;
            if changed {
                *value = chosen.into();
            }
            Edited::changed(changed)
        }),
        Kind::Optional(item) if is_none(value) => {
            // Nothing is made up here. A value that the stack runs with from the moment a box
            // is ticked, until the person has typed the one they meant, can do harm: a ball
            // speed limit of zero throws every ball away.
            let last = last_set().filter(|last| !is_none(last));
            let mut edited = Edited::default();
            if let Some(last) = last {
                let back = ui.small_button("as before");
                if back
                    .on_hover_text(format!("Sets it to {} again", format(item, &entry.unit, &last)))
                    .clicked()
                {
                    *value = last;
                    edited = Edited::changed(true);
                }
            }
            let inner = with_kind(entry, item);
            let hint = "none. Type a value and press Enter";
            Some(edited.and(text(ui, "", hint, |_| Ok(()), value, |text| typed(&inner, text))))
        }
        Kind::Optional(item) => {
            let unset = ui.small_button("none").on_hover_text("Takes the value away").clicked();
            if unset {
                *value = "none".into();
                Some(Edited::changed(true))
            } else {
                Some(editor(ui, &with_kind(entry, item), value, last_set))
            }
        }
        Kind::List { max, .. } => value.as_array().map(Array::len).map(|len| {
            let button = ui.add_enabled(len < *max, egui::Button::new("add").small());
            let hint = "Adds a copy of the last item at the end";
            let button = button.on_hover_text(hint).on_disabled_hover_text(format!("At most {max} fit"));
            let changed = button.clicked();
            if changed {
                list_add(entry, value);
            }
            summary(ui, entry, value);
            Edited::changed(changed)
        }),
        Kind::PerRobot(_) => value.is_inline_table().then(|| {
            let mut added = None;
            let button = MenuButton::from_button(egui::Button::new("add").small());
            let (button, _) = button.ui(ui, |ui| {
                let robots = value.as_inline_table();
                let has = |id: usize| robots.is_some_and(|robots| robots.contains_key(&id.to_string()));
                egui::Grid::new("robots").show(ui, |ui| {
                    for id in 0..MAX_ROBOTS {
                        if ui.add_enabled(!has(id), egui::Button::new(id.to_string())).clicked() {
                            added = Some(id);
                            ui.close();
                        }
                        if id % 4 == 3 {
                            ui.end_row();
                        }
                    }
                });
            });
            button.on_hover_text("Gives another robot a value");
            if let Some(id) = added {
                robot_add(entry, value, id);
            }
            summary(ui, entry, value);
            Edited::changed(added.is_some())
        }),
        Kind::Array { .. } | Kind::Struct(_) => None,
    };
    edited.unwrap_or_else(|| {
        summary(ui, entry, value);
        Edited::default()
    })
}

fn summary(ui: &mut Ui, entry: &Entry, value: &Value) {
    let text = format(&entry.kind, &entry.unit, value);
    ui.add(Label::new(text).truncate().show_tooltip_when_elided(false).selectable(false));
}

/// Whole numbers beyond this are not all numbers of a drag, which counts in `f64`.
const EXACT: i64 = 1 << 53;

fn integer(ui: &mut Ui, entry: &Entry, limits: (i64, i64), now: i64, value: &mut Value) -> Edited {
    if now.checked_abs().is_none_or(|size| size > EXACT) {
        let check =
            |text: &str| text.trim().parse::<i64>().map(|_| ()).map_err(|_| "not a whole number".to_string());
        return text(ui, &now.to_string(), "", check, value, |text| {
            text.trim().parse::<i64>().unwrap_or(now).into()
        });
    }
    let (new, edited) = drag(ui, now as f64, &Drag::integer(entry, limits), &entry.unit);
    if edited.changed {
        *value = (new as i64).into();
    }
    edited
}

/// How a number is dragged and typed.
struct Drag {
    /// Per point of the pointer.
    speed: f64,
    /// A drag stops at multiples of this.
    step: Option<f64>,
    /// The ends of a drag. What is typed may lie outside, and the stack says what it thinks.
    ends: (f64, f64),
    show: fn(f64) -> String,
    /// What a typed text says, or why it says nothing.
    read: fn(&str) -> Result<f64, &'static str>,
}

impl Drag {
    fn new(entry: &Entry, now: f64) -> Self {
        let ends = bounds(entry);
        let step = entry.step.as_deref().and_then(bound).filter(|step| *step > 0.0);
        let speed = match (step, ends) {
            (Some(step), _) => step / 4.0,
            (None, Some((lo, hi))) if hi > lo => (hi - lo) / 400.0,
            _ => (now.abs() / 100.0).max(0.001),
        };
        let ends = ends.unwrap_or((f64::NEG_INFINITY, f64::INFINITY));
        Self { speed, step, ends, show: |number| number.to_string(), read: read_float }
    }

    fn float(entry: &Entry, now: f64) -> Self {
        Self::new(entry, now)
    }

    fn integer(entry: &Entry, (min, max): (i64, i64)) -> Self {
        let drag = Self::new(entry, 0.0);
        let ends = (drag.ends.0.max(min.max(-EXACT) as f64), drag.ends.1.min(max.min(EXACT) as f64));
        let read = |text: &str| match read_float(text) {
            Ok(number) if number.fract() == 0.0 && number.abs() <= EXACT as f64 => Ok(number),
            _ => Err("not a whole number"),
        };
        let speed = drag.speed.max(0.1);
        Self { speed, step: drag.step.or(Some(1.0)), ends, read, ..drag }
    }

    /// In nanoseconds.
    fn duration(entry: &Entry, now: f64) -> Self {
        // Whole units of the size the value has, so that a drag does not end at 1.234567s.
        let unit = match now.abs() {
            0.0 | 1e7..1e10 => 1e6,
            1e10.. => 1e8,
            1e4..1e7 => 1e3,
            _ => 1.0,
        };
        let drag = Self::new(entry, now);
        let read = |text: &str| {
            let duration = Duration::parse(text);
            duration.map(|time| time.as_nanos() as f64).ok_or("not a duration with a unit, such as 300ms")
        };
        let show = |nanos: f64| Duration::from_nanos(nanos as i64).to_string();
        Self { speed: drag.speed.max(unit / 4.0), step: drag.step.or(Some(unit)), show, read, ..drag }
    }

    /// Where a drag that has come to `number` stops: at a multiple of the step, with few
    /// digits, and between the ends.
    fn snap(&self, number: f64) -> f64 {
        let number = self.step.map_or(number, |step| (number / step).round() * step);
        // Six digits, which an `f32` keeps, so that the value comes back as it was sent. A
        // step is as fine as its author wants it.
        let short = if self.step.is_some() { format!("{number:.11e}") } else { format!("{number:.5e}") };
        short.parse().unwrap_or(number).clamp(self.ends.0, self.ends.1.max(self.ends.0))
    }
}

fn read_float(text: &str) -> Result<f64, &'static str> {
    let text: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    text.parse().ok().filter(|number: &f64| number.is_finite()).ok_or("not a number")
}

/// A number that can be dragged, or clicked and typed. Returns the number after the frame.
fn drag(ui: &mut Ui, now: f64, how: &Drag, unit: &str) -> (f64, Edited) {
    // The one the widget will take.
    let id = ui.next_auto_id();
    abandon(ui, id);
    let typed_wrong = RefCell::new(None);
    let mut number = now;
    // The arrow keys go by one speed, so that is a step while the keyboard has the widget.
    let keyboard = ui.memory(|memory| memory.has_focus(id));
    let speed = how.step.filter(|_| keyboard).unwrap_or(how.speed);
    let mut widget = DragValue::new(&mut number)
        .speed(speed)
        .update_while_editing(false)
        .clip_text(true)
        .custom_formatter(|number, _| (how.show)(number))
        .custom_parser(|text| match (how.read)(text) {
            Ok(number) => Some(number),
            Err(why) => {
                *typed_wrong.borrow_mut() = Some(why.to_string());
                None
            }
        });
    if !unit.is_empty() {
        widget = widget.suffix(format!(" {unit}"));
    }
    if ui.ctx().is_being_dragged(id) {
        widget = widget.range(how.ends.0..=how.ends.1);
    }
    let response = ui.add(widget);
    keep_escape(ui, id);
    let held = response.dragged();
    if held && number != now {
        number = how.snap(number);
    }
    (number, Edited { changed: number != now, held, problem: typed_wrong.into_inner() })
}

/// A line of text. Enter or a click elsewhere commits it, Esc abandons it. `make` turns a text
/// that passes `check` into the value.
fn text(
    ui: &mut Ui,
    now: &str,
    hint: &str,
    check: impl Fn(&str) -> Result<(), String>,
    value: &mut Value,
    make: impl Fn(&str) -> Value,
) -> Edited {
    let id = ui.unique_id().with("text");
    abandon(ui, id);
    // What is being typed, while the field has the focus and for the frame it loses it.
    let typed = ui.data_mut(|data| data.remove_temp::<String>(id));
    let mut text = typed.unwrap_or_else(|| now.to_string());
    let problem = check(&text).err();
    let width = ui.available_width() - 10.0;
    let mut field = TextEdit::singleline(&mut text).id(id).hint_text(hint).desired_width(width);
    // Without a colour of its own it does not look as if it could be edited.
    field = field.background_color(ui.visuals().widgets.inactive.weak_bg_fill);
    if problem.is_some() {
        field = field.text_color(ui.visuals().error_fg_color);
    }
    let mut response = ui.add(field);
    keep_escape(ui, id);
    if let Some(problem) = &problem {
        response = response.on_hover_text(problem);
    }
    if response.has_focus() {
        ui.data_mut(|data| data.insert_temp(id, text));
        return Edited::default();
    }
    // A field that went out of view while it was typed in has no focus to lose, and what was
    // typed there is not committed by coming back.
    if text == now || !response.lost_focus() {
        return Edited::default();
    }
    match check(&text) {
        Ok(()) => {
            *value = make(&text);
            Edited::changed(true)
        }
        Err(why) => Edited { problem: Some(why), ..Edited::default() },
    }
}

/// What a person typed for a value of `entry`'s kind, as the TOML the stack reads. A number or
/// `true` is taken as it is; anything else is a text, such as `300ms` or the name of a variant.
/// Whether it is a value of the kind is for the stack to say.
fn typed(entry: &Entry, text: &str) -> Value {
    let text = text.trim();
    let literal = text.parse::<Value>().ok().filter(|_| !matches!(entry.kind, Kind::Text { .. }));
    match (literal, &entry.kind) {
        // `3` for a float is `3.0` to the stack.
        (Some(Value::Integer(whole)), Kind::Float | Kind::Angle) => (*whole.value() as f64).into(),
        (Some(value), _) => value,
        (None, _) => text.into(),
    }
}

/// Esc in a field that is being typed in leaves it, and what was typed is forgotten.
fn abandon(ui: &Ui, id: Id) {
    let typing = ui.memory(|memory| memory.has_focus(id));
    if typing && ui.input(|input| input.key_pressed(Key::Escape)) {
        ui.memory_mut(|memory| memory.surrender_focus(id));
        ui.data_mut(|data| data.remove_temp::<String>(id));
    }
}

/// Lets the field keep the focus when Esc is pressed, for [`abandon`] to deal with. Without
/// it egui takes the focus away before the frame, the window finds nobody typing, and the
/// key is an emergency stop.
fn keep_escape(ui: &Ui, id: Id) {
    let filter = EventFilter { escape: true, horizontal_arrows: true, vertical_arrows: true, tab: false };
    ui.memory_mut(|memory| memory.set_focus_lock_filter(id, filter));
}

fn is_none(value: &Value) -> bool {
    value.as_str() == Some("none")
}

fn point(value: &Value) -> Option<[f64; 2]> {
    let array = value.as_array().filter(|array| array.len() == 2)?;
    Some([settings::number(array.get(0)?)?, settings::number(array.get(1)?)?])
}

fn duration(nanos: f64) -> Value {
    Duration::from_nanos(nanos as i64).to_string().into()
}

/// A number of the schema: an end of a range, or a step. Durations are in nanoseconds.
fn bound(text: &str) -> Option<f64> {
    let value: Value = text.parse().ok()?;
    let time = || value.as_str().and_then(Duration::parse).map(|time| time.as_nanos() as f64);
    settings::number(&value).or_else(time).filter(|number| number.is_finite())
}

/// The range of an entry. Never upside down.
fn bounds(entry: &Entry) -> Option<(f64, f64)> {
    let (lo, hi) = entry.range.as_ref()?;
    Some((bound(lo)?, bound(hi)?)).filter(|(lo, hi)| lo <= hi)
}

/// The description of a part of a value that is itself of kind `kind`.
fn with_kind(entry: &Entry, kind: &Kind) -> Entry {
    Entry { kind: kind.clone(), ..entry.clone() }
}

/// What a value starts from when there is none: zero, or what is nearest to it in the range.
pub(super) fn blank(entry: &Entry) -> Value {
    let zero = bounds(entry).map_or(0.0, |(lo, hi)| 0f64.clamp(lo, hi));
    match &entry.kind {
        Kind::Bool => false.into(),
        Kind::Int { min, max } => (zero as i64).clamp(*min, (*max).max(*min)).into(),
        Kind::Float | Kind::Angle => zero.into(),
        Kind::Duration => duration(zero),
        Kind::Vec2 => [zero; 2].into_iter().collect(),
        Kind::Address => "0.0.0.0:0".into(),
        Kind::Text { .. } => "".into(),
        Kind::Enum(names) => names.first().map_or("", String::as_str).into(),
        Kind::Array { len, item } => {
            let item = blank(&with_kind(entry, item));
            // The length is what a recording claims, and nothing long can be sent anyway.
            std::iter::repeat_n(item, (*len).min(base::msg::control::VALUE)).collect()
        }
        Kind::List { .. } => Value::Array(Array::new()),
        Kind::PerRobot(_) => Value::InlineTable(InlineTable::new()),
        Kind::Optional(_) => "none".into(),
        Kind::Struct(entries) => {
            let mut table = Value::InlineTable(InlineTable::new());
            for entry in entries {
                let value = entry.default.parse().unwrap_or_else(|_| blank(entry));
                insert(&mut table, &entry.path, value);
            }
            table
        }
    }
}

/// Puts a value at a dotted path of nested tables.
fn insert(table: &mut Value, path: &str, value: Value) {
    let Value::InlineTable(table) = table else { return };
    match path.split_once('.') {
        None => _ = table.insert(path, value),
        Some((group, rest)) => {
            let inner = table.entry(group).or_insert_with(|| Value::InlineTable(InlineTable::new()));
            insert(inner, rest, value);
        }
    }
}

/// A step from a value to a part of it.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) enum Step {
    Item(usize),
    Key(String),
}

/// The part of a value at the end of `steps`.
pub(super) fn part_mut<'a>(value: &'a mut Value, steps: &[Step]) -> Option<&'a mut Value> {
    steps.iter().try_fold(value, |value, step| match step {
        Step::Item(index) => value.as_array_mut()?.get_mut(*index),
        Step::Key(key) => value.as_inline_table_mut()?.get_mut(key),
    })
}

/// What can be done to a part beside editing it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Place {
    Fixed,
    /// The position in a list, and the length of the list.
    InList(usize, usize),
    OfRobot,
}

#[derive(Debug, PartialEq)]
pub(super) struct Part {
    /// From the value it is a part of.
    pub(super) steps: Vec<Step>,
    pub(super) name: String,
    /// Describes the part as if it were a value of its own.
    pub(super) entry: Entry,
    pub(super) place: Place,
}

/// Whether a kind has its parts in rows of their own.
pub(super) fn has_parts(kind: &Kind) -> bool {
    match kind {
        Kind::Array { .. } | Kind::List { .. } | Kind::PerRobot(_) | Kind::Struct(_) => true,
        Kind::Optional(item) => has_parts(item),
        _ => false,
    }
}

/// The parts that a value has now, in order.
pub(super) fn parts(entry: &Entry, value: &Value) -> Vec<Part> {
    let items = |item: &Kind, listed: bool| {
        let len = value.as_array().map_or(0, Array::len);
        let part = |index| Part {
            steps: vec![Step::Item(index)],
            name: format!("[{index}]"),
            entry: with_kind(entry, item),
            place: if listed { Place::InList(index, len) } else { Place::Fixed },
        };
        (0..len).map(part).collect()
    };
    match &entry.kind {
        Kind::Optional(_) if is_none(value) => vec![],
        Kind::Optional(item) => parts(&with_kind(entry, item), value),
        Kind::Array { item, .. } => items(item, false),
        Kind::List { item, .. } => items(item, true),
        Kind::PerRobot(item) => {
            let robots = value.as_inline_table().into_iter().flat_map(InlineTable::iter);
            let part = |(id, _): (&str, &Value)| Part {
                steps: vec![Step::Key(id.to_string())],
                name: format!("robot {id}"),
                entry: with_kind(entry, item),
                place: Place::OfRobot,
            };
            robots.map(part).collect()
        }
        Kind::Struct(entries) => {
            let part = |entry: &Entry| Part {
                steps: entry.path.split('.').map(|key| Step::Key(key.to_string())).collect(),
                name: entry.path.clone(),
                entry: entry.clone(),
                place: Place::Fixed,
            };
            entries.iter().map(part).collect()
        }
        _ => vec![],
    }
}

/// The item kind of a list or a per-robot table, as an entry.
fn item_of(entry: &Entry) -> Entry {
    match &entry.kind {
        Kind::List { item, .. } | Kind::PerRobot(item) => with_kind(entry, item),
        _ => entry.clone(),
    }
}

/// Adds a copy of the last item, which is more often near what is wanted than zero is.
pub(super) fn list_add(entry: &Entry, value: &mut Value) {
    let Some(array) = value.as_array_mut() else { return };
    let last = array.len().checked_sub(1).and_then(|last| array.get(last)).cloned();
    array.push(last.unwrap_or_else(|| blank(&item_of(entry))));
}

/// Gives a robot a value: that of the robot before it or, without one, after it.
pub(super) fn robot_add(entry: &Entry, value: &mut Value, id: usize) {
    let Some(table) = value.as_inline_table_mut() else { return };
    let number = |key: &str| key.parse::<usize>().unwrap_or(usize::MAX);
    let mut robots: Vec<(usize, String, Value)> =
        table.iter().map(|(key, value)| (number(key), key.to_string(), value.clone())).collect();
    robots.sort_by_key(|(id, ..)| *id);
    let near = robots.iter().rfind(|(other, ..)| *other < id).or(robots.first());
    let new = near.map_or_else(|| blank(&item_of(entry)), |(.., value)| value.clone());
    robots.push((id, id.to_string(), new));
    // The order in which the stack writes them.
    robots.sort_by_key(|(id, ..)| *id);
    *table = robots.into_iter().map(|(_, key, value)| (key, value)).collect();
}

/// Takes a part out of the list or table that `value` is. Does nothing for a fixed one.
pub(super) fn remove(value: &mut Value, step: &Step) {
    match (value, step) {
        (Value::Array(array), Step::Item(index)) if *index < array.len() => _ = array.remove(*index),
        (Value::InlineTable(table), Step::Key(key)) => _ = table.remove(key),
        _ => {}
    }
}

/// Exchanges two items of a list.
pub(super) fn swap(value: &mut Value, a: usize, b: usize) {
    let Some(array) = value.as_array_mut() else { return };
    let mut items: Vec<Value> = array.iter().cloned().collect();
    if a.max(b) < items.len() {
        items.swap(a, b);
        *array = items.into_iter().collect();
    }
}

/// The value written plainly on one line, as the stack writes it: an edit in place leaves the
/// spacing of what was there before.
pub(super) fn tidy(value: &Value) -> Value {
    match value {
        Value::Array(array) => array.iter().map(tidy).collect(),
        Value::InlineTable(table) => table.iter().map(|(key, value)| (key, tidy(value))).collect(),
        other => {
            let mut plain = other.clone();
            plain.decor_mut().clear();
            plain
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::fixed;
    use super::*;
    use crate::demo::stack::Cfg;
    use crate::testing::TempDir;
    use config::Store;
    use egui::{Context, Event, Modifiers, PointerButton, Pos2, RawInput, Rect, pos2, vec2};

    /// The store of the demo's stack, without files.
    fn store(label: &str) -> (TempDir, Store<Cfg>) {
        let dir = TempDir::new(label);
        let store = Store::open(dir.path().join("config.toml"), dir.path().join("user.toml"));
        (dir, store)
    }

    fn entry(store: &Store<Cfg>, path: &str) -> Entry {
        store.schema().iter().find(|entry| entry.path == path).unwrap().clone()
    }

    fn toml(text: &str) -> Value {
        text.parse().unwrap()
    }

    fn text_of(value: &Value) -> String {
        tidy(value).to_string()
    }

    /// Sets a value in the form in which the pane sends it.
    fn set(store: &mut Store<Cfg>, path: &str, value: &Value) -> Result<String, String> {
        let text = text_of(value);
        fixed::<{ base::msg::control::VALUE }>(&text).expect("it fits into a request");
        store.set(path, &text).map_err(|problem| problem.to_string())?;
        let index = store.schema().iter().position(|entry| entry.path == path).unwrap();
        Ok(store.texts()[index].clone())
    }

    #[test]
    fn what_a_new_value_starts_from_is_accepted_for_every_kind() {
        let (_dir, mut store) = store("blank");
        for entry in store.schema().to_vec() {
            let value = blank(&entry);
            let stored = set(&mut store, &entry.path, &value);
            assert_eq!(stored.as_ref().map(|text| text.trim()), Ok(text_of(&value).trim()), "{}", entry.path);
            if let Kind::Optional(item) = &entry.kind {
                let value = blank(&with_kind(&entry, item));
                assert_eq!(set(&mut store, &entry.path, &value), Ok(text_of(&value)));
            }
        }
    }

    #[test]
    fn what_is_typed_for_a_value_without_one_is_read_as_its_kind() {
        let (_dir, mut store) = store("typed");
        let inner = |store: &Store<Cfg>, path: &str| {
            let whole = entry(store, path);
            let Kind::Optional(item) = &whole.kind else { return whole };
            with_kind(&whole, item)
        };
        for (path, text, stored) in [
            ("vision.ball.max_speed", " 3000 ", "3000.0"),
            ("vision.ball.max_speed", "2500.5", "2500.5"),
            ("soccer.goalie.clear_hysteresis", "250ms", "\"250ms\""),
            ("shell.teams", "Blue", "\"Blue\""),
            ("soccer.attack.aggressive", "true", "true"),
            ("soccer.name", "12", "\"12\""),
        ] {
            let value = typed(&inner(&store, path), text);
            assert_eq!(set(&mut store, path, &value).as_deref().map(str::trim), Ok(stored), "{path}");
        }
        // What is not a value of the kind goes to the stack as it was typed, and it says no.
        let nonsense = typed(&inner(&store, "vision.ball.max_speed"), "fast");
        assert!(set(&mut store, "vision.ball.max_speed", &nonsense).is_err());
    }

    #[test]
    fn numbers_are_sent_as_the_stack_writes_them() {
        let (_dir, mut store) = store("numbers");
        for (path, numbers) in [
            ("soccer.goalie.box_notch", vec![0.0, 0.1, 1234.56, 2000.0]),
            ("soccer.attack.shot_cone", vec![0.0, 22.5, 33.3333, 90.0]),
        ] {
            let entry = entry(&store, path);
            for number in numbers {
                let value = Value::from(Drag { step: None, ..Drag::float(&entry, number) }.snap(number));
                assert_eq!(set(&mut store, path, &value), Ok(text_of(&value)));
            }
        }
        let path = "shell.safety.manual_timeout";
        for nanos in [5e7, 123e6, 123_456_789.0, 1e9, 2e9] {
            assert_eq!(set(&mut store, path, &duration(nanos)), Ok(text_of(&duration(nanos))));
        }
        let xy: Value = [-1500.5, 0.0].into_iter().collect();
        let one: Value = [xy].into_iter().collect();
        assert_eq!(set(&mut store, "soccer.kickoff.positions", &one), Ok("[[-1500.5, 0.0]]".into()));
        for text in ["Immortals \"\\ [1] = é", "", "none", "0123456789012345678901234567890\n"] {
            let stored = set(&mut store, "soccer.name", &text.into()).unwrap();
            assert_eq!(toml(&stored).as_str(), Some(text));
        }
        for name in ["None", "Both"] {
            assert_eq!(set(&mut store, "shell.teams", &name.into()), Ok(format!("\"{name}\"")));
        }
        assert!(set(&mut store, "shell.network.vision", &"255.255.255.255:65535".into()).is_ok());
    }

    #[test]
    fn the_stack_refuses_what_is_out_of_range() {
        let (_dir, mut store) = store("refused");
        for (path, value) in [
            ("soccer.goalie.box_notch", Value::from(2000.5)),
            ("soccer.attack.shot_cone", 91.0.into()),
            ("shell.tick_rate", 9.into()),
            ("shell.safety.manual_timeout", duration(49e6)),
            ("soccer.name", "0123456789".repeat(4).into()),
            ("shell.network.vision", "224.5.23.2".into()),
            ("shell.teams", "Red".into()),
        ] {
            assert!(set(&mut store, path, &value).is_err(), "{path}");
        }
    }

    #[test]
    fn a_list_grows_shrinks_and_is_reordered() {
        let (_dir, mut store) = store("list");
        let path = "soccer.kickoff.positions";
        let entry = entry(&store, path);
        let mut value = toml("[[ 1.0, 2.0 ],[3.0,4.0]]");
        list_add(&entry, &mut value);
        *part_mut(&mut value, &[Step::Item(2), Step::Item(0)]).unwrap() = 5.0.into();
        assert_eq!(text_of(&value), "[[1.0, 2.0], [3.0, 4.0], [5.0, 4.0]]", "a copy of the last");
        swap(&mut value, 0, 1);
        remove(&mut value, &Step::Item(2));
        assert_eq!(set(&mut store, path, &value), Ok("[[3.0, 4.0], [1.0, 2.0]]".into()));
        (0..6).for_each(|_| list_add(&entry, &mut value));
        assert!(set(&mut store, path, &value).is_ok(), "eight fit");
        list_add(&entry, &mut value);
        assert!(set(&mut store, path, &value).is_err());

        (0..9).for_each(|_| remove(&mut value, &Step::Item(0)));
        remove(&mut value, &Step::Item(0));
        swap(&mut value, 0, 1);
        assert_eq!(set(&mut store, path, &value), Ok("[]".into()));
        list_add(&entry, &mut value);
        assert_eq!(text_of(&value), "[[0.0, 0.0]]", "nothing to copy");
    }

    #[test]
    fn robots_get_and_lose_a_value() {
        let (_dir, mut store) = store("robots");
        let path = "soccer.kick.calibration";
        let entry = entry(&store, path);
        let mut value = toml("{ 3 = 1.05 }");
        robot_add(&entry, &mut value, 11);
        robot_add(&entry, &mut value, 0);
        *part_mut(&mut value, &[Step::Key("11".into())]).unwrap() = 0.98.into();
        robot_add(&entry, &mut value, 15);
        let all = "{ 0 = 1.05, 3 = 1.05, 11 = 0.98, 15 = 0.98 }";
        assert_eq!(set(&mut store, path, &value), Ok(all.into()));
        for id in ["3", "11", "15", "7"] {
            remove(&mut value, &Step::Key(id.into()));
        }
        assert_eq!(set(&mut store, path, &value), Ok("{ 0 = 1.05 }".into()));
        remove(&mut value, &Step::Key("0".into()));
        assert_eq!(set(&mut store, path, &value).map(|text| text.replace(' ', "")), Ok("{}".into()));
        robot_add(&entry, &mut value, 5);
        assert_eq!(set(&mut store, path, &value), Ok("{ 5 = 0.0 }".into()));
    }

    #[test]
    fn a_value_with_parts_lists_them() {
        let (_dir, store) = store("parts");
        let mut whole = entry(&store, "soccer.goalie.box_notch");
        let field = |path: &str, kind: Kind, default: &str| Entry {
            path: path.into(),
            kind,
            default: default.into(),
            ..whole.clone()
        };
        let two = Kind::Array { len: 2, item: Box::new(Kind::Bool) };
        let fields = vec![field("x", Kind::Float, "7.0"), field("in.flags", two, "[true, false]")];
        whole.kind = Kind::Optional(Box::new(Kind::List { max: 3, item: Box::new(Kind::Struct(fields)) }));
        assert!(has_parts(&whole.kind) && !has_parts(&Kind::Vec2));
        assert!(parts(&whole, &toml("\"none\"")).is_empty());

        let Kind::Optional(list) = &whole.kind else { panic!() };
        let list = with_kind(&whole, list);
        let mut value = blank(&list);
        list_add(&list, &mut value);
        assert_eq!(text_of(&value), "[{ x = 7.0, in = { flags = [true, false] } }]");
        let items = parts(&whole, &value);
        assert_eq!((items.len(), items[0].place, items[0].name.as_str()), (1, Place::InList(0, 1), "[0]"));
        let item = part_mut(&mut value, &items[0].steps).unwrap();
        let fields = parts(&items[0].entry, item);
        let names: Vec<_> = fields.iter().map(|part| (part.name.as_str(), part.place)).collect();
        assert_eq!(names, [("x", Place::Fixed), ("in.flags", Place::Fixed)]);
        let flags = part_mut(item, &fields[1].steps).unwrap();
        assert_eq!(parts(&fields[1].entry, flags).len(), 2);

        // Values that are not of their kind have no parts, and none that is missing is found.
        assert!(parts(&whole, &toml("3")).is_empty());
        assert!(part_mut(&mut toml("[1]"), &[Step::Item(1)]).is_none());
        assert!(part_mut(&mut toml("[1]"), &[Step::Key("a".into())]).is_none());
    }

    /// One editor on a screen of its own.
    struct Screen {
        ctx: Context,
        time: f64,
        entry: Entry,
        value: Value,
    }

    const AT: Pos2 = pos2(20.0, 12.0);

    impl Screen {
        fn new(entry: Entry, value: &str) -> Self {
            let mut screen = Self { ctx: Context::default(), time: 0.0, entry, value: toml(value) };
            screen.frame(vec![]);
            screen
        }

        fn frame(&mut self, events: Vec<Event>) -> Edited {
            self.time += 0.02;
            let screen_rect = Some(Rect::from_min_size(Pos2::ZERO, vec2(400.0, 100.0)));
            let input = RawInput { events, time: Some(self.time), screen_rect, ..RawInput::default() };
            let mut edited = Edited::default();
            let (entry, value) = (&self.entry, &mut self.value);
            let output = self.ctx.run_ui(input, |ui| {
                ui.horizontal(|ui| edited = editor(ui, entry, value, &|| None));
            });
            output.drop_without_applying_deltas();
            edited
        }

        fn press(&mut self, at: Pos2, pressed: bool) -> Edited {
            let modifiers = Modifiers::NONE;
            let button = PointerButton::Primary;
            self.frame(vec![
                Event::PointerMoved(at),
                Event::PointerButton { pos: at, button, pressed, modifiers },
            ])
        }

        fn click(&mut self) {
            self.press(AT, true);
            self.press(AT, false);
            // The field takes the focus, and then is told to keep it on Esc.
            self.frame(vec![]);
            self.frame(vec![]);
        }

        fn key(&mut self, key: Key) -> Edited {
            let modifiers = Modifiers::NONE;
            let event = Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers };
            self.frame(vec![event])
        }

        /// Replaces the text of the field by `text` and ends with `key`. Returns what came of
        /// it in that frame or the one after.
        fn type_in(&mut self, text: &str, key: Key) -> Edited {
            self.click();
            let all = Modifiers::COMMAND;
            let select =
                Event::Key { key: Key::A, physical_key: None, pressed: true, repeat: false, modifiers: all };
            let typing = self.frame(vec![select, Event::Text(text.into())]);
            assert!(!typing.changed, "nothing is changed while it is typed");
            assert!(self.ctx.egui_wants_keyboard_input());
            let ended = self.key(key);
            assert!(!self.ctx.egui_wants_keyboard_input());
            ended.and(self.frame(vec![])).and(self.frame(vec![]))
        }
    }

    #[test]
    fn a_drag_moves_in_steps_and_stops_at_the_end_of_the_range() {
        let (_dir, store) = store("drag");
        let mut screen = Screen::new(entry(&store, "soccer.goalie.box_notch"), "600.0");
        assert!(!screen.press(AT, true).changed);
        let mut last = 600.0;
        for x in 1..=40 {
            let edited = screen.frame(vec![Event::PointerMoved(AT + vec2(x as f32 * 5.0, 0.0))]);
            let now = screen.value.as_float().unwrap();
            assert!((edited.held || x == 1) && now >= last && now % 10.0 == 0.0, "{now} after {last}");
            last = now;
        }
        assert!(last > 700.0, "{last}");
        screen.frame(vec![Event::PointerMoved(AT + vec2(3000.0, 0.0))]);
        assert_eq!(screen.value.as_float(), Some(2000.0));
        assert!(!screen.press(AT + vec2(3000.0, 0.0), false).held);
    }

    #[test]
    fn enter_commits_what_is_typed_and_esc_forgets_it() {
        let (_dir, store) = store("typed");
        for (path, before, typed, after) in [
            // Out of range: the stack is to say so.
            ("soccer.goalie.box_notch", "600.0", "-5", "-5.0"),
            ("shell.tick_rate", "100", "250", "250"),
            ("shell.safety.manual_timeout", "\"200ms\"", "0.3s", "\"300ms\""),
            ("shell.network.vision", "\"224.5.23.2:10006\"", "10.0.0.1:99", "\"10.0.0.1:99\""),
            ("soccer.name", "\"Immortals\"", "Us", "\"Us\""),
        ] {
            let mut screen = Screen::new(entry(&store, path), before);
            assert!(!screen.type_in(typed, Key::Escape).changed, "{path}");
            assert_eq!(screen.value.to_string(), before, "{path}");
            assert!(screen.type_in(typed, Key::Enter).changed, "{path}");
            assert_eq!(screen.value.to_string(), after, "{path}");
        }
    }

    #[test]
    fn what_is_not_a_value_of_the_kind_is_dropped_with_a_reason() {
        let (_dir, store) = store("wrong");
        for (path, before, typed) in [
            ("soccer.goalie.box_notch", "600.0", "much"),
            ("soccer.goalie.box_notch", "600.0", "inf"),
            ("shell.tick_rate", "100", "2.5"),
            ("shell.safety.manual_timeout", "\"200ms\"", "300"),
            ("shell.network.vision", "\"224.5.23.2:10006\"", "10.0.0.1"),
            ("soccer.name", "\"Immortals\"", "a name that is longer than thirty-two bytes"),
        ] {
            let mut screen = Screen::new(entry(&store, path), before);
            let edited = screen.type_in(typed, Key::Enter);
            assert!(!edited.changed && edited.problem.is_some(), "{path} {typed}: {edited:?}");
            assert_eq!(screen.value.to_string(), before);
        }
    }

    #[test]
    fn a_whole_number_beyond_the_precision_of_a_float_is_kept_exactly() {
        let (_dir, store) = store("seed");
        let mut seed = entry(&store, "shell.tick_rate");
        (seed.kind, seed.range) = (Kind::Int { min: i64::MIN, max: i64::MAX }, None);
        let mut screen = Screen::new(seed, "9007199254740993");
        assert!(screen.type_in("9007199254740995", Key::Enter).changed);
        assert_eq!(screen.value.as_integer(), Some(9_007_199_254_740_995));
        assert!(!screen.type_in("1e30", Key::Enter).changed);
    }

    #[test]
    fn a_value_that_is_not_of_its_kind_is_shown_and_left_alone() {
        let (_dir, store) = store("odd");
        for entry in store.schema() {
            for odd in ["[[[]]]", "{ a = { b = 1 } }", "1979-05-27", "true", "-1", "\"x\""] {
                let mut screen = Screen::new(entry.clone(), odd);
                assert!(!screen.frame(vec![]).changed);
                assert_eq!(screen.value.to_string(), odd);
            }
        }
    }
}
