//! The pane as a person uses it, in a window that is not there.

use super::*;
use crate::panes::Stack;
use crate::sites::SiteFilter;
use crate::testing::TempDir;
use crate::transport::Transport;
use crate::widgets::icons;
use egui::{Event, PointerButton, Pos2, vec2};

const THREE: &str = r#"
soccer.plays.list = [
  { name = "one", runners = [{ start = [1230.0, 0.0], run = [[1000.0, -1000.0]] }] },
  { name = "two" },
  { name = "three" },
]
"#;

struct Window {
    ctx: egui::Context,
    time: f64,
    /// Every text of the last frame, with its middle.
    texts: Vec<(String, Pos2)>,
    state: State,
}

impl Window {
    /// Shows the pane with a file, once it was read.
    fn open(path: &Path) -> Self {
        Self::with(State { path: path.to_path_buf(), ..State::default() })
    }

    fn with(state: State) -> Self {
        let mut window = Self { ctx: egui::Context::default(), time: 0.0, texts: vec![], state };
        window.wait(|state| state.in_file.is_some());
        window
    }

    /// The window is closed, and another one opened later.
    fn close(self) -> Table {
        let mut table = Table::new();
        save(&self.state, &mut table);
        let doc: toml_edit::DocumentMut = table.to_string().parse().unwrap();
        doc.as_table().clone()
    }

    fn frame(&mut self, events: Vec<Event>) {
        self.time += 0.05;
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1400.0, 1000.0))),
            time: Some(self.time),
            events,
            focused: true,
            ..Default::default()
        };
        let state = &mut self.state;
        let mut output = self.ctx.run_ui(input, |ui| {
            let mut held = Default::default();
            let mut cx = Cx {
                session: None,
                stack: Stack::none(&mut held),
                simulator: Default::default(),
                transport: &mut Transport::default(),
                ops: &Default::default(),
                config: &Default::default(),
                selected: &mut None,
                gamepad: &Default::default(),
                pick: &mut Default::default(),
                step_by: &mut None,
                sites: &mut SiteFilter::default(),
                switched: &Default::default(),
                actions: &mut vec![],
                gl: None,
                root: Path::new("."),
            };
            super::ui(ui, &mut cx, state);
        });
        output.textures_delta.clear();
        self.texts.clear();
        for shape in &output.shapes {
            if let egui::Shape::Text(text) = &shape.shape {
                self.texts.push((text.galley.text().to_string(), text.visual_bounding_rect().center()));
            }
        }
    }

    /// Where each `text` is, from top to bottom.
    fn find(&self, text: &str) -> Vec<Pos2> {
        let mut found: Vec<_> =
            self.texts.iter().filter(|(shown, _)| shown == text).map(|(_, at)| *at).collect();
        found.sort_by(|a, b| a.y.total_cmp(&b.y));
        found
    }

    fn press(&mut self, pos: Pos2, button: PointerButton, pressed: bool) {
        self.frame(vec![Event::PointerButton { pos, button, pressed, modifiers: Modifiers::NONE }]);
    }

    fn drag(&mut self, from: Pos2, to: Pos2, button: PointerButton) {
        // Long enough after the last one to be no double-click.
        self.time += 1.0;
        self.frame(vec![Event::PointerMoved(from)]);
        self.frame(vec![]);
        self.press(from, button, true);
        if from != to {
            self.frame(vec![Event::PointerMoved(from.lerp(to, 0.5))]);
            self.frame(vec![Event::PointerMoved(to)]);
        }
        self.press(to, button, false);
        self.frame(vec![]);
        self.frame(vec![]);
    }

    fn click(&mut self, pos: Pos2, button: PointerButton) {
        self.drag(pos, pos, button);
    }

    fn key(&mut self, key: Key, modifiers: Modifiers) {
        for pressed in [true, false] {
            self.frame(vec![Event::Key { key, physical_key: None, pressed, repeat: false, modifiers }]);
        }
    }

    fn wait(&mut self, done: impl Fn(&State) -> bool) {
        let start = std::time::Instant::now();
        while !done(&self.state) {
            assert!(start.elapsed().as_secs() < 20, "it never came to that: {:?}", self.state.problems);
            self.frame(vec![]);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        // Some widgets have their places only in the second frame.
        self.frame(vec![]);
        self.frame(vec![]);
    }

    fn weigh(&mut self, weight: f32) {
        self.state.history.book.list[0].weight = weight;
        self.frame(vec![]);
    }

    fn weight(&self) -> f32 {
        self.state.history.book.list[0].weight
    }

    fn names(&self) -> Vec<String> {
        self.state.history.book.list.iter().map(|play| play.name.to_string()).collect()
    }
}

