//! The editor for scripted free kicks: the plays that `soccer::script` runs, in `soccer.plays` of the
//! configuration.
//!
//! It works on a file and not on the running stack, whose control socket takes no value of this size.
//! A stack that runs with the file takes a save over by itself.
//!
//! - `file` reads and writes the file, on a thread of its own.
//! - `history` has the plays that are being edited, with undo.
//! - `edit` is what can be done to a play, and `canvas` paints it.
//! - `side` is the list of plays and the properties of one.
//! - `bar` is the playback, of the play as it is drawn or of a try in the simulator, which `trial`
//!   runs.
//!
//! A play is always drawn for a team that attacks to the right with the ball on the upper side. It can
//! be looked at, and changed, as it is played on the other side too.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, channel};

use base::field::FieldGeometry;
use base::msg::BallModel;
use base::{Duration, Vec2};
use egui::{Button, CursorIcon, Key, Modifiers, Rect, Response, RichText, Sense, Ui};
use playbook::{Pace, Play, Playbook, Point, Timing, faults, letter, timing};
use toml_edit::{Table, value};

use super::field::camera::Camera;
use super::field::grab::{Did, Grab};
use super::{Action, Cx, Pane};
use crate::settings;
use crate::tyr::Scratch;
use crate::widgets::icons;
use bar::{Playback, Show};
use canvas::{Look, View};
use edit::Part;
use file::File;
use history::History;
use side::Side;
use trial::{Setup, Trial, Tried};

pub mod bar;
pub mod canvas;
pub mod edit;
pub mod file;
pub mod history;
pub mod side;
pub mod trial;

/// How much a point of scrolling zooms, as on the field pane.
const ZOOM_PER_POINT: f32 = 0.0025;
const DEFAULT_FILE: &str = "data/config.toml";
/// The field that the plays are for, and that they are tried on.
const FIELD: FieldGeometry = FieldGeometry::DIVISION_A;
const LIST: &str = "soccer.plays.list";
const TAKE: &str = "Take the file's";
const TAKE_HINT: &str = "Give up the edits here. Undo brings them back";

pub struct State {
    path: PathBuf,
    /// `None` until the pane is first drawn, so that a window without it leaves the file alone.
    file: Option<File>,
    /// Why there is no file, or what is wrong with it.
    problems: Vec<String>,
    /// What the file says. `None` until it was read.
    in_file: Option<Box<Playbook>>,
    /// What the file said when the edits here began. When it says something else now, a save would
    /// undo what somebody else did.
    base: Option<Box<Playbook>>,
    /// The file dialog that is open; it answers from its own thread.
    picking: Option<Receiver<Option<PathBuf>>>,
    /// Edits that a window before this one had not saved, and what they are based on.
    draft: Option<(Playbook, Playbook)>,
    history: History,
    /// The number of the play that is shown.
    chosen: usize,
    selected: Option<Point>,
    pace: Pace,
    /// Where the free kick was put, in the frame of the play. Each play allows the nearest place to it.
    ball: Option<Vec2>,
    mirrored: bool,
    camera: Camera,
    fitted: bool,
    grab: Grab<Part>,
    /// The play before the drag that is going on.
    before_drag: Option<Box<Play>>,
    hot: Option<Part>,
    /// Where the menu was opened, in the frame of the play, and on what.
    menu: (Vec2, Option<Part>),
    playback: Playback,
    opponents: u8,
    seed: u32,
    trial: Option<Trial>,
    tried: Option<Box<Tried>>,
    /// Why the last try came to nothing.
    trial_problem: Option<String>,
    scratch: Scratch,
    in_use: InUse,
}

