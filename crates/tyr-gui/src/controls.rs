//! What the window always shows of the running stack: whether there is one, the emergency
//! stop, the switch of each team's AI, the robots held by hand, and what the stack refused.
//!
//! These are in the bar at the top and the row at the bottom, and not in a pane, because they
//! must be in reach whatever the dock shows. The stop in particular acts on the stack that is
//! running now, also while the screen shows an old recording. Nothing here appears or goes in
//! a way that moves another control: a click that was aimed at one thing must not land on
//! another. The button that lifts the stop has a place where nothing else ever is, and does
//! nothing for the first moment after a stop came up.
//!
//! The stop is taken whenever there is a link, connected or not: a stack that does not answer
//! may only hang, and the link still gets a stop to it.

use std::time::{Duration, Instant};

use base::msg::control::{Holder, Request};
use base::{TeamColor, Timestamp};
use egui::{Button, Color32, Key, Modifiers, RichText, Ui};

use crate::link::{Refusal, STOP_KEPT};
use crate::panes::{Robot, Stack};
use crate::theme;
use crate::widgets::{icons, team_color};

/// How long a notice stays on the screen unless it is closed before.
const NOTICE_TIME: Duration = Duration::from_secs(12);
/// More than this many at once are of no use; the oldest go.
const MOST_NOTICES: usize = 4;
/// For this long after a stop came on the screen it cannot be lifted. A click that was on
/// its way when the stop was set, by another key or another window, lifts nothing.
const REARM_AFTER: Duration = Duration::from_secs(1);
/// The part of the row that is the stop's alone. It depends on the width of the window and on
/// nothing else, so that what follows it stays where it is.
fn stop_width(window: f32) -> f32 {
    (window * 0.4).clamp(250.0, 420.0)
}
/// The place of Re-arm at its end.
const REARM_WIDTH: f32 = 64.0;
/// What the names of the held robots leave for a problem that is shown after them, if they have
/// more than `ENOUGH`.
const PROBLEM_WIDTH: f32 = 120.0;
const ENOUGH: f32 = 400.0;

/// What a person has to be told once: what the stack refused, and what the window did
/// without being asked. Each for as long as it is shown.
#[derive(Default)]
pub struct Notices {
    /// Each with the time it came on the screen, which is not when it came up in a window
    /// that is not drawn.
    shown: Vec<(String, Option<Instant>)>,
    /// The pointer is over them, so none goes: a click that is aimed at one must not land
    /// on what lies beneath it.
    pub pointed_at: bool,
}

impl Notices {
    /// Shows `text`. One that is on the screen already is not shown twice; it stays longer.
    pub fn say(&mut self, text: String) {
        self.shown.retain(|(shown, _)| *shown != text);
        self.shown.push((text, None));
        let extra = self.shown.len().saturating_sub(MOST_NOTICES);
        self.shown.drain(..extra);
    }

    pub fn add(&mut self, refusals: Vec<Refusal>) {
        for Refusal { what, why } in refusals {
            self.say(format!("Failed: {what} ({why})"));
        }
    }

    /// Drops the ones that were shown for long enough. Returns when the next one is due to
    /// go, so that the window can ask to be drawn then.
    pub fn expire(&mut self) -> Option<Duration> {
        if self.pointed_at {
            // The pointer leaving is a reason to draw by itself.
            return None;
        }
        self.shown.retain(|(_, since)| since.is_none_or(|since| since.elapsed() < NOTICE_TIME));
        self.shown
            .first()
            .map(|(_, since)| since.map_or(NOTICE_TIME, |since| NOTICE_TIME.saturating_sub(since.elapsed())))
    }
}

/// Whether a text is being typed or a menu is open, where Esc means "leave this".
pub fn busy(ctx: &egui::Context) -> bool {
    ctx.egui_wants_keyboard_input() || egui::Popup::is_any_open(ctx)
}

/// Whether Esc asks for the emergency stop in this frame. Not while the window is [`busy`]:
/// there the key leaves the text or the menu, and pressed again it stops. `linked` is
/// whether the window looks for a stack at all.
///
/// `busy_before` is [`busy`] at the end of the frame before. egui lets go of a text field
/// before the frame in which its Esc arrives, so by now nothing looks busy any more.
pub fn stop_key(ctx: &egui::Context, linked: bool, busy_before: bool) -> bool {
    linked
        && !busy_before
        && !busy(ctx)
        && ctx.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Escape))
}

/// What Esc does in this frame, for the line that says so.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Esc {
    Stops,
    /// It ends this first, and stops when pressed again.
    First(&'static str),
}

/// What [`stop_key`] and the field's pick make of Esc right now.
pub fn esc_now(ctx: &egui::Context, busy_before: bool, picking: bool) -> Esc {
    if egui::Popup::is_any_open(ctx) {
        Esc::First("closes the menu")
    } else if busy_before || ctx.egui_wants_keyboard_input() {
        Esc::First("leaves the text")
    } else if picking {
        Esc::First("takes back the pick")
    } else {
        Esc::Stops
    }
}

