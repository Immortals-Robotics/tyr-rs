use base::RobotId;
use base::msg::raw::Command;
use io::gc::{Action, Game, MatchType, Request};
use io::rcon::Kind;

use super::*;
use crate::gc::Peer;
use crate::testing::Desk;

/// The pane, what it is told of a game controller, and what was clicked.
#[derive(Default)]
struct Bench {
    state: State,
    view: View,
    orders: Vec<Order>,
}

/// With a game controller on this machine, which has both teams' places for this window.
fn desk() -> Desk<Bench> {
    let mut desk = Desk::new(Bench::default(), |ui, cx, table| {
        body(ui, cx, &mut table.state, &table.view, &mut table.orders);
    });
    let peer = Peer { connected: true, problem: String::new() };
    let view = &mut desk.state.view;
    (view.host, view.page) = (HERE.into(), peer.clone());
    view.state.game = Some(Game::Halt);
    view.state.match_type = Some(MatchType::Friendly);
    for team in &mut view.teams {
        (team.wanted, team.peer) = (true, peer.clone());
    }
    desk.frame(vec![]);
    desk
}

fn action(name: &str, possible: bool) -> Action {
    Action { name: name.into(), possible, ..Action::default() }
}

/// Lets the list of the next steps be clicked.
fn settled(desk: &mut Desk<Bench>) {
    // Without a clock egui takes a frame for a sixtieth of a second.
    for _ in 0..40 {
        desk.frame(vec![]);
    }
}

#[test]
fn a_click_is_what_the_referee_says() {
    let mut desk = desk();
    desk.click("HALT");
    desk.click("Free kick");
    let halt = Order::Referee(Request::Command(Command::Halt));
    let kick = Order::Referee(Request::Command(Command::FreeKick { team: TeamColor::Blue }));
    assert_eq!(desk.state.orders, [halt, kick]);
}

/// Prevents: somebody referees the match of another field.
#[test]
fn a_match_on_another_machine_is_only_shown() {
    let mut desk = desk();
    desk.state.view.host = "192.168.1.5".into();
    desk.state.view.state.next = Some(Command::ForceStart);
    desk.frame(vec![]);
    assert!(desk.shows("it is only shown") && desk.shows("Next: force start"));
    for button in ["HALT", "Normal start", "Kickoff", "New match", "Go there"] {
        desk.click(button);
    }
    assert_eq!(desk.state.orders, []);
    // Our team can be spoken for there.
    desk.state.view.teams[TeamColor::Blue.index()].state.available = vec![Kind::Timeout];
    desk.frame(vec![]);
    let timeout = desk.place("Exchange robots") - egui::vec2(0.0, 24.0);
    desk.click_at(timeout);
    assert_eq!(desk.state.orders, [Order::Ask(TeamColor::Blue, rcon::Request::Timeout(true))]);
}

/// Prevents: the list changes under the pointer, and the click starts what nobody meant.
#[test]
fn a_step_that_just_appeared_cannot_be_clicked() {
    let mut desk = desk();
    desk.state.view.state.actions = vec![action("STOP_GAME", true)];
    desk.frame(vec![]);
    let place = desk.place("Stop game");
    desk.click_at(place);
    assert_eq!(desk.state.orders, []);
    settled(&mut desk);
    desk.click_at(place);
    assert_eq!(desk.state.orders, [Order::Referee(Request::Continue("STOP_GAME".into(), None))]);
    desk.state.orders.clear();
    desk.state.view.state.actions.insert(0, action("FORCE_START", true));
    desk.frame(vec![]);

    desk.click_at(place);
    assert_eq!(desk.state.orders, []);
}

