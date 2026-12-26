//! Any recorded message at the cursor, decoded by the schema stored with it, and the record of
//! any module's tick. Nothing here knows a message type, only the types of `base` that every
//! message is made of.

use std::collections::BTreeSet;
use std::ops::Range;
use std::sync::Arc;

use base::{Duration, TeamColor, Timestamp};
use egui::containers::menu::{MenuButton, MenuConfig};
use egui::{TextStyle, Ui};
use record::reader::{Body, Entry, Reader, StreamId, Tick};
use record::schema::{Schema, SchemaKind, Value};
use record::store::Kind;
use toml_edit::{Array, Item, Table, value};

use super::{Cx, STALE};
use crate::numfmt::number;
use crate::widgets::search::{self, Query};
use crate::widgets::table::{self, Column, Spec, TableState};
use crate::widgets::{copy_item, icons, team_color, tree_cell};
use crate::{settings, sites, theme, timefmt};

#[derive(Default)]
pub struct State {
    /// Names of the streams shown, see [`stream_label`]. `None` until the user picks: then the
    /// one of [`first_shown`] is shown.
    selected: Option<Vec<String>>,
    search: String,
    /// The branches that are open, each as its stream's name, a slash and its path.
    opened: BTreeSet<String>,
    table: TableState,

    /// The streams to choose from with their names, and what they were listed for. Shared, so
    /// that a frame can hold on to them while it changes the rest.
    streams: Arc<[(StreamId, String)]>,
    listed: Listed,

    /// What the rows below were made of, to make them again only when that is another.
    shown: Option<Shown>,
    rows: Vec<Row>,
    /// Fields that pass the search, out of all.
    passing: usize,
    fields: usize,
}

/// A session and how many streams and types it had. Both only grow, and a stream has no name
/// before its type is there.
#[derive(PartialEq, Default)]
struct Listed {
    session: u64,
    streams: usize,
    types: usize,
}

#[derive(PartialEq)]
struct Shown {
    session: u64,
    /// The streams shown and their records at the cursor.
    records: Vec<(StreamId, Option<u64>)>,
}

const COLUMNS: [Column; 2] =
    [Column { title: "Field", width: 260.0 }, Column { title: "Value", width: 300.0 }];

/// A line of the table.
#[derive(Clone, Debug, PartialEq)]
enum Row {
    /// The heading of the stream at this position of [`Shown::records`].
    Stream(usize),
    Field(Field),
    Problem(String),
}

/// A field of a message, by path so that it is the same field when the cursor moves.
#[derive(Clone, Debug, PartialEq, Default)]
struct Field {
    /// The stream it belongs to, as a position in [`Shown::records`].
    stream: usize,
    /// `robots[0][3].position`
    path: String,
    name: String,
    /// Of its type, for the tooltip.
    ty: String,
    depth: usize,
    /// The value, or of a branch a summary of what is in it.
    text: String,
    /// The value with every digit.
    exact: String,
    /// Whether it is open. `None` when there is nothing inside.
    open: Option<bool>,
}

/// `vision WorldFrame`, `soccer blue tick`: unlike the numbers in the id, the same in every
/// session. `None` for a stream that this pane does not show.
fn stream_label(reader: &Reader, id: StreamId) -> Option<String> {
    let what = match id.kind {
        Kind::Tick => "tick",
        Kind::Message => &reader.types().iter().find(|ty| ty.number == id.ty)?.schema.name,
        _ => return None,
    };
    Some(format!("{} {what}", sites::stream_name(id.source, id.team)))
}

/// The streams that have a name: messages first, then the ticks.
fn list_streams(reader: &Reader) -> Arc<[(StreamId, String)]> {
    let mut streams: Vec<_> =
        reader.streams().filter_map(|id| Some((id, stream_label(reader, id)?))).collect();
    streams
        .sort_by_key(|(id, _)| (id.kind != Kind::Message, id.source, id.team.map(TeamColor::index), id.ty));
    streams.into()
}

