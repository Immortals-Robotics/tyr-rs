//! The gamepad on Linux, as the kernel's joystick devices give it: `/dev/input/js0` and so on.
//!
//! Such a device numbers its axes and buttons without saying which is which. The numbers
//! follow from the list of what the device has, which is in `/sys`. For the gamepads that the
//! kernel has a driver for, there is one code for each stick, trigger and button whatever the
//! maker prints on it. For any other it counts the buttons through, and which of them ends up
//! as Start depends on the gamepad.

use std::fs::{self, File};
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};

use base::Vec2;

use super::{Port, Reading, SEARCH};

/// Codes from the kernel's `input-event-codes.h`.
mod code {
    pub(super) const X: u16 = 0x00;
    pub(super) const Y: u16 = 0x01;
    pub(super) const Z: u16 = 0x02;
    pub(super) const RX: u16 = 0x03;
    pub(super) const RY: u16 = 0x04;
    pub(super) const RZ: u16 = 0x05;
    pub(super) const GAS: u16 = 0x09;
    pub(super) const BRAKE: u16 = 0x0a;
    pub(super) const SOUTH: u16 = 0x130;
    pub(super) const EAST: u16 = 0x131;
    pub(super) const START: u16 = 0x13b;

    /// Where the numbers of the buttons begin and where they go on.
    pub(super) const MISC: u16 = 0x100;
    pub(super) const JOYSTICK: u16 = 0x120;
    pub(super) const LAST_KEY: u16 = 0x2ff;
    pub(super) const LAST_AXIS: u16 = 0x3f;
}

/// Bytes of an event: a time that is not used, the value, the kind and the number.
const EVENT: usize = 8;
const BUTTON: u8 = 1;
const AXIS: u8 = 2;
/// Set on the events that say where everything is when the device is opened.
const INITIAL: u8 = 0x80;
/// The value of an axis at its end.
const FULL: f32 = 32767.0;

pub(super) fn run(port: &Port) {
    loop {
        let problem = match find(Path::new("/dev/input"), Path::new("/sys/class/input")) {
            Ok(Some((device, mut pad))) => {
                follow(device, &mut pad, port);
                String::new()
            }
            Ok(None) => String::new(),
            Err(problem) => problem,
        };
        port.none(problem);
        std::thread::sleep(SEARCH);
    }
}

/// What the numbers of a device mean, and the last value of each.
#[derive(Debug, PartialEq)]
struct Layout {
    name: String,
    /// The codes by number, and the values.
    axes: Vec<(u16, i16)>,
    buttons: Vec<(u16, bool)>,
}

/// The first gamepad that can be opened. An error is why one could not.
fn find(devices: &Path, about: &Path) -> Result<Option<(File, Layout)>, String> {
    // Nothing was ever plugged in, or this is a container.
    let Ok(entries) = fs::read_dir(devices) else { return Ok(None) };
    let number =
        |path: &PathBuf| -> Option<u32> { path.file_name()?.to_str()?.strip_prefix("js")?.parse().ok() };
    let mut found: Vec<(u32, PathBuf)> =
        entries.flatten().filter_map(|entry| Some((number(&entry.path())?, entry.path()))).collect();
    found.sort();
    let mut problem = None;
    for (number, path) in found {
        let Some(layout) = Layout::read(&about.join(format!("js{number}/device"))) else { continue };
        match File::open(&path) {
            Ok(device) => return Ok(Some((device, layout))),
            Err(error) => {
                problem.get_or_insert(format!("Cannot read {} at {}: {error}", layout.name, path.display()));
            }
        }
    }
    problem.map_or(Ok(None), Err)
}

/// Reads until the gamepad is gone.
fn follow(mut device: impl Read, layout: &mut Layout, port: &Port) {
    let mut event = [0; EVENT];
    // It first says where everything is, one by one. Before that is through, a stick that has not
    // had its turn would seem to be in the middle.
    let mut initial = layout.axes.len() + layout.buttons.len();
    loop {
        match device.read_exact(&mut event) {
            Ok(()) => {}
            Err(error) if error.kind() == ErrorKind::Interrupted => continue,
            Err(_) => return,
        }
        layout.take(event);
        match initial {
            0 => port.read(layout.reading()),
            1 => {
                initial = 0;
                port.found(layout.name.clone(), layout.reading());
            }
            _ => initial -= 1,
        }
    }
}

