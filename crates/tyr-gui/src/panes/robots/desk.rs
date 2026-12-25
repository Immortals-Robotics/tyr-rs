//! The pane worked by a pointer and keys, without a window.

use base::Vec2;
use base::msg::control::{Holder, Status};
use base::msg::{Manual, ManualOrder, RobotCommand};
use egui::{Event, Key, Modifiers, PointerButton, Pos2, Rect, pos2, vec2};

use super::orders::{is_on_bench, order_of};
use super::*;
use crate::cfg::Recorded;
use crate::gamepad::{self, Pad, Reading};
use crate::index::Index;
use crate::panes::{Pick, PointOf, Stack, Want};
use crate::sites::SiteFilter;
use crate::testing::{Recording, at};
use crate::transport::Transport;

const THREE: Robot = (TeamColor::Blue, RobotId::from_index(3));
const FOUR: Robot = (TeamColor::Blue, RobotId::from_index(4));
/// The window is wider than the pane, which is on its left.
const PANE: Rect = Rect { min: Pos2::ZERO, max: pos2(700.0, 600.0) };
const OUTSIDE: Pos2 = pos2(900.0, 300.0);

/// A window with only this pane, and a person at it.
struct Desk {
    ctx: egui::Context,
    recording: Recording,
    index: Index,
    transport: Transport,
    state: State,
    config: Recorded,
    held: Manual,
    /// Robots that the stack has as held and this window does not.
    elsewhere: Vec<Robot>,
    /// "Take over" of the top row is clicked in the next frame.
    take_over: bool,
    selected: Option<Robot>,
    pick: Pick,
    live: bool,
    stopped: bool,
    focused: bool,
    gamepad: gamepad::View,
    shown: bool,
    /// Why the recording says that blue 3 halts.
    halted_by: Option<&'static str>,
    /// Blue 4 is neither seen nor heard.
    lost_four: bool,
    /// Every text on the screen and where it is.
    texts: Vec<(String, Rect)>,
}

impl Desk {
    fn new(label: &str) -> Self {
        let recording = Recording::demo(label, 3.0);
        let index = recording.index();
        let mut desk = Self {
            ctx: egui::Context::default(),
            recording,
            index,
            transport: Transport { cursor: at(2.9), ..Transport::default() },
            state: State::default(),
            config: Recorded::default(),
            held: Manual::default(),
            elsewhere: vec![],
            take_over: false,
            selected: Some(THREE),
            pick: Pick::default(),
            live: true,
            stopped: false,
            focused: true,
            gamepad: gamepad::View::default(),
            shown: true,
            halted_by: None,
            lost_four: false,
            texts: vec![],
        };
        // The first frames settle the layout.
        desk.frame(&[]);
        desk.frame(&[]);
        desk
    }

    /// Blue 3 on the bench with its halt released.
    fn on_bench(label: &str) -> Self {
        let mut desk = Self::new(label);
        desk.click("Bench");
        assert_eq!(desk.command(THREE), RobotCommand::HALT);
        desk.click("Release the halt");
        assert_eq!(desk.command(THREE), RobotCommand { halt: false, ..RobotCommand::HALT });
        desk
    }

