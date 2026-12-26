//! What the referee sees and says.

use std::time::{Duration, Instant};

use base::TeamColor;
use base::msg::raw::{Command, Stage};
use egui::{Button, ComboBox, Grid, RichText, ScrollArea, Ui, vec2};
use io::gc::{Action, Game, MatchType, Request, State as Match};

use super::{Final, Order, State, TEAMS, clock, final_button, may_referee};
use crate::gc::View;
use crate::panes::{Cx, Want, pick_button};
use crate::theme;
use crate::widgets::{point_edit, team_color};

const STAGES: [(Stage, &str); 14] = [
    (Stage::FirstHalfPre, "Before the first half"),
    (Stage::FirstHalf, "First half"),
    (Stage::HalfTime, "Half time"),
    (Stage::SecondHalfPre, "Before the second half"),
    (Stage::SecondHalf, "Second half"),
    (Stage::ExtraTimeBreak, "Break before extra time"),
    (Stage::ExtraFirstHalfPre, "Before the first extra half"),
    (Stage::ExtraFirstHalf, "First extra half"),
    (Stage::ExtraHalfTime, "Extra half time"),
    (Stage::ExtraSecondHalfPre, "Before the second extra half"),
    (Stage::ExtraSecondHalf, "Second extra half"),
    (Stage::PenaltyShootoutBreak, "Break before the shootout"),
    (Stage::PenaltyShootout, "Penalty shootout"),
    (Stage::PostGame, "After the game"),
];

fn stage_name(stage: Stage) -> &'static str {
    STAGES.iter().find(|(other, _)| *other == stage).map_or("", |(_, name)| name)
}

/// Of the list of what can be done next.
const ROWS: f32 = 5.0;
/// For this long after that list changed, a click on it does nothing: it was meant for what was there.
const SETTLES: Duration = Duration::from_millis(500);

/// The steps that the game controller offers, as they are on the screen.
#[derive(Default)]
pub(super) struct Actions {
    shown: Vec<(String, Option<TeamColor>)>,
    changed: Option<Instant>,
}

impl Actions {
    /// How long they cannot be clicked yet.
    fn update(&mut self, actions: &[Action]) -> Option<Duration> {
        let same = |(name, team): &(String, _), action: &Action| *name == action.name && *team == action.team;
        if !(self.shown.len() == actions.len()
            && self.shown.iter().zip(actions).all(|(shown, action)| same(shown, action)))
        {
            self.shown = actions.iter().map(|action| (action.name.clone(), action.team)).collect();
            self.changed = Some(Instant::now());
        }
        SETTLES.checked_sub(self.changed?.elapsed())
    }
}

pub(super) fn ui(ui: &mut Ui, cx: &mut Cx<'_>, state: &mut State, view: &View, orders: &mut Vec<Order>) {
    let game = &view.state;
    header(ui, view);
    let mut say = |request: Request| orders.push(Order::Referee(request));
    ui.add_enabled_ui(may_referee(view), |ui| {
        commands(ui, &mut say);
        next(ui, state, game, &mut say);
        ui.horizontal_wrapped(|ui| {
            ui.label("Place the ball at");
            pick_button(ui, cx, Want::Placement, theme::BALL);
            point_edit(ui, &mut state.placement);
            let set = ui.button("Set").on_hover_text("At these numbers");
            if set.clicked() {
                say(Request::Placement(state.placement));
            }
            match game.placement {
                Some(at) => ui.weak(format!("Now {:.0}, {:.0} mm", at.x, at.y)),
                None => ui.weak("Not set"),
            };
        });
        options(ui, state, game, &mut say);
    });
}

