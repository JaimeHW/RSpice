//! The list's keys, its paste and its height.

use super::{ValueList, pasted_values};
use crate::raster::HeadlessContext as _;
use crate::widgets::CanvasEntry;
use egui::{Context, Event, Id, Key, Modifiers};

const SALT: &str = "test.values";

/// A list on a card, framed as the reader types.
struct Card {
    ctx: Context,
    values: Vec<String>,
    caret: Option<usize>,
    finished: bool,
}

impl Card {
    /// A card listing `values`, the keyboard in the row `caret` names.
    fn new(values: &[&str], caret: Option<usize>) -> Self {
        let ctx = Context::default();
        crate::Theme::default().apply(&ctx);
        let mut card = Self {
            ctx,
            values: values.iter().map(|value| (*value).to_owned()).collect(),
            caret,
            finished: false,
        };
        card.frames(3);
        card
    }

    /// One frame with `events`; returns where the card stands.
    fn frame(&mut self, events: Vec<Event>) -> egui::Rect {
        let Self {
            ctx,
            values,
            caret,
            finished,
        } = self;
        let _ = ctx.run_headless(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1024.0, 900.0),
                )),
                events,
                focused: true,
                ..Default::default()
            },
            |ctx| {
                CanvasEntry::new("test.card", "Values", egui::pos2(100.0, 40.0)).show(
                    ctx,
                    |rows| {
                        rows.block(|ui| {
                            let answer = ValueList::new(
                                SALT,
                                "Value",
                                "Resistance (\u{3a9})",
                                "+ Add value",
                            )
                            .show(ui, values, caret);
                            *finished |= answer.finished;
                        });
                        None
                    },
                );
            },
        );
        ctx.memory(|memory| memory.area_rect(Id::new(("rspice.canvas-entry", "test.card"))))
            .expect("the card was laid out")
    }

    fn frames(&mut self, count: usize) -> egui::Rect {
        let mut rect = egui::Rect::NOTHING;
        for _ in 0..count {
            rect = self.frame(Vec::new());
        }
        rect
    }

    fn press(&mut self, key: Key) {
        self.frame(vec![Event::Key {
            key,
            physical_key: Some(key),
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        }]);
        self.frames(2);
    }

    fn type_text(&mut self, text: &str) {
        self.frame(vec![Event::Text(text.to_owned())]);
        self.frames(2);
    }

    /// The row whose value holds the keyboard.
    fn caret_row(&self) -> Option<usize> {
        let focused = self.ctx.memory(|memory| memory.focused())?;
        (0..self.values.len()).find(|index| Id::new(SALT).with(("value", *index)) == focused)
    }
}

/// Enter in a row with a value opens an empty row under it and moves the
/// caret there, so a list is typed value, Enter, value; Enter in the empty
/// row is the list done, and adds nothing.
#[test]
fn enter_opens_a_row_under_and_moves_the_caret_into_it() {
    let mut card = Card::new(&["10k"], Some(0));
    assert_eq!(card.caret_row(), Some(0));
    card.type_text("1k");
    card.press(Key::Enter);
    assert_eq!(card.values, ["1k", ""]);
    assert_eq!(card.caret_row(), Some(1));
    card.type_text("2k");
    card.press(Key::Enter);
    card.type_text("4k");
    assert_eq!(card.values, ["1k", "2k", "4k"]);

    card.press(Key::Enter);
    assert!(!card.finished);
    card.press(Key::Enter);
    assert!(card.finished, "Enter in the empty row is the list done");
    assert_eq!(card.values, ["1k", "2k", "4k", ""]);

    card.caret = Some(0);
    card.frames(2);
    card.press(Key::ArrowDown);
    assert_eq!(card.caret_row(), Some(1), "Down moves to the row under");
    card.press(Key::ArrowUp);
    assert_eq!(card.caret_row(), Some(0), "Up moves to the row over");
}

/// A paste of several values fills a row each, from the empty row it lands
/// in; a unit after a space stays with its number.
#[test]
fn a_paste_of_several_values_fills_a_row_each() {
    let mut card = Card::new(&["1k", ""], Some(1));
    card.frame(vec![Event::Paste("2k, 4.7k\n10 kohm 22k".to_owned())]);
    card.frames(2);
    assert_eq!(card.values, ["1k", "2k", "4.7k", "10 kohm", "22k"]);
    assert_eq!(
        card.caret_row(),
        Some(4),
        "the caret ends on the last value pasted"
    );

    assert_eq!(pasted_values("1.8 V, 2 V"), ["1.8 V", "2 V"]);
    assert_eq!(pasted_values("SS TT FF"), ["SS", "TT", "FF"]);
    assert_eq!(pasted_values("-40\t27\r\n125"), ["-40", "27", "125"]);
}

/// Delete or Backspace in an empty row takes it away: Delete leaves the
/// caret on the row that took its place, Backspace on the row over it.
#[test]
fn delete_or_backspace_in_an_empty_row_takes_it_away() {
    let mut card = Card::new(&["1k", "", "4k"], Some(1));
    card.press(Key::Delete);
    assert_eq!(card.values, ["1k", "4k"]);
    assert_eq!(card.caret_row(), Some(1));

    let mut card = Card::new(&["1k", "", "4k"], Some(1));
    card.press(Key::Backspace);
    assert_eq!(card.values, ["1k", "4k"]);
    assert_eq!(card.caret_row(), Some(0));

    let mut card = Card::new(&["1k", "4k"], Some(1));
    card.press(Key::Delete);
    assert_eq!(
        card.values,
        ["1k", ""],
        "Delete clears the selected value first"
    );
    card.press(Key::Delete);
    assert_eq!(card.values, ["1k"], "and then takes its empty row away");
}

/// The list shows eight rows and then scrolls inside itself, so thirty
/// values make a card no taller than eight do.
#[test]
fn thirty_values_keep_the_card_at_eight_rows() {
    let height = |count: usize| {
        let values: Vec<String> = (1..=count).map(|value| format!("{value}k")).collect();
        let values: Vec<&str> = values.iter().map(String::as_str).collect();
        Card::new(&values, None).frames(2).height()
    };
    let four = height(4);
    let eight = height(8);
    assert!(
        four < eight,
        "four values make a shorter card: {four} {eight}"
    );
    assert_eq!(height(30), eight, "the rows scroll past eight");
}