impl Default for State {
    fn default() -> Self {
        Self {
            path: PathBuf::from(DEFAULT_FILE),
            file: None,
            problems: vec![],
            in_file: None,
            base: None,
            picking: None,
            draft: None,
            history: History::default(),
            chosen: 0,
            selected: None,
            pace: Pace {
                speed: 3300.0,
                accel: 4000.0,
                kicker_delay: Duration::from_millis(250),
                ball: BallModel::default(),
            },
            ball: None,
            mirrored: false,
            camera: Camera::default(),
            fitted: true,
            grab: Grab::default(),
            before_drag: None,
            hot: None,
            menu: (Vec2::ZERO, None),
            playback: Playback::default(),
            opponents: 11,
            seed: 1,
            trial: None,
            tried: None,
            trial_problem: None,
            scratch: Scratch::new("plays"),
            in_use: InUse::default(),
        }
    }
}

/// The plays that the stack runs with, as its recording has them, kept because reading them takes a
/// while.
#[derive(Default)]
struct InUse {
    /// The generation of the configuration that they are from.
    generation: Option<u64>,
    book: Option<Box<Playbook>>,
}

impl State {
    /// The configuration file that the plays come from. The GUI knows no other.
    pub fn config(&self) -> &Path {
        &self.path
    }

    fn play(&self) -> Option<&Play> {
        self.history.book.list.get(self.chosen)
    }

    /// Where the free kick is for the play that is shown.
    fn spot(&self) -> Option<Vec2> {
        self.play().map(|play| play.spot(&FIELD, self.ball))
    }

    fn is_unsaved(&self) -> bool {
        self.in_file.as_ref().is_some_and(|in_file| *in_file != self.history.book)
    }

    fn is_changed_outside(&self) -> bool {
        self.is_unsaved() && self.base != self.in_file
    }

    fn is_saving(&self) -> bool {
        self.file.as_ref().is_some_and(File::is_saving)
    }

    /// The try, when it is what the playback shows.
    fn shown_try(&self) -> Option<&Tried> {
        self.tried.as_deref().filter(|_| self.playback.show == Show::Tried)
    }
}

pub fn ui(ui: &mut Ui, cx: &mut Cx<'_>, state: &mut State) {
    if ui.input(|input| input.pointer.any_pressed()) {
        // What was typed until now is a step of its own.
        state.history.settle(false);
    }
    follow_file(ui.ctx(), state);
    follow_trial(state);
    follow_stack(cx, state);
    keys(ui, state);

    toolbar(ui, cx, state);
    let width = ui.available_width();
    egui::Panel::left("plays side").default_size(250.0).size_range(180.0..=(0.5 * width).max(181.0)).show(
        ui,
        |ui| {
            let timing = timed(state);
            let ball = state.spot().or(state.ball).unwrap_or(Vec2::new(3000.0, 3000.0));
            let mut side = Side {
                book: &mut state.history.book,
                chosen: &mut state.chosen,
                selected: &mut state.selected,
                ball,
                field: &FIELD,
                timing: timing.as_ref(),
            };
            side::list(ui, &mut side);
            ui.separator();
            side::properties(ui, &mut side);
        },
    );
    // The play may be gone, or have fewer points, after an edit or an undo.
    state.chosen = state.chosen.min(state.history.book.list.len().saturating_sub(1));
    let selected = state.selected;
    state.selected =
        selected.filter(|point| state.play().is_some_and(|play| edit::place(play, *point).is_some()));

    egui::Panel::bottom("plays bar").resizable(false).show(ui, |ui| playback(ui, cx, state));
    egui::CentralPanel::default().frame(egui::Frame::NONE).show(ui, |ui| field(ui, state));

    let is_editing = ui.input(|input| input.pointer.any_down()) || ui.ctx().egui_wants_keyboard_input();
    state.history.settle(is_editing);
}

/// The drawn play's timing for where the ball is.
fn timed(state: &State) -> Option<Timing> {
    Some(timing(state.play()?, state.spot()?, &state.pace))
}

