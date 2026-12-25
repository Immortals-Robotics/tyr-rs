//! The controls of the chosen robot: taking it over, orders by hand, the bench, and the
//! override of the referee's halt. What they do is in [`super::orders`].

use std::time::Instant;

use base::containers::FixedStr;
use base::msg::ManualOrder;
use base::msg::control::{Holder, Request};
use base::{Angle, Vec2};
use egui::{Button, Color32, ComboBox, DragValue, Id, Key, Rect, RichText, Sense, Ui, UiBuilder};

use super::orders::{self, Bench, Draft, Input, KickDraft, KickKind, Kind, MAX_KICK, Steer, Steering};
use super::{BENCH, HAND, State};
use crate::gamepad;
use crate::ops;
use crate::panes::{Action, Cx, Pane, PointOf, Robot, Want};
use crate::widgets::team_color;

/// Points of an order, mm per axis. A field of division A with its surroundings is well
/// inside.
const POINT: std::ops::RangeInclusive<f32> = -10_000.0..=10_000.0;
/// What the bench can drive with, mm/s per axis.
const SPEED: f32 = 3000.0;
/// How far ahead of its heading a robot on the bench can be told to face, degrees.
const TURN: f32 = 90.0;

/// The path of the switch that lets held robots move during a halt.
pub const IGNORES_HALT: &str = "shell.safety.manual_ignores_halt";

/// `pane` is where the whole pane is on the screen.
pub(super) fn ui(ui: &mut Ui, cx: &mut Cx<'_>, state: &mut State, pane: Rect) {
    let off = cx.why_not_live();
    let closes_list = closes_list(ui);
    if let Some(robot) = *cx.selected {
        state.hands.sync(cx.stack.held, robot);
        answer(cx, state, robot);
        ownership(ui, cx, state, robot, off, closes_list);
        match orders::order_of(cx.stack.held, robot) {
            None => {}
            Some(ManualOrder::Bench { .. }) => bench(ui, cx, state, robot, pane, off),
            Some(order) => order_editor(ui, cx, state, robot, order, off),
        }
    } else {
        ui.weak("Click a robot in the table or on the field to control it.");
        if let Some(why) = off {
            ui.weak(why);
        }
    }
}

/// A click that closes a list also reaches what is under the pointer. It must not be taken for
/// one that hands over a robot or overrides the referee. To be asked before any list is shown.
fn closes_list(ui: &Ui) -> bool {
    egui::Popup::is_any_open(ui.ctx())
}

/// A row of controls of one robot. Its widgets keep their ids when rows above it come and go
/// or another robot is chosen. Otherwise a mouse button that is held down on one of them would
/// count for whichever widget takes its place, and that may be one that kicks.
fn row(ui: &mut Ui, robot: Robot, name: &str, add: impl FnOnce(&mut Ui)) {
    let builder = UiBuilder::new().scope_id(Id::unique(("robot controls", name, robot)));
    ui.scope_builder(builder, |ui| ui.horizontal_wrapped(add));
}

/// Takes the point that was clicked on the field into the order being edited.
fn answer(cx: &mut Cx<'_>, state: &mut State, robot: Robot) {
    let Some((want, point)) = cx.pick.got.take() else { return };
    if want.robot != robot {
        return;
    }
    let draft = &mut state.hands.of(robot).draft;
    match want.what {
        PointOf::Target => draft.target = Some(point),
        PointOf::Facing => draft.facing_point = Some(point),
        PointOf::Aim => draft.aim = Some(point),
    }
}