/// Prevents: the free kick that is due becomes a penalty, and the click is for that.
#[test]
fn the_command_that_is_due_is_the_one_that_was_seen() {
    let mut desk = desk();
    let team = TeamColor::Yellow;
    let state = &mut desk.state.view.state;
    state.actions = vec![Action { team: Some(team), ..action("NEXT_COMMAND", true) }];
    state.next = Some(Command::FreeKick { team });
    settled(&mut desk);
    let place = desk.place("Free kick yellow");
    desk.click_at(place);
    assert_eq!(desk.state.orders, [Order::Referee(Request::Command(Command::FreeKick { team }))]);
    desk.state.orders.clear();
    desk.state.view.state.next = Some(Command::PreparePenalty { team });
    desk.frame(vec![]);
    desk.click_at(place);
    assert!(desk.shows("Penalty yellow") && desk.state.orders.is_empty());
    desk.state.view.state.next = None;
    settled(&mut desk);
    desk.click_at(place);
    assert_eq!(desk.state.orders, [], "it does not say which command that would be");
}

/// Prevents: a button that does nothing, as the game controller goes only forward.
#[test]
fn only_a_stage_that_is_ahead_can_be_gone_to() {
    let mut desk = desk();
    desk.state.state.stage = Stage::FirstHalf;
    desk.state.view.state.stage = Some(Stage::FirstHalf);
    desk.frame(vec![]);
    desk.click("Go there");
    assert_eq!(desk.state.orders, []);
    desk.state.view.state.stage = Some(Stage::FirstHalfPre);
    desk.frame(vec![]);
    desk.click("Go there");
    assert_eq!(desk.state.orders, [Order::Referee(Request::Stage(Stage::FirstHalf))]);
}

/// Prevents: the robots start after STOP although nobody clicked, and the pane says they would not.
#[test]
fn a_game_that_goes_on_unseen_is_said() {
    let mut desk = desk();
    desk.state.view.state.auto_continue = Some(true);
    desk.frame(vec![]);
    assert!(desk.shows("goes on after STOP without seeing the ball"));
}

/// Prevents: a warning about the addresses of a program that is gone.
#[test]
fn a_program_that_did_not_start_leaves_nothing_behind() {
    let mut desk = desk();
    let state = &mut desk.state.state;
    state.started = Some(state.network.clone());
    state.service.start(Ok(std::process::Command::new("no-such-program")));
    let ctx = desk.ctx.clone();
    desk.with(|cx, table| settle(&ctx, cx, &mut table.state));
    assert_eq!(desk.state.state.started, None);
}

#[test]
fn a_step_says_what_it_is_and_what_is_in_the_way() {
    let mut desk = desk();
    let mut next = Action { team: Some(TeamColor::Yellow), ..action("NEXT_COMMAND", true) };
    next.issues = vec!["Ball is moving".into()];
    let place = Action { team: Some(TeamColor::Blue), ..action("BALL_PLACEMENT_START", false) };
    let state = &mut desk.state.view.state;
    state.actions = vec![next, place];
    state.next = Some(Command::PrepareKickoff { team: TeamColor::Yellow });
    desk.frame(vec![]);
    settled(&mut desk);
    assert!(desk.shows("Kickoff yellow") && desk.shows("Ball is moving"));
    // The game controller has it switched off.
    desk.click("Ball placement start blue");
    assert_eq!(desk.state.orders, []);
}

/// Prevents: the list grows, and the buttons below it are not where they were a moment ago.
#[test]
fn nothing_moves_when_the_list_of_steps_changes() {
    let mut desk = desk();
    let before = (desk.place("New match"), desk.place("Challenge"));
    desk.state.view.state.actions = vec![action("STOP_GAME", true); 7];
    desk.state.view.teams[0].refusal = "No timeouts left".into();
    desk.frame(vec![]);
    assert_eq!((desk.place("New match"), desk.place("Challenge")), before);
}

#[test]
fn a_new_match_needs_two_clicks_at_two_places() {
    let mut desk = desk();
    let place = desk.place("New match");
    desk.click_at(place);
    assert!(desk.shows("Yes, do it") && desk.shows("Cancel"));
    desk.click_at(place);
    assert!(!desk.shows("Yes, do it") && desk.state.orders.is_empty());
    desk.click_at(place);
    desk.click("Yes, do it");
    assert_eq!(desk.state.orders, [Order::Referee(Request::ResetMatch)]);
    assert!(!desk.shows("Yes, do it"));
}