fn follow_file(ctx: &egui::Context, state: &mut State) {
    if let Some(picked) = state.picking.as_ref().and_then(|picking| picking.try_recv().ok()) {
        state.picking = None;
        let is_busy = state.is_unsaved() || state.is_saving();
        match picked {
            // The dialog does not stop anybody from editing in the meantime.
            Some(_) if is_busy => {
                state.problems.push("The other file was not opened: save or undo the edits first.".into());
            }
            Some(path) => {
                state.path = path;
                state.file = None;
                state.in_file = None;
            }
            None => {}
        }
    }
    if state.file.is_none() {
        let wake = ctx.clone();
        match File::open(&state.path, move || wake.request_repaint()) {
            Ok(file) => state.file = Some(file),
            Err(error) => state.problems = vec![format!("Cannot open {}: {error}", state.path.display())],
        }
    }
    while let Some(contents) = state.file.as_mut().and_then(File::poll) {
        let was_unsaved = state.is_unsaved();
        state.pace = contents.pace;
        state.problems = contents.problems;
        if state.in_file.is_none() {
            state.history.restart(*contents.book);
            if let Some((draft, base)) = state.draft.take() {
                *state.history.book = draft;
                state.base = Some(Box::new(base));
            }
        } else if !was_unsaved && contents.saved.is_none() {
            // Somebody else changed the file. It can be undone like an edit.
            state.history.book = contents.book.clone();
        }
        state.in_file = Some(contents.book);
        if contents.saved == Some(true) {
            state.base = state.in_file.clone();
        }
    }
    if !state.is_unsaved() && state.base != state.in_file {
        state.base = state.in_file.clone();
    }
}

fn follow_trial(state: &mut State) {
    let Some(outcome) = state.trial.as_ref().and_then(Trial::poll) else { return };
    state.trial = None;
    match outcome {
        Ok(tried) => {
            state.playback.show(Show::Tried, bar::tried_range(&tried), true);
            state.tried = Some(tried);
        }
        Err(problem) => state.trial_problem = Some(problem),
    }
}

fn follow_stack(cx: &Cx<'_>, state: &mut State) {
    if !cx.stack.live {
        state.in_use = InUse::default();
    } else if state.in_use.generation != Some(cx.config.generation) {
        let book = cx.config.value(LIST).and_then(|list| file::recorded(&list.text));
        state.in_use = InUse { generation: Some(cx.config.generation), book: book.map(Box::new) };
    }
}

fn save_file(state: &mut State) {
    if let (Some(file), Some(in_file)) = (&mut state.file, &state.in_file) {
        file.save(&state.history.book, in_file);
    }
}

/// Undo, redo, save, copy, delete and the playback, while the pointer is over the pane.
fn keys(ui: &mut Ui, state: &mut State) {
    if ui.ctx().egui_wants_keyboard_input()
        || state.before_drag.is_some()
        || !ui.rect_contains_pointer(ui.max_rect())
    {
        return;
    }
    let pressed = |modifiers, key| ui.input_mut(|input| input.consume_key(modifiers, key));
    let redo = pressed(Modifiers::COMMAND | Modifiers::SHIFT, Key::Z) || pressed(Modifiers::COMMAND, Key::Y);
    if redo {
        state.history.redo();
    }
    if pressed(Modifiers::COMMAND, Key::Z) {
        state.history.undo();
    }
    if pressed(Modifiers::COMMAND, Key::S) && state.is_unsaved() && !state.is_saving() {
        save_file(state);
    }
    if pressed(Modifiers::COMMAND, Key::D) {
        side::duplicate(&mut Side {
            book: &mut state.history.book,
            chosen: &mut state.chosen,
            selected: &mut state.selected,
            ball: Vec2::ZERO,
            field: &FIELD,
            timing: None,
        });
    }
    if (pressed(Modifiers::NONE, Key::Delete) || pressed(Modifiers::NONE, Key::Backspace))
        && let Some(point) = state.selected
        && let Some(play) = state.history.book.list.get_mut(state.chosen)
    {
        state.selected = edit::remove(play, point);
    }
    if pressed(Modifiers::NONE, Key::P)
        && let Some(range) = range(state)
    {
        state.playback.toggle(range);
    }
    if pressed(Modifiers::NONE, Key::F) {
        state.fitted = true;
    }
}