/// The button that halts everything. It is in every window.
fn stop_button(ui: &mut Ui, stack: &Stack<'_>) -> egui::Rect {
    let (name, hint) = if stack.demo {
        (
            "STOP DEMO",
            "Stops the demo inside this window until it is re-armed (Esc, or Start on a gamepad). No robot hears it.",
        )
    } else {
        ("STOP", "Halts every robot of both teams until it is re-armed (Esc, or Start on a gamepad)")
    };
    let stop = Button::new(RichText::new(name).strong().color(Color32::WHITE)).fill(theme::STOP);
    // As wide as the longer of its two names.
    let stop = ui.add_enabled(stack.link.is_some(), stop.min_size(egui::vec2(96.0, 0.0)));
    let place = stop.rect;
    if stop.on_hover_text(hint).on_disabled_hover_text("This window looks for no stack").clicked() {
        stack.send(Request::Stop);
    }
    place
}

/// The right end of the menu row, laid out from right to left. Nothing in it comes and goes
/// or changes its size, so that a button is where it was a moment ago.
pub fn bar(ui: &mut Ui, stack: &Stack<'_>, port: Option<u16>, problem: &str) {
    stop_button(ui, stack);
    ui.separator();

    let Some(status) = stack.status.filter(|_| stack.connected) else {
        let where_ = port.map_or_else(|| "nowhere".to_string(), |port| format!("port {port}"));
        ui.weak("no stack").on_hover_text(format!("Looking for a running stack on {where_}.\n{problem}"));
        return;
    };
    for team in [TeamColor::Blue, TeamColor::Yellow] {
        let runs = status.teams[team.index()];
        let text = format!("{team} AI {}", if runs { "on" } else { "off" });
        let text = if runs {
            RichText::new(text).color(team_color(team)).strong()
        } else {
            RichText::new(text).weak()
        };
        let hint = if runs {
            "Click to switch this team's AI off: its robots halt, except those held by hand"
        } else {
            "Click to let this team's AI play"
        };
        // As wide as the longer of its two texts.
        let button = Button::selectable(false, text).min_size(egui::vec2(96.0, 0.0));
        if ui.add(button).on_hover_text(hint).clicked() {
            stack.send(Request::Team { team, run: !runs });
        }
    }
    ui.separator();
    let (dot, _) =
        ui.allocate_exact_size(egui::vec2(10.0, ui.spacing().interact_size.y), egui::Sense::hover());
    icons::dot(ui.painter(), dot.center(), if stack.demo { theme::WARN } else { theme::GOOD });
    let recorded = if status.session.is_empty() { "It is not recording." } else { status.session.as_str() };
    let pending = format!("{} config edits are not saved.", status.config_pending);
    if stack.demo {
        ui.label(RichText::new("DEMO STACK").color(theme::WARN).strong()).on_hover_text(format!(
            "Connected to the stack that the demo plays inside this window. No robot hears it: STOP \
             and Esc stop the demo only.\nFile > Close the demo goes back to a real stack.\n{pending}"
        ));
    } else {
        let port = port.unwrap_or_default();
        ui.label("stack")
            .on_hover_text(format!("Connected to the stack on port {port}.\n{recorded}\n{pending}"));
    }
}

/// What the row at the bottom remembers from one frame to the next.
#[derive(Default, Debug, PartialEq)]
pub struct Row {
    /// The stop on the screen, and since when.
    stop_seen: Option<(Timestamp, Instant)>,
}

impl Row {
    /// Takes in the stop that the stack reports, and says whether it has been on the screen
    /// for long enough to be lifted.
    fn liftable(&mut self, stop: Option<Timestamp>) -> bool {
        match (stop, self.stop_seen) {
            (None, _) => self.stop_seen = None,
            (Some(stop), Some((seen, _))) if seen == stop => {}
            (Some(stop), _) => self.stop_seen = Some((stop, Instant::now())),
        }
        self.stop_seen.is_some_and(|(_, seen)| seen.elapsed() >= REARM_AFTER)
    }
}

/// What the row says besides the stack's own state.
#[derive(Clone, Copy)]
pub struct Told<'a> {
    pub problem: Option<&'a str>,
    pub esc: Esc,
    /// Robots held by hand move while the referee says halt.
    pub ignores_halt: bool,
    /// A stop was asked for and no stack has answered it yet.
    pub stop_unanswered: bool,
}

/// Where the buttons of the row are that change who commands a robot. They must never
/// trade places.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Placed {
    pub rearm: egui::Rect,
    pub give_back: egui::Rect,
    pub take_over: egui::Rect,
}

