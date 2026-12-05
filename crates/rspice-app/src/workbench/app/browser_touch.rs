//! The browser's touch input, told to egui as one pointer.
//!
//! eframe's web backend hears every finger twice. A finger landing raises
//! `pointerdown`, which it reports as a press and acts on at once, then
//! `touchstart`, which it reports as the touch and a press at the first
//! finger. Each further finger's `pointerdown` is a press too, at that
//! finger, and the `touchend` of any finger releases the pointer at the
//! first. A `touchcancel` releases nothing. So a second finger landing in
//! the middle of a pan jumps the drawing by the distance between the
//! fingers, and lifting it ends what the first finger still holds.
//!
//! Here the first finger alone drives the pointer, as the desktop's touch
//! backend drives it: its landing presses, its moves move the pointer, its
//! lift or cancel releases it. Every other finger is a touch and nothing
//! more. A mouse, whose events come with no touch, passes through.

use egui::{Event, Modifiers, PointerButton, Pos2, TouchId, TouchPhase};

/// Where the fingers stand between passes.
#[derive(Clone, Debug, Default)]
pub(crate) struct BrowserTouchPointer {
    /// The fingers on the glass.
    fingers: Vec<TouchId>,
    /// The finger that drives the pointer, until it lifts.
    primary: Option<TouchId>,
    /// Whether egui holds the primary button down.
    pressed: bool,
}

impl BrowserTouchPointer {
    /// Rewrite one pass's `events`. `touching` and `held` are what egui
    /// made of the last pass: whether a finger was down, and whether the
    /// primary button was.
    pub(crate) fn rewrite(&mut self, events: &mut Vec<Event>, touching: bool, held: bool) {
        if !touching {
            // Every finger egui knew of has lifted, whether or not its lift
            // reached here.
            self.fingers.clear();
            self.primary = None;
        }
        self.pressed = held;
        let incoming = std::mem::take(events);
        for (index, event) in incoming.iter().enumerate() {
            match event {
                Event::Touch { id, phase, pos, .. } => {
                    events.push(event.clone());
                    self.touch(*id, *phase, *pos, events);
                }
                // eframe's own account of the touch event that follows: the
                // touch itself says it here.
                Event::PointerMoved(_)
                | Event::PointerGone
                | Event::PointerButton {
                    button: PointerButton::Primary,
                    ..
                } if told_with_a_touch(&incoming[index + 1..]) => {}
                // A press or release that came alone is a mouse's, or a
                // finger's `pointerdown` or `pointerup`. Once a finger is
                // down, the touch events speak for every finger.
                Event::PointerButton {
                    button: PointerButton::Primary,
                    pressed,
                    ..
                } => {
                    if self.fingers.is_empty() {
                        self.pressed = *pressed;
                        events.push(event.clone());
                    }
                }
                _ => events.push(event.clone()),
            }
        }
    }

    fn touch(&mut self, id: TouchId, phase: TouchPhase, pos: Pos2, events: &mut Vec<Event>) {
        match phase {
            TouchPhase::Start => {
                if !self.fingers.contains(&id) {
                    self.fingers.push(id);
                }
                if self.primary.is_none() {
                    self.primary = Some(id);
                    events.push(Event::PointerMoved(pos));
                    if !self.pressed {
                        events.push(primary_button(pos, true));
                        self.pressed = true;
                    }
                }
            }
            TouchPhase::Move => {
                if self.primary == Some(id) {
                    events.push(Event::PointerMoved(pos));
                }
            }
            TouchPhase::End | TouchPhase::Cancel => {
                self.fingers.retain(|finger| *finger != id);
                if self.primary == Some(id) {
                    self.primary = None;
                    if self.pressed {
                        events.push(primary_button(pos, false));
                        self.pressed = false;
                    }
                    events.push(Event::PointerGone);
                }
            }
        }
    }
}

/// Whether the events after a pointer event begin, past any `PointerGone`,
/// with a touch: eframe reports each touch event as pointer events first,
/// then the touch.
fn told_with_a_touch(rest: &[Event]) -> bool {
    rest.iter()
        .find(|event| !matches!(event, Event::PointerGone))
        .is_some_and(|event| matches!(event, Event::Touch { .. }))
}

fn primary_button(pos: Pos2, pressed: bool) -> Event {
    Event::PointerButton {
        pos,
        button: PointerButton::Primary,
        pressed,
        modifiers: Modifiers::NONE,
    }
}

