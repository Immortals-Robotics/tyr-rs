//! A simulator: starting our own one, pausing and slowing it, and placing the ball and the robots.
//!
//! Placing is done in one click on the field, or with the numbers. Everything here acts on whatever
//! simulator answers at the address that the stack sends its commands to, also when it was started
//! elsewhere; only one that this window started is ended from here.

use std::net::SocketAddrV4;
use std::process::Command;

use base::{Angle, RobotId, TeamColor, Vec2};
use egui::{Button, Color32, ComboBox, DragValue, RichText, Ui};
use io::sim_control::{Ball, Order};
use toml_edit::{Table, value};

use super::{Action, Cx, Pane, Robot, Want};
use crate::service::Service;
use crate::settings;
use crate::simulator::HERE;
use crate::theme;
use crate::tyr::{self, Task};
use crate::widgets::{icons, point_edit, team_color, tinted};

/// Paths of the stack's config.
const CONTROL: &str = "shell.network.simulator.control";
const VISION: &str = "shell.network.vision";
const LINK: &str = "shell.network.link";
/// Where a stack listens to vision unless it is told otherwise.
const DEFAULT_VISION: &str = "224.5.23.2:10006";

const SPEEDS: [f32; 5] = [0.1, 0.25, 0.5, 1.0, 2.0];

/// What `sim` is started with.
#[derive(Clone, Debug, PartialEq)]
struct Options {
    division_b: bool,
    robots: u32,
    realism: String,
    limits: String,
    /// It also says where everything really is, as a tracker does.
    truth: bool,
    /// Nobody else on the network gets its vision.
    alone: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            division_b: false,
            robots: 6,
            realism: "realistic".into(),
            limits: "default".into(),
            truth: true,
            alone: true,
        }
    }
}

/// The names that an option of `sim` takes, and what each means.
type Presets = Vec<(String, String)>;

#[derive(Default, Debug, PartialEq)]
struct Lists {
    realism: Presets,
    limits: Presets,
}

pub struct State {
    options: Options,
    service: Service,
    /// Asks `sim` for its presets, once, when the pane is first shown.
    asking: Option<Task<Lists>>,
    lists: Option<Result<Lists, String>>,
    /// Where the one that this window started sends its vision.
    sent_to: String,
    /// The speed that it runs with.
    own_speed: f32,
    /// Where a pause goes on.
    speed: f32,
    ball: Vec2,
    height: f32,
    ball_speed: f32,
    direction: f32,
    robot: Robot,
    /// The one that was chosen in the window when `robot` was last taken from there.
    followed: Option<Robot>,
    position: Vec2,
    facing: f32,
    /// The addresses that the stack said last.
    control: SocketAddrV4,
    vision: String,
}

impl Default for State {
    fn default() -> Self {
        Self {
            options: Options::default(),
            service: Service::new("sim"),
            asking: None,
            lists: None,
            sent_to: String::new(),
            own_speed: 1.0,
            speed: 1.0,
            ball: Vec2::ZERO,
            height: 0.0,
            ball_speed: 0.0,
            direction: 0.0,
            robot: (TeamColor::Blue, RobotId::from_index(0)),
            followed: None,
            position: Vec2::ZERO,
            facing: 0.0,
            control: HERE,
            vision: DEFAULT_VISION.into(),
        }
    }
}

impl State {
    /// The simulator that answers is the one that this window started.
    fn is_ours(&self, cx: &Cx<'_>) -> bool {
        self.service.is_running() && cx.simulator.view.addr == HERE
    }

    fn ball(&self) -> Order {
        let velocity = Angle::from_deg(self.direction).to_vec() * self.ball_speed;
        Order::Ball(Ball { position: self.ball, height: self.height, velocity })
    }

    fn robot(&self) -> Order {
        let (team, id) = self.robot;
        Order::Robot { team, id, position: self.position, facing: Some(Angle::from_deg(self.facing)) }
    }
}