/// Who has the robot, the buttons that change it, and why a held robot does not move.
fn ownership(
    ui: &mut Ui,
    cx: &mut Cx<'_>,
    state: &mut State,
    robot: Robot,
    off: Option<&str>,
    closes_list: bool,
) {
    let (team, id) = robot;
    let held = orders::order_of(cx.stack.held, robot);
    let on_bench = orders::is_on_bench(cx.stack.held, robot);
    row(ui, robot, "who", |ui| {
        ui.label(RichText::new(format!("{team} {id}")).color(team_color(team)).strong());
        // Taking a robot of the other team would give those that are held back to the AI
        // without a word.
        let other = orders::other_team_held(cx.stack.held, team).map(|other| {
            format!(
                "Give the {other} robots back first: the stack takes orders by hand for one team at a time."
            )
        });
        let button =
            |ui: &mut Ui, on: bool, text: &str, color: Color32, hint: &str, why_not: Option<&str>| {
                let text = if on { RichText::new(text).color(color).strong() } else { RichText::new(text) };
                let response =
                    ui.add_enabled(why_not.is_none(), Button::new(text).selected(on)).on_hover_text(hint);
                response.on_disabled_hover_text(why_not.unwrap_or_default()).clicked() && !closes_list
            };
        // And whoever is held elsewhere comes first.
        let elsewhere = (!cx.stack.elsewhere.is_empty()).then(|| {
            let robots = crate::controls::names(cx.stack.elsewhere.iter().copied());
            if cx.stack.holder == Some(Holder::Other) {
                format!(
                    "Another window commands {robots} by hand. No robot can be taken here until it gives \
                     them back, is closed or stops answering."
                )
            } else {
                format!(
                    "Held by hand, and not by this window: {robots}. Take them over or give them back \
                     first, in the top row."
                )
            }
        });
        let take = off.or(other.as_deref()).or(elsewhere.as_deref());
        let hint = "Take it from the AI. It stands still until it gets an order.";
        if button(ui, held.is_some() && !on_bench, "Hold", HAND, hint, take) && (held.is_none() || on_bench) {
            state.hands.hold(cx.stack.held, robot, super::pose(state.world.as_ref(), robot));
        }
        let hint = "Command it directly, without the AI and without vision. It starts halted.";
        if button(ui, on_bench, "Bench", BENCH, hint, take) && !on_bench {
            state.hands.put_on_bench(cx.stack.held, robot);
        }
        if held.is_some() && button(ui, false, "Give back to the AI", HAND, "The AI commands it again", off) {
            state.hands.give_back(cx.stack.held, robot);
        }
        // On this line and cut to it, so that the buttons below stay where they are.
        let recorded = &cx.ops[team.index()].robots[id.index()];
        let halted = recorded.halted_by.as_ref().filter(|_| held.is_some());
        let held_elsewhere = held.is_none() && cx.stack.elsewhere.contains(&robot);
        let note = match (off, halted) {
            (Some(why), _) => RichText::new(why).color(ui.visuals().warn_fg_color),
            (None, Some(cause)) => RichText::new(format!("does not move: {}", ops::halt_reason(cause)))
                .color(ui.visuals().error_fg_color),
            (None, None) if held_elsewhere => {
                let why = if cx.stack.holder == Some(Holder::Other) {
                    "another window commands it by hand"
                } else {
                    "held by hand, but not by this window: Take over, in the top row"
                };
                RichText::new(why).color(ui.visuals().warn_fg_color)
            }
            (None, None) => return,
        };
        ui.add(egui::Label::new(note).truncate());
    });
}