/// Rewrite the events of the pass `ctx` is about to run, keeping the
/// fingers' state in its memory.
pub(crate) fn rewrite(ctx: &egui::Context, events: &mut Vec<Event>) {
    let id = egui::Id::new("rspice.browser-touch-pointer");
    let (touching, held) = ctx.input(|input| (input.any_touches(), input.pointer.primary_down()));
    let mut pointer = ctx
        .data(|data| data.get_temp::<BrowserTouchPointer>(id))
        .unwrap_or_default();
    pointer.rewrite(events, touching, held);
    ctx.data_mut(|data| data.insert_temp(id, pointer));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn press(x: f32, pressed: bool) -> Event {
        primary_button(Pos2::new(x, 0.0), pressed)
    }

    fn touch(id: u64, phase: TouchPhase, x: f32) -> Event {
        Event::Touch {
            device_id: egui::TouchDeviceId(0),
            id: TouchId(id),
            phase,
            pos: Pos2::new(x, 0.0),
            force: Some(0.0),
        }
    }

    /// The pointer events one pass leaves, `touching` and `held` carried
    /// from the pass before as egui would carry them.
    struct Passes {
        pointer: BrowserTouchPointer,
        touching: bool,
        held: bool,
    }

    impl Passes {
        fn new() -> Self {
            Self {
                pointer: BrowserTouchPointer::default(),
                touching: false,
                held: false,
            }
        }

        fn pass(&mut self, events: Vec<Event>) -> Vec<Event> {
            let mut events = events;
            self.pointer.rewrite(&mut events, self.touching, self.held);
            for event in &events {
                match event {
                    Event::PointerButton { pressed, .. } => self.held = *pressed,
                    Event::Touch { .. } => self.touching = !self.pointer.fingers.is_empty(),
                    _ => {}
                }
            }
            events
                .into_iter()
                .filter(|event| !matches!(event, Event::Touch { .. }))
                .collect()
        }
    }

    #[test]
    fn a_tap_is_one_press_and_one_release() {
        let mut passes = Passes::new();
        // pointerdown, then touchstart; pointerup, then touchend.
        assert_eq!(
            passes.pass(vec![press(10.0, true)]),
            vec![press(10.0, true)]
        );
        assert_eq!(
            passes.pass(vec![press(10.0, true), touch(1, TouchPhase::Start, 10.0)]),
            vec![Event::PointerMoved(Pos2::new(10.0, 0.0))]
        );
        assert_eq!(passes.pass(vec![press(10.0, false)]), vec![]);
        assert_eq!(
            passes.pass(vec![
                press(10.0, false),
                Event::PointerGone,
                touch(1, TouchPhase::End, 10.0),
            ]),
            vec![press(10.0, false), Event::PointerGone]
        );
    }

    #[test]
    fn only_the_first_finger_presses_moves_and_releases() {
        let mut passes = Passes::new();
        passes.pass(vec![press(10.0, true)]);
        passes.pass(vec![press(10.0, true), touch(1, TouchPhase::Start, 10.0)]);
        // The second finger lands at 200: its pointerdown, then touchstart.
        assert_eq!(passes.pass(vec![press(200.0, true)]), vec![]);
        assert_eq!(
            passes.pass(vec![press(10.0, true), touch(2, TouchPhase::Start, 200.0)]),
            vec![]
        );
        // Only the second finger moves.
        assert_eq!(
            passes.pass(vec![
                Event::PointerMoved(Pos2::new(10.0, 0.0)),
                touch(2, TouchPhase::Move, 240.0),
            ]),
            vec![]
        );
        // It lifts: its pointerup, then a touchend that eframe reports as
        // the first finger's release.
        assert_eq!(passes.pass(vec![press(240.0, false)]), vec![]);
        assert_eq!(
            passes.pass(vec![
                press(10.0, false),
                Event::PointerGone,
                touch(2, TouchPhase::End, 240.0),
            ]),
            vec![]
        );
        // The first finger still drives the pointer, and releases on its lift.
        assert_eq!(
            passes.pass(vec![
                Event::PointerMoved(Pos2::new(30.0, 0.0)),
                touch(1, TouchPhase::Move, 30.0),
            ]),
            vec![Event::PointerMoved(Pos2::new(30.0, 0.0))]
        );
        passes.pass(vec![press(30.0, false)]);
        assert_eq!(
            passes.pass(vec![
                press(30.0, false),
                Event::PointerGone,
                touch(1, TouchPhase::End, 30.0),
            ]),
            vec![press(30.0, false), Event::PointerGone]
        );
    }

    #[test]
    fn a_cancelled_touch_lets_go_of_the_pointer() {
        let mut passes = Passes::new();
        passes.pass(vec![press(10.0, true)]);
        passes.pass(vec![press(10.0, true), touch(1, TouchPhase::Start, 10.0)]);
        assert_eq!(
            passes.pass(vec![touch(1, TouchPhase::Cancel, 10.0)]),
            vec![press(10.0, false), Event::PointerGone]
        );
    }

    #[test]
    fn a_mouse_passes_through() {
        let mut passes = Passes::new();
        let events = vec![
            Event::PointerMoved(Pos2::new(5.0, 0.0)),
            press(5.0, true),
            press(5.0, false),
            Event::PointerGone,
        ];
        assert_eq!(passes.pass(events.clone()), events);
    }
}
