//! The gamepad: where its sticks and buttons are, read by a thread of its own.
//!
//! What it may do is little. The left stick, the right stick, the triggers and two buttons
//! work a robot on the bench for as long as a person has switched that on in the Robots pane
//! (`panes::robots::orders`). Start is the emergency stop, always. Nothing on a gamepad lifts a
//! stop or a halt.
//!
//! The stop goes from this thread straight to the connection to the stack, so it does not
//! wait for a frame of a window that hangs or is not drawn.
//!
//! One gamepad is used at a time: the first one found, until it is gone.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use base::Vec2;

use crate::link::{Link, Stopper};

#[cfg(target_os = "linux")]
#[path = "linux.rs"]
mod system;
#[cfg(not(target_os = "linux"))]
#[path = "gilrs.rs"]
mod system;

/// How often a gamepad is looked for while there is none.
const SEARCH: Duration = Duration::from_secs(1);
/// A stick or trigger that is moved less than this far does nothing: they do not come back
/// to exactly the middle.
const DEAD: f32 = 0.18;
/// A gamepad on which nothing changed for this long while it was not let go may have lost its
/// radio: the system goes on reporting the last position. A stick that a person holds at its end
/// all that time looks the same, so that ends too.
const SILENT: Duration = Duration::from_secs(5);

/// Where everything on a gamepad is. The default is a gamepad that nobody touches.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Reading {
    /// The sticks, -1 to 1 per axis, x to the right and y away from the person.
    pub left: Vec2,
    pub right: Vec2,
    /// The trigger that is pulled further, 0 to 1.
    pub trigger: f32,
    /// The lower one of the four buttons on the right: A, or the cross.
    pub south: bool,
    /// The right one of them: B, or the circle.
    pub east: bool,
    /// Start, also called Menu or Options.
    pub start: bool,
}

impl Reading {
    /// The left stick with its dead middle taken out, at most 1 long. A diagonal is as fast as
    /// straight ahead.
    pub fn drive(&self) -> Vec2 {
        let length = self.left.length();
        if length <= DEAD { Vec2::ZERO } else { self.left / length * alive(length) }
    }

    /// The right stick to the side, -1 to 1.
    pub fn turn(&self) -> f32 {
        alive(self.right.x.abs()).copysign(self.right.x)
    }

    pub fn dribble(&self) -> f32 {
        alive(self.trigger)
    }

    /// Nobody asks for anything.
    pub fn is_neutral(&self) -> bool {
        self.drive() == Vec2::ZERO && self.turn() == 0.0 && self.dribble() == 0.0 && !self.south && !self.east
    }
}

/// 0 up to [`DEAD`], and from there evenly up to 1.
fn alive(amount: f32) -> f32 {
    ((amount - DEAD) / (1.0 - DEAD)).clamp(0.0, 1.0)
}

/// A gamepad that is connected.
#[derive(Clone, Debug, PartialEq)]
pub struct Pad {
    /// Another one for every time that a gamepad is connected.
    pub id: u32,
    pub name: String,
    pub reading: Reading,
    /// When it last said something.
    pub heard: Instant,
}

impl Pad {
    /// Whether it should be taken for gone although the system still lists it.
    pub fn is_silent(&self, now: Instant) -> bool {
        !self.reading.is_neutral() && now.duration_since(self.heard) >= SILENT
    }
}

/// What a frame sees of the gamepad.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct View {
    pub pad: Option<Pad>,
    /// Why there may be a gamepad that cannot be read. Empty when nothing is wrong.
    pub problem: String,
}

#[derive(Default)]
struct Shared {
    view: View,
    /// How many gamepads were connected so far.
    count: u32,
    stopper: Option<Stopper>,
}

/// The window's end.
pub struct Gamepad {
    shared: Arc<Mutex<Shared>>,
}

impl Gamepad {
    /// Starts looking for a gamepad. The window is drawn again when one comes or goes and when it
    /// asked for a stop. Not for every movement: a window that holds robots is drawn all the time.
    pub fn start(window: &egui::Context) -> Self {
        let shared = Arc::new(Mutex::new(Shared::default()));
        let port = Port { shared: Arc::clone(&shared), window: window.clone() };
        // It has nothing to finish, so it ends with the process.
        let spawned = std::thread::Builder::new().name("gamepad".into()).spawn(move || system::run(&port));
        if let Err(error) = spawned {
            lock(&shared).view.problem = format!("Cannot look for a gamepad: {error}");
        }
        Self { shared }
    }

    pub fn view(&self) -> View {
        lock(&self.shared).view.clone()
    }

    /// Starts looking for a stack on `port`, as [`Link::start`] does, and sends the stops of the
    /// gamepad there from now on.
    pub fn link(&self, port: u16, window: &egui::Context) -> std::io::Result<Link> {
        let window = window.clone();
        let link = Link::start(port, move || window.request_repaint())?;
        lock(&self.shared).stopper = Some(link.stopper());
        Ok(link)
    }
}

/// The reading thread's end.
struct Port {
    shared: Arc<Mutex<Shared>>,
    window: egui::Context,
}

impl Port {
    /// A gamepad was connected, and this is where everything on it is.
    fn found(&self, name: String, reading: Reading) {
        let mut shared = lock(&self.shared);
        shared.count = shared.count.wrapping_add(1);
        let pad = Pad { id: shared.count, name, reading, heard: Instant::now() };
        shared.view = View { pad: Some(pad), problem: String::new() };
        drop(shared);
        self.window.request_repaint();
    }