/// The row at the bottom of the window: the emergency stop and the robots held by hand.
///
/// Every part of it has its place whatever there is to say. So what it says does not push
/// the panes down, and no button comes up under a pointer that was aimed at another: the
/// stop's part has a fixed width with Re-arm at its end, where nothing else ever is.
///
/// Returns where its buttons are, and whether the robots held elsewhere are to be taken
/// over, which is for the Robots pane to do.
pub fn state_row(ui: &mut Ui, row: &mut Row, stack: &mut Stack<'_>, told: &Told<'_>) -> (Placed, bool) {
    let height = ui.spacing().interact_size.y + 6.0;
    let nowhere = egui::Rect::NOTHING;
    let mut placed = Placed { rearm: nowhere, give_back: nowhere, take_over: nowhere };
    let mut take_over = false;
    ui.set_min_height(height);
    ui.horizontal_centered(|ui| {
        placed.rearm = stop_part(ui, row, stack, told, height);
        ui.separator();
        (placed.give_back, placed.take_over, take_over) = held_buttons(ui, stack);
        // Before the names, which may be cut: they take all the width there is.
        halt_override(ui, told);
        let spare = told.problem.is_some() && ui.available_width() > ENOUGH;
        held_names(ui, stack, if spare { PROBLEM_WIDTH } else { 0.0 });
        if let Some(problem) = told.problem {
            ui.add(egui::Label::new(RichText::new(problem).color(ui.visuals().error_fg_color)).truncate());
        }
    });
    (placed, take_over)
}

/// What there is to say of the stop: what must be seen at once, if there is anything, and the rest.
fn stop_words(stack: &Stack<'_>, told: &Told<'_>) -> (Option<&'static str>, String) {
    let stop = stack.status.filter(|_| stack.connected).and_then(|status| status.stop);
    let kept = STOP_KEPT.as_secs();
    let (strong, rest) = match (stop, stack.connected) {
        (Some(_), _) if stack.demo => (Some("DEMO STOPPED"), "No robot hears this."),
        (Some(_), _) => (Some("EMERGENCY STOP"), "Every robot is halted."),
        (None, true) if told.stop_unanswered => (Some("STOP NOT CONFIRMED"), "No answer yet."),
        (None, false) if told.stop_unanswered => {
            return (Some("STOP NOT CONFIRMED"), format!("No stack. Tried for {kept} s."));
        }
        (None, false) if stack.link.is_none() => (None, "This window looks for no stack."),
        (None, false) => {
            return (None, format!("No stack answers. STOP and Esc are still tried, for {kept} s."));
        }
        (None, true) => match told.esc {
            Esc::Stops if stack.demo => (None, "Esc stops the demo only"),
            Esc::Stops => (None, "Esc stops every robot"),
            Esc::First(what) => return (None, format!("Esc {what} first. STOP always stops.")),
        },
    };
    (strong, rest.to_string())
}

fn say_stop(ui: &mut Ui, strong: Option<&str>, rest: &str) {
    let rest = if let Some(strong) = strong {
        ui.label(RichText::new(strong).strong().color(Color32::WHITE));
        RichText::new(rest).color(Color32::WHITE)
    } else {
        RichText::new(rest).weak()
    };
    ui.add(egui::Label::new(rest).truncate());
}

/// The row at the bottom of a window beside the main one: STOP, and what the row of the main
/// window warns of. What lifts a stop or changes who commands a robot is in the main window only.
///
/// Returns where STOP is.
pub fn window_row(ui: &mut Ui, stack: &Stack<'_>, told: &Told<'_>) -> egui::Rect {
    let mut place = egui::Rect::NOTHING;
    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
        place = stop_button(ui, stack);
        ui.separator();
        ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
            // What has no room is cut, or it would lie over the button and take its clicks.
            ui.shrink_clip_rect(ui.max_rect());
            halt_override(ui, told);
            if !stack.held.orders.is_empty() || !stack.elsewhere.is_empty() {
                // The names leave half of the row to the stop.
                held_names(ui, stack, ui.available_width() / 2.0);
            }
            let (strong, rest) = stop_words(stack, told);
            let liftable = stack.connected && stack.status.is_some_and(|status| status.stop.is_some());
            say_stop(ui, strong, if liftable { "Re-arm is in the main window." } else { &rest });
        });
    });
    place
}

fn halt_override(ui: &mut Ui, told: &Told<'_>) {
    if told.ignores_halt {
        ui.label(RichText::new("HALT OVERRIDE ON").strong().color(ui.visuals().error_fg_color))
            .on_hover_text("Robots held by hand move also while the referee says halt (Robots pane)");
    }
}