/// A directory with a file that has [`THREE`].
fn file(label: &str) -> (TempDir, PathBuf) {
    let dir = TempDir::new(label);
    std::fs::create_dir_all(dir.path()).unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(&path, THREE).unwrap();
    (dir, path)
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap()
}

/// As if somebody else had added a play.
fn add_theirs(path: &Path) {
    let text = THREE.replace("\n]\n", "\n  { name = \"theirs\" },\n]\n");
    std::fs::write(path, text).unwrap();
}

#[test]
fn a_play_is_deleted_from_its_menu() {
    let (_dir, path) = file("plays-menu");
    let mut window = Window::open(&path);
    window.click(window.find("one")[0], PointerButton::Secondary);
    // One is above the list, and one in the menu.
    window.click(window.find(&icons::with(icons::DELETE, "Delete"))[1], PointerButton::Primary);
    assert_eq!(window.names(), ["two", "three"]);
    window.state.history.undo();
    assert_eq!(window.names(), ["one", "two", "three"]);
}

#[test]
fn a_text_and_the_drags_after_it_are_steps_of_their_own() {
    let (_dir, path) = file("plays-steps");
    let mut window = Window::open(&path);
    // The first is in the list, the second in the field for the name.
    window.click(window.find("one")[1], PointerButton::Primary);
    window.frame(vec![Event::Text("X".into())]);
    assert!(window.names()[0].contains('X') && window.ctx.egui_wants_keyboard_input());
    let start = |window: &Window| window.state.history.book.list[0].runners[0].start;
    let mut starts = vec![start(&window)];
    for _ in 0..2 {
        // The letters of the list and of the timeline are further to the left.
        let runner = window.find("A").into_iter().find(|at| at.x > 400.0).unwrap();
        window.drag(runner, runner + vec2(30.0, 20.0), PointerButton::Primary);
        starts.push(start(&window));
    }
    assert!(starts[0] != starts[1] && starts[1] != starts[2], "{starts:?}");
    // The field for the name has let go of the keys.
    let undo = Modifiers::COMMAND | Modifiers::CTRL;
    window.key(Key::Z, undo);
    assert_eq!(start(&window), starts[1]);
    window.key(Key::Z, undo);
    assert!(start(&window) == starts[0] && window.names()[0].contains('X'));
    window.key(Key::Z, undo);
    assert!(window.names()[0] == "one" && !window.state.history.can_undo());
}

#[test]
fn a_try_that_ends_during_a_drag_leaves_the_keys_alone() {
    let (_dir, path) = file("plays-drag-try");
    let mut window = Window::open(&path);
    let runner = window.find("A").into_iter().find(|at| at.x > 400.0).unwrap();
    window.frame(vec![Event::PointerMoved(runner)]);
    window.frame(vec![]);
    window.press(runner, PointerButton::Primary, true);
    window.frame(vec![Event::PointerMoved(runner + vec2(30.0, 20.0))]);
    assert!(window.state.before_drag.is_some());
    let play = *window.state.play().unwrap();
    window.state.tried = Some(Box::new(Tried {
        setup: Setup { config: path.clone(), play, ball: Vec2::ZERO, opponents: 0, seed: 0 },
        report: String::new(),
        session: PathBuf::new(),
        frames: vec![trial::Frame { time: 0.0, ball: None, robots: vec![] }],
        given: None,
        in_play: None,
    }));
    window.state.playback.show(Show::Tried, (0.0, 0.0), false);
    window.frame(vec![]);
    window.press(runner, PointerButton::Primary, false);
    window.frame(vec![]);
    window.key(Key::Z, Modifiers::COMMAND | Modifiers::CTRL);
    assert!(!window.state.is_unsaved() && window.state.history.can_redo(), "the drag was undone");
}

