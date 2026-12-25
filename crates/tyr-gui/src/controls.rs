//! What the window always shows of the running stack: whether there is one, the emergency
//! stop, the switch of each team's AI, the robots held by hand, and what the stack refused.
//!
//! These are in the top bar and not in a pane because they must be in reach whatever the
//! dock shows. The stop in particular acts on the stack that is running now, also while the
//! screen shows an old recording. Nothing here appears or goes in a way that moves another
//! control: a click that was aimed at one thing must not land on another.

use std::time::{Duration, Instant};

use base::TeamColor;
use base::msg::control::Request;
use egui::{Button, Color32, Key, Modifiers, RichText, Ui};

use crate::link::Refusal;
use crate::panes::Stack;
use crate::widgets::{icons, team_color};

const STOP: Color32 = Color32::from_rgb(0xdc, 0x26, 0x26);
const CONNECTED: Color32 = Color32::from_rgb(0x4a, 0xde, 0x80);
const HELD: Color32 = Color32::from_rgb(0xf5, 0x9e, 0x0b);

/// How long a refusal stays on the screen unless it is closed before.
const NOTICE_TIME: Duration = Duration::from_secs(12);
/// More than this many at once are of no use; the oldest go.
const MOST_NOTICES: usize = 4;

/// What the stack refused, for as long as it is shown.
#[derive(Default)]
pub struct Notices {
    shown: Vec<(Refusal, Instant)>,
}

impl Notices {
    pub fn add(&mut self, refusals: Vec<Refusal>) {
        let now = Instant::now();
        self.shown.extend(refusals.into_iter().map(|refusal| (refusal, now)));
        let extra = self.shown.len().saturating_sub(MOST_NOTICES);
        self.shown.drain(..extra);
    }

    /// Drops the ones that were shown for long enough. Returns when the next one is due to
    /// go, so that the window can ask to be drawn then.
    pub fn expire(&mut self) -> Option<Duration> {
        self.shown.retain(|(_, since)| since.elapsed() < NOTICE_TIME);
        self.shown.first().map(|(_, since)| NOTICE_TIME.saturating_sub(since.elapsed()))
    }
}

/// Whether a text is being typed or a menu is open, where Esc means "leave this".
pub fn busy(ctx: &egui::Context) -> bool {
    ctx.egui_wants_keyboard_input() || egui::Popup::is_any_open(ctx)
}

/// Whether Esc asks for the emergency stop in this frame. Not while the window is [`busy`]:
/// there the key leaves the text or the menu, and pressed again it stops.
///
/// `busy_before` is [`busy`] at the end of the frame before. egui lets go of a text field
/// before the frame in which its Esc arrives, so by now nothing looks busy any more.
pub fn stop_key(ctx: &egui::Context, connected: bool, busy_before: bool) -> bool {
    connected
        && !busy_before
        && !busy(ctx)
        && ctx.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Escape))
}

/// The right end of the menu row, laid out from right to left. Nothing in it comes and goes,
/// so that a button is where it was a moment ago.
pub fn bar(ui: &mut Ui, stack: &Stack<'_>, port: Option<u16>, problem: &str) {
    let stop = Button::new(RichText::new("STOP").strong().color(Color32::WHITE)).fill(STOP);
    let stop = ui.add_enabled(stack.connected, stop.min_size(egui::vec2(64.0, 0.0)));
    let hint = "Halts every robot of both teams until it is re-armed (Esc)";
    if stop.on_hover_text(hint).on_disabled_hover_text("No stack is connected").clicked() {
        stack.send(Request::Stop);
    }
    ui.separator();

    let Some(status) = stack.status.filter(|_| stack.connected) else {
        let where_ = port.map_or_else(|| "nowhere".to_string(), |port| format!("port {port}"));
        ui.weak("no stack").on_hover_text(format!("Looking for a running stack on {where_}.\n{problem}"));
        return;
    };
    for team in [TeamColor::Blue, TeamColor::Yellow] {
        let runs = status.teams[team.index()];
        let text = format!("{team} AI {}", if runs { "on" } else { "off" });
        let text =
            if runs { RichText::new(text).color(team_color(team)) } else { RichText::new(text).weak() };
        let hint = if runs {
            "Click to switch this team's AI off: its robots halt, except those held by hand"
        } else {
            "Click to let this team's AI play"
        };
        if ui.selectable_label(false, text).on_hover_text(hint).clicked() {
            stack.send(Request::Team { team, run: !runs });
        }
    }
    ui.separator();
    let (dot, _) =
        ui.allocate_exact_size(egui::vec2(10.0, ui.spacing().interact_size.y), egui::Sense::hover());
    icons::dot(ui.painter(), dot.center(), CONNECTED);
    let recorded = if status.session.is_empty() { "It is not recording." } else { status.session.as_str() };
    ui.label("stack").on_hover_text(format!(
        "Connected to the stack on port {}.\n{recorded}\n{} config edits are not saved.",
        port.unwrap_or_default(),
        status.config_pending
    ));
}