pub fn ui(ui: &mut Ui, cx: &mut Cx<'_>, state: &mut State) {
    let Some(session) = cx.session else { return super::no_session(ui) };
    let (reader, cursor, start) = (session.reader, cx.transport.cursor, session.zero);
    let listed =
        Listed { session: session.serial, streams: reader.streams().count(), types: reader.types().len() };
    if state.listed != listed {
        (state.streams, state.listed) = (list_streams(reader), listed);
    }
    let streams = Arc::clone(&state.streams);
    if streams.is_empty() {
        ui.weak("No messages and no ticks recorded yet.");
        return;
    }
    let total = (state.fields > 0).then_some((state.passing, state.fields));
    let (changed, searched) = ui
        .horizontal(|ui| {
            let changed = pick(ui, reader, &streams, state);
            (changed, search::bar(ui, &mut state.search, "Search fields by name", total).changed())
        })
        .inner;

    let is_selected = |label: &String| state.selected.as_ref().is_some_and(|list| list.contains(label));
    let mut chosen: Vec<_> = streams.iter().filter(|(_, label)| is_selected(label)).collect();
    if state.selected.is_none() {
        chosen.extend(first_shown(&streams));
    }
    if chosen.is_empty() {
        ui.weak("Choose a message above.");
        state.shown = None;
        state.rows.clear();
        return;
    }
    let labels: Vec<&str> = chosen.iter().map(|(_, label)| label.as_str()).collect();
    let records = chosen.iter().map(|(id, _)| (*id, reader.at(*id, cursor))).collect();
    let shown = Shown { session: session.serial, records };
    if changed || searched || state.shown.as_ref() != Some(&shown) {
        rebuild(state, reader, &shown, &labels, start);
        state.shown = Some(shown);
    }
    fields_table(ui, reader, cursor, start, &labels, state);
}

/// What is shown before anyone chose: the robots and the ball, or else the first message.
fn first_shown(streams: &[(StreamId, String)]) -> Option<&(StreamId, String)> {
    streams.iter().find(|(_, label)| label == "vision WorldFrame").or(streams.first())
}

/// The menu of the streams to choose from, a column for each module and team. What is chosen
/// is named by the headings of the table. Returns whether the choice changed.
fn pick(ui: &mut Ui, reader: &Reader, streams: &[(StreamId, String)], state: &mut State) -> bool {
    let mut toggled = None;
    let first = first_shown(streams).map(|(_, label)| label);
    // What is chosen is kept also while this session does not have it.
    let is_on = |label: &String, selected: &Option<Vec<String>>| {
        selected.as_ref().map_or(first == Some(label), |list| list.contains(label))
    };
    let count = streams.iter().filter(|(_, label)| is_on(label, &state.selected)).count();
    let title = icons::with(icons::LIST, &format!("Messages ({count} of {})", streams.len()));
    let stays = MenuConfig::new().close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside);
    let button = MenuButton::new(title).config(stays).ui(ui, |ui| {
        let mut groups: Vec<(u8, Option<TeamColor>)> =
            streams.iter().map(|(id, _)| (id.source, id.team)).collect();
        groups.sort_by_key(|(source, team)| (*source, team.map(TeamColor::index)));
        groups.dedup();
        ui.horizontal_top(|ui| {
            for (source, team) in groups {
                let name = sites::stream_name(source, team);
                ui.vertical(|ui| {
                    let color = team.map_or(ui.visuals().strong_text_color(), team_color);
                    ui.label(egui::RichText::new(&name).color(color).font(theme::semibold(12.0)));
                    let mine = streams.iter().filter(|(id, _)| (id.source, id.team) == (source, team));
                    for (id, label) in mine {
                        let mut on = is_on(label, &state.selected);
                        let what = label.strip_prefix(&name).unwrap_or(label).trim_start();
                        let hover = format!("{} records", reader.stream(*id).len());
                        if ui.checkbox(&mut on, what).on_hover_text(hover).changed() {
                            toggled = Some((label.clone(), !on));
                        }
                    }
                });
                ui.add_space(8.0);
            }
        });
    });
    button.0.on_hover_text("Choose what is shown at the cursor");
    let Some((label, on)) = toggled else { return false };
    let first = first_shown(streams).map(|(_, label)| label.clone());
    let list = state.selected.get_or_insert_with(|| first.into_iter().collect());
    if on {
        list.retain(|other| *other != label)
    } else {
        list.push(label)
    }
    true
}