/// How the match stands.
fn header(ui: &mut Ui, view: &View) {
    ui.horizontal_wrapped(|ui| {
        if !view.page.connected {
            ui.weak("No match.");
            return;
        }
        let game = &view.state;
        let (text, color) = match game.game {
            Some(Game::Halt) => ("Halt", theme::STATE_HALT),
            Some(Game::Stop) => ("Stop", theme::STATE_STOP),
            Some(Game::Running) => ("Running", theme::STATE_RUNNING),
            Some(Game::FreeKick) => ("Free kick", theme::STATE_OTHER),
            Some(Game::Kickoff) => ("Kickoff", theme::STATE_OTHER),
            Some(Game::Penalty) => ("Penalty", theme::STATE_OTHER),
            Some(Game::Timeout) => ("Timeout", theme::STATE_OTHER),
            Some(Game::BallPlacement) => ("Ball placement", theme::STATE_OTHER),
            None => ("?", theme::STATE_UNKNOWN),
        };
        let text = with_team(text, game.team);
        ui.label(RichText::new(format!(" {text} ")).background_color(color).color(theme::TEXT_STRONG));
        for (index, team) in TEAMS.into_iter().enumerate() {
            let info = &game.teams[team.index()];
            let name = if info.name == "Unknown" { team.to_string() } else { info.name.clone() };
            let name = RichText::new(name).color(team_color(team)).strong();
            let goals = RichText::new(info.goals.to_string()).strong();
            if index == 0 {
                ui.label(name);
                ui.label(goals);
                ui.label(":");
            } else {
                ui.label(goals);
                ui.label(name);
            }
        }
        ui.separator();
        ui.label(game.stage.map_or("?", stage_name));
        ui.label(clock(game.stage_left)).on_hover_text("What is left of it, or how long it is over");
        if let Some(next) = game.next.filter(|next| game.command != Some(*next)) {
            ui.separator();
            ui.label(format!("Next: {}", command_name(next)));
        }
        if !game.action_left.is_negative() && game.action_left != base::Duration::ZERO {
            ui.separator();
            ui.label(format!("{:.0} s", game.action_left.as_secs_f32())).on_hover_text("Left for this");
        }
        if !super::is_here(&view.host) {
            ui.separator();
            ui.weak("On another machine, so it is only shown.");
        }
    });
    if view.page.connected && !view.state.message.is_empty() {
        ui.weak(&view.state.message);
    }
}

fn with_team(text: &str, team: Option<TeamColor>) -> String {
    team.map_or_else(|| text.to_string(), |team| format!("{text} {team}"))
}

fn command_name(command: Command) -> String {
    let (text, team) = match command {
        Command::Halt => ("halt", None),
        Command::Stop => ("stop", None),
        Command::NormalStart => ("normal start", None),
        Command::ForceStart => ("force start", None),
        Command::PrepareKickoff { team } => ("kickoff", Some(team)),
        Command::PreparePenalty { team } => ("penalty", Some(team)),
        Command::FreeKick { team } => ("free kick", Some(team)),
        Command::Timeout { team } => ("timeout", Some(team)),
        Command::Goal { team } => ("goal", Some(team)),
        Command::BallPlacement { team } => ("ball placement", Some(team)),
    };
    with_team(text, team)
}

fn commands(ui: &mut Ui, say: &mut impl FnMut(Request)) {
    ui.horizontal(|ui| {
        for (text, command, color, hint) in [
            ("HALT", Command::Halt, Some(theme::STATE_HALT), "No robot moves"),
            ("STOP", Command::Stop, Some(theme::STATE_STOP), "Slowly, and away from the ball"),
            (
                "Normal start",
                Command::NormalStart,
                None,
                "Carries out the kickoff or penalty that is prepared",
            ),
            ("Force start", Command::ForceStart, None, "Both teams may play the ball"),
        ] {
            let button = Button::new(RichText::new(text).strong()).min_size(vec2(100.0, 28.0));
            let button = if let Some(color) = color { button.fill(color) } else { button };
            if ui.add(button).on_hover_text(hint).clicked() {
                say(Request::Command(command));
            }
        }
    });
    Grid::new("commands").show(ui, |ui| {
        for team in TEAMS {
            for (text, command) in [
                ("Kickoff", Command::PrepareKickoff { team }),
                ("Free kick", Command::FreeKick { team }),
                ("Penalty", Command::PreparePenalty { team }),
                ("Place ball", Command::BallPlacement { team }),
                ("Timeout", Command::Timeout { team }),
            ] {
                let button = Button::new(RichText::new(text).color(team_color(team)));
                if ui.add(button.min_size(vec2(78.0, 0.0))).clicked() {
                    say(Request::Command(command));
                }
            }
            ui.end_row();
        }
    });
}

/// `BALL_PLACEMENT_START` as `Ball placement start`.
fn action_name(action: &Action, game: &Match) -> String {
    // It does not say which one that is.
    if let ("NEXT_COMMAND", Some(next)) = (action.name.as_str(), game.next) {
        return capital(&command_name(next));
    }
    let words = action.name.to_lowercase().replace('_', " ").replace("bot ", "robot ");
    with_team(&capital(&words), action.team)
}