fn toolbar(ui: &mut Ui, cx: &mut Cx<'_>, state: &mut State) {
    egui::Panel::top("plays top").show(ui, |ui| {
        ui.horizontal_wrapped(|ui| {
            let name = state.path.display().to_string();
            let unsaved = state.is_unsaved();
            let can_open = state.picking.is_none() && !unsaved && !state.is_saving();
            let open = ui.add_enabled(can_open, Button::new(name));
            let open = open.on_hover_text("The configuration file that the plays are in. Click for another");
            if open.on_disabled_hover_text("Save or undo first").clicked() {
                pick_file(ui.ctx(), state);
            }
            let text = if unsaved { RichText::new("Save").strong() } else { RichText::new("Save") };
            let hint = if cx.stack.live {
                "Ctrl+S. A stack that runs with this file uses the plays at once"
            } else {
                "Ctrl+S"
            };
            if ui.add_enabled(unsaved && !state.is_saving(), Button::new(text)).on_hover_text(hint).clicked()
            {
                save_file(state);
            }
            let undo =
                ui.add_enabled(state.history.can_undo(), Button::new(icons::with(icons::UNDO, "Undo")));
            if undo.on_hover_text("Ctrl+Z").clicked() {
                state.history.undo();
            }
            let redo =
                ui.add_enabled(state.history.can_redo(), Button::new(icons::with(icons::REDO, "Redo")));
            if redo.on_hover_text("Ctrl+Shift+Z").clicked() {
                state.history.redo();
            }
            ui.separator();
            ui.toggle_value(&mut state.mirrored, icons::with(icons::FLIP, "Other side")).on_hover_text(
                "Show the play for a free kick on the other side of the field, where it is played mirrored",
            );
            if icons::button(ui, icons::FIT, "Show the whole field (F)").clicked() {
                state.fitted = true;
            }
            if unsaved {
                let note = if state.is_changed_outside() {
                    "Not saved, and the file has other changes now: a save replaces them"
                } else {
                    "Not saved"
                };
                ui.colored_label(ui.visuals().warn_fg_color, note);
                let take = state.is_changed_outside() && ui.button(TAKE).on_hover_text(TAKE_HINT).clicked();
                if let Some(in_file) = state.in_file.as_ref().filter(|_| take) {
                    // One step, so that the edits here can be had back.
                    state.history.book.clone_from(in_file);
                }
            } else if let Some(note) = stack_note(cx, state) {
                ui.colored_label(ui.visuals().warn_fg_color, note);
            }
        });
        for problem in &state.problems {
            ui.colored_label(ui.visuals().error_fg_color, problem);
        }
    });
}

