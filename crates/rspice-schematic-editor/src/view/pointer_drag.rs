//! A drag of the left button, followed from the button itself.
//!
//! egui ends its own drag when any button is let go, so panning with the
//! middle button beside a drag would stop it, and it takes a pointer outside
//! the window for one that is gone. A drag that carries something lives until
//! the left button is let go, wherever the pointer is and whatever the other
//! buttons do.

use egui::{PointerButton, Pos2, Response};

/// What this frame's input does to a drag of the left button.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LeftDrag {
    /// Where the pointer carries the drag to, while the button is down.
    pub held_at: Option<Pos2>,
    /// The button was let go.
    pub released: bool,
}

/// How the drag that `response`'s surface carries goes on; nothing happens to
/// one that is not under way. A release the window was never told of, made
/// over another program, is taken from the press that follows it.
pub fn left_drag(response: &Response, carrying: bool) -> LeftDrag {
    if !carrying {
        return LeftDrag {
            held_at: None,
            released: false,
        };
    }
    let begins = response.drag_started_by(PointerButton::Primary);
    response.ctx.input(|input| {
        let pointer = &input.pointer;
        LeftDrag {
            held_at: (pointer.latest_pos().or(pointer.interact_pos()))
                .filter(|_| pointer.primary_down()),
            released: pointer.primary_released() || (pointer.primary_pressed() && !begins),
        }
    })
}