    fn frame(&mut self, events: &[Event]) {
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1000.0, 600.0))),
            focused: self.focused,
            events: events.to_vec(),
            ..Default::default()
        };
        let mut output = self.ctx.clone().run_ui(input, |ui| {
            let session = self.recording.session(&self.index);
            self.config.update(session.reader, session.serial, self.transport.cursor);
            let mut ops = TeamColor::BOTH.map(|team| ops::read(&session, team, self.transport.cursor));
            ops[THREE.0.index()].robots[THREE.1.index()].halted_by = self.halted_by.map(String::from);
            if self.lost_four {
                ops[1].robots[4] = RobotOps::default();
            }
            let status = Status {
                stop: self.stopped.then_some(base::Timestamp::from_nanos(1)),
                session: base::containers::FixedStr::from_str_truncated("somewhere"),
                ..Status::default()
            };
            let mut cx = Cx {
                session: Some(session),
                stack: Stack {
                    link: None,
                    connected: true,
                    status: Some(status),
                    live: self.live,
                    demo: false,
                    held: &mut self.held,
                    elsewhere: &self.elsewhere,
                    holder: Some(Holder::Gone),
                },
                transport: &mut self.transport,
                ops: &ops,
                config: &self.config,
                selected: &mut self.selected,
                pick: &mut self.pick,
                gamepad: &self.gamepad,
                step_by: &mut None,
                sites: &mut SiteFilter::default(),
                switched: &Default::default(),
                actions: &mut Vec::new(),
                gl: None,
                root: session.dir,
            };
            if std::mem::take(&mut self.take_over) {
                take_over(&mut cx, &mut self.state);
            }
            if self.shown {
                let builder = egui::UiBuilder::new().max_rect(PANE);
                ui.scope_builder(builder, |ui| super::ui(ui, &mut cx, &mut self.state));
            }
            settle(&mut cx, &mut self.state);
        });
        output.textures_delta.clear();
        self.texts.clear();
        for shape in &output.shapes {
            note_texts(&shape.shape, &mut self.texts);
        }
    }

    fn find(&self, text: &str) -> Pos2 {
        let found = self.texts.iter().find(|(shown, _)| shown == text);
        let texts: Vec<_> = self.texts.iter().map(|(text, _)| text).collect();
        found.unwrap_or_else(|| panic!("no {text:?} in {texts:?}")).1.center()
    }

    fn shows(&self, text: &str) -> bool {
        self.texts.iter().any(|(shown, _)| shown.contains(text))
    }

    fn button(&mut self, at: Pos2, pressed: bool) {
        let button = PointerButton::Primary;
        let event = Event::PointerButton { pos: at, button, pressed, modifiers: Modifiers::NONE };
        self.frame(&[Event::PointerMoved(at)]);
        self.frame(&[event]);
    }

    fn click(&mut self, text: &str) {
        let at = self.find(text);
        self.button(at, true);
        self.button(at, false);
        self.frame(&[]);
    }

    fn key(&mut self, key: Key, pressed: bool) {
        let modifiers = Modifiers::NONE;
        self.frame(&[Event::Key { key, physical_key: None, pressed, repeat: false, modifiers }]);
    }

    fn command(&self, robot: Robot) -> RobotCommand {
        match order_of(&self.held, robot) {
            Some(ManualOrder::Bench { command }) => command,
            other => panic!("not on the bench: {other:?}"),
        }
    }

    /// Drives blue 3 ahead with the keys, W staying down.
    fn drive(&mut self) {
        self.click("Drive with keys");
        assert!(self.shows("DRIVING WITH KEYS"));
        self.key(Key::W, true);
        assert_eq!(self.command(THREE).velocity, Vec2::new(500.0, 0.0));
    }

    /// Pushes the left stick of the gamepad ahead, or lets it go.
    fn push(&mut self, pushed: bool) {
        let left = if pushed { Vec2::new(0.0, 1.0) } else { Vec2::ZERO };
        let reading = Reading { left, ..Reading::default() };
        let heard = std::time::Instant::now();
        self.gamepad.pad = Some(Pad { id: 1, name: "made-up pad".into(), reading, heard });
        self.frame(&[]);
    }

    fn is_halted(&mut self) -> bool {
        self.command(THREE) == RobotCommand::HALT && self.state.hands.steering.is_none()
    }
}

fn note_texts(shape: &egui::Shape, out: &mut Vec<(String, Rect)>) {
    match shape {
        egui::Shape::Text(text) => {
            let rect = text.galley.rect.translate(text.pos.to_vec2());
            out.push((text.galley.text().to_string(), rect));
        }
        egui::Shape::Vec(shapes) => shapes.iter().for_each(|shape| note_texts(shape, out)),
        _ => {}
    }
}

