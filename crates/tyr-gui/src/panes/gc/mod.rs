//! The game controller: getting and starting the league's program, refereeing a match with it, and
//! asking it for what a team may ask for.
//!
//! The person here is the referee only of a game controller on this machine. Of one elsewhere the match
//! is shown and not touched, since it may be that of a real game; for our team one can speak there too.

use std::path::PathBuf;

use base::msg::raw::Stage;
use base::{Duration, TeamColor, Vec2};
use egui::{Button, RichText, ScrollArea, TextEdit, Ui};
use io::{gc as page, rcon};
use toml_edit::{Table, value};

use super::simulator::{DEFAULT_VISION, VISION};
use super::{Cx, Want};
use crate::gc::program::{self, Installed, Network, Relay};
use crate::gc::{HERE, Link, View, is_here};
use crate::service::Service;
use crate::settings;
use crate::theme;
use crate::tyr::Task;
use crate::widgets::icons;

mod referee;
mod teams;

/// Path of the stack's config.
const REFEREE: &str = "shell.network.referee";
/// Where a stack listens to the referee unless it is told otherwise.
const DEFAULT_REFEREE: &str = "224.5.23.1:10003";

/// The teams from left to right.
const TEAMS: [TeamColor; 2] = [TeamColor::Blue, TeamColor::Yellow];

/// What cannot be taken back and is asked for twice.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Final {
    Reset,
    Challenge(TeamColor),
}

/// What a person clicked.
#[derive(Clone, Debug, PartialEq)]
enum Order {
    Referee(page::Request),
    /// In the name of a team.
    Ask(TeamColor, rcon::Request),
    /// Speak for a team, or do not any more.
    Speak(TeamColor, bool),
}

pub struct State {
    /// Where to look for a game controller, as it is being typed.
    host: String,
    /// Made when the pane is first shown: with it this window takes the teams' places at the game
    /// controller, which another program may want.
    link: Option<Link>,
    /// Why there is none, or why a browser did not open.
    problem: String,
    service: Service,
    /// Lives as long as the program.
    relay: Option<Relay>,
    /// What it was started with.
    started: Option<Network>,
    network: Network,
    home: Option<PathBuf>,
    installed: Option<Installed>,
    download: Option<Task<Installed>>,
    not_downloaded: String,
    /// The question that waits for a second click.
    asked: Option<Final>,
    actions: referee::Actions,
    stage: Stage,
    placement: Vec2,
    keepers: [usize; 2],
}

impl Default for State {
    fn default() -> Self {
        Self {
            host: HERE.into(),
            link: None,
            problem: String::new(),
            service: Service::new("game-controller"),
            relay: None,
            started: None,
            network: Network { vision: DEFAULT_VISION.into(), referee: DEFAULT_REFEREE.into(), alone: true },
            home: None,
            installed: None,
            download: None,
            not_downloaded: String::new(),
            asked: None,
            actions: Default::default(),
            stage: Stage::FirstHalf,
            placement: Vec2::ZERO,
            keepers: [0; 2],
        }
    }
}

impl State {
    fn stop(&mut self) {
        self.service.stop();
        self.ended();
    }

    /// The program is gone.
    fn ended(&mut self) {
        (self.relay, self.started) = (None, None);
        if let Some(link) = &self.link {
            link.halt_first(false);
        }
    }

    /// `host` is where the game controller is that the person saw.
    fn send(&self, host: &str, order: Order) {
        let Some(link) = &self.link else { return };
        match order {
            Order::Referee(request) => link.send(host, request),
            Order::Ask(team, request) => link.ask(host, team, request),
            Order::Speak(team, wanted) => link.want(host, team, wanted),
        }
    }
}

pub fn ui(ui: &mut Ui, cx: &mut Cx<'_>, state: &mut State) {
    if state.link.is_none() {
        let ctx = ui.ctx().clone();
        match Link::start(&state.host, move || ctx.request_repaint()) {
            Ok(link) => state.link = Some(link),
            Err(error) => state.problem = format!("Cannot look for a game controller: {error}"),
        }
        state.home = program::home();
        state.installed = state.home.as_deref().and_then(program::installed);
    }
    let view = state.link.as_ref().map(Link::view).unwrap_or_default();
    let mut orders = Vec::new();
    ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
        program_part(ui, state, &view);
        ui.separator();
        body(ui, cx, state, &view, &mut orders);
        ui.separator();
        state.service.output(ui);
    });
    for order in orders {
        state.send(&view.host, order);
    }
}

/// All that needs a game controller.
fn body(ui: &mut Ui, cx: &mut Cx<'_>, state: &mut State, view: &View, orders: &mut Vec<Order>) {
    referee::ui(ui, cx, state, view, orders);
    ui.separator();
    teams::ui(ui, state, view, orders);
}

