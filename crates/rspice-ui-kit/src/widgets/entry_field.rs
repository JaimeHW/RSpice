//! A field a value is typed into, on a bar, in a menu or in a panel.
//!
//! Every such field keeps what a reader typed until it is taken: it commits
//! a changed text on Enter or when it is left, puts its value back on
//! Escape, and leaves a text nobody changed alone. A text it cannot take
//! stays in it, marked, with the reason said beside it, until it is mended
//! or Escape returns the field to its value.

use egui::text::{CCursor, CCursorRange};
use egui::text_edit::TextEditState;
use egui::{Align, Id, LayerId, Order, Rect, Response, Stroke, TextEdit, Ui, vec2};

use super::{PointerNoteTone, paint_pointer_note};
use crate::theme;
use crate::tokens::Tokens;

/// One frame of an [`EntryField`].
pub struct EntryOutput<T> {
    /// What the reader entered this frame.
    pub entered: Option<T>,
    /// Why the field will not take what it holds, while it holds that.
    pub refusal: Option<String>,
    /// The text's well.
    pub response: Response,
}

/// What a field keeps between frames.
#[derive(Clone, Default)]
struct Held {
    draft: Option<Draft>,
    /// The draft was read and not taken.
    refused: bool,
}

/// A text typed over the value the field showed as `over`. Once the keyboard
/// has left the field, it goes when that value changes by another hand.
#[derive(Clone)]
struct Draft {
    text: String,
    over: String,
}

/// A field that shows a value as text and reads what is typed over it.
#[must_use = "an entry field does nothing until it is shown"]
pub struct EntryField<'a> {
    id: Id,
    label: &'a str,
    shown: &'a str,
    at_rest: Option<&'a str>,
    hint: &'a str,
    width: f32,
    rows: usize,
    opened: bool,
    words: bool,
}

impl<'a> EntryField<'a> {
    /// A field named `label` that shows `shown`, `width` wide. `id` tells it
    /// from the other fields of the `Ui` it is drawn in.
    pub fn new(id: Id, label: &'a str, shown: &'a str, width: f32) -> Self {
        Self {
            id,
            label,
            shown,
            at_rest: None,
            hint: "",
            width,
            rows: 1,
            opened: false,
            words: false,
        }
    }

    /// A shorter spelling of the value, which the field shows until the
    /// reader enters it.
    pub fn at_rest(mut self, text: &'a str) -> Self {
        self.at_rest = Some(text);
        self
    }

    /// What stands faint in the field while it is empty.
    pub fn hint(mut self, hint: &'a str) -> Self {
        self.hint = hint;
        self
    }

    /// Set the text in the face of words, for a name or a note rather than a
    /// value.
    pub fn words(mut self) -> Self {
        self.words = true;
        self
    }

    /// Let the text run over `rows` lines. Enter then starts a line, and the
    /// text is read when the field is left.
    pub fn rows(mut self, rows: usize) -> Self {
        self.rows = rows.max(1);
        self
    }

    /// Give the field the keyboard, with its text selected, so that what is
    /// typed takes its place.
    pub fn opened(mut self, opened: bool) -> Self {
        self.opened = opened;
        self
    }