#[test]
fn no_robot_is_taken_while_others_are_held_elsewhere() {
    let mut desk = Desk::new("elsewhere");
    // A window that is gone left blue 4. The stack refuses orders for blue 3 alone, and must not
    // be asked: blue 4 is taken over or given back because somebody means it.
    desk.elsewhere = vec![FOUR];
    desk.frame(&[]);
    for button in ["Hold", "Bench"] {
        desk.click(button);
        assert!(desk.held.orders.is_empty(), "{button} took a robot: {:?}", desk.held);
    }
    desk.selected = Some(FOUR);
    desk.frame(&[]);
    assert!(desk.shows("held by hand, but not by this window"));
    desk.click("Hold");
    assert!(desk.held.orders.is_empty(), "blue 4 was taken alone: {:?}", desk.held);

    // Taken over, it stands still, and the stack has heard of it from this window. Where it
    // is, is looked up then: the pane may be hidden, and have seen it long ago.
    desk.shown = false;
    let world = desk.state.world.take().unwrap();
    desk.state.world_from = None;
    desk.take_over = true;
    desk.frame(&[]);
    desk.shown = true;
    let seen = world.robots.iter().find(|at| (at.team, at.id) == FOUR).unwrap();
    assert_eq!(desk.state.hands.of(FOUR).draft.target, Some(seen.position.round()));
    assert_eq!(desk.held.orders.mask(), 1 << 4);
    assert_eq!(order_of(&desk.held, FOUR), Some(ManualOrder::Hold));
    desk.elsewhere.clear();
    desk.selected = Some(THREE);
    desk.frame(&[]);
    desk.click("Hold");
    assert_eq!(desk.held.orders.mask(), 1 << 3 | 1 << 4, "now another robot is taken beside it");
}

#[test]
fn keys_drive_only_after_they_were_switched_on_and_only_while_they_are_down() {
    let mut desk = Desk::on_bench("desk-keys");
    desk.key(Key::W, true);
    assert_eq!(desk.command(THREE).velocity, Vec2::ZERO);
    desk.key(Key::W, false);
    desk.drive();
    desk.frame(&[]);
    assert_eq!(desk.command(THREE).velocity, Vec2::new(500.0, 0.0), "it goes on while the key is down");
    desk.key(Key::W, false);
    let still = desk.command(THREE);
    assert_eq!((still.halt, still.velocity), (false, Vec2::ZERO));
}

#[test]
fn a_gamepad_drives_only_where_it_was_switched_on_and_lifts_no_halt_or_stop() {
    let mut desk = Desk::new("desk-gamepad");
    desk.push(true);
    desk.click("Bench");
    desk.click("Release the halt");
    desk.push(true);
    assert_eq!(desk.command(THREE).velocity, Vec2::ZERO, "it was not switched on");
    desk.click("Drive with gamepad");
    assert!(desk.shows("DRIVING WITH GAMEPAD") && desk.shows("Let go of the gamepad once"));
    assert_eq!(desk.command(THREE).velocity, Vec2::ZERO, "the stick was pushed all along");
    let ahead = Vec2::new(500.0, 0.0);
    desk.push(false);
    desk.push(true);
    assert_eq!(desk.command(THREE).velocity, ahead);
    // Nothing is typed on it, so a click elsewhere takes nothing away.
    desk.button(OUTSIDE, true);
    desk.button(OUTSIDE, false);
    assert_eq!(desk.command(THREE).velocity, ahead);
    // The Drive button and its numbers win for as long as it is down.
    let drive = desk.find("Drive");
    desk.button(drive, true);
    assert_eq!(desk.command(THREE).velocity, Vec2::new(300.0, 0.0));
    desk.button(drive, false);
    assert_eq!(desk.command(THREE).velocity, ahead);

    // The halt of the bench, and the emergency stop with its re-arm.
    desk.click("HALT");
    for pushed in [true, false, true] {
        desk.push(pushed);
        assert!(desk.is_halted());
    }
    desk.click("Release the halt");
    desk.click("Drive with gamepad");
    desk.push(false);
    desk.push(true);
    assert_eq!(desk.command(THREE).velocity, ahead);
    desk.stopped = true;
    desk.frame(&[]);
    desk.stopped = false;
    for pushed in [true, false, true] {
        desk.push(pushed);
        assert!(desk.is_halted(), "no stick undoes a stop, nor drives on after it was lifted");
    }

    // Unplugged while it drives.
    desk.click("Release the halt");
    desk.click("Drive with gamepad");
    desk.push(false);
    desk.push(true);
    assert_eq!(desk.command(THREE).velocity, ahead);
    desk.gamepad.pad = None;
    desk.frame(&[]);
    assert_eq!(desk.command(THREE).velocity, Vec2::ZERO);
    desk.frame(&[]);
    assert!(desk.shows("was disconnected"));
    desk.push(false);
    desk.click("Drive with gamepad");
    desk.click("DRIVING WITH GAMEPAD");
    assert!(!desk.shows("was disconnected") && desk.state.hands.steering.is_none());
}