/// Ends the pane's part of a frame, also of one in which it was not drawn.
pub fn settle(ctx: &egui::Context, cx: &mut Cx<'_>, state: &mut State) {
    if let Some(left) = state.service.poll() {
        ctx.request_repaint_after(left);
    } else if state.started.is_some() {
        // It ended by itself, or did not even start.
        state.ended();
    }
    if let Some(outcome) = state.download.as_ref().and_then(Task::poll) {
        state.download = None;
        match outcome {
            Ok(installed) => state.installed = Some(installed),
            Err(problem) => state.not_downloaded = problem,
        }
    }
    for (path, addr) in [(VISION, &mut state.network.vision), (REFEREE, &mut state.network.referee)] {
        if let Some(running) = cx.running(path).filter(|running| running != addr) {
            *addr = running.to_string();
        }
    }
    let view = state.link.as_ref().map(Link::view).unwrap_or_default();
    // Without a session there is no field to click on.
    if !(may_referee(&view) && cx.session.is_some()) && cx.pick.want == Some(Want::Placement) {
        cx.pick.want = None;
    }
    if let Some((_, point)) = cx.pick.got.take_if(|(want, _)| *want == Want::Placement) {
        state.placement = point;
        // The game controller may have gone since the button was pressed.
        if may_referee(&view) {
            state.send(&view.host, Order::Referee(page::Request::Placement(point)));
        }
    }
}

pub fn save(state: &State, out: &mut Table) {
    out["host"] = value(&state.host);
    out["alone"] = value(state.network.alone);
}

pub fn load(table: &Table) -> State {
    let mut state = State::default();
    if let Some(host) = settings::get_str(table, "host").filter(|host| is_host(host)) {
        state.host = host.to_string();
    }
    state.network.alone = settings::get_bool(table, "alone").unwrap_or(state.network.alone);
    state
}

/// A name or an IPv4 address.
fn is_host(text: &str) -> bool {
    !text.is_empty() && text.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
}

/// The person at this window is the referee.
fn may_referee(view: &View) -> bool {
    view.page.connected && is_here(&view.host)
}

/// `3:07`, and `-0:12` below zero.
fn clock(time: Duration) -> String {
    let seconds = time.as_nanos() / 1_000_000_000;
    let sign = if seconds < 0 { "-" } else { "" };
    format!("{sign}{}:{:02}", seconds.abs() / 60, seconds.abs() % 60)
}

/// A button that has to be confirmed. The one that means yes is not where the first click was, so that
/// a double click takes the question back.
fn final_button(ui: &mut Ui, asked: &mut Option<Final>, what: Final, text: &str, hint: &str) -> bool {
    let waits = *asked == Some(what);
    let first = Button::new(if waits { "Cancel" } else { text }).min_size(teams::WIDTH);
    if ui.add(first).on_hover_text(hint).clicked() {
        *asked = (!waits).then_some(what);
    }
    // Its place is kept free, so that nothing moves.
    let yes = Button::new(RichText::new("Yes, do it").color(theme::BAD));
    let sure = ui.add_visible(waits, yes).clicked();
    if sure {
        *asked = None;
    }
    sure
}

