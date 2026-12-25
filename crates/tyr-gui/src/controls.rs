//! What the window always shows of the running stack: whether there is one, the emergency
//! stop, the switch of each team's AI, the robots held by hand, and what the stack refused.
//!
//! These are in the top bar and not in a pane because they must be in reach whatever the
//! dock shows. The stop in particular acts on the stack that is running now, also while the
//! screen shows an old recording.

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

/// Esc sets the emergency stop. Only when no menu is open and no text is being typed, where
/// the key means "leave this": pressed again it stops.
pub fn keys(ctx: &egui::Context, stack: &Stack<'_>) {
    if !stack.connected || ctx.egui_wants_keyboard_input() || egui::Popup::is_any_open(ctx) {
        return;
    }
    if ctx.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Escape)) {
        stack.send(Request::Stop);
    }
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

/// The rows below the menu that are there only when something needs saying.
pub fn banners(ui: &mut Ui, stack: &mut Stack<'_>, notices: &mut Notices) {
    if let Some(stop) = stack.status.and_then(|status| status.stop) {
        egui::Frame::new().fill(STOP).inner_margin(egui::Margin::symmetric(8, 4)).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new("EMERGENCY STOP").strong().color(Color32::WHITE));
                ui.label(
                    RichText::new("Every robot is halted until the stop is lifted.").color(Color32::WHITE),
                );
                if ui.button("Re-arm").on_hover_text("Lifts the emergency stop").clicked() {
                    // It names the stop that is on the screen. One that was set since stays.
                    stack.send(Request::Rearm { stop });
                }
                // The band goes from edge to edge.
                ui.allocate_space(egui::vec2(ui.available_width(), 0.0));
            });
        });
    }
    if !stack.held.orders.is_empty() {
        ui.horizontal(|ui| {
            let robots: Vec<String> = stack.held.orders.ids().map(|id| id.index().to_string()).collect();
            let text = format!("HELD BY HAND  {} {}", stack.held.team, robots.join(", "));
            ui.label(RichText::new(text).strong().color(HELD)).on_hover_text(
                "These robots do what they were told by hand and not what the AI says. \
                 They halt when this window is closed, hidden or stops answering.",
            );
            if ui.button("Give all back to the AI").clicked() {
                stack.held.orders.clear();
            }
        });
    }
    let mut closed = None;
    for (index, (refusal, _)) in notices.shown.iter().enumerate() {
        ui.horizontal(|ui| {
            if icons::cross_button(ui, "Close").clicked() {
                closed = Some(index);
            }
            let text = format!("The stack refused to {}: {}", refusal.what, refusal.why);
            ui.colored_label(ui.visuals().error_fg_color, text);
        });
    }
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

    #[test]
    fn without_refusals_nothing_is_due() {
        assert_eq!(Notices::default().expire(), None);
    }
}