pub fn ui(ui: &mut Ui, cx: &mut Cx<'_>, state: &mut State) {
    if *cx.selected != state.followed {
        state.followed = *cx.selected;
        state.robot = state.followed.unwrap_or(state.robot);
    }
    presets(ui, state);
    program(ui, cx, state);
    ui.separator();
    let answers = cx.simulator.view.answers;
    ui.add_enabled_ui(answers, |ui| {
        time(ui, cx, state);
        ui.separator();
        ball(ui, cx, state);
        ui.separator();
        robot(ui, cx, state);
    });
    ui.separator();
    state.service.output(ui);
}

/// Ends the pane's part of a frame, also of one in which it was not drawn.
pub fn settle(ctx: &egui::Context, cx: &mut Cx<'_>, state: &mut State) {
    if let Some(left) = state.service.poll() {
        ctx.request_repaint_after(left);
    }
    if cx.stack.live {
        // What the stack runs with. An edit of these waits until it is started again.
        let text = |path: &str| cx.config.running(path).and_then(|value| value.value.as_str());
        if let Some(addr) = text(CONTROL).and_then(|text| text.parse().ok())
            && addr != state.control
        {
            state.control = addr;
            if let Some(link) = cx.simulator.link {
                link.look_at(addr);
            }
        }
        if let Some(vision) = text(VISION).filter(|vision| *vision != state.vision) {
            state.vision = vision.to_string();
        }
    }
    if let Some(speed) = cx.simulator.view.speed.filter(|_| state.is_ours(cx)) {
        state.own_speed = speed;
    }
    // Without a session there is no field to click on.
    let askable = cx.simulator.view.answers && cx.session.is_some();
    let ours = |want: &Want| matches!(want, Want::Ball | Want::Robot(_));
    if !askable && cx.pick.want.as_ref().is_some_and(ours) {
        cx.pick.want = None;
    }
    if let Some((want, point)) = cx.pick.got.take_if(|(want, _)| ours(want)) {
        match want {
            Want::Ball => {
                state.ball = point;
                cx.simulator.send(state.ball());
            }
            Want::Robot(robot) => {
                (state.robot, state.position) = (robot, point);
                cx.simulator.send(state.robot());
            }
            Want::Order(..) => {}
        }
    }
}

pub fn save(state: &State, out: &mut Table) {
    let options = &state.options;
    out["division_b"] = value(options.division_b);
    out["robots"] = value(i64::from(options.robots));
    out["realism"] = value(&options.realism);
    out["limits"] = value(&options.limits);
    out["truth"] = value(options.truth);
    out["alone"] = value(options.alone);
}

pub fn load(table: &Table) -> State {
    let mut state = State::default();
    let options = &mut state.options;
    let flag = |key: &str, default: bool| settings::get_bool(table, key).unwrap_or(default);
    options.division_b = flag("division_b", options.division_b);
    options.truth = flag("truth", options.truth);
    options.alone = flag("alone", options.alone);
    if let Some(robots) = settings::get_i64(table, "robots") {
        options.robots = robots.clamp(0, base::MAX_ROBOTS as i64) as u32;
    }
    for (key, name) in [("realism", &mut options.realism), ("limits", &mut options.limits)] {
        if let Some(saved) = settings::get_str(table, key) {
            *name = saved.to_string();
        }
    }
    state
}

/// Asks `sim` for the names that it takes, so that no list of them here can be out of date. If it did
/// not say them, it is asked again at the next start.
fn presets(ui: &Ui, state: &mut State) {
    if state.lists.is_some() {
        return;
    }
    let Some(asking) = &state.asking else {
        let ctx = ui.ctx().clone();
        let ask = |_: &std::sync::atomic::AtomicBool| {
            let mut command = Command::new(tyr::program("sim", "sim-cli")?);
            let output =
                command.arg("presets").output().map_err(|error| format!("Cannot start sim: {error}"))?;
            if !output.status.success() {
                return Err(format!("sim does not say its presets ({}).", output.status));
            }
            Ok(read_presets(&String::from_utf8_lossy(&output.stdout)))
        };
        match Task::start("presets", ask, move || ctx.request_repaint()) {
            Ok(task) => state.asking = Some(task),
            Err(error) => state.lists = Some(Err(format!("Cannot ask sim for its presets: {error}"))),
        }
        return;
    };
    if let Some(answer) = asking.poll() {
        (state.lists, state.asking) = (Some(answer), None);
    }
}