/// The row below the menu: the emergency stop while it is set, and the robots held by hand.
/// It is there, empty, also when there is nothing to say, so that what it says does not push
/// the panes down under a pointer that was about to click.
pub fn state_row(ui: &mut Ui, stack: &mut Stack<'_>, problem: Option<&str>) {
    let height = ui.spacing().interact_size.y + 6.0;
    ui.allocate_ui_with_layout(
        egui::vec2(ui.available_width(), height),
        egui::Layout::left_to_right(egui::Align::Center),
        |ui| {
            ui.set_min_height(height);
            if let Some(stop) = stack.status.and_then(|status| status.stop) {
                egui::Frame::new().fill(STOP).inner_margin(egui::Margin::symmetric(8, 3)).show(ui, |ui| {
                    ui.label(RichText::new("EMERGENCY STOP").strong().color(Color32::WHITE));
                    ui.label(RichText::new("Every robot is halted.").color(Color32::WHITE));
                    // It names the stop that is on the screen. One that was set since stays.
                    if ui.button("Re-arm").on_hover_text("Lifts the emergency stop").clicked() {
                        stack.send(Request::Rearm { stop });
                    }
                });
            }
            if !stack.held.orders.is_empty() {
                let robots: Vec<String> = stack.held.orders.ids().map(|id| id.index().to_string()).collect();
                let text = format!("HELD BY HAND  {} {}", stack.held.team, robots.join(", "));
                ui.label(RichText::new(text).strong().color(HELD)).on_hover_text(
                    "These robots do what they were told by hand and not what the AI says. \
                     They halt when this window is closed, hidden or stops answering.",
                );
                if ui.button("Give all back to the AI").clicked() {
                    stack.held.orders.clear();
                }
            }
            if let Some(problem) = problem {
                ui.colored_label(ui.visuals().error_fg_color, problem);
            } else if stack.connected
                && stack.held.orders.is_empty()
                && stack.status.is_some_and(|s| s.stop.is_none())
            {
                ui.weak("No stop is set and no robot is held by hand. Esc stops every robot.");
            }
        },
    );
}

/// What the stack refused, over the top right corner of the panes. It lies on top of them
/// and moves nothing.
pub fn refusals(ctx: &egui::Context, top: f32, notices: &mut Notices) {
    if notices.shown.is_empty() {
        return;
    }
    let mut closed = None;
    egui::Area::new(egui::Id::unique("refusals"))
        .order(egui::Order::Foreground)
        .anchor(egui::Align2::RIGHT_TOP, egui::vec2(-8.0, top + 4.0))
        .show(ctx, |ui| {
            egui::Frame::popup(ui.style()).show(ui, |ui| {
                ui.set_max_width(520.0);
                for (index, (refusal, _)) in notices.shown.iter().enumerate() {
                    ui.horizontal_wrapped(|ui| {
                        if icons::cross_button(ui, "Close").clicked() {
                            closed = Some(index);
                        }
                        let text = format!("The stack refused to {}: {}", refusal.what, refusal.why);
                        ui.colored_label(ui.visuals().error_fg_color, text);
                    });
                }
            });
        });
    if let Some(index) = closed {
        notices.shown.remove(index);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn refusal(what: &str) -> Refusal {
        Refusal { what: what.into(), why: "no".into() }
    }

    #[test]
    fn only_the_newest_refusals_are_kept() {
        let mut notices = Notices::default();
        notices.add((0..6).map(|n| refusal(&n.to_string())).collect());
        let shown: Vec<_> = notices.shown.iter().map(|(refusal, _)| refusal.what.as_str()).collect();
        assert_eq!(shown, ["2", "3", "4", "5"]);
        assert!(notices.expire().is_some_and(|left| left <= NOTICE_TIME));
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
    fn esc_does_nothing_without_a_stack() {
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
