//! Dragging things on the field with the pointer.
//!
//! What can be dragged is up to the caller, who names each thing with a small value of its
//! own, such as a corner of a region or a waypoint of a play. [`Grab`] keeps which one is
//! held and says where it is to be. It moves nothing itself, so the caller can round the
//! place, refuse it, or wait for the drop.

use base::Vec2;
use egui::{PointerButton, Pos2, Rect, Response};

use super::camera::Camera;

/// How far from a thing the pointer may be to take hold of it, in points.
const REACH: f32 = 9.0;

#[derive(Debug)]
pub struct Grab<T> {
    hold: Hold<T>,
}

#[derive(Clone, Copy, Debug)]
enum Hold<T> {
    Nothing,
    Thing(Held<T>),
    /// The thing was taken away and the button is still down. What is left of the drag must not
    /// become one of the camera.
    Cancelled,
}

#[derive(Clone, Copy, Debug)]
struct Held<T> {
    what: T,
    /// From the pointer to the place of the thing, so that it does not jump when it is taken.
    offset: Vec2,
    at: Vec2,
    /// Where the button went down.
    start: Pos2,
    /// The pointer has left that point. A button that is only held down moves nothing.
    moved: bool,
}

/// What the pointer does with the things on the field in this frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Did<T> {
    Nothing,
    /// The pointer is over a thing that a drag would take hold of, or has and did not move yet.
    Over(T),
    /// Held, and to be shown at this place.
    Moving(T, Vec2),
    /// Let go at this place.
    Dropped(T, Vec2),
}

impl<T> Default for Grab<T> {
    fn default() -> Self {
        Self { hold: Hold::Nothing }
    }
}

impl<T: Copy> Grab<T> {
    /// Whether the drag that is going on is or was for a thing, and so not for the camera.
    pub fn is_held(&self) -> bool {
        !matches!(self.hold, Hold::Nothing)
    }

    /// Lets go without a drop: the thing stays where it was. To be called in place of
    /// [`Self::update`] in every frame in which nothing can be dragged.
    pub fn cancel(&mut self, response: &Response) {
        let going_on = self.is_held() && response.dragged_by(PointerButton::Primary);
        self.hold = if going_on { Hold::Cancelled } else { Hold::Nothing };
    }

    /// Takes in the pointer. `response` senses the drags of the whole pane, and `find` says
    /// which thing is within a distance in mm of a point, and where that thing is.
    ///
    /// To be called before the camera takes the drag. A drag with a modifier key is not for
    /// things: with Shift it is the ruler's.
    pub fn update(
        &mut self,
        response: &Response,
        view: Rect,
        camera: &Camera,
        find: impl Fn(Vec2, f32) -> Option<(T, Vec2)>,
    ) -> Did<T> {
        let find = |start| {
            let point = camera.to_field(view, start);
            let found = find(point, REACH / camera.scale);
            found.map(|(what, at)| Held { what, offset: at - point, at, start, moved: false })
        };
        let (origin, plain) =
            response.ctx.input(|input| (input.pointer.press_origin(), input.modifiers.is_none()));
        if response.drag_started_by(PointerButton::Primary) {
            // Where the button went down, not where the pointer was once it counted as a drag.
            self.hold = origin.filter(|_| plain).and_then(find).map_or(Hold::Nothing, Hold::Thing);
        }
        let dragged = response.dragged_by(PointerButton::Primary);
        if let Hold::Thing(held) = &mut self.hold {
            if let Some(pos) = response.interact_pointer_pos() {
                held.moved |= pos != held.start;
                held.at = camera.to_field(view, pos) + held.offset;
            }
            let Held { what, at, moved, .. } = *held;
            if !dragged {
                self.hold = Hold::Nothing;
            }
            return match (dragged, response.drag_stopped_by(PointerButton::Primary)) {
                (true, _) | (_, true) if !moved => Did::Over(what),
                (true, _) => Did::Moving(what, at),
                (false, true) => Did::Dropped(what, at),
                // Taken away, as by a dialog.
                (false, false) => Did::Nothing,
            };
        }
        if !dragged {
            self.hold = Hold::Nothing;
        }
        let over = response.hover_pos().filter(|_| plain && !response.dragged());
        over.and_then(find).map_or(Did::Nothing, |held| Did::Over(held.what))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Event, Modifiers, Sense, pos2, vec2};

    const VIEW: Rect = Rect { min: pos2(0.0, 0.0), max: pos2(1000.0, 800.0) };
    /// Where the only thing is.
    const THING: Vec2 = Vec2::new(500.0, -300.0);

    /// One frame of a window that is all field.
    fn frame(ctx: &egui::Context, grab: &mut Grab<u8>, camera: &Camera, events: Vec<Event>) -> Did<u8> {
        frame_at(ctx, grab, camera, events, None)
    }