#[test]
fn turning_away_in_any_way_stops_a_driven_robot() {
    // A window without the focus: egui hears no key any more, and no release either.
    let mut desk = Desk::on_bench("desk-focus");
    desk.drive();
    desk.focused = false;
    desk.frame(&[]);
    assert!(desk.is_halted());
    desk.focused = true;
    desk.frame(&[]);
    assert!(desk.is_halted(), "it does not start again by itself");

    let mut desk = Desk::on_bench("desk-hidden");
    desk.drive();
    desk.shown = false;
    desk.frame(&[]);
    assert!(desk.is_halted());

    let mut desk = Desk::on_bench("desk-paused");
    desk.drive();
    desk.live = false;
    desk.frame(&[]);
    assert!(desk.is_halted());

    let mut desk = Desk::on_bench("desk-stop");
    desk.drive();
    desk.stopped = true;
    desk.frame(&[]);
    assert!(desk.is_halted());
    desk.stopped = false;
    desk.frame(&[]);
    assert!(desk.is_halted(), "a re-arm does not drive it on");

    let mut desk = Desk::on_bench("desk-other");
    desk.drive();
    desk.selected = Some(FOUR);
    desk.frame(&[]);
    assert!(desk.is_halted());
    assert_eq!(order_of(&desk.held, FOUR), None);
}

#[test]
fn a_click_elsewhere_takes_the_keys_away() {
    let mut desk = Desk::on_bench("desk-click");
    desk.drive();
    desk.button(OUTSIDE, true);
    assert_eq!(desk.command(THREE).velocity, Vec2::ZERO);
    assert_eq!(desk.state.hands.steering, None);
    desk.button(OUTSIDE, false);
    desk.frame(&[]);
    assert_eq!(desk.command(THREE).velocity, Vec2::ZERO, "the key is still down");
}

#[test]
fn drive_and_kick_act_only_while_the_button_is_down() {
    let mut desk = Desk::on_bench("desk-hold");
    let drive = desk.find("Drive");
    desk.button(drive, true);
    assert_eq!(desk.command(THREE).velocity, Vec2::new(300.0, 0.0));
    desk.button(drive, false);
    assert_eq!(desk.command(THREE).velocity, Vec2::ZERO);

    let kick = desk.find("Kick");
    desk.button(kick, true);
    assert_eq!(desk.command(THREE).kick, base::msg::Kick::Flat { speed: 3000.0 });
    // A note comes and goes while it is held down: it stays this button in this place.
    let command = desk.command(THREE);
    let place = desk.find("Kick");
    for halted_by in [Some("Referee"), None] {
        desk.halted_by = halted_by;
        desk.frame(&[]);
        assert_eq!(desk.shows("does not move"), halted_by.is_some());
        assert_eq!((desk.command(THREE), desk.find("Kick")), (command, place));
    }
    desk.button(kick, false);
    assert_eq!(desk.command(THREE).kick, base::msg::Kick::None);
}

#[test]
fn drive_and_kick_go_on_for_as_long_as_the_button_is_down() {
    let mut desk = Desk::on_bench("desk-long-hold");
    // Two seconds, far more than a click, and then a hand that is not still.
    let hold = |desk: &mut Desk, name: &str| {
        let at = desk.find(name);
        desk.button(at, true);
        let command = desk.command(THREE);
        assert_ne!(command, RobotCommand { halt: false, ..RobotCommand::HALT }, "{name}");
        for frame in 0..120 {
            desk.frame(&[]);
            assert_eq!(desk.command(THREE), command, "{name}, frame {frame}");
        }
        for moved in 1..20 {
            desk.frame(&[Event::PointerMoved(at + vec2(moved as f32, 0.0))]);
            assert_eq!(desk.command(THREE), command, "{name}, moved by {moved}");
        }
        desk.button(at, false);
        assert_eq!(desk.command(THREE), RobotCommand { halt: false, ..RobotCommand::HALT }, "{name}");
    };
    hold(&mut desk, "Drive");
    hold(&mut desk, "Kick");
}

