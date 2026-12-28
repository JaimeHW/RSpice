//! A short note beside the pointer on a canvas or a plot.
//!
//! A move's readout says what the gesture would do, and a refusal says why a
//! click or a key there did nothing. Such a refusal depends on where the
//! reader points, so no control can be greyed for it, and the answer has to
//! appear where the reader is looking: beside the pointer, or beside the
//! place a keyboard step acted on.

use egui::{Context, FontId, Id, Painter, Pos2, Rect, Stroke, Vec2};

use crate::theme::{self, FontWeight};
use crate::tokens::{self, Tokens};

/// What a pointer note says about the act at the pointer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PointerNoteTone {
    /// The act would be accepted: the note reads in the success tone.
    Accepted,
    /// The act was refused: the note reads in the error tone.
    Refused,
}

/// How far right of and below its anchor a note's words start.
const NOTE_OFFSET: f32 = 12.0;
/// The gap between a note's border and its words.
const NOTE_PAD: f32 = 5.0;
/// The gap a note keeps from the edge of the clip it is held inside.
const NOTE_CLIP_INSET: f32 = 4.0;
/// The corner radius of a note's background.
const NOTE_RADIUS: f32 = 5.0;

/// The face a pointer note letters its words in.
#[must_use]
pub fn pointer_note_font() -> FontId {
    theme::mono(tokens::FS_0, FontWeight::Medium)
}

/// Paint `text` in a note beside `anchor`: the inset background, a border and
/// the words in the tone's colour, starting 12 points right of and below the
/// anchor and held inside the painter's clip.
pub fn paint_pointer_note(
    painter: &Painter,
    anchor: Pos2,
    text: impl Into<String>,
    tone: PointerNoteTone,
) {
    let palette = Tokens::get(painter.ctx()).color;
    let color = match tone {
        PointerNoteTone::Accepted => palette.ok,
        PointerNoteTone::Refused => palette.err,
    };
    let clip = painter.clip_rect();
    // Wide enough that a distance read in both units on an inch sheet, with
    // the mode beside it, stays one line.
    let wrap_width = (clip.width() * 0.7).clamp(80.0, 420.0);
    let galley = painter.layout(text.into(), pointer_note_font(), color, wrap_width);
    let requested = anchor + Vec2::splat(NOTE_OFFSET);
    let background_size = galley.size() + Vec2::splat(2.0 * NOTE_PAD);
    let inset = clip.shrink(NOTE_CLIP_INSET);
    let background_min = egui::pos2(
        (requested.x - NOTE_PAD).clamp(
            inset.left(),
            (inset.right() - background_size.x).max(inset.left()),
        ),
        (requested.y - NOTE_PAD).clamp(
            inset.top(),
            (inset.bottom() - background_size.y).max(inset.top()),
        ),
    );
    let background = Rect::from_min_size(background_min, background_size);
    let position = background.min + Vec2::splat(NOTE_PAD);
    painter.rect_filled(
        background,
        NOTE_RADIUS,
        palette.bg_inset.gamma_multiply(0.96),
    );
    painter.rect_stroke(
        background,
        NOTE_RADIUS,
        Stroke::new(1.0, color.gamma_multiply(0.75)),
        egui::StrokeKind::Inside,
    );
    painter.galley(position, galley, color);
}

/// A refusal raised by a click or a key, kept past the event that raised it.
#[derive(Debug, Clone)]
struct HeldRefusal {
    reason: String,
    /// Where the note stands: the pointer, or the place a keyboard step
    /// acted on.
    anchor: Pos2,
    /// Where the pointer was when the refusal was raised, or first seen
    /// after it when it was raised with the pointer away.
    pointer: Option<Pos2>,
    /// The input time the refusal was raised at.
    raised_at: f64,
    /// The pass the refusal was raised in, whose own key or press must not
    /// dismiss it.
    raised_pass: u64,
}

/// Why a click or a key at the pointer did nothing, shown in a
/// [`paint_pointer_note`] beside where it was raised until the reader moves
/// on.
///
/// The refusal is kept under an id, one per surface, and outlives the event
/// that raised it. It goes when the pointer moves away from where it was
/// raised, at the next key or button press, or after
/// [`PointerRefusal::LIFETIME`] seconds. The surface paints it every frame
/// with [`PointerRefusal::show`].
pub struct PointerRefusal;