fn order_editor(
    ui: &mut Ui,
    cx: &mut Cx<'_>,
    state: &mut State,
    robot: Robot,
    order: ManualOrder,
    off: Option<&str>,
) {
    let draft = &mut state.hands.of(robot).draft;
    let mut want = None;
    let mut send = false;
    ui.add_enabled_ui(off.is_none(), |ui| {
        row(ui, robot, "order", |ui| {
            ComboBox::from_id_salt("kind").selected_text(draft.kind.name()).height(400.0).show_ui(ui, |ui| {
                for kind in Kind::ALL {
                    ui.selectable_value(&mut draft.kind, kind, kind.name()).on_hover_text(kind.hint());
                }
            });
            let built = draft.order();
            let new = built.is_ok_and(|built| built != order);
            let button = Button::new(RichText::new("Send").strong());
            let button = if new { button.fill(HAND.gamma_multiply(0.45)) } else { button };
            let response = ui.add_enabled(new, button).on_hover_text("The robot does this from now on");
            send = response.clicked();
            match built {
                Err(missing) => _ = ui.colored_label(ui.visuals().warn_fg_color, missing),
                Ok(_) if new => _ = ui.colored_label(HAND, "not sent yet"),
                Ok(_) => _ = ui.weak("sent"),
            }
        });
        if draft.kind.has_target() {
            row(ui, robot, "target", |ui| {
                ui.label("Target");
                point_edit(ui, &mut draft.target);
                pick_button(ui, cx, robot, PointOf::Target, &mut want);
            });
        }
        if draft.kind == Kind::GoTo {
            facing(ui, cx, draft, robot, &mut want);
        }
        if draft.kind.has_kick() {
            row(ui, robot, "aim", |ui| {
                ui.label("Aim at");
                ui.selectable_value(&mut draft.aim_at_point, false, "open goal")
                    .on_hover_text("The widest gap in the opponent's goal");
                ui.selectable_value(&mut draft.aim_at_point, true, "point");
                if draft.aim_at_point {
                    point_edit(ui, &mut draft.aim);
                    pick_button(ui, cx, robot, PointOf::Aim, &mut want);
                }
            });
            row(ui, robot, "kick", |ui| {
                ui.label("Kick");
                ui.selectable_value(&mut draft.kick.kind, KickKind::None, "none");
                kick_edit(ui, &mut draft.kick);
            });
        }
    });
    if send {
        state.hands.send(cx.stack.held, robot);
    }
    if let Some(what) = want {
        let want = Want { robot, what };
        // The same button takes the question back.
        cx.pick.want = if cx.pick.want == Some(want) { None } else { Some(want) };
        cx.actions.push(Action::Focus(Pane::Field));
    }
    if off.is_none() && matches!(order, ManualOrder::GoTo { .. }) {
        ui.weak("A right click on the field sends it there at once. Shift and a right click opens the menu.");
    }
}

fn facing(ui: &mut Ui, cx: &Cx<'_>, draft: &mut Draft, robot: Robot, want: &mut Option<PointOf>) {
    row(ui, robot, "facing", |ui| {
        ui.label("Face");
        ui.selectable_value(&mut draft.face_a_point, false, "direction");
        ui.selectable_value(&mut draft.face_a_point, true, "point");
        if draft.face_a_point {
            point_edit(ui, &mut draft.facing_point);
            pick_button(ui, cx, robot, PointOf::Facing, want);
        } else {
            let mut degrees = draft.facing.deg();
            let edit = DragValue::new(&mut degrees).range(-180.0..=180.0).suffix(" deg").max_decimals(1);
            // Only when it was changed: through degrees and back is not exactly the same.
            if ui.add(edit).on_hover_text("0 is towards +x, 90 towards +y").changed() {
                draft.facing = Angle::from_deg(degrees);
            }
        }
    });
}

fn point_edit(ui: &mut Ui, point: &mut Option<Vec2>) {
    let Some(point) = point else {
        if ui.button("set").on_hover_text("Start from the centre of the field").clicked() {
            *point = Some(Vec2::ZERO);
        }
        return;
    };
    for (name, number) in [("x ", &mut point.x), ("y ", &mut point.y)] {
        let edit = DragValue::new(number).range(POINT).speed(5.0).max_decimals(0);
        ui.add(edit.prefix(name).suffix(" mm"));
    }
}

fn pick_button(ui: &mut Ui, cx: &Cx<'_>, robot: Robot, what: PointOf, want: &mut Option<PointOf>) {
    let waits = cx.pick.want == Some(Want { robot, what });
    let text = if waits { "Click on the field..." } else { "Pick on the field" };
    if ui.add(Button::new(text).selected(waits)).clicked() {
        *want = Some(what);
    }
}

