//! The pointers of the other people, and where they press.

use std::collections::HashMap;
use std::time::Duration;

use egui::{Color32, Context, Painter, Pos2, Shape, Stroke, Vec2, vec2};

/// How long a pointer takes to where it was last seen. The next place arrives
/// about then.
const GLIDE: f64 = 0.08;
/// A pointer that rests this long begins to fade.
const RESTS: f64 = 4.0;
const FADES: f64 = 0.4;
/// How long the ring around a press grows, and from where to where.
const RINGS: f64 = 0.5;
const RING: (f32, f32) = (4.0, 18.0);

/// Where a pointer was, and where it is going.
#[derive(Clone, Copy)]
struct Moving {
    from: Vec2,
    to: Vec2,
    since: f64,
    presses: u32,
    /// Where and when it pressed last.
    pressed: Option<(Vec2, f64)>,
}

impl Moving {
    fn at(&self, now: f64) -> Vec2 {
        let part = ((now - self.since) / GLIDE).clamp(0.0, 1.0) as f32;
        self.from + (self.to - self.from) * part
    }
}

/// A pointer as it stands now, in the coordinates it was given in.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shown {
    pub at: Vec2,
    pub alpha: f32,
    /// Where it pressed, and how much of the ring's time has passed.
    pub ring: Option<(Vec2, f32)>,
}

/// Pointers that glide from one place to the next, each under the number of its
/// window.
#[derive(Clone, Default)]
pub struct Pointers {
    moving: HashMap<u128, Moving>,
}

impl Pointers {
    /// Each window points `there` at the time `now`, and has pressed so often.
    /// The others point nowhere.
    pub fn point(&mut self, there: impl IntoIterator<Item = (u128, Vec2, u32)>, now: f64) {
        let before = std::mem::take(&mut self.moving);
        self.moving = (there.into_iter())
            .map(|(window, to, presses)| {
                let Some(was) = before.get(&window) else {
                    let moving = Moving {
                        from: to,
                        to,
                        since: now,
                        presses,
                        pressed: None,
                    };
                    return (window, moving);
                };
                let mut moving = *was;
                if was.presses != presses {
                    moving.presses = presses;
                    moving.pressed = Some((to, now));
                }
                // One that rests is seen again when it presses.
                if was.to != to || was.presses != presses {
                    (moving.from, moving.to) = (was.at(now), to);
                    moving.since = now;
                }
                (window, moving)
            })
            .collect();
    }

    /// The pointer of `window` at the time `now`, which does not fade if it
    /// `stays`. `ctx` draws again once there is something new to see of it.
    pub fn show(&self, ctx: &Context, (window, stays): (u128, bool), now: f64) -> Option<Shown> {
        let moving = self.moving.get(&window)?;
        let rested = now - moving.since;
        let ring = (moving.pressed)
            .map(|(at, since)| (at, (now - since) / RINGS))
            .filter(|(_, part)| *part < 1.0);
        let fades = !stays && (RESTS..RESTS + FADES).contains(&rested);
        if ring.is_some() || rested < GLIDE || fades {
            ctx.request_repaint();
        } else if !stays && rested < RESTS {
            ctx.request_repaint_after(Duration::from_secs_f64(RESTS - rested));
        }
        let faded = ((rested - RESTS) / FADES).clamp(0.0, 1.0) as f32;
        Some(Shown {
            at: moving.at(now),
            alpha: if stays { 1.0 } else { 1.0 - faded },
            ring: ring.map(|(at, part)| (at, part as f32)),
        })
    }
}

/// Paint a pointer with its tip at `tip`.
pub fn paint_pointer(painter: &Painter, tip: Pos2, fill: Color32, edge: Color32) {
    let corner = |x, y| tip + vec2(x, y);
    let points = [tip, corner(4.6, 14.0), corner(7.5, 8.6), corner(13.3, 6.6)];
    // The arrow is hollow at its back: two halves that meet in the middle.
    for half in [
        [points[0], points[1], points[2]],
        [points[0], points[2], points[3]],
    ] {
        painter.add(Shape::convex_polygon(half.to_vec(), fill, Stroke::NONE));
    }
    painter.add(Shape::closed_line(points.to_vec(), Stroke::new(1.0, edge)));
}

/// Paint the ring around a press at `at`, once `part` of its time has passed.
pub fn paint_press(painter: &Painter, at: Pos2, part: f32, color: Color32) {
    let radius = egui::lerp(RING.0..=RING.1, part);
    let line = Stroke::new(2.0, color.gamma_multiply(1.0 - part));
    painter.circle(at, radius, color.gamma_multiply(0.3 * (1.0 - part)), line);
}