    /// Draw the field at the control height of `ui`, and take what `read`
    /// makes of a text the reader entered, or keep it with the reason `read`
    /// gives. A text that was refused is read again each frame: what was
    /// wrong with it may be another field's value.
    pub fn show<T>(
        self,
        ui: &mut Ui,
        read: impl FnOnce(&str) -> Result<T, String>,
    ) -> EntryOutput<T> {
        let c = Tokens::get(ui.ctx()).color;
        let id = ui.id().with(self.id);
        let mut held: Held = ui.data(|data| data.get_temp(id)).unwrap_or_default();
        if self.opened {
            ui.memory_mut(|memory| memory.request_focus(id));
            let mut selection = TextEditState::load(ui.ctx(), id).unwrap_or_default();
            selection.cursor.set_char_range(Some(CCursorRange::two(
                CCursor::new(0),
                CCursor::new(self.shown.chars().count()),
            )));
            selection.store(ui.ctx(), id);
        }
        let focused = ui.memory(|memory| memory.has_focus(id));
        if let Some(draft) = &mut held.draft
            && draft.over != self.shown
        {
            if focused {
                draft.over = self.shown.to_owned();
            } else {
                held = Held::default();
            }
        }

        let resting = self.at_rest.filter(|_| !focused).unwrap_or(self.shown);
        let mut text = held
            .draft
            .as_ref()
            .map_or(resting, |draft| draft.text.as_str())
            .to_owned();
        let field = if self.rows > 1 {
            TextEdit::multiline(&mut text).desired_rows(self.rows)
        } else {
            TextEdit::singleline(&mut text).vertical_align(Align::Center)
        }
        .id(id)
        .font(if self.words {
            theme::field_sans()
        } else {
            theme::field_mono()
        })
        .text_color(if held.refused { c.err } else { c.text });
        // An empty hint is laid out too, in a taller face than the field's.
        let field = if self.hint.is_empty() {
            field
        } else {
            field.hint_text(self.hint)
        };
        let response = if self.rows > 1 {
            ui.add(field.desired_width(self.width))
        } else {
            ui.add_sized(vec2(self.width, super::control_height(ui)), field)
        };

        if response.changed() {
            held.refused = false;
            held.draft = Some(Draft {
                text: text.clone(),
                over: self.shown.to_owned(),
            });
        }
        let left = response.lost_focus();
        if left && ui.input(|input| input.key_pressed(egui::Key::Escape)) {
            held = Held::default();
        }

        let was_refused = held.refused;
        let mut entered = None;
        let mut refusal = None;
        // A draft is read when the field is left, and one whose field went
        // away under the keyboard when it is next drawn.
        if let Some(draft) = &held.draft
            && (held.refused || !response.has_focus())
        {
            let typed = draft.text.trim();
            if typed == self.shown.trim() {
                held = Held::default();
            } else {
                match read(typed) {
                    Ok(value) => {
                        entered = Some(value);
                        held = Held::default();
                    }
                    Err(why) => {
                        held.refused = true;
                        refusal = Some(why);
                    }
                }
            }
            if entered.is_some() || held.refused != was_refused {
                ui.ctx().request_repaint();
            }
        }

        if refusal.is_some() {
            ui.painter().rect_stroke(
                response.rect,
                Tokens::get(ui.ctx()).radius,
                Stroke::new(1.0, c.err),
                egui::StrokeKind::Inside,
            );
        }
        let label = self.label.to_owned();
        let described = refusal.clone();
        ui.ctx().accesskit_node_builder(response.id, |node| {
            node.set_label(label);
            if let Some(why) = described {
                node.set_description(why);
                node.set_invalid(egui::accesskit::Invalid::True);
            } else {
                node.clear_invalid();
            }
        });
        ui.data_mut(|data| {
            if held.draft.is_some() {
                data.insert_temp(id, held);
            } else {
                data.remove::<Held>(id);
            }
        });
        EntryOutput {
            entered,
            refusal,
            response,
        }
    }
}

/// Why `field`, on a bar, will not take what it holds: a note under the
/// field, where a bar has no line to say it on.
pub fn bar_field_refusal(ui: &Ui, field: Rect, reason: &str) {
    let id = ui.id().with("rspice.bar-field-refusal");
    let painter = ui.ctx().layer_painter(LayerId::new(Order::Tooltip, id));
    let under = field.left_bottom() + vec2(-NOTE_LEAD, NOTE_GAP - NOTE_LEAD);
    paint_pointer_note(&painter, under, reason, PointerNoteTone::Refused);
}