/// From what `sim presets` prints: a title that ends in the option, and under it a line for each name.
fn read_presets(text: &str) -> Lists {
    let mut lists = Lists::default();
    let mut list = None;
    for line in text.lines() {
        let Some(comment) = line.strip_prefix('#') else { break };
        if comment.ends_with("(`--realism`):") {
            list = Some(&mut lists.realism);
        } else if comment.ends_with("(`--robot-limits`):") {
            list = Some(&mut lists.limits);
        } else if let Some(list) = list.as_mut()
            && let Some((name, what)) = comment.trim().split_once(' ')
            && comment.starts_with("   ")
        {
            list.push((name.to_string(), what.trim().to_string()));
        } else {
            list = None;
        }
    }
    lists
}

fn command(options: &Options, vision: &str) -> Result<Command, String> {
    let mut command = Command::new(tyr::program("sim", "sim-cli")?);
    command.args(arguments(options, vision));
    Ok(command)
}

fn arguments(options: &Options, vision: &str) -> Vec<String> {
    let mut arguments = vec!["run".to_string()];
    let mut add = |option: &str, value: &str| arguments.extend([option.to_string(), value.to_string()]);
    add("--division", if options.division_b { "b" } else { "a" });
    add("--robots", &options.robots.to_string());
    add("--realism", &options.realism);
    add("--robot-limits", &options.limits);
    add("--vision-addr", vision);
    if options.alone {
        arguments.push("--loopback".to_string());
    }
    if options.truth {
        arguments.push("--truth".to_string());
    }
    arguments
}