fn rebuild(state: &mut State, reader: &Reader, shown: &Shown, labels: &[&str], start: Timestamp) {
    let query = Query::parse(&state.search);
    let mut walk = Walk { opened: Some(&state.opened), ..Walk::new(&query, start) };
    for (position, (_, record)) in shown.records.iter().enumerate() {
        (walk.stream, walk.label) = (position, labels[position]);
        walk.rows.push(Row::Stream(position));
        if let Some(record) = record {
            match reader.get(*record) {
                Ok(entry) => walk.entry(&entry),
                Err(error) => walk.rows.push(Row::Problem(error.to_string())),
            }
        }
    }
    (state.rows, state.passing, state.fields) = (walk.rows, walk.passing, walk.fields);
}

/// Turns decoded values into rows.
struct Walk<'a> {
    query: &'a Query,
    /// See [`State::opened`]. `None` opens everything, as a search does.
    opened: Option<&'a BTreeSet<String>>,
    start: Timestamp,
    /// The stream being walked: its position and name.
    stream: usize,
    label: &'a str,
    rows: Vec<Row>,
    passing: usize,
    fields: usize,
}

impl<'a> Walk<'a> {
    fn new(query: &'a Query, start: Timestamp) -> Self {
        let (rows, label) = (Vec::new(), "");
        Self { query, opened: None, start, stream: 0, label, rows, passing: 0, fields: 0 }
    }

    fn entry(&mut self, entry: &Entry<'_>) {
        match &entry.body {
            Body::Tick(tick) => self.tick(tick),
            Body::Message(message) => match message.decode() {
                Ok(value) => self.message(&message.ty.schema, &value),
                Err(error) => self.rows.push(Row::Problem(error.to_string())),
            },
            // No other kind of stream can be picked.
            _ => {}
        }
    }

    fn message(&mut self, schema: &Schema, value: &Value<'_>) {
        match children(schema, value).filter(|_| matches!(value, Value::Struct(_))) {
            Some(fields) => {
                for child in fields {
                    self.field(&child, &child.path, &child.name, 0);
                }
            }
            None => {
                let child = Child { path: String::new(), name: schema.name.clone(), schema, value };
                self.field(&child, "", &child.name, 0);
            }
        }
    }

    /// Adds a field and, when it is open, what is inside. `trail` is what a search looks at:
    /// the names from the message down to this field. Returns whether any row was added.
    fn field(&mut self, child: &Child<'_>, path: &str, trail: &str, depth: usize) -> bool {
        let Child { name, schema, value, .. } = child;
        let (schema, value) = inside_options(schema, value);
        let ty = type_name(child.schema);
        let row = Field {
            stream: self.stream,
            path: path.into(),
            name: name.clone(),
            ty,
            depth,
            ..Field::default()
        };
        let Some(inner) = children(schema, value).filter(|inner| !inner.is_empty()) else {
            let (text, exact) = leaf(schema, value, self.start);
            return self.leaf(Field { text, exact, ..row }, trail);
        };

        let searching = !self.query.is_empty();
        let key = || format!("{}/{path}", self.label);
        let open = searching || self.opened.is_none_or(|opened| opened.contains(&key()));
        let at = self.rows.len();
        self.rows.push(Row::Field(Field { text: summary(value, &inner), open: Some(open), ..row }));
        let mut any = false;
        // Also when closed, to count the fields.
        for child in &inner {
            let joined = if child.path.starts_with('[') { "" } else { "." };
            let path = format!("{path}{joined}{}", child.path);
            let trail = format!("{trail} {}", child.name);
            any |= self.field(child, &path, &trail, depth + 1);
        }
        if !any {
            self.rows.truncate(at);
        } else if !open {
            self.rows.truncate(at + 1);
        }
        any
    }

    fn leaf(&mut self, field: Field, trail: &str) -> bool {
        self.fields += 1;
        let passes = self.query.matches(&[trail, &field.path]);
        if passes {
            self.passing += 1;
            self.rows.push(Row::Field(field));
        }
        passes
    }