/// What to know when the stack that is on the screen plays with other plays than the file has.
fn stack_note(cx: &Cx<'_>, state: &State) -> Option<&'static str> {
    if !cx.stack.live {
        return None;
    }
    let (in_file, in_use) = (state.in_file.as_ref()?, state.in_use.book.as_ref()?);
    (in_file.list != in_use.list).then_some("The running stack uses other plays than this file has")
}

fn pick_file(ctx: &egui::Context, state: &mut State) {
    let (sender, receiver) = channel();
    let dir = state.path.parent().map(Path::to_path_buf);
    let ctx = ctx.clone();
    let spawned = std::thread::Builder::new().name("dialog".into()).spawn(move || {
        let dialog =
            rfd::AsyncFileDialog::new().set_title("Open a configuration").add_filter("TOML", &["toml"]);
        let dialog = match dir.filter(|dir| dir.is_dir()) {
            Some(dir) => dialog.set_directory(dir),
            None => dialog,
        };
        let picked = crate::block_on(dialog.pick_file());
        // The window may be gone by now; then nobody is asking any more.
        let _ = sender.send(picked.map(|file| file.path().to_path_buf()));
        ctx.request_repaint();
    });
    match spawned {
        Ok(_) => state.picking = Some(receiver),
        Err(error) => state.problems = vec![format!("Cannot show a dialog: {error}")],
    }
}

/// The times that the playback goes through.
fn range(state: &State) -> Option<(f32, f32)> {
    match state.shown_try() {
        Some(tried) => Some(bar::tried_range(tried)),
        None => Some(bar::drawn_range(&timed(state)?, state.play()?.runners.len())),
    }
}

fn playback(ui: &mut Ui, cx: &mut Cx<'_>, state: &mut State) {
    let Some(range) = range(state) else { return };
    let seconds = ui.input(|input| input.stable_dt).min(0.1);
    state.playback.advance(seconds, range);
    if state.playback.playing {
        ui.ctx().request_repaint();
    }
    ui.add_space(3.0);
    ui.horizontal_wrapped(|ui| {
        let name = if state.playback.playing { "Pause" } else { "Play" };
        if ui.add(Button::new(name).min_size(egui::vec2(48.0, 0.0))).on_hover_text("P").clicked() {
            state.playback.toggle(range);
        }
        for speed in [0.25, 0.5, 1.0] {
            ui.selectable_value(&mut state.playback.speed, speed, format!("{speed}x"));
        }
        ui.separator();
        show_buttons(ui, state);
        ui.separator();
        trial_controls(ui, cx, state);
    });
    match state.tried.as_deref().filter(|_| state.playback.show == Show::Tried) {
        Some(tried) => {
            bar::tried(ui, tried, &mut state.playback);
            if Some(&tried.setup.play) != state.history.book.list.get(state.chosen) {
                ui.colored_label(ui.visuals().warn_fg_color, "This try was of another version of the play");
            }
            ui.label(tried.report.lines().collect::<Vec<_>>().join(".  ") + ".");
        }
        None => {
            if let (Some(timing), Some(play)) = (timed(state), state.play().copied()) {
                bar::drawn(ui, &play, &timing, &mut state.selected, &mut state.playback);
            }
        }
    }
    if let Some(problem) = &state.trial_problem {
        ui.colored_label(ui.visuals().error_fg_color, problem);
    }
}

fn show_buttons(ui: &mut Ui, state: &mut State) {
    let show = state.playback.show;
    let drawn = ui.selectable_label(show == Show::Drawn, "As drawn");
    if drawn.on_hover_text("Robots that do everything as drawn").clicked() && show != Show::Drawn {
        state.playback.show(Show::Drawn, (0.0, 0.0), false);
    }
    let button = ui.add_enabled(state.tried.is_some(), Button::selectable(show == Show::Tried, "As tried"));
    let button = button.on_hover_text("What the simulator made of it");
    if button.on_disabled_hover_text("Nothing was tried yet").clicked()
        && show != Show::Tried
        && let Some(tried) = &state.tried
    {
        state.playback.show(Show::Tried, bar::tried_range(tried), false);
    }
}

fn trial_controls(ui: &mut Ui, cx: &mut Cx<'_>, state: &mut State) {
    if state.trial.is_some() {
        ui.spinner();
        ui.label("Trying");
        if ui.button("Cancel").clicked() {
            state.trial = None;
        }
        return;
    }
    let is_fine = state.play().is_some_and(|play| faults(play, &FIELD).is_empty());
    let button = ui.add_enabled(is_fine, Button::new(RichText::new("Try it").strong()));
    let button = button.on_hover_text("Play this free kick in the simulator, with the real AI on both sides");
    if button.on_disabled_hover_text("The play has a mistake").clicked() {
        start_trial(ui.ctx(), state);
    }
    ui.add(egui::DragValue::new(&mut state.opponents).range(0..=11).speed(0.05).suffix(" opponents"));
    ui.add(egui::DragValue::new(&mut state.seed).speed(0.05).prefix("seed "))
        .on_hover_text("Another seed gives another course of the same free kick");
    if let Some(tried) = state.tried.as_deref().filter(|_| state.playback.show == Show::Tried) {
        let open = ui.button("Open in the field pane");
        if open.on_hover_text("With everything the AI drew and logged").clicked() {
            state.scratch.keep(&tried.session);
            cx.actions.push(Action::Open(tried.session.clone()));
            cx.actions.push(Action::Focus(Pane::Field));
        }
    }
}

fn start_trial(ctx: &egui::Context, state: &mut State) {
    let (Some(play), Some(spot)) = (state.play().copied(), state.spot()) else { return };
    state.trial_problem = None;
    let ball = if state.mirrored { Vec2::new(spot.x, -spot.y) } else { spot };
    let setup =
        Setup { config: state.path.clone(), play, ball, opponents: state.opponents, seed: state.seed };
    let ctx = ctx.clone();
    let shown = state.tried.as_ref().map(|tried| tried.session.as_path());
    match trial::start(setup, &mut state.scratch, shown, move || ctx.request_repaint()) {
        Ok(trial) => state.trial = Some(trial),
        Err(error) => state.trial_problem = Some(format!("Cannot start a thread: {error}")),
    }
}

/// The field with the play on it.
fn field(ui: &mut Ui, state: &mut State) {
    let (response, painter) = ui.allocate_painter(ui.available_size(), Sense::click_and_drag());
    let rect = response.rect;
    if response.is_pointer_button_down_on() {
        // A text field keeps the keys until something else is clicked, and a drag is no click.
        ui.memory_mut(|memory| memory.stop_text_input());
    }
    if state.fitted {
        // The run-off beyond the lines has nothing to show but the goals.
        state.camera.fit(rect, FIELD.playing_area(1.5 * FIELD.goal_depth).max);
    }
    let mut view = View { rect, camera: state.camera, mirrored: state.mirrored };
    let Some(ball) = state.spot() else {
        canvas::ground(&painter, &view, &FIELD);
        return crate::widgets::centred_note(ui, rect, "No play is chosen.");
    };
    if state.shown_try().is_some() {
        state.grab.cancel(&response);
        state.before_drag = None;
        state.hot = None;
    } else {
        drag(&response, &view, ball, state);
    }
    move_camera(ui, &response, state);
    view.camera = state.camera;

    canvas::ground(&painter, &view, &FIELD);
    let (Some(play), Some(timing)) = (state.play(), timed(state)) else { return };
    let ball = play.spot(&FIELD, state.ball);
    let faults = faults(play, &FIELD);
    match state.shown_try() {
        Some(tried) => {
            // The play that was tried, on the side where it was.
            let view = View { mirrored: tried.setup.ball.y < 0.0, ..view };
            let ball = view.turn(tried.setup.ball);
            let pass = playbook::pass(&state.pace.ball, ball, &tried.setup.play.ball);
            let look = Look { selected: None, hot: None, faults: &[], faint: true };
            canvas::play(&painter, &view, &tried.setup.play, ball, &pass, &look);
            canvas::tried(&painter, &view, tried, state.playback.time);
            canvas::teams(&painter, &view);
        }
        None => {
            canvas::area(&painter, &view, play, state.hot);
            let look = Look { selected: state.selected, hot: state.hot, faults: &faults, faint: false };
            canvas::play(&painter, &view, play, ball, &timing.pass, &look);
            canvas::ball(&painter, &view, ball, state.hot == Some(Part::Ball));
            // At its beginning everybody is at its start, where the play is drawn already.
            if state.playback.playing || state.playback.time > 0.0 {
                let time = Duration::from_secs_f32(state.playback.time);
                canvas::drawn(&painter, &view, play, ball, &timing, time);
            }
            hint(&painter, &response, &view, state, &timing);
        }
    }
    if state.shown_try().is_none() {
        clicks(&response, &view, state);
    }
}

/// Lets go of the ball, the kick, the runners' points and the area be dragged.
fn drag(response: &Response, view: &View, ball: Vec2, state: &mut State) {
    let Some(play) = state.history.book.list.get_mut(state.chosen) else {
        state.grab.cancel(response);
        return;
    };
    // Bending a leg changes the play, but what is held stays the leg of the play before.
    let found = |at: Vec2, reach: f32| {
        let part = edit::part_at(play, ball, state.selected, view.turn(at), reach);
        part.map(|(part, place)| (part, view.turn(place)))
    };
    let did = state.grab.update(response, view.rect, &view.camera, found);
    state.hot = None;
    let (part, to, dropped) = match did {
        Did::Nothing => {
            state.before_drag = None;
            return;
        }
        Did::Over(part) => {
            state.hot = Some(part);
            response.ctx.set_cursor_icon(CursorIcon::Grab);
            return;
        }
        Did::Moving(part, to) => (part, to, false),
        Did::Dropped(part, to) => (part, to, true),
    };
    response.ctx.set_cursor_icon(CursorIcon::Grabbing);
    let to = view.turn(to);
    let before = state.before_drag.get_or_insert_with(|| Box::new(*play));
    *play = edit::moved(before, part, to, &FIELD);
    state.hot = Some(part);
    match part {
        Part::Ball => state.ball = Some(to),
        Part::Point(point) | Part::Leg(point) => {
            state.selected = Some(point);
            state.hot = Some(Part::Point(point));
        }
        _ => {}
    }
    if dropped {
        state.before_drag = None;
    }
}

/// Selects with a click, adds to a run with a double-click, and has a menu for the rest.
fn clicks(response: &Response, view: &View, state: &mut State) {
    let at = |pos| view.turn(view.camera.to_field(view.rect, pos));
    let hot = state.hot;
    let pos = response.interact_pointer_pos();
    let selected = state.selected;
    if let (true, Some(pos), None, Some(point)) = (response.double_clicked(), pos, hot, selected)
        && let Some(play) = state.history.book.list.get_mut(state.chosen)
    {
        state.selected = edit::append(play, point.runner, at(pos), &FIELD).or(selected);
    } else if let (true, Some(Part::Point(point))) = (response.clicked(), hot) {
        state.selected = Some(point);
    }
    if response.secondary_clicked()
        && let Some(pos) = pos
    {
        state.menu = (at(pos), hot);
        if let Some(Part::Point(point)) = hot {
            state.selected = Some(point);
        }
    }
    response.context_menu(|ui| menu(ui, state));
}

fn menu(ui: &mut Ui, state: &mut State) {
    let (at, part) = state.menu;
    let Some(play) = state.history.book.list.get_mut(state.chosen) else { return };
    let clicked = |ui: &mut Ui, text: String| {
        let clicked = ui.button(text).clicked();
        if clicked {
            ui.close();
        }
        clicked
    };
    if let Some(Part::Point(point)) = part {
        let name = letter(point.runner);
        if point.index > 0 && clicked(ui, format!("Delete point {} of {name}", point.index)) {
            state.selected = edit::remove(play, point);
        }
        if clicked(ui, format!("Delete runner {name}")) {
            state.selected = edit::remove(play, Point { index: 0, ..point });
        }
        ui.separator();
    }
    let has_room = |slot: &u8| play.runners.get(usize::from(*slot)).is_some_and(edit::has_room);
    if let Some(runner) = state.selected.map(|point| point.runner).filter(has_room)
        && clicked(ui, format!("Runner {} goes on to here", letter(runner)))
    {
        state.selected = edit::append(play, runner, at, &FIELD);
    }
    if play.runners.len() < playbook::MAX_RUNNERS && clicked(ui, "New runner here".into()) {
        state.selected = edit::add_runner(play, at, &FIELD);
    }
    if clicked(ui, "Kick the ball here".into()) {
        *play = edit::moved(play, Part::Target, at, &FIELD);
    }
    if clicked(ui, "Free kick from here".into()) {
        state.ball = Some(at);
    }
}

/// What the pointer is at, and otherwise what can be done.
fn hint(painter: &egui::Painter, response: &Response, view: &View, state: &State, timing: &Timing) {
    let corner = view.rect.left_bottom() + egui::vec2(6.0, -6.0);
    let help = match state.selected {
        Some(point) => format!(
            "Double-click adds a point to runner {}. Drag the small ring in a leg to bend it. Delete takes a point away.",
            letter(point.runner)
        ),
        None => "Drag anything. Click a runner to add to its run. Right-click for more.".to_string(),
    };
    canvas::label(painter, corner, egui::Align2::LEFT_BOTTOM, &help);
    let (Some(part), Some(pos), Some(play)) = (state.hot, response.hover_pos(), state.play()) else { return };
    let place = |at: Vec2| {
        let at = view.turn(at);
        format!("({:.0}, {:.0})", at.x + 0.0, at.y + 0.0)
    };
    let text = match part {
        Part::Ball => format!("Free kick from {}", place(play.spot(&FIELD, state.ball))),
        Part::Target => {
            let miss = timing.pass.miss;
            let short =
                if miss > 50.0 { format!(", the ball stops {miss:.0} mm short") } else { String::new() };
            format!("Kick to {}{short}", place(play.ball.target))
        }
        Part::Point(point) => {
            let Some(at) = edit::place(play, point) else { return };
            let what = if point.index == 0 { "start".to_string() } else { format!("point {}", point.index) };
            format!("{} {what} {}", letter(point.runner), place(at))
        }
        Part::Leg(_) => "Drag to bend".to_string(),
        Part::Area { .. } => "Where the ball has to be for this play".to_string(),
    };
    canvas::label(painter, pos + egui::vec2(14.0, -10.0), egui::Align2::LEFT_BOTTOM, &text);
}

/// Wheel and drag, as on the field pane.
fn move_camera(ui: &Ui, response: &Response, state: &mut State) {
    let view: Rect = response.rect;
    if response.contains_pointer() {
        let (scroll, pinch, pointer) =
            ui.input(|input| (input.smooth_scroll_delta().y, input.zoom_delta(), input.pointer.hover_pos()));
        let factor = (scroll * ZOOM_PER_POINT).exp() * pinch;
        if let Some(pos) = pointer.filter(|_| factor != 1.0) {
            state.camera.zoom_about(view, pos, factor);
            state.fitted = false;
        }
    }
    if !state.grab.is_held() && response.dragged() {
        state.camera.pan(response.drag_delta());
        state.fitted = false;
    }
}

pub fn save(state: &State, out: &mut Table) {
    out["file"] = value(state.path.display().to_string());
    out["chosen"] = value(state.chosen as i64);
    out["opponents"] = value(i64::from(state.opponents));
    out["mirrored"] = value(state.mirrored);
    // What is not saved survives a window that was closed by mistake.
    let edits = state.base.as_deref().filter(|_| state.is_unsaved()).map(|base| (&*state.history.book, base));
    if let Some((draft, base)) = state.draft.as_ref().map(|(draft, base)| (draft, base)).or(edits) {
        out["draft"] = value(config::to_text(draft));
        out["draft_base"] = value(config::to_text(base));
    }
}

pub fn load(table: &Table) -> State {
    let mut state = State::default();
    if let Some(path) = settings::get_str(table, "file").filter(|path| !path.is_empty()) {
        state.path = PathBuf::from(path);
    }
    state.chosen = settings::get_i64(table, "chosen").and_then(|chosen| chosen.try_into().ok()).unwrap_or(0);
    let opponents = settings::get_i64(table, "opponents").unwrap_or(11);
    state.opponents = opponents.clamp(0, 11) as u8;
    state.mirrored = settings::get_bool(table, "mirrored").unwrap_or(false);
    let book = |name| {
        let (book, problems) = config::from_text::<Playbook>(settings::get_str(table, name)?);
        problems.is_empty().then_some(book)
    };
    // Without a base the file counts as changed, and the pane warns of that.
    state.draft = book("draft").map(|draft| (draft, book("draft_base").unwrap_or_default()));
    state
}

#[cfg(test)]
mod tests;