impl Layout {
    /// From what `/sys` says about a device. `None` when it is not a gamepad: some mice, keyboards
    /// and the motion sensors of a gamepad are joysticks to the kernel too.
    fn read(about: &Path) -> Option<Self> {
        let text = |name: &str| fs::read_to_string(about.join(name)).ok();
        let axes = bits(&text("capabilities/abs")?)?;
        let keys = bits(&text("capabilities/key")?)?;
        let has = |set: &[u64], code: u16| {
            set.get(usize::from(code) / 64).is_some_and(|word| word >> (code % 64) & 1 != 0)
        };
        if !(has(&axes, code::X) && has(&axes, code::Y) && has(&keys, code::SOUTH)) {
            return None;
        }
        // The order in which the kernel's `joydev` numbers them.
        let axes = (0..=code::LAST_AXIS).filter(|code| has(&axes, *code)).map(|code| (code, 0));
        let buttons = (code::JOYSTICK..=code::LAST_KEY).chain(code::MISC..code::JOYSTICK);
        let buttons = buttons.filter(|code| has(&keys, *code)).map(|code| (code, false));
        let name = text("name").map(|name| name.trim().to_string()).filter(|name| !name.is_empty());
        Some(Self {
            name: name.unwrap_or_else(|| "gamepad".into()),
            axes: axes.collect(),
            buttons: buttons.collect(),
        })
    }

    fn take(&mut self, event: [u8; EVENT]) {
        let [_, _, _, _, low, high, kind, number] = event;
        let value = i16::from_le_bytes([low, high]);
        let number = usize::from(number);
        match kind & !INITIAL {
            AXIS => _ = self.axes.get_mut(number).map(|axis| axis.1 = value),
            BUTTON => _ = self.buttons.get_mut(number).map(|button| button.1 = value != 0),
            _ => {}
        }
    }

    fn reading(&self) -> Reading {
        let axis =
            |code: u16| self.axes.iter().find(|axis| axis.0 == code).map(|axis| f32::from(axis.1) / FULL);
        let button = |code: u16| self.buttons.contains(&(code, true));
        // Upwards is negative.
        let stick = |x: u16, y: u16| Vec2::new(axis(x).unwrap_or(0.0), -axis(y).unwrap_or(0.0));
        // -1 when it is let go. A device without it has it let go.
        let trigger = |code: u16| (axis(code).unwrap_or(-1.0) + 1.0) / 2.0;
        // Most have the right stick at RX and RY and the triggers at Z and RZ. One without a driver
        // of its own has the stick there, and its triggers are pedals or buttons.
        let (right, triggers) = if axis(code::RX).is_none() {
            (stick(code::Z, code::RZ), [code::GAS, code::BRAKE])
        } else {
            (stick(code::RX, code::RY), [code::Z, code::RZ])
        };
        Reading {
            left: stick(code::X, code::Y),
            right,
            trigger: triggers.map(trigger).into_iter().fold(0.0, f32::max),
            south: button(code::SOUTH),
            east: button(code::EAST),
            start: button(code::START),
        }
    }
}

