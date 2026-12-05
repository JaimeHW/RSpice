//! A pinch is neither a tap nor a press-and-hold.
//!
//! egui reads a tap and a long press from the first finger alone. A pinch
//! made with that finger resting still, as a thumb rests while the other
//! finger spreads, held it past the long-press time and opened the menu of
//! whatever lay under it, on the schematic, a plot or the symbol canvas
//! alike; lifted sooner, it tapped there. Every surface reads its menu and
//! its taps from egui, so the gesture is put right once, before egui hears
//! it: when a second finger lands while the first holds the pointer, egui is
//! told the first has travelled past a tap's reach. Its press is then a drag,
//! which is what a pinch is to a surface, and never a tap or a long press.
//! The pointer ends the pass where it was, so nothing moves.

use egui::{Context, Event, Id, PointerButton, Pos2, TouchId, TouchPhase, Vec2};

/// The fingers on the glass between passes.
#[derive(Clone, Debug, Default)]
struct Fingers(Vec<TouchId>);

/// What egui made of the passes before this one: whether the primary button
/// is held, where it was pressed, and where the pointer stands.
#[derive(Clone, Copy, Debug, Default)]
struct Pointer {
    held: bool,
    origin: Option<Pos2>,
    at: Option<Pos2>,
}

/// Rewrite the events of the pass `ctx` is about to run so a second finger
/// landing ends any tap or long press the first was making.
pub fn guard(ctx: &Context, events: &mut Vec<Event>) {
    let id = Id::new("rspice.pinch-guard");
    let (touching, pointer) = ctx.input(|input| {
        (
            input.any_touches(),
            Pointer {
                held: input.pointer.primary_down(),
                origin: input.pointer.press_origin(),
                at: input.pointer.latest_pos(),
            },
        )
    });
    let reach = ctx.options(|options| options.input_options.max_click_dist);
    let mut fingers = ctx
        .data(|data| data.get_temp::<Fingers>(id))
        .unwrap_or_default();
    if !touching {
        // Every finger egui knew of has lifted, whether or not its lift
        // reached here.
        fingers.0.clear();
    }
    rewrite(&mut fingers, pointer, reach, events);
    ctx.data_mut(|data| data.insert_temp(id, fingers));
}

fn rewrite(fingers: &mut Fingers, mut pointer: Pointer, reach: f32, events: &mut Vec<Event>) {
    let incoming = std::mem::take(events);
    for event in incoming {
        let landed = match &event {
            Event::PointerMoved(pos) => {
                pointer.at = Some(*pos);
                None
            }
            Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed,
                ..
            } => {
                pointer.held = *pressed;
                pointer.origin = pressed.then_some(*pos);
                pointer.at = Some(*pos);
                None
            }
            Event::Touch { id, phase, .. } => match phase {
                TouchPhase::Start => {
                    if !fingers.0.contains(id) {
                        fingers.0.push(*id);
                    }
                    Some(fingers.0.len())
                }
                TouchPhase::End | TouchPhase::Cancel => {
                    fingers.0.retain(|finger| finger != id);
                    None
                }
                TouchPhase::Move => None,
            },
            _ => None,
        };
        events.push(event);
        if landed.is_some_and(|count| count >= 2)
            && pointer.held
            && let Some(origin) = pointer.origin
        {
            events.push(Event::PointerMoved(origin + Vec2::new(reach + 1.0, 0.0)));
            events.push(Event::PointerMoved(pointer.at.unwrap_or(origin)));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn press(x: f32, pressed: bool) -> Event {
        Event::PointerButton {
            pos: Pos2::new(x, 0.0),
            button: PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        }
    }

    fn touch(id: u64, phase: TouchPhase, x: f32) -> Event {
        Event::Touch {
            device_id: egui::TouchDeviceId(0),
            id: TouchId(id),
            phase,
            pos: Pos2::new(x, 0.0),
            force: None,
        }
    }

    fn moved(x: f32) -> Event {
        Event::PointerMoved(Pos2::new(x, 0.0))
    }

    fn pass(fingers: &mut Fingers, pointer: Pointer, events: Vec<Event>) -> Vec<Event> {
        let mut events = events;
        rewrite(fingers, pointer, 6.0, &mut events);
        events
    }

    #[test]
    fn a_second_finger_takes_the_first_past_a_taps_reach_and_back() {
        let mut fingers = Fingers::default();
        let landed = vec![
            touch(1, TouchPhase::Start, 10.0),
            moved(10.0),
            press(10.0, true),
        ];
        assert_eq!(
            pass(&mut fingers, Pointer::default(), landed.clone()),
            landed
        );
        let held = Pointer {
            held: true,
            origin: Some(Pos2::new(10.0, 0.0)),
            at: Some(Pos2::new(12.0, 0.0)),
        };
        assert_eq!(
            pass(&mut fingers, held, vec![touch(2, TouchPhase::Start, 200.0)]),
            vec![touch(2, TouchPhase::Start, 200.0), moved(17.0), moved(12.0)]
        );
        // The fingers move on as they came.
        let moving = vec![touch(1, TouchPhase::Move, 14.0), moved(14.0)];
        assert_eq!(pass(&mut fingers, held, moving.clone()), moving);
    }

    #[test]
    fn two_fingers_landing_in_one_pass_are_a_pinch_from_the_start() {
        let mut fingers = Fingers::default();
        let events = vec![
            touch(1, TouchPhase::Start, 10.0),
            moved(10.0),
            press(10.0, true),
            touch(2, TouchPhase::Start, 200.0),
        ];
        let mut expected = events.clone();
        expected.extend([moved(17.0), moved(10.0)]);
        assert_eq!(pass(&mut fingers, Pointer::default(), events), expected);
    }

    #[test]
    fn one_finger_and_a_mouse_pass_through() {
        let mut fingers = Fingers::default();
        let tap = vec![
            touch(1, TouchPhase::Start, 10.0),
            moved(10.0),
            press(10.0, true),
            touch(1, TouchPhase::End, 10.0),
            press(10.0, false),
            Event::PointerGone,
        ];
        assert_eq!(pass(&mut fingers, Pointer::default(), tap.clone()), tap);
        let click = vec![moved(5.0), press(5.0, true), press(5.0, false)];
        assert_eq!(pass(&mut fingers, Pointer::default(), click.clone()), click);
    }

    #[test]
    fn a_second_finger_with_no_press_held_changes_nothing() {
        let mut fingers = Fingers::default();
        pass(
            &mut fingers,
            Pointer::default(),
            vec![touch(1, TouchPhase::Start, 10.0)],
        );
        let second = vec![touch(2, TouchPhase::Start, 200.0)];
        assert_eq!(
            pass(&mut fingers, Pointer::default(), second.clone()),
            second
        );
    }
}