/// The stop's part of the row. Returns the place of Re-arm, which is kept free while there
/// is nothing to lift.
fn stop_part(ui: &mut Ui, row: &mut Row, stack: &Stack<'_>, told: &Told<'_>, height: f32) -> egui::Rect {
    let stop = stack.status.filter(|_| stack.connected).and_then(|status| status.stop);
    let liftable = row.liftable(stop);
    let (part, _) =
        ui.allocate_exact_size(egui::vec2(stop_width(ui.available_width()), height), egui::Sense::hover());
    let rearm = egui::Rect::from_min_max(egui::pos2(part.right() - REARM_WIDTH, part.top()), part.max);
    let text = egui::Rect::from_min_max(part.min, egui::pos2(rearm.left() - 4.0, part.bottom()));
    let (strong, rest) = stop_words(stack, told);
    if strong.is_some() {
        ui.painter().rect_filled(part, 3.0, theme::STOP);
    }
    let mut says = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(text.shrink2(egui::vec2(8.0, 0.0)))
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    say_stop(&mut says, strong, &rest);
    if let Some((stop, seen)) = row.stop_seen {
        if !liftable {
            ui.ctx().request_repaint_after(REARM_AFTER.saturating_sub(seen.elapsed()));
        }
        let mut at = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(rearm.shrink2(egui::vec2(4.0, 2.0)))
                .layout(egui::Layout::right_to_left(egui::Align::Center)),
        );
        let button = at.add_enabled(liftable, Button::new("Re-arm"));
        // It names the stop that is on the screen. One that was set since stays.
        if button.on_hover_text("Lifts the emergency stop").clicked() {
            stack.send(Request::Rearm { stop });
        }
    }
    rearm
}

/// `blue 2, blue 5`.
pub fn names(robots: impl Iterator<Item = Robot>) -> String {
    robots.map(|(team, id)| format!("{team} {id}")).collect::<Vec<_>>().join(", ")
}