    fn tick(&mut self, tick: &Tick<'_>) {
        let start = self.start;
        let record = &tick.record;
        let time = |time: Timestamp| (when(time, start), format!("{} ns", time.as_nanos()));
        let span = |span: Duration| (timefmt::span(span), span.to_string());
        let none = || ("none".to_string(), "none".to_string());
        let plain = |text: String| (text.clone(), text);
        let since_packet = |end: Option<Timestamp>| {
            end.zip(record.packet_arrival).map_or_else(none, |(end, packet)| span(end - packet))
        };
        let sequence = |range: &Range<u64>| {
            plain(match range.end.saturating_sub(range.start) {
                0 => "none".into(),
                count => format!("{count} from number {}", range.start),
            })
        };
        let lines = [
            ("index", plain(record.index.to_string())),
            ("start", time(record.start)),
            ("end", time(record.end)),
            ("duration", span(record.end - record.start)),
            ("time", time(record.time)),
            ("dt", span(record.dt)),
            ("world", record.world.map_or_else(none, |id| plain(id.to_string()))),
            ("packet_arrival", record.packet_arrival.map_or_else(none, time)),
            ("frame_arrival", record.frame_arrival.map_or_else(none, time)),
            ("world_published", record.world_published.map_or_else(none, time)),
            ("commands_sent", record.commands_sent.map_or_else(none, time)),
            ("packet to tick start", since_packet(Some(record.start))),
            ("packet to commands", since_packet(record.commands_sent)),
            ("feedback", sequence(&record.feedback)),
            ("manual", sequence(&record.manual)),
            ("config_version", plain(record.config_version.to_string())),
            ("debug", (timefmt::bytes(tick.debug.len() as u64), format!("{} bytes", tick.debug.len()))),
            ("debug lost", plain(yes_no(tick.debug_lost))),
            ("debug cut", plain(yes_no(tick.debug_cut))),
        ];
        for (name, (text, exact)) in lines {
            let (path, name) = (name.to_string(), name.to_string());
            let trail = name.clone();
            self.leaf(Field { stream: self.stream, path, name, text, exact, ..Field::default() }, &trail);
        }
    }
}

fn yes_no(yes: bool) -> String {
    if yes { "yes" } else { "no" }.into()
}

/// A part of a value: a field, an item of a list or a robot.
struct Child<'a> {
    /// The step from the parent, `position` or `[3]`.
    path: String,
    name: String,
    schema: &'a Schema,
    value: &'a Value<'a>,
}

/// What an option holds, in any number of options; the innermost `None` as it is.
fn inside_options<'a>(mut schema: &'a Schema, mut value: &'a Value<'a>) -> (&'a Schema, &'a Value<'a>) {
    while let (SchemaKind::Option(inner), Value::Option(Some(some))) = (&schema.kind, value) {
        (schema, value) = (inner, some);
    }
    (schema, value)
}

/// The parts of a value to show in rows of their own. `None` for one that is shown whole.
fn children<'a>(schema: &'a Schema, value: &'a Value<'a>) -> Option<Vec<Child<'a>>> {
    let named =
        |schemas: &'a [record::schema::Field], values: &'a [(&'a str, Value<'a>)]| {
            let pairs = schemas.iter().zip(values);
            let child = |(field, (name, value)): (&'a record::schema::Field, &'a (&'a str, Value<'a>))| {
                Child { path: (*name).to_string(), name: (*name).to_string(), schema: &field.ty, value }
            };
            pairs.map(child).collect()
        };
    match (&schema.kind, value) {
        (SchemaKind::Struct(_), Value::Struct(_)) if is_whole(schema) => None,
        (SchemaKind::Struct(fields), Value::Struct(values)) => Some(named(fields, values)),
        (SchemaKind::Enum(variants), Value::Enum { variant, fields }) => {
            let schema = variants.iter().find(|other| other.name == *variant)?;
            Some(named(&schema.fields, fields))
        }
        (SchemaKind::Array { elem, .. } | SchemaKind::Vec { elem, .. }, Value::List(items)) => {
            // Everything in `base` that holds something for each team is an array by team.
            let teams = elem.name == "RobotArray" && items.len() == TeamColor::BOTH.len();
            let name = |index: usize| match TeamColor::BOTH.get(index).filter(|_| teams) {
                Some(team) => format!("[{index}] {team}"),
                None => format!("[{index}]"),
            };
            let child = |(index, value)| Child {
                path: format!("[{index}]"),
                name: name(index),
                schema: elem.as_ref(),
                value,
            };
            Some(items.iter().enumerate().map(child).collect())
        }
        (SchemaKind::Struct(fields), Value::Robots(robots)) => {
            // The element of the array of slots, see `record::schema`.
            let Some(SchemaKind::Array { elem, .. }) = fields.get(1).map(|items| &items.ty.kind) else {
                return None;
            };
            let child = |(id, value): &'a (usize, Value<'a>)| Child {
                path: format!("[{id}]"),
                name: format!("robot {id}"),
                schema: elem.as_ref(),
                value,
            };
            Some(robots.iter().map(child).collect())
        }
        _ => None,
    }
}