/// Flat or chipped, and how far.
fn kick_edit(ui: &mut Ui, kick: &mut KickDraft) {
    ui.selectable_value(&mut kick.kind, KickKind::Flat, "flat");
    ui.selectable_value(&mut kick.kind, KickKind::Chip, "chip");
    match kick.kind {
        KickKind::None => {}
        KickKind::Flat => {
            let speed = DragValue::new(&mut kick.speed).range(0.0..=MAX_KICK).speed(20.0).max_decimals(0);
            ui.add(speed.suffix(" mm/s")).on_hover_text("The league allows 6500 mm/s");
        }
        KickKind::Chip => {
            let far = DragValue::new(&mut kick.distance).range(0.0..=6000.0).speed(20.0).max_decimals(0);
            ui.add(far.suffix(" mm")).on_hover_text("Where the ball first touches the ground");
        }
    }
}

fn bench(ui: &mut Ui, cx: &mut Cx<'_>, state: &mut State, robot: Robot, pane: Rect, off: Option<&str>) {
    let stopped =
        cx.stack.status.is_some_and(|status| status.stop.is_some()) || cx.ops[robot.0.index()].stop.is_some();
    let focused = ui.input(|input| input.focused);
    // Without all of these the robot is not tended, and so halted at the end of the frame.
    let tended = off.is_none() && focused && !stopped;
    let steering = state.hands.steering.filter(|(steered, _)| tended && *steered == robot);
    let mut steering = steering.map(|(_, by)| by);
    let lost = state.hands.gamepad_lost.filter(|(lost, _)| *lost == robot).map(|(_, why)| why);
    let mut input = Input::default();
    let mut kick = false;

    let frame = egui::Frame::new()
        .fill(BENCH.gamma_multiply(0.10))
        .stroke(egui::Stroke::new(1.0, BENCH))
        .corner_radius(4.0)
        .inner_margin(6.0);
    frame.show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.add_enabled_ui(tended, |ui| {
            let controls = &mut state.hands.of(robot).bench;
            row(ui, robot, "bench", |ui| {
                ui.label(RichText::new("BENCH").color(BENCH).strong())
                    .on_hover_text("These commands go to the robot as they are: the AI does not check them");
                halt_buttons(ui, controls);
                if stopped {
                    ui.colored_label(ui.visuals().error_fg_color, "The emergency stop is set.");
                } else if !focused {
                    ui.colored_label(ui.visuals().warn_fg_color, "This window does not have the focus.");
                }
            });
            ui.add_enabled_ui(!controls.halt, |ui| {
                drive_row(ui, robot, controls, &mut input);
                steer_row(ui, robot, controls, &mut steering, cx.gamepad, lost);
                row(ui, robot, "bench kick", |ui| {
                    kick = hold_button(ui, "Kick", "Kicks when the ball is there, while this is held down");
                    kick_edit(ui, &mut controls.kick);
                    ui.separator();
                    ui.checkbox(&mut controls.dribble, "Dribble");
                    let speed = DragValue::new(&mut controls.dribbler.speed).range(-10_000.0..=10_000.0);
                    ui.add(speed.speed(20.0).max_decimals(0).suffix(" mm/s"))
                        .on_hover_text("Of the bar's surface. Positive pulls the ball in");
                    let force = DragValue::new(&mut controls.dribbler.force).range(0.0..=20.0).speed(0.05);
                    ui.add(force.max_decimals(1).suffix(" N"));
                });
            });
            if controls.halt {
                steering = None;
            }
        });
    });

    if !tended {
        return;
    }
    if steering == Some(Steering::Keys) && left_the_pane(ui, pane) {
        steering = None;
    }
    if steering.is_some() {
        state.hands.gamepad_lost = None;
    }
    state.hands.steering = steering.map(|by| (robot, by));
    match steering {
        None => {}
        Some(Steering::Keys) => input.steer = keys_down(ui),
        Some(Steering::Gamepad { .. }) => {
            let drive = input.drive;
            input = state.hands.read_gamepad(robot, cx.gamepad.pad.as_ref(), Instant::now());
            input.drive = drive;
        }
    }
    if kick {
        input.kick = state.hands.of(robot).bench.kick.kick();
    }
    state.hands.tend(cx.stack.held, robot, input);
}

