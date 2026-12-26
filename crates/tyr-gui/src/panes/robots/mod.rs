//! The robots of one team at the cursor: who commands each, why it halts, what it was ordered
//! and what it reports. Below them the controls of the chosen robot, while the view is live.
//!
//! - [`orders`] is what the controls make a robot do, as data. The rules that keep a robot
//!   from moving when nobody means it to are there, with their tests.
//! - `controls` draws the controls and reads the keys.
//! - This file is the pane and its table.

use base::{RobotId, TeamColor};
use egui::{Color32, RichText, Ui, vec2};
use toml_edit::{Table, value};

use super::field::scene::Freshness;
use super::field::world::{self, World, age};
use super::{Cx, Robot, Session, Stack};
use crate::ops::{self, Feedback, Owner, RobotOps, TeamOps};
use crate::widgets::table::{self, Column, Row, Spec, TableState};
use crate::widgets::{team_color, tinted};
use crate::{settings, theme, timefmt};

mod controls;
pub use controls::IGNORES_HALT;
pub mod orders;

use orders::Hands;

const HAND: Color32 = theme::HAND;
const BENCH: Color32 = theme::BENCH;

/// Volts below which a battery is low. The newer robots report about 25 V when it is full;
/// this is 3.65 V for each of six cells. Other batteries need another number, so it can be
/// set in the pane.
const DEFAULT_LOW_BATTERY: f32 = 22.0;

pub struct State {
    pub team: TeamColor,
    table: TableState,
    low_battery: f32,
    hands: Hands,
    /// The chosen robot when the pane was last drawn, to notice a choice made elsewhere.
    selected: Option<Robot>,
    /// The pane was drawn in this frame.
    shown: bool,
    /// The robots of each team that have a row, a bit for each, for as long as the view stays
    /// live on one session. A row that went when vision loses its robot would move everything
    /// below it under a pointer that is about to click there.
    rows: [u16; 2],
    /// The session `rows` are of.
    rows_from: Option<u64>,
    world: Option<World>,
    /// The session and the record that `world` was read from.
    world_from: Option<(u64, u64)>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            team: TeamColor::Blue,
            table: TableState::default(),
            low_battery: DEFAULT_LOW_BATTERY,
            hands: Hands::default(),
            selected: None,
            shown: false,
            rows: [0; 2],
            rows_from: None,
            world: None,
            world_from: None,
        }
    }
}

/// Nothing about held robots is saved: after a restart nobody is held.
pub fn save(state: &State, out: &mut Table) {
    out["team"] = value(state.team.to_string());
    out["low_battery"] = value(f64::from(state.low_battery));
    state.table.save(out);
}

pub fn load(table: &Table) -> State {
    let mut state = State::default();
    let name = settings::get_str(table, "team");
    if let Some(team) = TeamColor::BOTH.into_iter().find(|team| name == Some(team.to_string().as_str())) {
        state.team = team;
    }
    if let Some(volts) = settings::get_f32(table, "low_battery").filter(|volts| volts.is_finite()) {
        state.low_battery = volts.clamp(*LOW_BATTERY.start(), *LOW_BATTERY.end());
    }
    state.table = TableState::load(table);
    state
}

pub fn ui(ui: &mut Ui, cx: &mut Cx<'_>, state: &mut State) {
    state.shown = true;
    let Some(session) = cx.session else { return super::no_session(ui) };
    read_world(state, &session, cx);
    if state.selected != *cx.selected {
        // Chosen on the field: show it.
        if let Some((team, _)) = *cx.selected {
            state.team = team;
        }
        state.selected = *cx.selected;
    }

    let pane = ui.max_rect();
    heading(ui, cx, state);
    controls::halt_override(ui, cx);
    let team = &cx.ops[state.team.index()];
    let there = listed(team, state.world.as_ref(), state.team, &cx.stack);
    let serial = cx.session.map(|session| session.serial);
    if !cx.stack.live || state.rows_from != serial {
        state.rows = [0; 2];
        state.rows_from = serial;
    }
    let rows = &mut state.rows[state.team.index()];
    *rows |= there;
    if let Some((_, id)) = cx.selected.filter(|(team, _)| cx.stack.live && *team == state.team) {
        *rows |= 1 << id.index();
    }
    let robots: Vec<RobotId> = RobotId::all().filter(|id| *rows & 1 << id.index() != 0).collect();
    if robots.is_empty() {
        ui.weak(format!("There is no {} robot at this moment.", state.team));
    } else {
        robot_table(ui, cx, state, &robots, there);
    }
    state.selected = *cx.selected;
    ui.separator();
    egui::ScrollArea::vertical().id_salt("controls").auto_shrink(false).show(ui, |ui| {
        controls::ui(ui, cx, state, pane);
    });
}