/// Whether a struct is one value to a person: a wrapped number, or a short vector.
fn is_whole(schema: &Schema) -> bool {
    let SchemaKind::Struct(fields) = &schema.kind else { return false };
    let float = |kind: &SchemaKind| matches!(kind, SchemaKind::F32 | SchemaKind::F64);
    match fields.as_slice() {
        [only] => !matches!(
            only.ty.kind,
            SchemaKind::Struct(_)
                | SchemaKind::Enum(_)
                | SchemaKind::Array { .. }
                | SchemaKind::Vec { .. }
                | SchemaKind::Option(_)
        ),
        [_, _] | [_, _, _] => {
            schema.name.starts_with("Vec") && fields.iter().all(|field| float(&field.ty.kind))
        }
        _ => false,
    }
}

/// What a closed branch says about its inside.
fn summary(value: &Value<'_>, inner: &[Child<'_>]) -> String {
    match value {
        Value::List(items) if items.len() == 1 => "1 item".into(),
        Value::List(items) => format!("{} items", items.len()),
        Value::Robots(robots) => {
            let ids: Vec<_> = robots.iter().map(|(id, _)| id.to_string()).collect();
            let robots = if ids.len() == 1 { "robot" } else { "robots" };
            format!("{} {robots}: {}", ids.len(), ids.join(" "))
        }
        Value::Enum { variant, .. } => {
            // Short fields are named with the variant: `FreeKick, team Blue`.
            let field = |child: &Child<'_>| {
                let (schema, value) = inside_options(child.schema, child.value);
                let whole = children(schema, value).is_none_or(|inner| inner.is_empty());
                whole.then(|| format!(", {} {}", child.name, leaf(schema, value, Timestamp::default()).0))
            };
            format!("{variant}{}", inner.iter().filter_map(field).collect::<String>())
        }
        _ => inner.iter().map(|child| child.name.as_str()).collect::<Vec<_>>().join(", "),
    }
}

/// A value without rows inside it, as shown and with every digit.
fn leaf(schema: &Schema, value: &Value<'_>, start: Timestamp) -> (String, String) {
    let same = |text: String| (text.clone(), text);
    match value {
        Value::Bool(value) => same(value.to_string()),
        Value::Uint(value) => same(value.to_string()),
        Value::Int(value) => same(value.to_string()),
        Value::F32(value) => (number(f64::from(*value)), value.to_string()),
        Value::F64(value) => (number(*value), value.to_string()),
        Value::Str(text) => same(format!("{text:?}")),
        Value::Option(_) => same("none".into()),
        Value::List(_) => same("empty".into()),
        Value::Robots(_) => same("no robot".into()),
        Value::Enum { variant, .. } => same((*variant).to_string()),
        Value::Struct(fields) => match (schema.name.as_str(), fields.as_slice()) {
            ("Timestamp", [(_, Value::Int(ns))]) => {
                (when(Timestamp::from_nanos(*ns), start), format!("{ns} ns"))
            }
            ("Duration", [(_, Value::Int(ns))]) => {
                let span = Duration::from_nanos(*ns);
                (timefmt::span(span), span.to_string())
            }
            ("Angle", [(_, Value::F32(rad))]) => {
                (format!("{} deg", number(f64::from(rad.to_degrees()))), format!("{rad} rad"))
            }
            (_, [(_, only)]) => match &schema.kind {
                SchemaKind::Struct(schemas) if schemas.len() == 1 => leaf(&schemas[0].ty, only, start),
                _ => same(String::new()),
            },
            _ => {
                let parts: Vec<_> = fields.iter().map(|(_, part)| leaf(schema, part, start)).collect();
                let (texts, exact): (Vec<_>, Vec<_>) = parts.into_iter().unzip();
                (format!("({})", texts.join(", ")), format!("({})", exact.join(", ")))
            }
        },
    }
}

/// A moment as session time; as a date when it is so far from the session that it belongs to
/// another clock or was never set.
fn when(time: Timestamp, start: Timestamp) -> String {
    const NEAR: Duration = Duration::from_secs(86_400);
    let away = time - start;
    if away < NEAR && -away < NEAR { timefmt::session(time, start) } else { timefmt::date(time) }
}