fn capital(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map(|first| first.to_ascii_uppercase()).into_iter().chain(chars).collect()
}

/// What the game controller offers as the next step. Always as high, whatever it offers, so that
/// nothing below moves.
fn next(ui: &mut Ui, state: &mut State, game: &Match, say: &mut impl FnMut(Request)) {
    ui.horizontal(|ui| {
        ui.label(RichText::new("Next").strong());
        let mut auto = game.auto_continue.unwrap_or(false);
        let hint = "The game controller takes a step by itself when the rules allow it and nothing is in \
                    the way. It needs a tracker to know that";
        if ui.checkbox(&mut auto, "By itself").on_hover_text(hint).changed() {
            say(Request::AutoContinue(auto));
        }
        if game.trackers.is_empty() {
            let text = "It hears no tracker, so it does not see the ball and the robots.";
            ui.colored_label(theme::WARN, text)
                .on_hover_text("Our simulator is one, with Tracker switched on");
        } else {
            ui.weak(format!("Tracker: {}", game.trackers.join(", ")));
        }
    });
    let settling = state.actions.update(&game.actions);
    if let Some(left) = settling {
        ui.ctx().request_repaint_after(left);
    }
    let row = ui.spacing().interact_size.y + ui.spacing().item_spacing.y;
    let area = ScrollArea::vertical().id_salt("next").max_height(ROWS * row).min_scrolled_height(ROWS * row);
    area.auto_shrink(false).show(ui, |ui| {
        for action in &game.actions {
            ui.horizontal(|ui| {
                let button = Button::new(action_name(action, game)).min_size(vec2(190.0, 0.0));
                let button = ui.add_enabled(action.possible && settling.is_none(), button);
                if button.clicked() {
                    say(Request::Continue(action.name.clone(), action.team));
                }
                if !action.issues.is_empty() {
                    let issues = RichText::new(action.issues.join(", ")).color(theme::WARN);
                    ui.add(egui::Label::new(issues).truncate());
                } else if action.automatic && game.auto_continue == Some(true) {
                    ui.weak("by itself");
                }
            });
        }
        for hint in &game.hints {
            ui.weak(hint);
        }
    });
}

/// What is settled before a match, and going through its stages.
fn options(ui: &mut Ui, state: &mut State, game: &Match, say: &mut impl FnMut(Request)) {
    ui.horizontal_wrapped(|ui| {
        ui.label("Match");
        for (text, kind, hint) in [
            ("Friendly", MatchType::Friendly, "Not part of a tournament"),
            ("Group", MatchType::GroupPhase, "Can end in a draw"),
            ("Elimination", MatchType::EliminationPhase, "Goes on until there is a winner"),
        ] {
            if ui.selectable_label(game.match_type == Some(kind), text).on_hover_text(hint).clicked() {
                say(Request::MatchType(kind));
            }
        }
        if game.match_type.is_none() {
            ui.colored_label(theme::WARN, "Choose one, or it stays halted.");
        }
    });
    ui.horizontal_wrapped(|ui| {
        ui.label("Division");
        for (text, b) in [("A", false), ("B", true)] {
            if ui.selectable_label(game.division_b == b, text).clicked() {
                say(Request::DivisionB(b));
            }
        }
        ui.separator();
        ui.label("Goal at +x");
        for team in TEAMS {
            let is_there = game.positive_half == Some(team);
            let button = crate::widgets::tinted(is_there, &team.to_string(), team_color(team));
            if ui.add(button).on_hover_text("The other team has the goal at -x").clicked() {
                say(Request::PositiveHalf(team));
            }
        }
    });
    ui.horizontal_wrapped(|ui| {
        ui.label("Stage");
        ComboBox::from_id_salt("stage").width(200.0).selected_text(stage_name(state.stage)).show_ui(
            ui,
            |ui| {
                for (stage, name) in STAGES {
                    ui.selectable_value(&mut state.stage, stage, name);
                }
            },
        );
        if ui.button("Go there").on_hover_text("Its time starts anew").clicked() {
            say(Request::Stage(state.stage));
        }
        let hint = "Starts a new match. The score, the cards and the time are gone";
        if final_button(ui, &mut state.asked, Final::Reset, "New match", hint) {
            say(Request::ResetMatch);
        }
    });
}