    fn frame_at(
        ctx: &egui::Context,
        grab: &mut Grab<u8>,
        camera: &Camera,
        events: Vec<Event>,
        time: Option<f64>,
    ) -> Did<u8> {
        let mut did = Did::Nothing;
        let input = egui::RawInput { screen_rect: Some(VIEW), events, time, ..Default::default() };
        let mut output = ctx.run_ui(input, |ui| {
            let response = ui.interact(VIEW, egui::Id::unique("field"), Sense::click_and_drag());
            did = grab.update(&response, VIEW, camera, |point, reach| {
                (point.distance(THING) <= reach).then_some((7, THING))
            });
        });
        output.textures_delta.clear();
        did
    }

    fn button(pos: Pos2, pressed: bool) -> Event {
        Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE }
    }

    #[test]
    fn a_thing_follows_the_pointer_from_where_it_was_taken() {
        for flip in [false, true] {
            let camera = Camera { flip, ..Camera::default() };
            let (ctx, mut grab) = (egui::Context::default(), Grab::default());
            // Not in its middle.
            let start = camera.to_screen(VIEW, THING) + vec2(4.0, 3.0);
            let mut step = |events| frame(&ctx, &mut grab, &camera, events);
            step(vec![Event::PointerMoved(start)]);
            assert_eq!(step(vec![]), Did::Over(7));
            step(vec![button(start, true)]);
            let end = start + vec2(100.0, -50.0);
            let place = THING + Vec2::new(1000.0, 500.0) * camera.sign();
            let close = |did| match did {
                Did::Moving(7, at) | Did::Dropped(7, at) => at.distance(place) < 0.1,
                _ => false,
            };
            let moving = step(vec![Event::PointerMoved(end)]);
            assert!(matches!(moving, Did::Moving(..)) && close(moving), "{moving:?}");
            let dropped = step(vec![button(end, false)]);
            assert!(matches!(dropped, Did::Dropped(..)) && close(dropped), "{dropped:?}");
            assert_eq!(step(vec![]), Did::Nothing);
            assert!(!grab.is_held());
        }
    }

    #[test]
    fn a_drag_that_starts_beside_a_thing_is_not_for_it() {
        let (ctx, mut grab, camera) = (egui::Context::default(), Grab::default(), Camera::default());
        let thing = camera.to_screen(VIEW, THING);
        let start = thing + vec2(REACH + 2.0, 0.0);
        let mut step = |events| frame(&ctx, &mut grab, &camera, events);
        step(vec![Event::PointerMoved(start)]);
        step(vec![button(start, true)]);
        // Over the thing by the time it counts as a drag.
        assert_eq!(step(vec![Event::PointerMoved(thing)]), Did::Nothing);
        assert_eq!(step(vec![button(thing, false)]), Did::Over(7), "and no drop");
    }

    #[test]
    fn a_button_that_is_only_held_down_moves_nothing() {
        let (ctx, mut grab, camera) = (egui::Context::default(), Grab::default(), Camera::default());
        let thing = camera.to_screen(VIEW, THING);
        let mut step = |events, time| frame_at(&ctx, &mut grab, &camera, events, Some(time));
        step(vec![Event::PointerMoved(thing)], 0.0);
        step(vec![button(thing, true)], 0.1);
        // Long enough to count as a drag.
        assert_eq!(step(vec![], 3.0), Did::Over(7));
        assert_eq!(step(vec![], 3.1), Did::Over(7));
        assert_eq!(step(vec![button(thing, false)], 3.2), Did::Over(7), "no drop");
        assert!(!grab.is_held());
    }

    #[test]
    fn a_cancelled_drag_keeps_the_camera_still_until_the_button_is_up() {
        let (ctx, camera) = (egui::Context::default(), Camera::default());
        let mut grab = Grab::default();
        let thing = camera.to_screen(VIEW, THING);
        let mut step = |events, cancel: bool| {
            let input = egui::RawInput { screen_rect: Some(VIEW), events, ..Default::default() };
            let mut did = Did::Nothing;
            let mut output = ctx.run_ui(input, |ui| {
                let response = ui.interact(VIEW, egui::Id::unique("field"), Sense::click_and_drag());
                if cancel {
                    grab.cancel(&response);
                } else {
                    did = grab.update(&response, VIEW, &camera, |_, _| Some((7, THING)));
                }
            });
            output.textures_delta.clear();
            (did, grab.is_held())
        };
        step(vec![Event::PointerMoved(thing)], false);
        step(vec![button(thing, true)], false);
        let far = thing + vec2(50.0, 0.0);
        assert!(matches!(step(vec![Event::PointerMoved(far)], false), (Did::Moving(..), true)));
        assert_eq!(step(vec![], true), (Did::Nothing, true));
        let farther = far + vec2(50.0, 0.0);
        assert_eq!(step(vec![Event::PointerMoved(farther)], true), (Did::Nothing, true));
        assert_eq!(step(vec![], false), (Did::Nothing, true), "possible again, but not this drag");
        assert_eq!(step(vec![button(farther, false)], false), (Did::Over(7), false), "no drop");
    }
}