/// The type in words of Rust: `Option<Vec2>`.
fn type_name(schema: &Schema) -> String {
    match &schema.kind {
        SchemaKind::Option(inner) => format!("Option<{}>", type_name(inner)),
        SchemaKind::Array { elem, len } => format!("[{}; {len}]", type_name(elem)),
        SchemaKind::Vec { elem, cap } => format!("{}<{}, {cap}>", schema.name, type_name(elem)),
        _ => schema.name.clone(),
    }
}

fn fields_table(
    ui: &mut Ui,
    reader: &Reader,
    cursor: Timestamp,
    start: Timestamp,
    labels: &[&str],
    state: &mut State,
) {
    let State { rows, shown, opened, table, search, .. } = state;
    let Some(shown) = shown else { return };
    let searching = !search.trim().is_empty();
    let height = ui.text_style_height(&TextStyle::Body) + 2.0;
    let id = ui.scope_id().with("fields");
    let mut toggled = None;
    // The order is the message's.
    let spec = Spec {
        id,
        columns: &COLUMNS,
        rows: rows.len(),
        row_height: height,
        sortable: false,
        scroll_to: None,
    };
    table::show(ui, spec, table, |row, at| {
        let style = row.response.ctx.global_style();
        let font = TextStyle::Body.resolve(&style);
        let visuals = &style.visuals;
        match &rows[at] {
            Row::Stream(stream) => {
                row.text(labels[*stream], font.clone(), visuals.strong_text_color());
                let record = shown.records[*stream].1.and_then(|record| reader.get(record).ok());
                match record {
                    None => row.text("nothing yet at the cursor", font, visuals.weak_text_color()),
                    Some(entry) => {
                        let age = cursor - entry.time;
                        let (time, ago) = (timefmt::session(entry.time, start), timefmt::span(age));
                        let (text, color) = if age > STALE {
                            (format!("{time}, stale: {ago} old"), visuals.error_fg_color)
                        } else {
                            (format!("{time}, {ago} old"), visuals.weak_text_color())
                        };
                        row.text(&text, font, color);
                    }
                }
            }
            Row::Problem(problem) => {
                row.text(problem, font, visuals.error_fg_color);
            }
            Row::Field(field) => {
                let color =
                    if field.open.is_some() { visuals.strong_text_color() } else { visuals.text_color() };
                row.cell(|ui| tree_cell(ui, field.depth + 1, field.open, &field.name, &font, color));
                let absent = field.open.is_some() || field.text == "none";
                let color = if absent { visuals.weak_text_color() } else { visuals.text_color() };
                row.text(&field.text, font, color);
                if !searching && field.open.is_some() && row.response.clicked() {
                    toggled = Some(format!("{}/{}", labels[field.stream], field.path));
                }
                row.response.clone().on_hover_ui_at_pointer(|ui| {
                    ui.strong(&field.path);
                    ui.weak(&field.ty);
                    ui.label(if field.open.is_some() { &field.text } else { &field.exact });
                });
                let record = shown.records[field.stream].1;
                row.response.context_menu(|ui| {
                    copy_item(ui, "Copy value", || copy_of(reader, record, field, start));
                    copy_item(ui, "Copy path", || field.path.clone());
                });
            }
        }
    });
    if let Some(key) = toggled {
        if !opened.remove(&key) {
            opened.insert(key);
        }
        state.shown = None;
        ui.ctx().request_repaint();
    }
}

/// What "Copy value" copies: the value with every digit, and of a branch a line
/// `path = value` for each value inside.
fn copy_of(reader: &Reader, record: Option<u64>, field: &Field, start: Timestamp) -> String {
    if field.open.is_none() {
        return field.exact.clone();
    }
    let Some(entry) = record.and_then(|record| reader.get(record).ok()) else { return String::new() };
    let query = Query::default();
    let mut walk = Walk::new(&query, start);
    walk.entry(&entry);
    let inside = |path: &str| {
        path.strip_prefix(&field.path)
            .is_some_and(|rest| field.path.is_empty() || rest.starts_with(['.', '[']))
    };
    let lines = walk.rows.iter().filter_map(|row| match row {
        Row::Field(leaf) if leaf.open.is_none() && inside(&leaf.path) => {
            Some(format!("{} = {}\n", leaf.path, leaf.exact))
        }
        _ => None,
    });
    lines.collect()
}