/// Takes the robots that are held by hand elsewhere into this window's hands, as the bottom
/// row offers it. One that the recording shows on the bench stays there.
pub fn take_over(cx: &mut Cx<'_>, state: &mut State) {
    if let Some(session) = cx.session {
        // The pane may not have been drawn for long.
        read_world(state, &session, cx);
    }
    let recorded = cx.ops;
    let on_bench = |(team, id): Robot| {
        let robot = &recorded[team.index()].robots[id.index()];
        robot.owner == Some(Owner::Bench) || robot.order.as_ref().is_some_and(|order| order.kind == "Bench")
    };
    let world = state.world.as_ref();
    let robots = cx.stack.elsewhere.iter().map(|robot| (*robot, on_bench(*robot), pose(world, *robot)));
    state.hands.take_over(cx.stack.held, robots);
}

/// Where vision sees a robot.
fn pose(world: Option<&World>, robot: Robot) -> Option<(base::Vec2, Option<base::Angle>)> {
    let seen = world?.robots.iter().find(|at| (at.team, at.id) == robot)?;
    Some((seen.position, seen.angle))
}

/// Ends the pane's part of a frame, also of one in which it was not drawn: whatever moves only
/// while somebody works its controls stops when nobody did.
pub fn settle(cx: &mut Cx<'_>, state: &mut State) {
    let shown = std::mem::take(&mut state.shown);
    state.hands.settle(cx.stack.held, *cx.selected);
    let answerable = |robot| shown && cx.stack.live && orders::order_of(cx.stack.held, robot).is_some();
    if matches!(cx.pick.want, Some(super::Want::Order(robot, _)) if !answerable(robot)) {
        cx.pick.want = None;
    }
    if !shown {
        cx.pick.got.take_if(|(want, _)| matches!(want, super::Want::Order(..)));
    }
}

fn read_world(state: &mut State, session: &Session<'_>, cx: &Cx<'_>) {
    let cursor = cx.transport.cursor;
    let record = world::stream(session.reader).and_then(|stream| session.reader.at(stream, cursor));
    let fresh = |record: &u64| {
        let time = session.reader.get(*record).map(|entry| entry.time);
        time.is_ok_and(|time| Freshness::of(age(time, cursor)) != Freshness::Gone)
    };
    let from = record.filter(fresh).map(|record| (session.serial, record));
    if state.world_from != from {
        state.world = from.and_then(|(_, record)| world::read(session.reader, record));
        state.world_from = from;
    }
}

/// The robots that exist as far as anybody knows: vision sees them, they report, or somebody
/// holds them. A bit for each.
fn listed(ops: &TeamOps, world: Option<&World>, team: TeamColor, stack: &Stack<'_>) -> u16 {
    let is_there = |id: &RobotId| {
        let robot = &ops.robots[id.index()];
        let seen =
            || world.is_some_and(|world| world.robots.iter().any(|at| (at.team, at.id) == (team, *id)));
        robot.feedback.is_some()
            || robot.owner.is_some_and(|owner| owner != Owner::Ai)
            || orders::order_of(stack.held, (team, *id)).is_some()
            || stack.elsewhere.contains(&(team, *id))
            || seen()
    };
    RobotId::all().filter(is_there).fold(0, |all, id| all | 1 << id.index())
}