/// Whether there is a game controller, and getting, starting and stopping our own.
fn program_part(ui: &mut Ui, state: &mut State, view: &View) {
    let running = state.service.is_running();
    ui.horizontal(|ui| {
        // Each at its own place, so that a second click too fast does not undo the first.
        let why_not = if running {
            "It runs"
        } else if !is_here(&view.host) {
            "The one that is looked at is on another machine"
        } else if view.page.connected {
            "A game controller answers already"
        } else if state.installed.is_none() {
            "Download it first"
        } else {
            ""
        };
        let start = ui.add_enabled(why_not.is_empty(), Button::new(icons::with(icons::PLAY, "Start")));
        let start = start
            .on_hover_text("The league's program, on this machine. It goes on with the last match, halted");
        if start.on_disabled_hover_text(why_not).clicked()
            && let (Some(installed), Some(home)) = (&state.installed, &state.home)
        {
            state.started = Some(state.network.clone());
            let command = program::command(&installed.path, home, &state.network);
            let command = command.map(|(command, relay)| {
                state.relay = relay;
                command
            });
            state.service.start(command);
            if let Some(link) = state.link.as_ref().filter(|_| state.service.is_running()) {
                link.halt_first(true);
            }
            ui.ctx().request_repaint();
        }
        let stop = ui.add_enabled(running, Button::new(icons::with(icons::STOP, "Stop")));
        let why_not = "Only one that this window started is ended from here";
        if stop.on_hover_text("It also ends with this window").on_disabled_hover_text(why_not).clicked() {
            state.stop();
        }
        let (rect, _) = ui.allocate_exact_size(egui::vec2(10.0, 10.0), egui::Sense::hover());
        let color = if view.page.connected { theme::GOOD } else { theme::TEXT_FAINT };
        icons::dot(ui.painter(), rect.center(), color);
        let at = format!("{}:{}", view.host, page::PORT);
        let text = if !view.page.problem.is_empty() {
            RichText::new(format!("Cannot reach {at}: {}", view.page.problem)).color(theme::BAD)
        } else if let Some(problem) = state.service.problem().filter(|_| !view.page.connected) {
            RichText::new(problem).color(theme::BAD)
        } else {
            match (view.page.connected, running) {
                (true, true) => RichText::new(format!("Runs, and answers at {at}")),
                (true, false) => RichText::new(format!("One that was started elsewhere answers at {at}")),
                (false, true) => {
                    RichText::new(format!("It runs, but does not answer at {at}")).color(theme::WARN)
                }
                (false, false) => RichText::new(format!("None answers at {at}")).weak(),
            }
        };
        ui.add(egui::Label::new(text).truncate());
    });
    ui.horizontal_wrapped(|ui| {
        let hint =
            "The game controller's own page, for the rarer things: cards, goals, the names of the teams";
        let browse = Button::new(icons::with(icons::BROWSER, "Its page"));
        if ui.add_enabled(view.page.connected, browse).on_hover_text(hint).clicked() {
            state.problem =
                program::browse(&format!("http://{}:{}", view.host, page::PORT)).err().unwrap_or_default();
        }
        ui.label("Host");
        let edit = ui.add_enabled(!running, TextEdit::singleline(&mut state.host).desired_width(110.0));
        let edit = edit
            .on_hover_text("The machine that the game controller runs on, by name or address, and Enter")
            .on_disabled_hover_text("Not while one runs that this window started: it would be out of sight");
        // A click on a button takes the focus away too, and that button is meant for the host on the screen:
        // it must not lose a HALT to another one that was only half typed.
        let entered = ui.input(|input| input.key_pressed(egui::Key::Enter));
        if edit.lost_focus() && !entered {
            state.host.clone_from(&view.host);
        } else if edit.lost_focus() && state.host != view.host {
            state.host = state.host.trim().to_string();
            if !is_host(&state.host) {
                state.host = HERE.into();
            }
            if let Some(link) = &state.link {
                link.look_at(&state.host);
            }
        }
        let elsewhere = view.page.connected && !running;
        let alone = egui::Checkbox::new(&mut state.network.alone, "This machine only");
        // Whoever started that one chose, and it does not say what.
        let alone = ui.add_enabled(!running && !elsewhere, alone.indeterminate(elsewhere));
        let hint = "What the referee says does not leave this machine. Without this the robots of everybody \
                    on the network obey, as in a real game";
        alone.on_hover_text(hint).on_disabled_hover_text(if elsewhere {
            "This one was started elsewhere. What it says may reach everybody on the network"
        } else {
            hint
        });
        download(ui, state, running);
    });
    if !state.problem.is_empty() {
        ui.colored_label(theme::BAD, &state.problem);
    }
    if !state.not_downloaded.is_empty() {
        ui.colored_label(theme::BAD, &state.not_downloaded);
    }
    if let Some(started) = state.started.as_ref().filter(|started| {
        (&started.referee, &started.vision) != (&state.network.referee, &state.network.vision)
    }) {
        let text = format!(
            "It sends to {} and listens to vision at {}, and the stack uses {} and {}. Stop it and start it \
             again.",
            started.referee, started.vision, state.network.referee, state.network.vision
        );
        ui.colored_label(theme::WARN, text);
    }
}

fn download(ui: &mut Ui, state: &mut State, running: bool) {
    let Some(home) = &state.home else {
        ui.weak("This system has no place to keep the program.");
        return;
    };
    let kept = format!("It is kept in {}", home.display());
    if state.download.is_some() {
        if ui.button("Cancel").clicked() {
            state.download = None;
            return;
        }
        ui.spinner();
        ui.label(format!("{:.1} MB", program::loaded(home) as f64 / 1e6)).on_hover_text(kept);
        return;
    }
    let (text, hint) = match &state.installed {
        None => ("Download it", "The newest release, from the league's page at GitHub. About 15 MB"),
        Some(_) => ("Update", "Looks for a newer release on the league's page at GitHub, and gets it"),
    };
    let button = ui.add_enabled(!running, Button::new(icons::with(icons::DOWNLOAD, text)));
    if button.on_hover_text(hint).on_disabled_hover_text("Not while it runs").clicked() {
        state.not_downloaded.clear();
        let (home, ctx) = (home.clone(), ui.ctx().clone());
        let work = move |stop: &std::sync::atomic::AtomicBool| program::download(&home, stop);
        match Task::start("download", work, move || ctx.request_repaint()) {
            Ok(task) => state.download = Some(task),
            Err(error) => state.not_downloaded = format!("Cannot download it: {error}"),
        }
    }
    if let Some(installed) = &state.installed {
        ui.weak(&installed.version).on_hover_text(kept);
    }
}

#[cfg(test)]
mod tests;