    /// The gamepad said something.
    fn read(&self, reading: Reading) {
        let mut shared = lock(&self.shared);
        let Some(pad) = &mut shared.view.pad else { return };
        // Only when it goes down. One that is held as the gamepad is connected asks for nothing.
        let stop = reading.start && !pad.reading.start;
        (pad.reading, pad.heard) = (reading, Instant::now());
        if stop {
            let stopper = shared.stopper.clone();
            drop(shared);
            if let Some(stopper) = stopper {
                stopper.stop();
            }
            self.window.request_repaint();
        }
    }

    /// There is no gamepad, and `problem` says why that may be wrong.
    fn none(&self, problem: String) {
        let view = View { pad: None, problem };
        let mut shared = lock(&self.shared);
        if shared.view != view {
            shared.view = view;
            drop(shared);
            self.window.request_repaint();
        }
    }
}

/// The thread ended, which it does not do unless something in it failed. A stick that was pushed
/// then must not stay pushed, and nobody should count on Start any more.
impl Drop for Port {
    fn drop(&mut self) {
        if lock(&self.shared).view.problem.is_empty() {
            let problem = "The gamepad is not read any more, nor is its Start. Open this window again.";
            self.none(problem.into());
        }
    }
}

fn lock(shared: &Mutex<Shared>) -> MutexGuard<'_, Shared> {
    // Whoever panicked with the lock held had no half-done change in it.
    shared.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sticks_have_a_dead_middle_and_go_evenly_to_their_end() {
        let at =
            |x: f32, y: f32| Reading { left: Vec2::new(x, y), right: Vec2::new(x, y), ..Reading::default() };
        let resting = Reading { trigger: DEAD, ..at(0.12, -0.12) };
        assert!(resting.is_neutral(), "{resting:?}");
        assert!((at(0.0, 1.0).drive() - Vec2::Y).length() < 1e-6);
        assert!((at(-1.0, 0.0).turn() + 1.0).abs() < 1e-6);
        assert!((at(0.0, 0.59).drive().y - 0.5).abs() < 1e-3);
        // A stick that reaches into the corners of its square.
        assert!((at(1.0, 1.0).drive().length() - 1.0).abs() < 1e-6);
        for one in [at(0.3, 0.0), Reading { trigger: 0.3, ..at(0.0, 0.0) }] {
            assert!(!one.is_neutral(), "{one:?}");
        }
        assert!(!Reading { south: true, ..at(0.0, 0.0) }.is_neutral());
        assert!(!Reading { east: true, ..at(0.0, 0.0) }.is_neutral());
    }

    /// Both ends without the thread.
    pub(super) fn ends() -> (Gamepad, Port) {
        let shared = Arc::new(Mutex::new(Shared::default()));
        let port = Port { shared: Arc::clone(&shared), window: egui::Context::default() };
        (Gamepad { shared }, port)
    }

    /// A port on which no stack listens: that of a socket that is closed again.
    fn nobody() -> u16 {
        std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
    }

    #[test]
    fn start_stops_without_a_frame_whenever_it_goes_down() {
        let (gamepad, port) = ends();
        let window = egui::Context::default();
        let link = gamepad.link(nobody(), &window).unwrap();
        let (up, down) = (Reading::default(), Reading { start: true, ..Reading::default() });
        // Held while the gamepad is connected: nobody pressed it now.
        port.found("pad".into(), down);
        port.read(down);
        assert!(!link.view().stop_unanswered);
        port.read(up);
        assert!(!link.view().stop_unanswered);
        port.read(down);
        assert!(link.view().stop_unanswered);

        // From then on it is another stack.
        let another = gamepad.link(nobody(), &window).unwrap();
        port.read(up);
        assert!(!another.view().stop_unanswered);
        port.read(down);
        assert!(another.view().stop_unanswered);
        drop((link, another));
        port.read(up);
        port.read(down);
    }

    #[test]
    fn a_pushed_stick_does_not_outlive_the_thread_that_reads_it() {
        let (gamepad, port) = ends();
        port.found("pad".into(), Reading { left: Vec2::Y, ..Reading::default() });
        drop(port);
        let view = gamepad.view();
        assert!(view.pad.is_none() && !view.problem.is_empty(), "{view:?}");
        // It keeps to the reason it was given.
        let (gamepad, port) = ends();
        port.none("why".into());
        drop(port);
        assert_eq!(gamepad.view().problem, "why");
    }

    #[test]
    fn every_connected_gamepad_is_a_new_one() {
        let (gamepad, port) = ends();
        assert_eq!(gamepad.view(), View::default());
        port.found("pad".into(), Reading::default());
        let first = gamepad.view().pad.unwrap();
        port.none("no right to read it".into());
        assert_eq!(gamepad.view(), View { pad: None, problem: "no right to read it".into() });
        port.read(Reading { south: true, ..Reading::default() });
        assert_eq!(gamepad.view().pad, None, "it is gone");
        port.found("pad".into(), Reading::default());
        let second = gamepad.view();
        assert!(second.problem.is_empty() && second.pad.unwrap().id != first.id);
    }
}