#[test]
fn a_robot_is_held_sent_somewhere_and_given_back() {
    let mut desk = Desk::new("desk-hold-order");
    assert!(desk.held.orders.is_empty());
    desk.click("Hold");
    assert_eq!(order_of(&desk.held, THREE), Some(ManualOrder::Hold));

    // The answer of the field changes what is edited and not yet what the robot does.
    desk.state.hands.of(THREE).draft.kind = orders::Kind::GoTo;
    desk.frame(&[]);
    desk.click("Pick on the field");
    let want = Want { robot: THREE, what: PointOf::Target };
    assert_eq!(desk.pick.want, Some(want));
    let point = Vec2::new(1234.0, -567.0);
    desk.pick = Pick { want: None, got: Some((want, point)) };
    desk.frame(&[]);
    assert_eq!(order_of(&desk.held, THREE), Some(ManualOrder::Hold));
    assert!(desk.shows("not sent yet"));
    desk.click("Send");
    let sent = order_of(&desk.held, THREE);
    assert!(matches!(sent, Some(ManualOrder::GoTo { target, .. }) if target == point), "{sent:?}");

    desk.click("Give back to the AI");
    assert!(desk.held.orders.is_empty());
}

#[test]
fn a_click_that_closes_a_list_does_nothing_else() {
    let mut desk = Desk::new("desk-list");
    desk.click("Hold");
    let give_back = desk.find("Give back to the AI");
    desk.click("Hold still");
    desk.button(give_back, true);
    desk.button(give_back, false);
    assert!(order_of(&desk.held, THREE).is_some(), "the list was closed and the robot let go");
    desk.frame(&[]);
    desk.click("Give back to the AI");
    assert!(desk.held.orders.is_empty());
}

#[test]
fn nothing_can_be_done_in_a_view_that_is_not_live() {
    let mut desk = Desk::new("desk-replay");
    desk.live = false;
    desk.frame(&[]);
    assert!(desk.shows("The screen shows a recording"));
    desk.click("Hold");
    desk.click("Bench");
    assert!(desk.held.orders.is_empty() && !is_on_bench(&desk.held, THREE));
}

#[test]
fn a_question_for_the_field_ends_when_its_answer_would_be_of_no_use() {
    let want = Want { robot: THREE, what: PointOf::Aim };
    let asked = |label: &str, change: fn(&mut Desk)| {
        let mut desk = Desk::new(label);
        desk.click("Hold");
        desk.pick.want = Some(want);
        change(&mut desk);
        desk.frame(&[]);
        desk.pick.want
    };
    assert_eq!(asked("desk-pick", |_| {}), Some(want));
    assert_eq!(asked("desk-pick-back", |desk| desk.held.orders.clear()), None);
    assert_eq!(asked("desk-pick-paused", |desk| desk.live = false), None);
    assert_eq!(asked("desk-pick-hidden", |desk| desk.shown = false), None);
}

#[test]
fn a_robot_that_disappears_in_a_live_view_leaves_everything_in_its_place() {
    let mut desk = Desk::new("desk-lost");
    let places = (desk.find("5"), desk.find("Hold"));
    desk.lost_four = true;
    // The world frame has all robots; one without them stands for vision that lost it.
    desk.transport.cursor = at(20.0);
    desk.frame(&[]);
    assert!(desk.shows("not seen and not heard"));
    assert_eq!((desk.find("5"), desk.find("Hold")), places);
    // In a recording that is looked through, only what is there has a row.
    desk.live = false;
    desk.frame(&[]);
    assert!(!desk.shows("not seen and not heard"));
}

#[test]
fn a_robot_that_nothing_is_known_of_can_be_put_on_the_bench() {
    let mut desk = Desk::new("desk-blind");
    desk.click("any id");
    desk.click("12");
    let twelve = (TeamColor::Blue, RobotId::from_index(12));
    assert_eq!(desk.selected, Some(twelve));
    assert!(desk.shows("not seen and not heard"));
    desk.click("Bench");
    assert_eq!(desk.command(twelve), RobotCommand::HALT);
}

#[test]
fn a_click_on_a_row_chooses_its_robot_and_the_other_team_none() {
    let mut desk = Desk::new("desk-choose");
    desk.selected = None;
    desk.frame(&[]);
    desk.click("4");
    assert_eq!(desk.selected, Some(FOUR));
    desk.click("yellow");
    assert_eq!((desk.selected, desk.state.team), (None, TeamColor::Yellow));
    desk.selected = Some(THREE);
    desk.frame(&[]);
    assert_eq!(desk.state.team, TeamColor::Blue, "the pane follows a click on the field");
}