/// The team, and what holds for all of it.
fn heading(ui: &mut Ui, cx: &mut Cx<'_>, state: &mut State) {
    ui.horizontal(|ui| {
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            // In a narrower pane the buttons of the teams would lie over the list of the robots.
            if ui.available_width() > 320.0 {
                let low = egui::DragValue::new(&mut state.low_battery).range(LOW_BATTERY).speed(0.05);
                ui.add(low.fixed_decimals(1).suffix(" V"))
                    .on_hover_text("A battery below this is shown in red");
                ui.weak("low battery");
                ui.separator();
            }
            let team = state.team;
            let list = egui::ComboBox::from_id_salt("any robot").selected_text("any id").width(60.0);
            let list = list.height(400.0).show_ui(ui, |ui| {
                for id in RobotId::all() {
                    if ui.selectable_label(*cx.selected == Some((team, id)), id.to_string()).clicked() {
                        *cx.selected = Some((team, id));
                    }
                }
            });
            list.response.on_hover_text(
                "Choose a robot that is not in the table, to put it on the bench without vision",
            );
            ui.separator();
            // Cut to what is left, or it would lie under the controls on the right.
            ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Truncate);
                for team in [TeamColor::Blue, TeamColor::Yellow] {
                    let shown = state.team == team;
                    let button = tinted(shown, &team.to_string(), team_color(team));
                    if ui.add(button).clicked() && !shown {
                        state.team = team;
                        // The controls are those of a robot in the table.
                        *cx.selected = None;
                    }
                }
                ui.separator();
                let ops = &cx.ops[state.team.index()];
                match ops.run {
                    Some(true) => ui.label("AI on"),
                    Some(false) => ui.colored_label(ui.visuals().warn_fg_color, "AI off"),
                    None => ui.weak("AI not recorded"),
                };
                if let Some(stop) = &ops.stop {
                    let start = cx.session.map(|session| session.zero);
                    let since = stop.time.zip(start).map(|(time, start)| timefmt::session(time, start));
                    let since = since.map_or(String::new(), |since| format!(" since {since}"));
                    ui.colored_label(ui.visuals().error_fg_color, format!("EMERGENCY STOP{since}"))
                        .on_hover_text(match stop.reason.as_str() {
                            "Operator" => "A person pressed it",
                            "Panics" => "The AI crashed again and again",
                            other => other,
                        });
                }
                let silent = ops.commanded.map(|time| age(time, cx.transport.cursor));
                if let Some(silent) = silent.filter(|silent| Freshness::of(*silent) != Freshness::Fresh) {
                    let text = format!("no commands for {}", timefmt::span(silent));
                    ui.colored_label(ui.visuals().warn_fg_color, text);
                }
            });
        });
    });
}

const LOW_BATTERY: std::ops::RangeInclusive<f32> = 5.0..=60.0;

const COLUMNS: [Column; 9] = [
    Column { title: "Id", width: 24.0 },
    Column { title: "By", width: 44.0 },
    Column { title: "State", width: 150.0 },
    // Wide enough for `go to -10000, -10000`: a coordinate that is cut reads as another one.
    Column { title: "Order", width: 142.0 },
    Column { title: "Battery", width: 56.0 },
    Column { title: "Kicker", width: 98.0 },
    Column { title: "Ball", width: 34.0 },
    Column { title: "Temp", width: 44.0 },
    Column { title: "Heard", width: 52.0 },
];

fn robot_table(ui: &mut Ui, cx: &mut Cx<'_>, state: &mut State, robots: &[RobotId], there: u16) {
    let row_height = ui.text_style_height(&egui::TextStyle::Body) + 3.0;
    let spacing = ui.spacing().item_spacing.y;
    let all = (robots.len() + 1) as f32 * (row_height + spacing) + 6.0;
    // The controls need room too; the table scrolls.
    let share = if cx.selected.is_some() { 0.55 } else { 0.85 };
    let height = all.min((ui.available_height() * share).max(3.0 * row_height));
    let team = state.team;
    let ops = &cx.ops[team.index()];
    let chosen = &mut *cx.selected;
    let (cursor, low_battery) = (cx.transport.cursor, state.low_battery);
    let commands = ops.commanded.map_or(Freshness::Gone, |time| Freshness::of(age(time, cursor)));
    ui.allocate_ui(vec2(ui.available_width(), height), |ui| {
        ui.set_max_height(height);
        let spec = Spec {
            id: ui.scope_id().with("robots"),
            columns: &COLUMNS,
            rows: robots.len(),
            row_height,
            sortable: false,
            scroll_to: None,
        };
        table::show(ui, spec, &mut state.table, |row, index| {
            let id = robots[index];
            if *chosen == Some((team, id)) {
                row.mark(theme::INFO.gamma_multiply(0.2));
            }
            if there & 1 << id.index() == 0 {
                let font = egui::TextStyle::Body.resolve(&row.response.ctx.global_style());
                let weak = row.response.ctx.global_style().visuals.weak_text_color();
                for text in [&id.to_string(), "", "not seen and not heard"] {
                    row.text(text, font.clone(), weak);
                }
                if row.response.clicked() {
                    *chosen = Some((team, id));
                }
                return;
            }
            let robot = &ops.robots[id.index()];
            let report = robot.feedback.as_ref().map(|report| (report, ops::report_age(robot, cursor)));
            robot_row(row, id, team, robot, commands, report, low_battery);
            if row.response.clicked() {
                *chosen = Some((team, id));
            }
            let details = || details(robot, commands, report);
            row.response.clone().on_hover_ui_at_pointer(|ui| {
                ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);
                ui.label(RichText::new(format!("{team} {id}")).color(team_color(team)).strong());
                ui.label(details());
            });
        });
    });
}