/// Whether there is a simulator, and starting and stopping our own.
fn program(ui: &mut Ui, cx: &Cx<'_>, state: &mut State) {
    let view = &cx.simulator.view;
    let (running, ours) = (state.service.is_running(), state.is_ours(cx));
    ui.horizontal(|ui| {
        // Each at its own place, so that a second click too fast does not undo the first.
        let why_not = if running {
            "It runs"
        } else if view.answers {
            "A simulator answers already"
        } else if view.addr != HERE {
            "Ours can only be reached here at 127.0.0.1:10300, and the stack's config has another address"
        } else {
            ""
        };
        let start = Button::new(icons::with(icons::PLAY, "Start"));
        let start = ui.add_enabled(why_not.is_empty(), start).on_disabled_hover_text(why_not);
        if start.on_hover_text("Our own simulator, on this machine").clicked() {
            state.service.start(command(&state.options, &state.vision));
            (state.sent_to, state.own_speed) = (state.vision.clone(), 1.0);
            if matches!(state.lists, Some(Err(_))) {
                state.lists = None;
            }
            ui.ctx().request_repaint();
        }
        let stop = ui.add_enabled(running, Button::new(icons::with(icons::STOP, "Stop")));
        let why_not = "Only one that this window started is ended from here";
        if stop.on_hover_text("It also ends with this window").on_disabled_hover_text(why_not).clicked() {
            state.service.stop();
            // Otherwise it is taken for one that somebody else started until it is missed.
            if let Some(link) = cx.simulator.link {
                link.look_at(state.control);
            }
        }
        let (rect, _) = ui.allocate_exact_size(egui::vec2(10.0, 10.0), egui::Sense::hover());
        icons::dot(ui.painter(), rect.center(), if view.answers { theme::GOOD } else { theme::TEXT_FAINT });
        let addr = view.addr;
        let text = match (view.answers, ours) {
            _ if !view.problem.is_empty() => {
                RichText::new(format!("Cannot reach {addr}: {}", view.problem)).color(theme::BAD)
            }
            (false, _) if let Some(problem) = state.service.problem() => {
                RichText::new(problem).color(theme::BAD)
            }
            (true, true) => RichText::new(format!("Runs, and answers at {addr}")),
            (true, false) => RichText::new(format!("One that was started elsewhere answers at {addr}")),
            (false, true) => {
                RichText::new(format!("It runs, but does not answer at {addr}")).color(theme::WARN)
            }
            (false, false) => RichText::new(format!("None answers at {addr}")).weak(),
        };
        ui.add(egui::Label::new(text).truncate());
    });
    let to_robots =
        cx.config.running(LINK).and_then(|link| link.value.as_str()).filter(|link| *link != "Simulator");
    if let Some(link) = to_robots.filter(|_| cx.stack.live) {
        let text = format!("The stack does not send its commands to a simulator: {LINK} is {link}.");
        ui.colored_label(theme::WARN, text);
    }

    ui.add_enabled_ui(!running, |ui| {
        let options = &mut state.options;
        ui.horizontal_wrapped(|ui| {
            ui.label("Division");
            ui.selectable_value(&mut options.division_b, false, "A").on_hover_text("12 x 9 m");
            ui.selectable_value(&mut options.division_b, true, "B").on_hover_text("9 x 6 m");
            ui.add(DragValue::new(&mut options.robots).range(0..=base::MAX_ROBOTS as u32).suffix(" robots"))
                .on_hover_text("Of each team");
            ui.checkbox(&mut options.truth, "Tracker").on_hover_text(
                "It also publishes where everything really is, as an autoref's tracker does. The game \
                 controller needs a tracker to go on by itself",
            );
            ui.checkbox(&mut options.alone, "This machine only").on_hover_text(
                "Its vision and tracker do not leave this machine. Without this everybody on the network \
                 gets them, on the addresses of a real game",
            );
        });
        ui.horizontal_wrapped(|ui| {
            let empty = Presets::new();
            let lists = state.lists.as_ref().and_then(|lists| lists.as_ref().ok());
            let list = |of: fn(&Lists) -> &Presets| lists.map_or(&empty, of);
            ui.label("Realism");
            choose(ui, "realism", &mut options.realism, list(|lists| &lists.realism));
            ui.label("Robots move like");
            choose(ui, "limits", &mut options.limits, list(|lists| &lists.limits));
        });
        if let Some(Err(problem)) = &state.lists {
            ui.colored_label(theme::WARN, problem);
        }
    });
    ui.horizontal_wrapped(|ui| {
        if running && state.sent_to != state.vision {
            let text = format!(
                "Its vision goes to {}, and the stack listens at {}. Stop it and start it again.",
                state.sent_to, state.vision
            );
            ui.colored_label(theme::WARN, text);
            return;
        }
        let elsewhere = view.answers && !ours;
        let text = if elsewhere { "The stack listens to vision at" } else { "Vision goes to the stack, at" };
        ui.weak(format!("{text} {}.", state.vision));
        let port = state.vision.rsplit_once(':').and_then(|(_, port)| port.parse().ok());
        let Some(port) = port.filter(|_| elsewhere) else { return };
        let hint = "The simulator was started elsewhere, and may send its vision to another port. The group \
                    stays as it is";
        if ui.small_button(format!("Send it to port {port}")).on_hover_text(hint).clicked() {
            cx.simulator.send(Order::VisionPort(port));
        }
    });
}

fn choose(ui: &mut Ui, id: &str, chosen: &mut String, list: &Presets) {
    ComboBox::from_id_salt(id).selected_text(chosen.as_str()).show_ui(ui, |ui| {
        for (name, what) in list {
            ui.selectable_value(chosen, name.clone(), name).on_hover_text(what);
        }
    });
}

fn time(ui: &mut Ui, cx: &Cx<'_>, state: &mut State) {
    // Of one that was started elsewhere nobody knows it until this window has set it.
    let speed = if state.is_ours(cx) { Some(state.own_speed) } else { cx.simulator.view.speed };
    if speed != Some(0.0) {
        state.speed = speed.unwrap_or(1.0);
    }
    ui.horizontal_wrapped(|ui| {
        let paused = speed == Some(0.0);
        let (sign, text) = if paused { (icons::PLAY, "Resume") } else { (icons::PAUSE, "Pause") };
        // Of one width, so that the speeds stay where they are.
        let button = Button::new(icons::with(sign, text)).selected(paused).min_size(egui::vec2(90.0, 0.0));
        if ui.add(button).clicked() {
            cx.simulator.send(Order::Speed(if paused { state.speed } else { 0.0 }));
        }
        for preset in SPEEDS {
            if ui.selectable_label(speed == Some(preset), format!("{preset}x")).clicked() {
                cx.simulator.send(Order::Speed(preset));
            }
        }
        if paused {
            ui.weak("What is put on the field shows when it goes on.");
        } else if speed.is_none() && cx.simulator.view.answers {
            ui.weak("It does not say how fast it runs.");
        }
    });
}