/// A set as `/sys` prints it: words of 64 bits in hexadecimal, the last one first.
fn bits(text: &str) -> Option<Vec<u64>> {
    text.split_whitespace().rev().map(|word| u64::from_str_radix(word, 16).ok()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gamepad::tests::ends;
    use crate::testing::TempDir;

    /// What `/sys` has for an Xbox 360 gamepad: X Y Z RX RY RZ and the cross.
    const XBOX_ABS: &str = "3003f";
    const XBOX_KEYS: &str = "7cdb000000000000 0 0 0 0";

    /// Directories like `/dev/input` and `/sys/class/input`, with a joystick for each entry:
    /// its number, name, axes and keys.
    struct Machine(TempDir);

    impl Machine {
        fn new(label: &str, joysticks: &[(u32, &str, &str, &str)]) -> Self {
            let dir = TempDir::new(label);
            let root = dir.path();
            fs::create_dir_all(root.join("dev")).unwrap();
            fs::write(root.join("dev/event0"), "").unwrap();
            for (number, name, axes, keys) in joysticks {
                let about = root.join(format!("sys/js{number}/device"));
                fs::create_dir_all(about.join("capabilities")).unwrap();
                fs::write(about.join("name"), format!("{name}\n")).unwrap();
                fs::write(about.join("capabilities/abs"), format!("{axes}\n")).unwrap();
                fs::write(about.join("capabilities/key"), format!("{keys}\n")).unwrap();
                fs::write(root.join(format!("dev/js{number}")), "").unwrap();
            }
            Self(dir)
        }

        fn find(&self) -> Result<Option<Layout>, String> {
            let found = find(&self.0.path().join("dev"), &self.0.path().join("sys"))?;
            Ok(found.map(|(_, layout)| layout))
        }
    }

    fn event(kind: u8, number: u8, value: i16) -> [u8; EVENT] {
        let [low, high] = value.to_le_bytes();
        [1, 2, 3, 4, low, high, kind, number]
    }

    fn xbox() -> Layout {
        Machine::new("xbox", &[(0, "pad", XBOX_ABS, XBOX_KEYS)]).find().unwrap().unwrap()
    }

    #[test]
    fn the_first_gamepad_is_found_among_other_joysticks() {
        let machine = Machine::new(
            "find",
            &[
                // The motion sensors of a gamepad have axes and no buttons.
                (0, "motion", "3f", "0"),
                // A mouse with a joystick's name: BTN_LEFT, and no gamepad button.
                (1, "mouse", "3", "10000 0 0 0 0"),
                (10, "second", XBOX_ABS, XBOX_KEYS),
                (2, "Microsoft X-Box 360 pad", XBOX_ABS, XBOX_KEYS),
            ],
        );
        let layout = machine.find().unwrap().unwrap();
        assert_eq!(layout.name, "Microsoft X-Box 360 pad");
        let axes: Vec<u16> = layout.axes.iter().map(|axis| axis.0).collect();
        assert_eq!(axes, [0, 1, 2, 3, 4, 5, 16, 17]);
        let buttons: Vec<u16> = layout.buttons.iter().map(|button| button.0).collect();
        assert_eq!(buttons, [0x130, 0x131, 0x133, 0x134, 0x136, 0x137, 0x13a, 0x13b, 0x13c, 0x13d, 0x13e]);

        assert_eq!(Machine::new("none", &[]).find(), Ok(None));
        assert!(find(Path::new("/nowhere/at/all"), Path::new("/nowhere")).unwrap().is_none());
        // One that is listed and cannot be opened.
        let machine = Machine::new("barred", &[(0, "pad", XBOX_ABS, XBOX_KEYS)]);
        let device = machine.0.path().join("dev/js0");
        fs::remove_file(&device).unwrap();
        std::os::unix::fs::symlink("nothing", &device).unwrap();
        assert!(machine.find().unwrap_err().starts_with("Cannot read pad at "));
    }

    #[test]
    fn numbers_become_sticks_triggers_and_buttons() {
        let mut layout = xbox();
        for (number, value) in [(0, 32767), (1, -32767), (2, 0), (3, -32767), (4, 32767), (5, -32767)] {
            layout.take(event(AXIS, number, value));
        }
        layout.take(event(BUTTON, 1, 1));
        layout.take(event(BUTTON, 7, 1));
        // A number that the device does not have.
        layout.take(event(AXIS, 200, 1));
        layout.take(event(BUTTON, 200, 1));
        let expected = Reading {
            left: Vec2::new(1.0, 1.0),
            right: Vec2::new(-1.0, -1.0),
            trigger: 0.5,
            south: false,
            east: true,
            start: true,
        };
        assert_eq!(layout.reading(), expected);

        // On Bluetooth without a driver of its own: X Y Z RZ GAS BRAKE.
        let machine = Machine::new("bluetooth", &[(0, "pad", "627", "7fff000000000000 0 0 0 0")]);
        let mut layout = machine.find().unwrap().unwrap();
        for (number, value) in [(0, 0), (1, 0), (2, 32767), (3, 0), (4, -32767), (5, 32767)] {
            layout.take(event(AXIS, number, value));
        }
        let expected = Reading { right: Vec2::new(1.0, 0.0), trigger: 1.0, ..Reading::default() };
        assert_eq!(layout.reading(), expected);

        // The triggers are buttons: X Y Z RZ. And BTN_0, which counts after the gamepad's own.
        let keys = "7fff000000000001 0 0 0 0";
        let machine = Machine::new("buttons", &[(0, "pad", "27", keys)]);
        let mut layout = machine.find().unwrap().unwrap();
        assert!(layout.reading().is_neutral());
        layout.take(event(AXIS, 2, -32767));
        layout.take(event(BUTTON, 15, 1));
        let expected = Reading { right: Vec2::new(-1.0, 0.0), ..Reading::default() };
        assert_eq!(layout.reading(), expected);
        layout.take(event(BUTTON, 0, 1));
        assert!(layout.reading().south);
    }

    #[test]
    fn a_gamepad_counts_only_once_it_has_said_where_everything_is() {
        let (gamepad, port) = ends();
        // The triggers come after the left stick, and let go they are at -32767.
        let axes = [0, 0, -32767, 0, 0, -32767, 0, 0].into_iter().zip(0..);
        let mut said: Vec<u8> =
            axes.flat_map(|(value, number)| event(AXIS | INITIAL, number, value)).collect();
        said.extend((0..11).flat_map(|number| event(BUTTON | INITIAL, number, i16::from(number == 7))));
        let all = said.len();

        follow(&said[..all - 1], &mut xbox(), &port);
        assert_eq!(gamepad.view().pad, None, "one byte is missing");
        follow(&said[..], &mut xbox(), &port);
        let pad = gamepad.view().pad.unwrap();
        assert!(pad.reading.is_neutral() && pad.reading.start, "{pad:?}");

        said.extend(event(AXIS, 1, -32767));
        follow(&said[..], &mut xbox(), &port);
        assert_eq!(gamepad.view().pad.unwrap().reading.left, Vec2::Y);
    }
}
