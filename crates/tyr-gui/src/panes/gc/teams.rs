//! What each team can ask the game controller for, as the robot handlers do in a match.

use base::{Duration, MAX_ROBOTS, RobotId, TeamColor};
use egui::{Button, DragValue, RichText, Ui};
use io::rcon::{Kind, Request};

use super::{Final, Order, State, TEAMS, clock, final_button};
use crate::gc::View;
use crate::theme;
use crate::widgets::team_color;

/// Of a button, so that two are beside each other in a column.
pub(super) const WIDTH: egui::Vec2 = egui::vec2(130.0, 0.0);

pub(super) fn ui(ui: &mut Ui, state: &mut State, view: &View, orders: &mut Vec<Order>) {
    ui.columns(2, |columns| {
        for (ui, team) in columns.iter_mut().zip(TEAMS) {
            ui.push_id(team.index(), |ui| column(ui, state, view, team, orders));
        }
    });
}

fn column(ui: &mut Ui, state: &mut State, view: &View, team: TeamColor, orders: &mut Vec<Order>) {
    let info = &view.teams[team.index()];
    ui.horizontal_wrapped(|ui| {
        let mut wanted = info.wanted;
        let text = RichText::new(format!("Speak for {team}")).color(team_color(team)).strong();
        let hint = "The game controller takes one program for each team. While this window has the place no \
                    other one gets it";
        if ui.checkbox(&mut wanted, text).on_hover_text(hint).changed() {
            orders.push(Order::Speak(team, wanted));
        }
    });
    // One line in every case, so that nothing below moves.
    let line = if info.peer.connected {
        RichText::new(&info.refusal).color(theme::WARN)
    } else if !info.peer.problem.is_empty() {
        RichText::new(&info.peer.problem).color(theme::BAD)
    } else {
        RichText::new(if info.wanted { "No game controller." } else { "Left to others." }).weak()
    };
    let line = if line.is_empty() { RichText::new("Connected.").weak() } else { line };
    ui.add(egui::Label::new(line).truncate());

    let mut ask = |request: Request| orders.push(Order::Ask(team, request));
    let team_state = &info.state;
    let can = |kind: Kind| team_state.available.contains(&kind);
    let asked = |kind: Kind| team_state.active.contains(&kind);
    ui.add_enabled_ui(info.peer.connected, |ui| {
        ui.horizontal_wrapped(|ui| {
            ui.label("Keeper");
            ui.label(RichText::new(team_state.keeper.map_or("?".into(), |id| id.to_string())).strong());
            let keeper = &mut state.keepers[team.index()];
            ui.add(DragValue::new(keeper).range(0..=MAX_ROBOTS - 1).speed(0.1));
            let change = ui.add_enabled(can(Kind::Keeper), Button::new("Change"));
            let why_not = "While the game runs only when the ball is in the other half";
            if change.on_disabled_hover_text(why_not).clicked() {
                ask(Request::Keeper(RobotId::from_index(*keeper)));
            }
        });
        // What is granted later stays pressed until then, and a second click takes it back.
        let mut button = |ui: &mut Ui, kind: Kind, text: &str, request: Request, hint: &str| {
            let button = Button::new(text).selected(asked(kind)).min_size(WIDTH);
            let button = ui.add_enabled(can(kind) || asked(kind), button).on_hover_text(hint);
            if button.on_disabled_hover_text("Not possible now").clicked() {
                ask(request);
            }
        };
        ui.horizontal_wrapped(|ui| {
            let request = Request::Timeout(!asked(Kind::Timeout));
            button(ui, Kind::Timeout, "Timeout", request, "At the next stoppage");
            let hint = "That of this team";
            button(ui, Kind::StopTimeout, "End the timeout", Request::StopTimeout, hint);
        });
        ui.horizontal_wrapped(|ui| {
            let request = Request::Substitution(!asked(Kind::Substitution));
            let hint = "At the next chance the game is halted for it";
            button(ui, Kind::Substitution, "Exchange robots", request, hint);
            let hint = "The ball placement of this team";
            button(ui, Kind::FailPlacement, "Give up placement", Request::FailPlacement, hint);
        });
        ui.horizontal_wrapped(|ui| {
            let request = Request::EmergencyStop(!asked(Kind::EmergencyStop));
            let hint = "The game controller interrupts the game after some seconds, with a timeout of this \
                        team or a halt if none is left, and gives it a yellow card. It is not the emergency \
                        stop of the stack, which works at once";
            button(ui, Kind::EmergencyStop, "Emergency", request, hint);
        });
        ui.add_enabled_ui(can(Kind::Challenge), |ui| {
            ui.horizontal_wrapped(|ui| {
                let hint = "The referee looks at the last decision again. If it stands, a timeout is gone";
                if final_button(ui, &mut state.asked, Final::Challenge(team), "Challenge", hint) {
                    ask(Request::Challenge);
                }
            });
        });
    });
    if !info.peer.connected {
        return;
    }
    let left = |time: Duration| time != Duration::ZERO && !time.is_negative();
    let info = team_state;
    ui.weak(format!("{} of {} robots", info.robots, info.max_robots));
    ui.weak(format!("{} timeouts, {}", info.timeouts_left, clock(info.timeout_left)));
    ui.weak(format!("{} challenges, {} exchanges", info.challenges_left, info.substitutions_left));
    if info.may_substitute {
        ui.colored_label(theme::GOOD, format!("Exchange robots now, {}", clock(info.substitution_left)));
    }
    if left(info.emergency_stop_in) {
        ui.colored_label(
            theme::WARN,
            format!("Interrupted in {:.0} s", info.emergency_stop_in.as_secs_f32()),
        );
    }
    if !info.yellow_cards.is_empty() {
        let times: Vec<_> = info.yellow_cards.iter().map(|time| clock(*time)).collect();
        ui.colored_label(theme::YELLOW, format!("Yellow cards: {}", times.join(", ")));
    }
}