/// The halt and its release, each at its own place whichever of them can be used. A second
/// click that follows the first too fast finds the same button, which does nothing then.
fn halt_buttons(ui: &mut Ui, controls: &mut Bench) {
    let halt = Button::new(RichText::new("HALT").strong()).fill(BENCH.gamma_multiply(0.6));
    if ui.add_enabled(!controls.halt, halt).on_disabled_hover_text("It is halted").clicked() {
        controls.stop();
    }
    let release = ui.add_enabled(controls.halt, Button::new("Release the halt")).on_hover_text(
        "Lets the controls below move it. It halts again when another robot is chosen, the pane is \
         hidden, the view is not live or the window loses the focus.",
    );
    if release.clicked() {
        controls.release();
    }
    ui.add_enabled(controls.halt, egui::Checkbox::new(&mut controls.discharge, "Discharge the kicker"))
        .on_hover_text("Also empties the kicker's capacitors, while the robot is halted");
}

fn drive_row(ui: &mut Ui, robot: Robot, controls: &mut Bench, input: &mut Input) {
    row(ui, robot, "bench drive", |ui| {
        input.drive = hold_button(ui, "Drive", "Drives with these numbers while this is held down");
        for (name, number) in [("forward ", &mut controls.forward), ("left ", &mut controls.left)] {
            let edit = DragValue::new(number).range(-SPEED..=SPEED).speed(5.0).max_decimals(0);
            ui.add(edit.prefix(name).suffix(" mm/s"));
        }
        let turn = DragValue::new(&mut controls.turn).range(-TURN..=TURN).speed(0.5).max_decimals(0);
        ui.add(turn.prefix("turn ").suffix(" deg"))
            .on_hover_text("How far to the left of its heading it is told to face. It turns all the while");
    });
}

/// What steers the robot, and how fast. Every part keeps its width whatever it says, because the
/// one that is clicked must not push another one under the pointer.
fn steer_row(
    ui: &mut Ui,
    robot: Robot,
    controls: &mut Bench,
    steering: &mut Option<Steering>,
    gamepad: &gamepad::View,
    lost: Option<&str>,
) {
    row(ui, robot, "bench steer", |ui| {
        let button = |on: bool, text: &str| {
            let button = Button::new(RichText::new(text).strong()).selected(on);
            let button = if on { button.fill(BENCH.gamma_multiply(0.6)) } else { button };
            button.min_size(egui::vec2(140.0, 0.0))
        };
        let on = *steering == Some(Steering::Keys);
        let hint = "W S forward and back, A D left and right, Q E turn. Without a key it stands. \
                    A click outside this pane ends it.";
        let text = if on { "DRIVING WITH KEYS" } else { "Drive with keys" };
        if ui.add(button(on, text)).on_hover_text(hint).clicked() {
            *steering = (!on).then_some(Steering::Keys);
        }

        let on = matches!(steering, Some(Steering::Gamepad { .. }));
        let pad = gamepad.pad.as_ref();
        let hint = format!(
            "{}: the left stick drives and the right one turns. The lower one of the four buttons kicks \
             flat and the right one chips, while it is held down. The triggers dribble. Start is the \
             emergency stop, also when this is off. Try it before you count on it: on an uncommon \
             gamepad it can be another button.",
            pad.map_or("", |pad| &pad.name)
        );
        let why_not = if gamepad.problem.is_empty() { "No gamepad is connected" } else { &gamepad.problem };
        let text = if on { "DRIVING WITH GAMEPAD" } else { "Drive with gamepad" };
        let response = ui.add_enabled(pad.is_some(), button(on, text).min_size(egui::vec2(170.0, 0.0)));
        if response.on_hover_text(hint).on_disabled_hover_text(why_not).clicked() {
            *steering = pad.filter(|_| !on).map(|pad| Steering::Gamepad { id: pad.id, ready: false });
        }

        let speed = egui::Slider::new(&mut controls.steer_speed, 0.0..=SPEED).max_decimals(0);
        ui.add(speed.suffix(" mm/s")).on_hover_text("With a key, or a stick pushed all the way");
        let turn = DragValue::new(&mut controls.steer_turn).range(0.0..=TURN).speed(0.5).max_decimals(0);
        ui.add(turn.prefix("turn ").suffix(" deg"));
    });
    // A line that is always there and never longer than one, so that the rows below stay where
    // they are.
    row(ui, robot, "bench steer note", |ui| {
        let waits = matches!(steering, Some(Steering::Gamepad { ready: false, .. }));
        let note = match (*steering, lost) {
            _ if waits => {
                RichText::new("Let go of the gamepad once, then it drives.").color(ui.visuals().warn_fg_color)
            }
            (None, Some(lost)) => RichText::new(lost).color(ui.visuals().warn_fg_color),
            (Some(Steering::Gamepad { .. }), _) => RichText::new(
                "The lower button kicks, the right one chips, the triggers dribble. Start stops all.",
            )
            .weak(),
            _ => RichText::new("Keys: W A S D and Q E").weak(),
        };
        ui.add(egui::Label::new(note).truncate());
    });
}