fn ball(ui: &mut Ui, cx: &mut Cx<'_>, state: &mut State) {
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new("Ball").strong());
        place_button(ui, cx, Want::Ball, theme::BALL);
        point_edit(ui, &mut state.ball);
        let height = DragValue::new(&mut state.height).range(0.0..=5000.0).speed(5.0).max_decimals(0);
        ui.add(height.prefix("up ").suffix(" mm"));
        let speed = DragValue::new(&mut state.ball_speed).range(0.0..=10_000.0).speed(20.0).max_decimals(0);
        ui.add(speed.suffix(" mm/s")).on_hover_text("It starts rolling with this speed");
        angle_edit(ui, &mut state.direction, "Where it rolls");
        if ui.button("Put").on_hover_text("At these numbers").clicked() {
            cx.simulator.send(state.ball());
        }
    });
}

fn robot(ui: &mut Ui, cx: &mut Cx<'_>, state: &mut State) {
    ui.horizontal_wrapped(|ui| {
        let (team, id) = &mut state.robot;
        ui.label(RichText::new("Robot").strong());
        for other in [TeamColor::Blue, TeamColor::Yellow] {
            if ui.add(tinted(*team == other, &other.to_string(), team_color(other))).clicked() {
                *team = other;
            }
        }
        let mut index = id.index();
        if ui.add(DragValue::new(&mut index).range(0..=base::MAX_ROBOTS - 1).speed(0.1)).changed() {
            *id = RobotId::from_index(index);
        }
        let robot = state.robot;
        place_button(ui, cx, Want::Robot(robot), team_color(robot.0));
        point_edit(ui, &mut state.position);
        angle_edit(ui, &mut state.facing, "Where it faces");
        if ui.button("Put").on_hover_text("At these numbers. One that is not there is added").clicked() {
            cx.simulator.send(state.robot());
        }
        if ui.button("Remove").on_hover_text("Takes it off the field").clicked() {
            cx.simulator.send(Order::RemoveRobot { team: robot.0, id: robot.1 });
        }
    });
}

/// Asks for the place on the field, or takes the question back. The click there is the order.
fn place_button(ui: &mut Ui, cx: &mut Cx<'_>, want: Want, color: Color32) {
    let waits = cx.pick.want == Some(want);
    let text = if waits { "Click on the field..." } else { "Put on the field" };
    let button = Button::new(RichText::new(text).color(color)).selected(waits);
    let button = button.min_size(egui::vec2(140.0, 0.0));
    let button = ui.add_enabled(cx.session.is_some(), button);
    let button = button.on_disabled_hover_text("There is no field to click on: no session is open");
    if button.on_hover_text("With the next click on the field").clicked() {
        cx.pick.want = (!waits).then_some(want);
        cx.actions.push(Action::Focus(Pane::Field));
    }
}