/// A report and how old it is, if it says.
type Report<'a> = Option<(&'a Feedback, Option<base::Duration>)>;

fn robot_row(
    row: &mut Row<'_>,
    id: RobotId,
    team: TeamColor,
    robot: &RobotOps,
    commands: Freshness,
    report: Report<'_>,
    low_battery: f32,
) {
    let visuals = row.response.ctx.global_style().visuals.clone();
    let font = egui::TextStyle::Body.resolve(&row.response.ctx.global_style());
    let (normal, weak, bad) = (visuals.text_color(), visuals.weak_text_color(), visuals.error_fg_color);
    let faded =
        |freshness: Freshness, color: Color32| if freshness == Freshness::Fresh { color } else { weak };
    let mut text = |text: &str, color: Color32| row.text(text, font.clone(), color);

    text(&id.to_string(), team_color(team));
    if commands == Freshness::Gone {
        text("-", weak);
        text("no commands recorded", weak);
    } else {
        let owner = match robot.owner {
            Some(Owner::Manual) => HAND,
            Some(Owner::Bench) => BENCH,
            _ => normal,
        };
        text(robot.owner.map_or("?", Owner::name), faded(commands, owner));
        let state = if robot.halted_by.is_some() { visuals.warn_fg_color } else { normal };
        text(&ops::state_text(robot), faded(commands, state));
    }
    text(&robot.order.as_ref().map_or(String::new(), ops::order_text), faded(commands, normal));

    let freshness = report.map_or(Freshness::Gone, |(_, age)| age.map_or(Freshness::Fresh, Freshness::of));
    // A reading that old says nothing about the robot any more; its age still does.
    let current = report.map(|(report, _)| report).filter(|_| freshness != Freshness::Gone);
    let battery = current.and_then(|report| report.battery);
    let color = if battery.is_some_and(|volts| volts < low_battery) { bad } else { normal };
    text(&battery.map_or(String::new(), |volts| format!("{volts:.1} V")), faded(freshness, color));
    let kicker = current.and_then(|report| report.kicker.as_ref());
    let color = if kicker.is_some_and(|kicker| kicker.fault) { bad } else { normal };
    text(&kicker.map_or(String::new(), kicker_text), faded(freshness, color));
    let ball = current.and_then(|report| report.ball_contact) == Some(true);
    text(if ball { "yes" } else { "" }, faded(freshness, normal));
    let temperature = current.and_then(|report| report.temperature);
    text(&temperature.map_or(String::new(), |degrees| format!("{degrees:.0} C")), faded(freshness, normal));
    let color = match freshness {
        Freshness::Fresh => normal,
        Freshness::Stale => visuals.warn_fg_color,
        Freshness::Gone => bad,
    };
    match report {
        None => text("never", weak),
        Some((_, None)) => text("?", weak),
        Some((_, Some(age))) => text(&timefmt::span(age), color),
    }
}

fn kicker_text(kicker: &ops::Kicker) -> String {
    let volts = kicker.voltage.map_or(String::new(), |volts| format!(" {volts:.0} V"));
    if kicker.fault { format!("FAULT{volts}") } else { format!("{}{volts}", kicker.state) }
}

/// Everything about a robot that a row has no room for.
fn details(robot: &RobotOps, commands: Freshness, report: Report<'_>) -> String {
    let mut lines = Vec::new();
    if commands != Freshness::Gone {
        lines.push(match robot.owner {
            Some(Owner::Ai) => "Commanded by the AI".into(),
            Some(Owner::Manual) => "Held by hand: a person picks what the AI's code does with it".into(),
            Some(Owner::Bench) => "On the bench: a person commands it directly".into(),
            None => "Who commands it is not recorded".to_string(),
        });
        lines.push(ops::state_text(robot));
    }
    if let Some(order) = &robot.order {
        lines.push(format!("Order: {}", ops::order_text(order)));
    }
    if let Some(command) = robot.command.as_ref().filter(|_| commands != Freshness::Gone) {
        lines.push(format!("Command: {}", ops::command_text(command)));
    }
    let Some((report, age)) = report else {
        lines.push("It has not reported anything".into());
        return lines.join("\n");
    };
    if let Some(kicker) = &report.kicker {
        lines.push(format!("Kicker: {}", kicker_text(kicker)));
        if kicker.fault && kicker.faults.is_empty() {
            lines.push("  a fault that the board does not name".into());
        }
        lines.extend(kicker.faults.iter().map(|fault| format!("  {fault}")));
    }
    if let Some(age) = age {
        lines.push(format!("Last report {} ago", timefmt::span(age)));
    }
    lines.join("\n")
}