/// A button that does something for as long as it is held down with the left mouse button.
fn hold_button(ui: &mut Ui, text: &str, hint: &str) -> bool {
    // A widget that senses clicks alone loses the press once it is too long, or has moved too far,
    // to be a click.
    let button = Button::new(RichText::new(text).strong()).sense(Sense::click_and_drag());
    let response = ui.add(button).on_hover_text(hint);
    response.is_pointer_button_down_on() && ui.input(|input| input.pointer.primary_down())
}

/// Whether the person turned to something else in this frame: a click outside the pane, or a
/// widget that takes the keys.
fn left_the_pane(ui: &Ui, pane: Rect) -> bool {
    let elsewhere = ui.input(|input| {
        let at = input.pointer.interact_pos();
        input.pointer.any_pressed() && !at.is_some_and(|at| pane.contains(at))
    });
    elsewhere || ui.egui_wants_keyboard_input()
}

fn keys_down(ui: &Ui) -> Steer {
    ui.input(|input| {
        // With one of these a key is a shortcut and not a direction.
        if input.modifiers.ctrl || input.modifiers.alt || input.modifiers.command {
            return Steer::default();
        }
        // Two opposite keys cancel out.
        let axis = |plus, minus| f32::from(i8::from(input.key_down(plus)) - i8::from(input.key_down(minus)));
        Steer { ahead: axis(Key::W, Key::S), left: axis(Key::A, Key::D), turn: axis(Key::Q, Key::E) }
    })
}

/// The switch that lets robots held by hand move while the referee says halt. It is a value
/// of the stack's config, shown as it is recorded. It has a place that never changes: below the
/// controls it would slide under a pointer that is about to press one of them.
pub(super) fn halt_override(ui: &mut Ui, cx: &Cx<'_>) {
    let (off, closes_list) = (cx.why_not_live(), closes_list(ui));
    let config = cx.config;
    let Some(index) = config.entries.iter().position(|entry| entry.path == IGNORES_HALT) else { return };
    let recorded = config.values.get(index).and_then(Option::as_ref);
    let Some(on) = recorded.and_then(|value| value.value.as_bool()) else { return };
    let text = RichText::new("Robots held by hand ignore the referee's HALT (lab only)");
    let text = if on { text.color(ui.visuals().error_fg_color).strong() } else { text };
    let mut wanted = on;
    let response = ui.add_enabled(off.is_none(), egui::Checkbox::new(&mut wanted, text));
    let hint = "For both teams, and also for a referee that is not heard. Never in a match.";
    let response = response.on_hover_text(hint).on_disabled_hover_text(off.unwrap_or_default());
    if response.changed() && !closes_list {
        cx.stack.send(Request::ConfigSet {
            path: FixedStr::from_str_truncated(IGNORES_HALT),
            value: FixedStr::from_str_truncated(if wanted { "true" } else { "false" }),
        });
    }
}