/// How far a pointer note's border stands from its anchor, either way.
const NOTE_LEAD: f32 = 7.0;
/// The gap between a field and the note under it.
const NOTE_GAP: f32 = 3.0;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::raster::HeadlessContext as _;
    use egui::{Context, Event, Key, Modifiers, Pos2, Vec2};

    /// One field over a whole number below ten, drawn alone.
    struct Bench {
        ctx: Context,
        id: Id,
        value: i32,
        entered: Vec<i32>,
        refusal: Option<String>,
        shown: String,
    }

    impl Bench {
        fn new() -> Self {
            let ctx = Context::default();
            crate::Theme::default().apply(&ctx);
            let mut bench = Self {
                ctx,
                id: Id::NULL,
                value: 5,
                entered: Vec::new(),
                refusal: None,
                shown: String::new(),
            };
            bench.frame(Vec::new());
            bench
        }

        fn frame(&mut self, events: Vec<Event>) {
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::splat(400.0))),
                events,
                ..Default::default()
            };
            let Self {
                ctx,
                id,
                value,
                entered,
                refusal,
                shown,
            } = self;
            let _ = ctx.clone().run_headless(input, |ui| {
                let printed = value.to_string();
                let output =
                    EntryField::new(Id::new("count"), "Count", &printed, 80.0).show(ui, |text| {
                        text.parse::<i32>()
                            .ok()
                            .filter(|count| *count < 10)
                            .ok_or_else(|| format!("{text} is not a count below ten."))
                    });
                if let Some(count) = output.entered {
                    *value = count;
                    entered.push(count);
                }
                *refusal = output.refusal;
                *id = output.response.id;
                *shown = ui
                    .data(|data| data.get_temp::<Held>(*id))
                    .and_then(|held| held.draft)
                    .map_or(printed, |draft| draft.text);
            });
        }

        /// Put the keyboard in the field and type `text` over what it holds.
        fn type_over(&mut self, text: &str) {
            self.ctx.memory_mut(|memory| memory.request_focus(self.id));
            self.frame(Vec::new());
            self.frame(vec![
                key(Key::A, Modifiers::COMMAND),
                Event::Text(text.to_owned()),
            ]);
        }

        fn leave(&mut self) {
            self.ctx
                .memory_mut(|memory| memory.surrender_focus(self.id));
            self.frame(Vec::new());
        }
    }

    fn key(key: Key, modifiers: Modifiers) -> Event {
        Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        }
    }

    #[test]
    fn only_a_changed_text_is_entered() {
        let mut bench = Bench::new();
        bench.type_over("5");
        bench.leave();
        assert!(bench.entered.is_empty());

        bench.type_over("7");
        assert!(bench.entered.is_empty(), "nothing is entered while typing");
        bench.leave();
        assert_eq!(bench.entered, [7]);

        bench.type_over("8");
        bench.frame(vec![key(Key::Enter, Modifiers::NONE)]);
        assert_eq!(bench.entered, [7, 8]);
        bench.frame(Vec::new());
        assert_eq!(bench.entered, [7, 8]);
    }

    #[test]
    fn escape_puts_the_value_back() {
        let mut bench = Bench::new();
        bench.type_over("7");
        bench.frame(vec![key(Key::Escape, Modifiers::NONE)]);
        bench.frame(Vec::new());
        assert!(bench.entered.is_empty());
        assert_eq!(bench.shown, "5");
    }

    #[test]
    fn a_refused_text_stays_with_its_reason_until_it_is_mended() {
        let mut bench = Bench::new();
        bench.type_over("12");
        bench.leave();
        bench.frame(Vec::new());
        assert!(bench.entered.is_empty());
        assert_eq!(bench.shown, "12");
        assert_eq!(
            bench.refusal.as_deref(),
            Some("12 is not a count below ten.")
        );

        bench.type_over("9");
        assert_eq!(bench.refusal, None);
        bench.leave();
        assert_eq!(bench.entered, [9]);

        bench.type_over("12");
        bench.leave();
        bench.type_over("13");
        bench.frame(vec![key(Key::Escape, Modifiers::NONE)]);
        bench.frame(Vec::new());
        assert_eq!(
            (bench.refusal.as_deref(), bench.shown.as_str()),
            (None, "9")
        );
    }

    #[test]
    fn a_value_changed_by_another_hand_takes_the_place_of_a_refused_text() {
        let mut bench = Bench::new();
        bench.type_over("12");
        bench.leave();
        bench.value = 3;
        bench.frame(Vec::new());
        assert_eq!(
            (bench.refusal.as_deref(), bench.shown.as_str()),
            (None, "3")
        );
        assert!(bench.entered.is_empty());
    }
}