/// Where the refusal last painted beside the pointer is kept.
fn painted_id() -> Id {
    Id::new("rspice.pointer-refusal-painted")
}

impl PointerRefusal {
    /// How many seconds a refusal stays when the reader does nothing.
    pub const LIFETIME: f64 = 4.0;
    /// How far, in points, the pointer may drift before the refusal goes.
    pub const POINTER_TOLERANCE: f32 = 8.0;

    /// Raise `reason` under `id`, standing beside `anchor`, in place of any
    /// refusal the id held.
    pub fn raise(ctx: &Context, id: Id, anchor: Pos2, reason: impl Into<String>) {
        let held = HeldRefusal {
            reason: reason.into(),
            anchor,
            pointer: ctx.pointer_latest_pos(),
            raised_at: ctx.input(|input| input.time),
            raised_pass: ctx.cumulative_pass_nr(),
        };
        ctx.data_mut(|data| data.insert_temp(id, held));
        ctx.request_repaint();
    }

    /// Raise `reason` under `id` beside the pointer. With the pointer away
    /// from the window nothing is raised, and the caller's other answer
    /// stands alone.
    pub fn raise_at_pointer(ctx: &Context, id: Id, reason: impl Into<String>) {
        if let Some(pointer) = ctx.pointer_latest_pos() {
            Self::raise(ctx, id, pointer, reason);
        }
    }

    /// The refusal `id` holds, if the reader has not moved on from it.
    #[must_use]
    pub fn reason(ctx: &Context, id: Id) -> Option<String> {
        Self::live(ctx, id).map(|held| held.reason)
    }

    /// Drop the refusal `id` holds.
    pub fn dismiss(ctx: &Context, id: Id) {
        ctx.data_mut(|data| data.remove::<HeldRefusal>(id));
    }

    /// Paint the refusal `id` holds, if the reader has not moved on from it
    /// and the painter's clip holds the place it was raised at: a surface
    /// drawn elsewhere leaves it to the one it was raised on.
    pub fn show(painter: &Painter, id: Id) {
        let ctx = painter.ctx();
        let Some(held) = Self::live(ctx, id) else {
            return;
        };
        if !painter.clip_rect().contains(held.anchor) {
            return;
        }
        let left = Self::LIFETIME - (ctx.input(|input| input.time) - held.raised_at);
        ctx.request_repaint_after(std::time::Duration::from_secs_f64(left.max(0.0)));
        ctx.accesskit_node_builder(id, |node| {
            node.set_role(egui::accesskit::Role::Status);
            node.set_live(egui::accesskit::Live::Assertive);
            node.set_label(held.reason.as_str());
        });
        ctx.data_mut(|data| data.insert_temp(painted_id(), held.reason.clone()));
        paint_pointer_note(painter, held.anchor, held.reason, PointerNoteTone::Refused);
    }

    /// Whether `reason` was painted beside the pointer since this was last
    /// asked. Its reader has it where they look, and needs no notice of it.
    pub fn take_painted(ctx: &Context, reason: &str) -> bool {
        ctx.data_mut(|data| data.remove_temp::<String>(painted_id()))
            .is_some_and(|painted| painted == reason)
    }