pub fn save(state: &State, out: &mut Table) {
    if let Some(selected) = &state.selected {
        out["selected"] = value(Array::from_iter(selected.iter().map(String::as_str)));
    }
    out["search"] = value(state.search.as_str());
    out["opened"] = value(Array::from_iter(state.opened.iter().map(String::as_str)));
    let mut table = Table::new();
    state.table.save(&mut table);
    out["table"] = Item::Table(table);
}

pub fn load(table: &Table) -> State {
    let strings = |key: &'static str| settings::get_strs(table, key).map(str::to_string);
    State {
        selected: table.contains_key("selected").then(|| strings("selected").collect()),
        search: settings::get_str(table, "search").unwrap_or_default().to_string(),
        opened: strings("opened").collect(),
        table: table.get("table").and_then(Item::as_table).map(TableState::load).unwrap_or_default(),
        ..State::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::Recording;
    use base::msg::WorldFrame;

    /// The rows of the world frame `seconds` into a demo session.
    fn world_rows(
        name: &str,
        seconds: f64,
        search: &str,
        opened: Option<&[&str]>,
    ) -> (Vec<Field>, usize, usize) {
        let recording = Recording::demo(name, seconds + 0.01);
        let reader = &recording.reader;
        let start = reader.time_range().0;
        let id = reader.streams().find(|id| id.kind == Kind::Message).unwrap();
        assert_eq!(stream_label(reader, id).as_deref(), Some("vision WorldFrame"));
        let record = reader.at(id, start + Duration::from_secs_f64(seconds)).unwrap();
        let query = Query::parse(search);
        let opened: Option<BTreeSet<String>> =
            opened.map(|paths| paths.iter().map(|path| format!("w/{path}")).collect());
        let mut walk = Walk { opened: opened.as_ref(), label: "w", ..Walk::new(&query, start) };
        walk.entry(&reader.get(record).unwrap());
        let fields = walk.rows.iter().map(|row| match row {
            Row::Field(field) => field.clone(),
            other => panic!("{other:?}"),
        });
        (fields.collect(), walk.passing, walk.fields)
    }

    fn find<'a>(rows: &'a [Field], path: &str) -> &'a Field {
        rows.iter().find(|row| row.path == path).unwrap_or_else(|| panic!("no {path}"))
    }

    #[test]
    fn a_world_frame_becomes_rows_by_path() {
        let (rows, passing, fields) = world_rows("world", 5.5, "", None);
        assert_eq!((passing, fields), (rows.iter().filter(|row| row.open.is_none()).count(), passing));
        let names: Vec<_> = rows.iter().filter(|row| row.depth == 0).map(|row| row.path.as_str()).collect();
        assert_eq!(names, ["id", "time", "ball", "robots", "referee", "field", "ball_model"]);
        assert!(find(&rows, "time").text.starts_with("0:05.4") || find(&rows, "time").text == "0:05.500");

        let robot = find(&rows, "robots[1][3].position");
        assert_eq!((robot.depth, robot.ty.as_str()), (3, "Vec2"));
        assert!(robot.text.starts_with('(') && robot.text.contains(", "), "{}", robot.text);
        assert_eq!(find(&rows, "robots[1]").name, "[1] blue");
        assert_eq!(find(&rows, "robots[1]").text, "6 robots: 0 1 2 3 4 5");
        assert_eq!(find(&rows, "robots[1][3]").name, "robot 3");
        assert!(find(&rows, "robots[0][0].angle").text.ends_with(" deg"));

        assert_eq!(find(&rows, "ball").ty, "Option<BallState>", "present, so it opens like any struct");
        assert_eq!(find(&rows, "ball.spin").text, "(0, 0)");
        assert_eq!(find(&rows, "referee.action_time_left").text, "none");
        assert_eq!(find(&rows, "referee.game").text, "Kickoff, team Yellow, ready false");
        assert_eq!(find(&rows, "referee.game.team").text, "Yellow");
    }

    #[test]
    fn a_robot_that_left_has_no_row() {
        let (rows, _, _) = world_rows("absent", 19.0, "", None);
        assert_eq!(find(&rows, "robots[1]").text, "5 robots: 0 1 2 3 5");
        assert!(rows.iter().any(|row| row.path == "robots[1][5].position"));
        assert!(!rows.iter().any(|row| row.path.starts_with("robots[1][4]")));
    }

    #[test]
    fn only_open_branches_show_their_inside() {
        let (rows, passing, fields) = world_rows("open", 1.0, "", Some(&["robots", "robots[0][2]"]));
        let paths: Vec<_> = rows.iter().map(|row| row.path.as_str()).collect();
        assert_eq!(
            paths,
            ["id", "time", "ball", "robots", "robots[0]", "robots[1]", "referee", "field", "ball_model"],
            "robot 2 is inside a closed branch"
        );
        assert_eq!(passing, fields);
        assert!(fields > 80, "what is closed counts too: {fields}");
    }

    #[test]
    fn a_search_finds_fields_in_closed_branches() {
        let (rows, passing, fields) = world_rows("search", 1.0, "blue position", Some(&[]));
        let paths: Vec<_> = rows.iter().map(|row| row.path.as_str()).collect();
        assert_eq!(paths[..4], ["robots", "robots[1]", "robots[1][0]", "robots[1][0].position"]);
        assert_eq!((passing, rows.len()), (6, 2 + 6 * 2));
        assert!(fields > passing);
        let (rows, passing, _) = world_rows("search-none", 1.0, "nonsense", Some(&[]));
        assert_eq!((rows.len(), passing), (0, 0));
    }

    #[test]
    fn a_tick_is_shown_like_a_message() {
        let recording = Recording::demo("tick", 1.0);
        let reader = &recording.reader;
        let id = StreamId::tick(4, Some(TeamColor::Blue));
        assert_eq!(stream_label(reader, id).as_deref(), Some("soccer blue tick"));
        let start = reader.time_range().0;
        let record = reader.at(id, start + Duration::from_millis(505)).unwrap();
        let query = Query::default();
        let mut walk = Walk::new(&query, start);
        walk.entry(&reader.get(record).unwrap());
        let text = |name: &str| {
            let found = walk.rows.iter().find_map(|row| match row {
                Row::Field(field) if field.name == name => Some(field.text.clone()),
                _ => None,
            });
            found.unwrap_or_else(|| panic!("no {name}"))
        };
        assert_eq!(
            (text("index"), text("start"), text("dt")),
            ("50".into(), "0:00.500".into(), "10.0 ms".into())
        );
        assert_eq!((text("config_version"), text("commands_sent")), ("1".into(), "none".into()));
        assert_eq!((text("debug lost"), text("feedback")), ("no".into(), "1 from number 5".into()));
    }

    #[test]
    fn copying_a_branch_copies_the_values_in_it() {
        let recording = Recording::demo("copy", 0.1);
        let reader = &recording.reader;
        let start = reader.time_range().0;
        let id = reader.streams().find(|id| id.kind == Kind::Message).unwrap();
        let record = reader.at(id, start);
        let world: WorldFrame = match reader.get(record.unwrap()).unwrap().body {
            Body::Message(message) => message.read().unwrap(),
            _ => panic!("not a message"),
        };
        let field = Field { path: "robots[0][1]".into(), open: Some(false), ..Field::default() };
        let text = copy_of(reader, record, &field, start);
        let position = world.robots[0].iter().nth(1).unwrap().1.position;
        assert_eq!(
            text.lines().next().unwrap(),
            format!("robots[0][1].position = ({}, {})", position.x, position.y)
        );
        assert!(text.lines().all(|line| line.starts_with("robots[0][1].")), "not robot 11: {text}");
    }

    #[test]
    fn a_time_of_another_clock_is_a_date() {
        let start = Timestamp::from_nanos(1_798_187_042_000_000_000);
        assert_eq!(when(start + Duration::from_millis(1500), start), "0:01.500");
        assert_eq!(when(Timestamp::default(), start), "1970-01-01 00:00");
        assert_eq!(when(Timestamp::from_nanos(i64::MIN), Timestamp::from_nanos(i64::MAX)).len(), 16);
    }

    #[test]
    fn what_was_set_up_survives_a_restart() {
        let state = State {
            selected: Some(vec!["vision WorldFrame".into()]),
            search: "ball".into(),
            opened: ["vision WorldFrame/ball".to_string()].into(),
            ..State::default()
        };
        let mut table = Table::new();
        save(&state, &mut table);
        let loaded = load(&table);
        assert_eq!((loaded.selected, loaded.search), (state.selected, state.search));
        assert_eq!(loaded.opened, state.opened);
        assert_eq!(load(&Table::new()).selected, None);
        // Nothing picked is a choice too.
        let mut table = Table::new();
        save(&State { selected: Some(vec![]), ..State::default() }, &mut table);
        assert_eq!(load(&table).selected, Some(vec![]));
    }
}