fn angle_edit(ui: &mut Ui, degrees: &mut f32, hint: &str) {
    let edit = DragValue::new(degrees).range(-180.0..=180.0).suffix(" deg").max_decimals(0);
    ui.add(edit).on_hover_text(format!("{hint}. 0 is towards +x, 90 towards +y"));
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use egui::{Event, Modifiers, PointerButton, Pos2, Rect, vec2};

    use super::*;
    use crate::index::Index;
    use crate::panes::{Pick, PointOf, Simulator, Stack};
    use crate::simulator::View;
    use crate::testing::{Recording, texts};
    use crate::transport::Transport;

    const SAID: &str = "\
# sim default configuration (`sim presets`)
# Save this to a file and pass it with `sim run --config <file>`.
#
# Realism presets (`--realism`):
#   none               no noise, no loss
#   realistic          DEFAULT: measured from ten 2026 games (vision.md §8)
#
# Ball presets (`--ball-preset`):
#   go26     German Open 2026 carpet
#
# Robot limit presets (`--robot-limits`):
#   default    fitted from 2026 game logs (alias measured)
#   tigers     TIGERs Mannheim envelope
#
# Field presets (`--division`):
#   a  12 x 9 m, division A

seed = 1
#   nobody  is a preset
";

    #[test]
    fn the_presets_of_the_program_are_read_with_what_they_mean() {
        let lists = read_presets(SAID);
        let names = |list: &Presets| list.iter().map(|(name, _)| name.clone()).collect::<Vec<_>>();
        assert_eq!(names(&lists.realism), ["none", "realistic"]);
        assert_eq!(names(&lists.limits), ["default", "tigers"]);
        assert_eq!(lists.realism[0].1, "no noise, no loss");
        assert_eq!(read_presets("nothing of the kind"), Lists::default());
    }

    #[test]
    fn the_program_sends_its_vision_to_where_the_stack_listens() {
        let options = Options { division_b: true, robots: 11, ..Options::default() };
        assert_eq!(
            arguments(&options, "224.5.23.2:10006").join(" "),
            "run --division b --robots 11 --realism realistic --robot-limits default \
             --vision-addr 224.5.23.2:10006 --loopback --truth"
        );
        let bare = arguments(&Options { truth: false, alone: false, ..options }, "");
        assert!(!bare.contains(&"--truth".to_string()) && !bare.contains(&"--loopback".to_string()));
    }

    #[test]
    fn the_options_survive_a_restart_and_nonsense_does_not() {
        let options = Options {
            division_b: true,
            robots: 11,
            realism: "go26".into(),
            limits: "tigers".into(),
            truth: false,
            alone: false,
        };
        let state = State { options, ..State::default() };
        let mut table = Table::new();
        save(&state, &mut table);
        assert_eq!(load(&table).options, state.options);
        table["robots"] = value(-3);
        assert_eq!(load(&table).options.robots, 0);
        assert_eq!(load(&Table::new()).options, Options::default());
    }

    /// The pane in a window, with a simulator that answers or does not.
    struct Desk {
        ctx: egui::Context,
        recording: Option<(Recording, Index)>,
        state: State,
        view: View,
        pick: Pick,
        actions: Vec<Action>,
        texts: Vec<(String, Rect)>,
    }

    impl Desk {
        fn new(answers: bool) -> Self {
            // Without the lists it would start the program to ask for them.
            let state = State { lists: Some(Ok(read_presets(SAID))), ..State::default() };
            let recording = Recording::demo("simulator", 0.1);
            let index = recording.index();
            let mut desk = Self {
                ctx: crate::testing::context(),
                recording: Some((recording, index)),
                state,
                view: View { answers, ..View::default() },
                pick: Pick::default(),
                actions: vec![],
                texts: vec![],
            };
            desk.frame(vec![]);
            desk
        }

        /// Gives `run` what a pane gets in a frame.
        fn with(&mut self, run: impl FnOnce(&mut Cx<'_>, &mut State)) {
            let session = self.recording.as_ref().map(|(recording, index)| recording.session(index));
            let mut held = Default::default();
            let mut cx = Cx {
                session,
                stack: Stack::none(&mut held),
                simulator: Simulator { link: None, view: self.view.clone() },
                transport: &mut Transport::default(),
                ops: &Default::default(),
                config: &Default::default(),
                selected: &mut None,
                pick: &mut self.pick,
                gamepad: &Default::default(),
                step_by: &mut None,
                sites: &mut Default::default(),
                switched: &Default::default(),
                actions: &mut self.actions,
                gl: None,
                root: Path::new("."),
            };
            run(&mut cx, &mut self.state);
        }

        fn frame(&mut self, events: Vec<Event>) {
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(900.0, 700.0))),
                events,
                focused: true,
                ..Default::default()
            };
            let mut output = self.ctx.clone().run_ui(input, |ui| {
                self.with(|cx, state| {
                    super::ui(ui, cx, state);
                    super::super::robots::settle(cx, &mut Default::default());
                    settle(ui.ctx(), cx, state);
                });
            });
            output.textures_delta.clear();
            self.texts = texts(&output);
        }

        fn shows(&self, text: &str) -> bool {
            self.texts.iter().any(|(shown, _)| shown.contains(text))
        }

        fn click(&mut self, text: &str) {
            let found = self.texts.iter().find(|(shown, _)| shown.contains(text));
            let at = found.unwrap_or_else(|| panic!("no {text:?} in {:?}", self.texts)).1.center();
            self.frame(vec![Event::PointerMoved(at)]);
            for pressed in [true, false] {
                let (button, modifiers) = (PointerButton::Primary, Modifiers::NONE);
                self.frame(vec![Event::PointerButton { pos: at, button, pressed, modifiers }]);
            }
            self.frame(vec![]);
        }
    }

    #[test]
    fn the_ball_is_put_where_the_field_is_clicked() {
        let mut desk = Desk::new(true);
        desk.state.ball_speed = 1000.0;
        desk.click("Put on the field");
        assert_eq!(desk.pick.want, Some(Want::Ball));
        assert_eq!(desk.actions, [Action::Focus(Pane::Field)]);
        assert!(desk.shows("Click on the field..."));
        desk.pick.got = desk.pick.want.take().map(|want| (want, Vec2::new(100.0, -200.0)));
        desk.frame(vec![]);
        assert!(desk.pick.got.is_none());
        let velocity = Vec2::new(1000.0, 0.0);
        let ball = Ball { position: Vec2::new(100.0, -200.0), height: 0.0, velocity };
        assert_eq!(desk.state.ball(), Order::Ball(ball));
    }

    #[test]
    fn nothing_is_asked_of_a_simulator_that_is_not_there() {
        let mut desk = Desk::new(false);
        assert!(desk.shows("None answers at 127.0.0.1:10300"));
        desk.click("Put on the field");
        assert_eq!(desk.pick.want, None);
        // It went away while the place was asked for.
        desk.pick.want = Some(Want::Robot(desk.state.robot));
        desk.frame(vec![]);
        assert_eq!(desk.pick.want, None);
    }

    /// Prevents: the pane waits for a click on a field that is not drawn, and takes the Esc that is to
    /// stop the robots.
    #[test]
    fn no_place_is_asked_for_while_no_field_is_shown() {
        let mut desk = Desk::new(true);
        desk.recording = None;
        desk.click("Put on the field");
        assert_eq!(desk.pick.want, None);
        assert_eq!(desk.actions, []);
    }

    /// Prevents: one pane takes the point that another one asked for.
    #[test]
    fn an_answer_for_another_pane_is_left_alone() {
        let mut desk = Desk::new(true);
        let got = Some((Want::Order(desk.state.robot, PointOf::Aim), Vec2::ZERO));
        desk.pick.got = got;
        let ctx = desk.ctx.clone();
        desk.with(|cx, state| settle(&ctx, cx, state));
        assert_eq!(desk.pick.got, got);
    }

    #[test]
    fn why_the_program_did_not_start_is_on_the_screen() {
        let mut desk = Desk::new(false);
        desk.state.service.start(Ok(Command::new("no-such-program")));
        desk.frame(vec![]);
        assert!(desk.shows("Cannot start no-such-program"));
    }

    #[test]
    fn a_pause_goes_on_at_the_speed_before_it() {
        let mut desk = Desk::new(true);
        assert!(desk.shows("It does not say how fast it runs."));
        desk.view.speed = Some(0.25);
        desk.frame(vec![]);
        assert!(desk.shows("Pause"));
        desk.view.speed = Some(0.0);
        desk.frame(vec![]);
        assert!(desk.shows("Resume") && !desk.shows("Pause"));
        assert_eq!(desk.state.speed, 0.25);
        // That of the one before says nothing about the next.
        desk.view.speed = None;
        desk.frame(vec![]);
        assert_eq!(desk.state.speed, 1.0);
    }
}