    /// The refusal `id` holds, dropped first when the reader has moved on.
    fn live(ctx: &Context, id: Id) -> Option<HeldRefusal> {
        let mut held = ctx.data(|data| data.get_temp::<HeldRefusal>(id))?;
        let (now, pressed, pointer) = ctx.input(|input| {
            let pressed = input.events.iter().any(|event| {
                matches!(
                    event,
                    egui::Event::Key { pressed: true, .. }
                        | egui::Event::PointerButton { pressed: true, .. }
                )
            });
            (input.time, pressed, input.pointer.latest_pos())
        });
        let later_pass = ctx.cumulative_pass_nr() > held.raised_pass;
        let moved = match (held.pointer, pointer) {
            (Some(raised), Some(now)) => raised.distance(now) > Self::POINTER_TOLERANCE,
            (Some(_), None) => true,
            (None, _) => false,
        };
        if now - held.raised_at >= Self::LIFETIME || (later_pass && pressed) || moved {
            Self::dismiss(ctx, id);
            return None;
        }
        if held.pointer.is_none() && pointer.is_some() {
            held.pointer = pointer;
            ctx.data_mut(|data| data.insert_temp(id, held.clone()));
        }
        Some(held)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::raster::HeadlessContext as _;

    struct Bench {
        ctx: Context,
        time: f64,
        id: Id,
    }

    impl Bench {
        fn new() -> Self {
            let ctx = Context::default();
            crate::Theme::default().apply(&ctx);
            Self {
                ctx,
                time: 0.0,
                id: Id::new("pointer refusal bench"),
            }
        }

        /// Run one frame with `events`, `seconds` after the last, raising
        /// `raise` at the pointer when given, and answer what the id holds
        /// at the frame's end.
        fn frame(
            &mut self,
            seconds: f64,
            events: Vec<egui::Event>,
            raise: Option<&str>,
        ) -> Option<String> {
            self.time += seconds;
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::splat(400.0))),
                time: Some(self.time),
                events,
                ..Default::default()
            };
            let id = self.id;
            let mut held = None;
            let _ = self.ctx.run_headless(input, |ui| {
                if let Some(reason) = raise {
                    PointerRefusal::raise_at_pointer(ui.ctx(), id, reason);
                }
                PointerRefusal::show(ui.painter(), id);
                held = PointerRefusal::reason(ui.ctx(), id);
            });
            held
        }

        /// Point at `at`, then press M there and raise `reason` for it.
        fn refuse_at(&mut self, at: Pos2, reason: &str) -> Option<String> {
            let _ = self.frame(0.0, vec![egui::Event::PointerMoved(at)], None);
            self.frame(0.1, vec![key(egui::Key::M)], Some(reason))
        }
    }

    fn key(key: egui::Key) -> egui::Event {
        egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        }
    }

    const REASON: &str = "There is no curve under the pointer to put the marker on.";

    #[test]
    fn a_refusal_outlives_the_key_that_raised_it() {
        let mut bench = Bench::new();
        let at = egui::pos2(100.0, 100.0);
        assert_eq!(bench.refuse_at(at, REASON).as_deref(), Some(REASON));
        assert_eq!(bench.frame(1.0, Vec::new(), None).as_deref(), Some(REASON));
        // The hand trembles on the mouse: the note stays.
        let jitter = vec![egui::Event::PointerMoved(at + Vec2::new(3.0, -2.0))];
        assert_eq!(bench.frame(0.5, jitter, None).as_deref(), Some(REASON));
    }

    #[test]
    fn a_refusal_goes_after_four_seconds() {
        let mut bench = Bench::new();
        let _ = bench.refuse_at(egui::pos2(100.0, 100.0), REASON);
        assert!(bench.frame(3.0, Vec::new(), None).is_some());
        assert_eq!(bench.frame(1.5, Vec::new(), None), None);
    }

    #[test]
    fn a_refusal_goes_when_the_pointer_moves_away() {
        let mut bench = Bench::new();
        let at = egui::pos2(100.0, 100.0);
        let _ = bench.refuse_at(at, REASON);
        let away = vec![egui::Event::PointerMoved(at + Vec2::new(30.0, 0.0))];
        assert_eq!(bench.frame(0.1, away, None), None);
    }

    #[test]
    fn a_refusal_goes_at_the_next_key_or_button_press() {
        let mut bench = Bench::new();
        let at = egui::pos2(100.0, 100.0);
        let _ = bench.refuse_at(at, REASON);
        assert_eq!(bench.frame(0.1, vec![key(egui::Key::H)], None), None);

        let _ = bench.refuse_at(at, REASON);
        let press = egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: egui::Modifiers::NONE,
        };
        assert_eq!(bench.frame(0.1, vec![press], None), None);
    }

    #[test]
    fn a_new_refusal_takes_the_place_of_the_last() {
        let mut bench = Bench::new();
        let at = egui::pos2(100.0, 100.0);
        let _ = bench.refuse_at(at, REASON);
        let other = "Both horizontal cursors are placed.";
        assert_eq!(
            bench
                .frame(0.1, vec![key(egui::Key::H)], Some(other))
                .as_deref(),
            Some(other)
        );
    }
}
