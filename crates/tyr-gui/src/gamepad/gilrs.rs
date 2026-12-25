//! The gamepad on Windows and macOS, through the `gilrs` crate, which knows how the buttons
//! of the usual gamepads are numbered there.

use std::time::Duration;

use base::Vec2;
use gilrs::{Axis, Button, EventType, Gilrs, GilrsBuilder};

use super::{Port, Reading, SEARCH};

const BREATH: Duration = Duration::from_millis(20);

pub(super) fn run(port: &Port) {
    // Without its filters: they have dead middles of their own.
    let mut gilrs = match GilrsBuilder::new().with_default_filters(false).build() {
        Ok(gilrs) => gilrs,
        Err(error) => return port.none(format!("Cannot look for a gamepad: {error}")),
    };
    let mut used = None;
    loop {
        if used.is_none() {
            // Pedals, flight sticks and wheels are listed too.
            let mut pads = gilrs.gamepads().filter(|(_, pad)| {
                let has = |button| pad.button_code(button).is_some();
                has(Button::Start) && has(Button::South) && pad.axis_code(Axis::LeftStickX).is_some()
            });
            used = pads.next().map(|(id, _)| id);
            if let Some(id) = used {
                port.found(gilrs.gamepad(id).name().to_string(), reading(&gilrs, id));
            }
        }
        let Some(event) = gilrs.next_event_blocking(Some(SEARCH)) else {
            // It returns at once, every time, when its own thread is gone.
            std::thread::sleep(BREATH);
            continue;
        };
        if Some(event.id) != used {
            continue;
        }
        if event.event == EventType::Disconnected {
            used = None;
            port.none(String::new());
        } else {
            port.read(reading(&gilrs, event.id));
        }
    }
}

fn reading(gilrs: &Gilrs, id: gilrs::GamepadId) -> Reading {
    let pad = gilrs.gamepad(id);
    let trigger = |button| pad.button_data(button).map_or(0.0, gilrs::ev::state::ButtonData::value);
    Reading {
        left: Vec2::new(pad.value(Axis::LeftStickX), pad.value(Axis::LeftStickY)),
        right: Vec2::new(pad.value(Axis::RightStickX), pad.value(Axis::RightStickY)),
        trigger: trigger(Button::LeftTrigger2).max(trigger(Button::RightTrigger2)),
        south: pad.is_pressed(Button::South),
        east: pad.is_pressed(Button::East),
        start: pad.is_pressed(Button::Start),
    }
}