/// Why the robots held elsewhere cannot be taken over, if they cannot.
fn why_not_taken(stack: &Stack<'_>) -> Option<&'static str> {
    let Some((team, _)) = stack.elsewhere.first() else {
        return Some("No robot is held outside this window");
    };
    if stack.holder == Some(Holder::Other) {
        Some(OTHER_HOLDS)
    } else if !stack.held.orders.is_empty() && stack.held.team != *team {
        Some("This window holds robots of the other team: give all back")
    } else if !stack.live {
        Some(
            "The screen does not show what this stack does now, so where the robots stand is not known. Open \
             its session and press L to follow it. A stack that does not record cannot be followed, and \
             then they can only be given back.",
        )
    } else {
        None
    }
}

const OTHER_HOLDS: &str = "Another window commands them by hand. They can be taken over or given back here \
                           once it is closed or stops answering.";

/// Why there is nobody to give back or to take over.
fn nobody(stack: &Stack<'_>) -> &'static str {
    match (stack.connected, stack.holder) {
        (false, _) => "No stack is connected",
        (true, None) => "The stack has not said yet who is held by hand",
        (true, Some(_)) => "No robot is held by hand",
    }
}

/// Returns the places of the button that gives the held robots back and of the one that takes
/// over, which are there whoever is held, and whether the second was clicked.
fn held_buttons(ui: &mut Ui, stack: &mut Stack<'_>) -> (egui::Rect, egui::Rect, bool) {
    let mine = !stack.held.orders.is_empty();
    let elsewhere = stack.elsewhere;
    let nobody = nobody(stack);
    let not_given = match stack.holder {
        _ if mine => None,
        _ if elsewhere.is_empty() => Some(nobody),
        Some(Holder::Other) => Some(OTHER_HOLDS),
        _ => None,
    };
    let give_back = ui.add_enabled(not_given.is_none(), Button::new(icons::with(icons::AI, "Give all back")));
    let give_back = give_back
        .on_hover_text("The AI commands every robot again that is held by hand, in this window or elsewhere")
        .on_disabled_hover_text(not_given.unwrap_or_default());
    if give_back.clicked() {
        stack.held.orders.clear();
        if !elsewhere.is_empty() {
            // Robots this window does not hold are not let go by its silence.
            stack.send(Request::Release);
        }
    }
    let not_taken = if elsewhere.is_empty() && !mine { Some(nobody) } else { why_not_taken(stack) };
    let take_over = ui.add_enabled(not_taken.is_none(), Button::new(icons::with(icons::HAND, "Take over")));
    let take_over = take_over
        .on_hover_text(
            "Hold the robots that are held elsewhere from this window. Each stands still, and one \
             that is on the bench stays there, halted.",
        )
        .on_disabled_hover_text(not_taken.unwrap_or_default());
    (give_back.rect, take_over.rect, take_over.clicked())
}

/// Who is held by hand, here and elsewhere, in the width that is left but for `spare`. Each of
/// the two is cut rather than pushing the other out of the window.
fn held_names(ui: &mut Ui, stack: &Stack<'_>, spare: f32) {
    let mine = !stack.held.orders.is_empty();
    let elsewhere = stack.elsewhere;
    let mut say = |text: String, parts: f32, why: &str| {
        let width = ((ui.available_width() - spare) / parts).max(0.0);
        let label = egui::Label::new(RichText::new(text).strong().color(theme::HAND)).truncate();
        ui.scope(|ui| {
            ui.set_max_width(width);
            ui.add(label).on_hover_text(why);
        });
    };
    if mine {
        let team = stack.held.team;
        let robots = names(stack.held.orders.ids().map(|id| (team, id)));
        // The number first: it stays when the rest is cut.
        let text = format!("{} HELD BY HAND  {robots}", stack.held.orders.len());
        let why = "These robots do what they were told by hand and not what the AI says. They halt when \
                   this window is closed, hidden or stops answering, until they are taken over or given back.";
        say(text, if elsewhere.is_empty() { 1.0 } else { 2.0 }, why);
    }
    if !elsewhere.is_empty() {
        let (count, robots) = (elsewhere.len(), names(elsewhere.iter().copied()));
        let (text, why) = if stack.holder == Some(Holder::Other) {
            let why = "Another window commands these robots by hand. No robot can be taken here until it gives \
                       them back, is closed or stops answering.";
            (format!("{count} HELD BY ANOTHER WINDOW  {robots}"), why)
        } else {
            let why = "The stack has these robots as held by hand, and nobody commands them, so they halt. \
                       The window that held them is gone, or was not drawn for a while.\nTake them over to \
                       command them from here, or give all back to the AI. Until then no other robot \
                       can be taken by hand.";
            (format!("{count} LEFT BY HAND  {robots}"), why)
        };
        say(text, 1.0, why);
    }
    if !mine && elsewhere.is_empty() && stack.connected {
        ui.weak(format!("{}.", nobody(stack)));
    }
}

/// What the program has to say once, over the top right corner of the panes of every window. It
/// lies on top of them and moves nothing. `pointed_at` is cleared before the first window.
pub fn notices(ctx: &egui::Context, top: f32, notices: &mut Notices) {
    if notices.shown.is_empty() {
        return;
    }
    for (_, since) in &mut notices.shown {
        since.get_or_insert_with(Instant::now);
    }
    let mut closed = None;
    let area = egui::Area::new(egui::Id::unique("notices"))
        .order(egui::Order::Foreground)
        .anchor(egui::Align2::RIGHT_TOP, egui::vec2(-8.0, top + 4.0))
        .show(ctx, |ui| {
            egui::Frame::popup(ui.style()).show(ui, |ui| {
                ui.set_max_width(520.0);
                for (index, (text, _)) in notices.shown.iter().enumerate() {
                    ui.horizontal_wrapped(|ui| {
                        if icons::cross_button(ui, "Close").clicked() {
                            closed = Some(index);
                        }
                        ui.colored_label(ui.visuals().error_fg_color, text);
                    });
                }
            });
        });
    notices.pointed_at |= area.response.contains_pointer();
    if let Some(index) = closed {
        notices.shown.remove(index);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use base::RobotId;
    use base::msg::control::Status;
    use base::msg::{Manual, ManualOrder};

    fn refusal(what: &str) -> Refusal {
        Refusal { what: what.into(), why: "no".into() }
    }

    fn shown(notices: &Notices) -> Vec<&str> {
        notices.shown.iter().map(|(text, _)| text.as_str()).collect()
    }

    #[test]
    fn only_the_newest_notices_are_kept() {
        let mut notices = Notices::default();
        notices.add((0..6).map(|n| refusal(&n.to_string())).collect());
        assert_eq!(shown(&notices), ["Failed: 2 (no)", "Failed: 3 (no)", "Failed: 4 (no)", "Failed: 5 (no)"]);
        assert!(notices.expire().is_some_and(|left| left <= NOTICE_TIME));
    }

    #[test]
    fn a_notice_that_comes_again_is_shown_once() {
        let mut notices = Notices::default();
        notices.add(vec![refusal("orders by hand"), refusal("re-arm")]);
        // As a stack does that refuses the same orders thirty times a second.
        notices.add((0..40).map(|_| refusal("orders by hand")).collect());
        assert_eq!(shown(&notices), ["Failed: re-arm (no)", "Failed: orders by hand (no)"]);
    }

    /// What the row is shown: a stop, robots held by this window, robots held elsewhere.
    #[derive(Clone, Copy, Default)]
    struct Case {
        connected: bool,
        stop: bool,
        held: usize,
        elsewhere: usize,
        unanswered: bool,
        demo: bool,
        /// Another window commands the ones held elsewhere.
        other: bool,
        ignores_halt: bool,
        /// Of the window; 0 is a wide one.
        width: f32,
    }

    type Texts = Vec<(String, egui::Rect)>;

    /// Draws the row once. Returns where its buttons are, and its texts.
    fn row(ctx: &egui::Context, row: &mut Row, case: Case, held: &mut Manual) -> (Placed, Texts) {
        held.orders.clear();
        for id in 0..case.held {
            held.orders.insert(RobotId::from_index(id), ManualOrder::Hold);
        }
        let elsewhere: Vec<Robot> =
            (0..case.elsewhere).map(|id| (TeamColor::Yellow, RobotId::from_index(id))).collect();
        let status = Status { stop: case.stop.then_some(Timestamp::from_nanos(7)), ..Status::default() };
        let mut placed = None;
        let size = egui::vec2(if case.width > 0.0 { case.width } else { 1600.0 }, 200.0);
        let screen_rect = Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size));
        let mut output = ctx.run_ui(egui::RawInput { screen_rect, ..Default::default() }, |ui| {
            let mut stack = Stack {
                connected: case.connected,
                live: case.connected,
                status: case.connected.then_some(status),
                demo: case.demo,
                elsewhere: &elsewhere,
                holder: case.connected.then_some(if case.other { Holder::Other } else { Holder::Gone }),
                ..Stack::none(held)
            };
            let told = Told {
                problem: None,
                esc: Esc::Stops,
                ignores_halt: case.ignores_halt,
                stop_unanswered: case.unanswered,
            };
            placed = Some(state_row(ui, row, &mut stack, &told).0);
        });
        output.textures_delta.clear();
        (placed.unwrap(), crate::testing::texts(&output))
    }

    #[test]
    fn whoever_is_held_is_named_with_the_one_who_holds_them() {
        let (ctx, mut state, mut held) = (crate::testing::context(), Row::default(), Manual::default());
        let mut shown = |case| -> Vec<String> {
            row(&ctx, &mut state, case, &mut held);
            let texts = row(&ctx, &mut state, case, &mut held).1;
            let texts = texts.into_iter().map(|(text, _)| text);
            texts.filter(|text| text.contains("HAND") || text.contains("ANOTHER")).collect()
        };
        let nobody = Case { connected: true, ..Case::default() };
        assert_eq!(shown(nobody), Vec::<String>::new());
        assert_eq!(shown(Case { elsewhere: 2, ..nobody }), ["2 LEFT BY HAND  yellow 0, yellow 1"]);
        let other = Case { elsewhere: 2, other: true, ..nobody };
        assert_eq!(shown(other), ["2 HELD BY ANOTHER WINDOW  yellow 0, yellow 1"]);
        assert_eq!(
            shown(Case { held: 1, elsewhere: 1, ..nobody }),
            ["1 HELD BY HAND  yellow 0", "1 LEFT BY HAND  yellow 0"]
        );
    }

    /// Prevents: robots move by hand through a halt, and the words that say so are outside the window.
    #[test]
    fn a_long_list_of_held_robots_pushes_no_warning_out_of_the_window() {
        let (ctx, mut state, mut held) = (crate::testing::context(), Row::default(), Manual::default());
        for width in [1000.0, 1280.0, 1600.0] {
            for (here, elsewhere) in [(3, 0), (16, 0), (0, 16), (11, 11)] {
                let case = Case { connected: true, held: here, elsewhere, width, ..Case::default() };
                let case = Case { ignores_halt: true, ..case };
                row(&ctx, &mut state, case, &mut held);
                let texts = row(&ctx, &mut state, case, &mut held).1;
                let mut last = 0.0;
                for (what, shown) in
                    [("HALT OVERRIDE", true), ("HELD BY", here > 0), ("LEFT BY", elsewhere > 0)]
                {
                    let place = texts.iter().find(|(text, _)| text.contains(what)).map(|(_, rect)| *rect);
                    assert_eq!(place.is_some(), shown, "{what} at {width}");
                    let Some(place) = place else { continue };
                    let room = place.left() >= last && place.width() > 60.0 && place.right() <= width;
                    assert!(room, "{what} at {width} with {here} and {elsewhere}: {place:?}, after {last}");
                    last = place.right();
                }
            }
        }
    }

    /// Prevents: a warning that has no room lies over STOP and takes the click that is meant for it.
    #[test]
    fn stop_can_be_clicked_in_a_window_of_any_width() {
        for width in [120.0, 200.0, 340.0, crate::layout::LEAST.x, 1000.0] {
            for unanswered in [false, true] {
                for at in [0.05, 0.5, 0.95] {
                    assert!(click_stop(width, unanswered, at), "{at} of STOP in {width}, {unanswered}");
                }
            }
        }
    }

    /// Clicks at a part of the width of STOP in a row that has everything to say. Returns whether a
    /// stop was asked for.
    fn click_stop(width: f32, stop_unanswered: bool, at: f32) -> bool {
        let mut server = io::control::Server::bind(0).unwrap();
        let link = crate::link::Link::start(server.local_port(), || {}).unwrap();
        let elsewhere =
            [(TeamColor::Blue, RobotId::from_index(2)), (TeamColor::Blue, RobotId::from_index(3))];
        let mut held = Manual::default();
        held.orders.insert(RobotId::from_index(1), ManualOrder::Hold);
        let ctx = crate::testing::context();
        let mut frame = |events| {
            let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(width, 40.0));
            let input = egui::RawInput { screen_rect: Some(screen), events, ..Default::default() };
            let mut place = egui::Rect::NOTHING;
            let mut output = ctx.run_ui(input, |ui| {
                let stack = Stack { link: Some(&link), elsewhere: &elsewhere, ..Stack::none(&mut held) };
                let told = Told { problem: None, esc: Esc::Stops, ignores_halt: true, stop_unanswered };
                place = window_row(ui, &stack, &told);
            });
            output.textures_delta.clear();
            place
        };
        let place = frame(vec![]);
        assert!(place.width() > 90.0 && place.right() <= width, "{place:?} at {width}");
        let pos = egui::pos2(egui::lerp(place.x_range(), at), place.center().y);
        let button = |pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        frame(vec![egui::Event::PointerMoved(pos), button(true)]);
        frame(vec![button(false)]);
        let (mut asked, until) = (false, Instant::now() + Duration::from_secs(2));
        while !asked && Instant::now() < until {
            server.poll(Timestamp::from_nanos(0), |_, request| {
                asked |= matches!(request, Request::Stop);
                base::msg::control::Reply::Done
            });
            std::thread::sleep(Duration::from_millis(1));
        }
        asked
    }

    #[test]
    fn the_buttons_of_the_row_are_where_they_were_whatever_it_says() {
        for width in [500.0, 700.0, 1000.0, 1600.0] {
            buttons_stay(width);
        }
    }

    fn buttons_stay(width: f32) {
        let ctx = crate::testing::context();
        let (mut state, mut held) = (Row::default(), Manual::default());
        let calm = Case { connected: true, width, ..Case::default() };
        let first = row(&ctx, &mut state, calm, &mut held).0;
        assert!(first.rearm.is_positive() && first.give_back.is_positive() && first.take_over.is_positive());
        assert!(!first.rearm.intersects(first.give_back), "{first:?}");
        assert!(!first.give_back.intersects(first.take_over), "{first:?}");
        for (stop, demo) in [(false, false), (true, false), (true, true)] {
            for held_robots in [0, 1, 16] {
                for (elsewhere, other) in [(0, false), (3, false), (3, true)] {
                    for (connected, unanswered) in
                        [(true, false), (true, true), (false, true), (false, false)]
                    {
                        let case = Case { connected, stop, unanswered, demo, ..calm };
                        let case = Case { held: held_robots, elsewhere, other, ignores_halt: other, ..case };
                        // Twice: a text that came new may move what follows it one frame later.
                        row(&ctx, &mut state, case, &mut held);
                        let placed = row(&ctx, &mut state, case, &mut held).0;
                        let what =
                            format!("stop {stop}, {held_robots} held, {elsewhere} elsewhere, {connected}");
                        assert_eq!(placed, first, "{what}");
                    }
                }
            }
        }
    }

    /// Prevents: the button sends orders without robots, which the stack refuses from a window that is
    /// not the holder.
    #[test]
    fn giving_all_back_releases_robots_that_are_held_elsewhere() {
        const LONG: Duration = Duration::from_secs(5);
        let mut server = io::control::Server::bind(0).unwrap();
        let link = crate::link::Link::start(server.local_port(), || {}).unwrap();
        // Returns what was asked.
        let mut serve = |done: &mut dyn FnMut(&[Request]) -> bool| {
            let (mut asked, until) = (Vec::new(), Instant::now() + LONG);
            while !done(&asked) {
                assert!(Instant::now() < until, "only {asked:?} came");
                server.poll(Timestamp::from_nanos(0), |_, request| {
                    asked.push(*request);
                    base::msg::control::Reply::Done
                });
                std::thread::sleep(Duration::from_millis(1));
            }
            asked
        };
        serve(&mut |_| link.view().connected);

        // Also when the screen shows something else than what happens now, but not while another
        // window commands them: the stack would refuse it.
        let elsewhere = &[(TeamColor::Blue, RobotId::from_index(2))];
        let mut also_here = Manual { team: TeamColor::Blue, ..Manual::default() };
        also_here.orders.insert(RobotId::from_index(3), ManualOrder::Hold);
        let cases = [
            (Manual::default(), true, Holder::Gone, true),
            (Manual::default(), false, Holder::Gone, true),
            (also_here, true, Holder::You, true),
            (Manual::default(), true, Holder::Other, false),
        ];
        for (mut held, live, holder, released) in cases {
            let (ctx, mut state) = (crate::testing::context(), Row::default());
            let mut frame = |events| {
                let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1600.0, 200.0));
                let input = egui::RawInput { screen_rect: Some(screen), events, ..Default::default() };
                let mut placed = None;
                let mut output = ctx.run_ui(input, |ui| {
                    let link = Some(&link);
                    let holder = Some(holder);
                    let mut stack =
                        Stack { link, connected: true, live, elsewhere, holder, ..Stack::none(&mut held) };
                    let told =
                        Told { problem: None, esc: Esc::Stops, ignores_halt: false, stop_unanswered: false };
                    placed = Some(state_row(ui, &mut state, &mut stack, &told).0);
                });
                output.textures_delta.clear();
                placed.unwrap().give_back.center()
            };
            frame(vec![]);
            let pos = frame(vec![]);
            let button = |pressed| egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            };
            frame(vec![egui::Event::PointerMoved(pos)]);
            frame(vec![button(true)]);
            frame(vec![button(false)]);
            // Requests come in order, so with this one all that the click sent is there.
            let last = Request::Team { team: TeamColor::Blue, run: true };
            link.send(last);
            let asked = serve(&mut |asked| asked.contains(&last));
            assert_eq!(asked.contains(&Request::Release), released, "live {live}, {holder:?}: {asked:?}");
            assert!(held.orders.is_empty());
        }
    }

    #[test]
    fn robots_held_elsewhere_are_taken_over_only_where_that_can_work() {
        let robot = |team, id| (team, RobotId::from_index(id));
        let (blue, yellow) = (TeamColor::Blue, TeamColor::Yellow);
        let why = |held: &mut Manual, elsewhere: &[Robot], live, holder| {
            why_not_taken(&Stack { live, elsewhere, holder: Some(holder), ..Stack::none(held) })
        };
        let mut held = Manual { team: blue, ..Manual::default() };
        let left = [robot(yellow, 1), robot(yellow, 4)];
        assert!(why(&mut held, &[], true, Holder::Nobody).is_some(), "nobody to take");
        assert_eq!(why(&mut held, &left, true, Holder::Gone), None);
        // As after this window was hidden for a moment: the stack may not have missed it yet.
        assert_eq!(why(&mut held, &left, true, Holder::You), None);
        assert_eq!(why(&mut held, &left, true, Holder::Other), Some(OTHER_HOLDS));
        assert!(why(&mut held, &left, false, Holder::Gone).is_some(), "their places are not known");
        held.orders.insert(RobotId::from_index(0), ManualOrder::Hold);
        assert_eq!(why(&mut held, &[robot(blue, 4)], true, Holder::Gone), None);
        assert!(why(&mut held, &left, true, Holder::Gone).is_some(), "this window holds the other team");
    }

    #[test]
    fn a_stop_that_just_came_up_cannot_be_lifted_yet() {
        let mut row = Row::default();
        let stop = Timestamp::from_nanos(7);
        assert!(!row.liftable(Some(stop)), "it came up in this very frame");
        row.stop_seen = Some((stop, Instant::now() - REARM_AFTER));
        assert!(row.liftable(Some(stop)));
        // A stop that was set again is another one, and new on the screen.
        assert!(!row.liftable(Some(Timestamp::from_nanos(8))));
        assert!(!row.liftable(None));
        assert_eq!(row.stop_seen, None);
    }

    #[test]
    fn the_line_says_what_esc_does_now() {
        let ctx = egui::Context::default();
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            assert_eq!(esc_now(ui.ctx(), false, false), Esc::Stops);
            assert_eq!(esc_now(ui.ctx(), false, true), Esc::First("takes back the pick"));
            assert_eq!(esc_now(ui.ctx(), true, true), Esc::First("leaves the text"));
        });
        output.textures_delta.clear();
    }

    /// One frame with a text field in it. `focus` gives it the focus; `esc` presses the key.
    fn frame(
        ctx: &egui::Context,
        text: &mut String,
        focus: bool,
        esc: bool,
        busy_before: bool,
    ) -> (bool, bool) {
        let key = egui::Event::Key {
            key: Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        };
        let input = egui::RawInput { events: if esc { vec![key] } else { vec![] }, ..Default::default() };
        let mut stop = false;
        let mut output = ctx.run_ui(input, |ui| {
            stop = stop_key(ui.ctx(), true, busy_before);
            let field = ui.text_edit_singleline(text);
            if focus {
                field.request_focus();
            }
        });
        // Nothing is on a screen here that would need the font texture.
        output.textures_delta.clear();
        (stop, busy(ctx))
    }

    #[test]
    fn esc_stops_unless_it_left_a_text_field() {
        let ctx = egui::Context::default();
        let mut text = String::new();
        let (stop, is_busy) = frame(&ctx, &mut text, false, true, false);
        assert!(stop && !is_busy, "nothing is being typed: the key is the stop");

        let (_, is_busy) = frame(&ctx, &mut text, true, false, false);
        let (stop, is_busy) = frame(&ctx, &mut text, false, false, is_busy);
        assert!(!stop && is_busy, "the field has the focus");
        // The key that leaves the field.
        let (stop, is_busy) = frame(&ctx, &mut text, false, true, is_busy);
        assert!(!stop, "leaving a text field set the emergency stop");
        // And once more, with nothing to leave.
        let (stop, _) = frame(&ctx, &mut text, false, true, is_busy);
        assert!(stop);
    }

    #[test]
    fn esc_does_nothing_in_a_window_that_looks_for_no_stack() {
        let ctx = egui::Context::default();
        let input = egui::RawInput::default();
        let mut output = ctx.run_ui(input, |ui| assert!(!stop_key(ui.ctx(), false, false)));
        output.textures_delta.clear();
    }

    #[test]
    fn without_refusals_nothing_is_due() {
        assert_eq!(Notices::default().expire(), None);
    }
}