#[cfg(test)]
mod desk;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ops::Kicker;
    use crate::testing::{Recording, at};
    use base::msg::{Manual, ManualOrder};
    use base::{Angle, Vec2};

    const BLUE: TeamColor = TeamColor::Blue;

    #[test]
    fn the_team_and_the_columns_survive_a_restart_and_no_order_does() {
        let mut state = State { team: TeamColor::Yellow, low_battery: 14.0, ..State::default() };
        state.table.widths = vec![50.0; COLUMNS.len()];
        let mut held = Manual::default();
        let robot = (BLUE, RobotId::from_index(3));
        state.hands.hold(&mut held, robot, Some((Vec2::new(1.0, 2.0), Some(Angle::ZERO))));
        state.hands.put_on_bench(&mut held, robot);
        state.hands.steering = Some((robot, orders::Steering::Keys));
        let mut table = Table::new();
        save(&state, &mut table);
        let doc: toml_edit::DocumentMut = table.to_string().parse().unwrap();
        let mut loaded = load(doc.as_table());
        assert_eq!((loaded.team, loaded.low_battery), (TeamColor::Yellow, 14.0));
        assert_eq!(loaded.table, state.table);
        assert_eq!(loaded.hands.steering, None);
        assert_eq!(*loaded.hands.of(robot), orders::Hand::default());
    }

    #[test]
    fn broken_settings_give_the_defaults() {
        let doc: toml_edit::DocumentMut = "team = \"green\"\nlow_battery = nan\nwidths = 3".parse().unwrap();
        let state = load(doc.as_table());
        assert_eq!((state.team, state.low_battery), (BLUE, DEFAULT_LOW_BATTERY));
    }

    #[test]
    fn a_robot_that_nobody_knows_of_has_no_row() {
        let recording = Recording::demo("robots-listed", 1.0);
        let (index, reader) = (recording.index(), &recording.reader);
        let session = recording.session(&index);
        let ops = ops::read(&session, BLUE, at(0.9));
        let ids = |ops: &TeamOps, world: Option<&World>, held: &Manual| {
            listed(ops, world, BLUE, &Stack::none(&mut held.clone()))
        };
        let nobody = Manual::default();
        assert_eq!(ids(&ops, None, &nobody), 0b11_1111, "they report");
        let empty = TeamOps::default();
        assert!(ids(&empty, None, &nobody) == 0);
        let world = world::read(reader, reader.at(world::stream(reader).unwrap(), at(0.9)).unwrap()).unwrap();
        assert_eq!(ids(&empty, Some(&world), &nobody), 0b11_1111, "vision sees them");
        // One that this window holds although nothing else is heard of it.
        let mut held = Manual { team: BLUE, ..Manual::default() };
        held.orders.insert(RobotId::from_index(9), ManualOrder::Hold);
        assert_eq!(ids(&empty, None, &held), 1 << 9);
        let other = Manual { team: TeamColor::Yellow, ..held };
        assert!(ids(&empty, None, &other) == 0);
        // Or somebody else, by the word of the stack.
        let elsewhere = &[(BLUE, RobotId::from_index(5)), (TeamColor::Yellow, RobotId::from_index(6))];
        let mut held = nobody;
        let stack = Stack { elsewhere, ..Stack::none(&mut held) };
        assert_eq!(listed(&empty, None, BLUE, &stack), 1 << 5);
        let mut remote = TeamOps::default();
        remote.robots[7].owner = Some(Owner::Bench);
        remote.robots[8].owner = Some(Owner::Ai);
        assert_eq!(ids(&remote, None, &nobody), 1 << 7);
    }

    #[test]
    fn a_fault_of_the_kicker_is_spelled_out() {
        let kicker = Kicker {
            state: "charged".into(),
            voltage: Some(219.6),
            fault: true,
            faults: vec!["it does not discharge".into()],
        };
        let report = Feedback { kicker: Some(kicker.clone()), ..Feedback::default() };
        let text = details(&RobotOps::default(), Freshness::Fresh, Some((&report, None)));
        assert!(text.contains("FAULT 220 V") && text.contains("it does not discharge"), "{text}");
        assert_eq!(kicker_text(&Kicker { fault: false, ..kicker }), "charged 220 V");
    }
}