#[test]
fn a_change_from_outside_is_shown_or_warned_of() {
    let (_dir, path) = file("plays-outside");
    let mut window = Window::open(&path);
    // Without edits here the pane shows what the file says now.
    add_theirs(&path);
    window.wait(|state| state.history.book.list.len() == 4);
    assert!(!window.state.is_unsaved());

    window.weigh(5.0);
    assert!(window.state.is_unsaved() && !window.state.is_changed_outside());
    std::fs::write(&path, THREE.replace("\"two\"", "\"two\", wieght = 3.0")).unwrap();
    window.wait(State::is_changed_outside);
    assert_eq!((window.weight(), window.names().len()), (5.0, 4));

    // Theirs can be taken instead, and that can be undone.
    window.click(window.find(TAKE)[0], PointerButton::Primary);
    assert!(window.weight() == 10.0 && !window.state.is_unsaved());
    window.state.history.undo();
    assert_eq!(window.weight(), 5.0);
    // Whoever took them has seen them, so there is no warning any more. The rest needs it.
    assert!(!window.state.is_changed_outside());
    window.state.base = None;

    // A play that cannot be read would be lost.
    save_file(&mut window.state);
    window.wait(|state| !state.is_saving());
    assert!(read(&path).contains("wieght") && window.state.is_changed_outside());
    std::fs::write(&path, THREE).unwrap();
    window.wait(|state| state.problems.is_empty());
    assert!(window.state.is_changed_outside());
    save_file(&mut window.state);
    window.wait(|state| !state.is_saving());
    assert!(!window.state.is_unsaved() && read(&path).contains("theirs"));
    window.weigh(6.0);
    assert!(!window.state.is_changed_outside());
}

#[test]
fn edits_survive_a_restart() {
    let (_dir, path) = file("plays-restart");
    let mut window = Window::open(&path);
    assert!(load(&window.close()).draft.is_none());
    window = Window::open(&path);
    window.state.opponents = 3;
    window.state.mirrored = true;
    window.weigh(5.0);
    // A window in between in which nobody looks at the pane.
    let mut unseen = Table::new();
    save(&load(&window.close()), &mut unseen);
    window = Window::with(load(&unseen));
    let State { opponents, mirrored, .. } = window.state;
    assert_eq!((window.weight(), opponents, mirrored), (5.0, 3, true));
    assert!(window.state.is_unsaved() && !window.state.is_changed_outside());

    // Somebody changes the file while no window is open.
    let settings = window.close();
    add_theirs(&path);
    window = Window::with(load(&settings));
    assert!(window.weight() == 5.0 && window.state.is_changed_outside());
    window.state.history.undo();
    assert_eq!((window.weight(), window.names().len()), (10.0, 4), "the draft can be undone");
}

#[test]
fn edits_during_a_save_stay() {
    let (_dir, path) = file("plays-during");
    let mut window = Window::open(&path);
    window.weigh(5.0);
    save_file(&mut window.state);
    window.state.history.undo();
    window.wait(|state| !state.is_saving());
    assert!(window.weight() == 10.0 && window.state.is_unsaved(), "the undo was undone");
    assert!(read(&path).contains("weight = 5.0") && !window.state.is_changed_outside());
}

#[test]
fn another_file_is_not_opened_over_edits() {
    let (dir, path) = file("plays-pick");
    let other = dir.path().join("other.toml");
    std::fs::write(&other, "").unwrap();
    let mut window = Window::open(&path);
    let pick = |window: &mut Window, picked: Option<&PathBuf>| {
        let (sender, receiver) = channel();
        window.state.picking = Some(receiver);
        sender.send(picked.cloned()).unwrap();
        window.frame(vec![]);
    };
    window.weigh(5.0);
    pick(&mut window, None);
    assert!(window.state.problems.is_empty(), "nothing was picked");
    pick(&mut window, Some(&other));
    assert_eq!((window.weight(), &window.state.path, window.state.problems.len()), (5.0, &path, 1));
    window.state.history.undo();
    pick(&mut window, Some(&other));
    window.wait(|state| state.in_file.is_some());
    assert!(window.state.path != path && window.names().is_empty());
}

#[test]
fn broken_settings_give_the_defaults() {
    let text = "file = 3\nchosen = -4\nopponents = 400\ndraft = \"list = 3\"";
    let doc: toml_edit::DocumentMut = text.parse().unwrap();
    let state = load(doc.as_table());
    assert_eq!((state.path.as_path(), state.chosen, state.opponents), (Path::new(DEFAULT_FILE), 0, 11));
    assert!(state.draft.is_none());
}