#[test]
fn a_team_can_ask_only_for_what_is_possible_and_take_it_back() {
    let mut desk = desk();
    let blue = TeamColor::Blue;
    desk.click("Exchange robots");
    assert_eq!(desk.state.orders, []);
    let team = &mut desk.state.view.teams[blue.index()];
    team.state.available = vec![Kind::Substitution];
    team.state.keeper = RobotId::new(5);
    desk.frame(vec![]);
    desk.click("Exchange robots");
    desk.state.view.teams[blue.index()].state.active = vec![Kind::Substitution];
    desk.frame(vec![]);
    desk.click("Exchange robots");
    let ask = |wanted| Order::Ask(blue, rcon::Request::Substitution(wanted));
    assert_eq!(desk.state.orders, [ask(true), ask(false)]);
}

#[test]
fn the_ball_is_to_be_placed_where_the_field_is_clicked() {
    let mut desk = desk();
    desk.click("Put on the field");
    assert_eq!(desk.pick.want, Some(Want::Placement));
    // The window looks at no game controller, so the question is taken back.
    let ctx = desk.ctx.clone();
    desk.with(|cx, table| settle(&ctx, cx, &mut table.state));
    assert_eq!(desk.pick.want, None);
    desk.pick.got = Some((Want::Placement, Vec2::new(100.0, -200.0)));
    desk.with(|cx, table| settle(&ctx, cx, &mut table.state));
    assert_eq!((desk.pick.got, desk.state.state.placement), (None, Vec2::new(100.0, -200.0)));
    desk.pick.got = Some((Want::Ball, Vec2::ZERO));
    desk.with(|cx, table| settle(&ctx, cx, &mut table.state));
    assert!(desk.pick.got.is_some(), "that is the simulator's");
}

#[test]
fn the_host_survives_a_restart_and_nonsense_does_not() {
    let mut state = State { host: "gc.local".into(), ..State::default() };
    state.network.alone = false;
    let mut table = Table::new();
    save(&state, &mut table);
    let loaded = load(&table);
    assert_eq!((loaded.host.as_str(), loaded.network.alone), ("gc.local", false));
    table["host"] = value("a\r\nb");
    assert_eq!(load(&table).host, HERE);
    assert!(load(&Table::new()).network.alone);
}

/// Prevents: a click on HALT or Start while something is typed there chooses that host in the same frame,
/// and the HALT is dropped, or a program is started that nobody halts.
#[test]
fn another_host_is_chosen_only_with_enter() {
    // Nobody listens on these.
    let link = Link::on_ports(HERE, 1, 1, || {}).unwrap();
    let mut desk = Desk::new(State { link: Some(link), ..State::default() }, |ui, _, state| {
        let view = state.link.as_ref().unwrap().view();
        program_part(ui, state, &view);
    });
    let looks_at = |desk: &Desk<State>| desk.state.link.as_ref().unwrap().view().host;
    desk.frame(vec![]);
    let field = desk.place("This machine only") - egui::vec2(130.0, 0.0);
    let typed = || vec![egui::Event::Text("7".into())];
    desk.click_at(field);
    desk.frame(typed());
    assert_ne!(desk.state.host, HERE, "it was not typed into");
    desk.click("This machine only");
    assert_eq!((looks_at(&desk).as_str(), desk.state.host.as_str()), (HERE, HERE));
    desk.click_at(field);
    desk.frame(typed());
    let host = desk.state.host.clone();
    let (key, modifiers) = (egui::Key::Enter, egui::Modifiers::NONE);
    desk.frame(vec![egui::Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers }]);
    assert_eq!(looks_at(&desk), host);
    assert_ne!(host, HERE);
}

#[test]
fn a_time_reads_as_on_the_board() {
    let shown = [187.9, 0.0, -12.0, -200.0].map(|seconds| clock(Duration::from_secs_f64(seconds)));
    assert_eq!(shown, ["3:07", "0:00", "-0:12", "-3:20"]);
}
