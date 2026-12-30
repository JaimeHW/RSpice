//! A mouse press that selects, and the drag that goes on from it.
//!
//! One record says what the press selected, whether it selects by the
//! character, the word, the line or in columns, and which selections it adds
//! to. It is made as the button goes down, so a drag never starts from an
//! earlier press, and tells the next press whether it is a double or a triple
//! click.

use super::*;

/// What a press and the drag from it select by.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Unit {
    Character,
    Word,
    Line,
    /// The same cells of every line between the press and the pointer.
    Columns,
}

impl Unit {
    /// The piece of text around `column` of `line`.
    fn around(
        self,
        model: &TextDocumentModel,
        words: Words,
        line: usize,
        column: usize,
    ) -> Range<usize> {
        let index = model.char_at_line_column(line, column);
        match self {
            Self::Character | Self::Columns => index..index,
            Self::Word => words::word_range(model, words, index),
            Self::Line => line_range(model, line),
        }
    }
}

#[derive(Clone)]
pub(super) struct SelectingPress {
    unit: Unit,
    /// What a word of the text is.
    words: Words,
    /// What stays selected whichever way the drag goes: what was pressed or,
    /// with Shift, the place the selection there already started from.
    anchor: Range<usize>,
    /// The selections there already that an Alt press adds one to.
    kept: Vec<TextSelection>,
    /// Where it was pressed, and how many presses in a row that makes there.
    at: egui::Pos2,
    count: usize,
    held: bool,
}

/// The press of the mouse at `pointer`, which is `line` and `column` of the
/// text, or `beside` it in the gutter. In the text it selects at once: Shift
/// goes on from the selection there, Alt adds one to it, and Shift and Alt
/// together select columns once it is dragged.
pub(super) fn begin(
    ui: &Ui,
    session: &mut VirtualEditorSession,
    words: Words,
    pointer: egui::Pos2,
    (line, column): (usize, usize),
    beside: bool,
) -> SelectingPress {
    let clicks = ui.ctx().options(|options| options.input_options.clone());
    let (modifiers, since_click, now) = ui.input(|input| {
        (
            input.modifiers,
            input.pointer.time_since_last_click(),
            input.time,
        )
    });
    let before = session.press.take().filter(|press| {
        press.at.distance(pointer) < clicks.max_click_dist
            && f64::from(since_click) < clicks.max_double_click_delay
    });
    let count = before.as_ref().map_or(0, |press| press.count) + 1;
    let model = &mut session.model;
    let started = model.selections().last().map_or(0, |last| last.anchor);
    let unit = match count {
        _ if beside => Unit::Line,
        _ if modifiers.alt && modifiers.shift => Unit::Columns,
        1 => Unit::Character,
        2 => Unit::Word,
        _ => Unit::Line,
    };
    let mut press = SelectingPress {
        unit,
        words,
        anchor: unit.around(model, words, line, column),
        kept: Vec::new(),
        at: pointer,
        count,
        held: true,
    };
    if unit == Unit::Columns {
        model.set_selections(vec![TextSelection {
            anchor: started,
            cursor: press.anchor.end,
        }]);
    } else {
        if modifiers.shift {
            press.anchor = started..started;
        } else if modifiers.alt {
            // The second click of two selects the word its first put a caret
            // in: that caret is not one to keep.
            press.kept = match before {
                Some(before) => before.kept,
                None => model.selections().to_vec(),
            };
        }
        if !beside {
            press.select_to(model, line, column);
        }
    }
    session.preferred_column = None;
    session.caret_moved_at = now;
    press
}

impl SelectingPress {
    pub(super) const fn held(&self) -> bool {
        self.held
    }

    pub(super) fn release(&mut self) {
        self.held = false;
    }

    pub(super) fn selects_lines(&self) -> bool {
        self.unit == Unit::Line
    }

    /// Select from what was pressed to `column` of `line`, whole words or
    /// lines where the press selected one.
    pub(super) fn select_to(&self, model: &mut TextDocumentModel, line: usize, column: usize) {
        let to = self.unit.around(model, self.words, line, column);
        let (anchor, cursor) = if to.start < self.anchor.start {
            (self.anchor.end, to.start)
        } else {
            (self.anchor.start, to.end.max(self.anchor.end))
        };
        let mut selections = self.kept.clone();
        selections.push(TextSelection { anchor, cursor });
        model.set_selections(selections);
    }

    /// Carry the drag to `column` of `line`, which the pointer is over at the
    /// display cell `cell`.
    pub(super) fn drag_to(
        &mut self,
        model: &mut TextDocumentModel,
        line: usize,
        column: usize,
        cell: f32,
    ) {
        // A drag is no click for the next press to count from.
        self.count = 0;
        if self.unit == Unit::Columns {
            let (from, column) = model.line_column_for_char(self.anchor.start);
            let from_cell = model.cell_at(from, column) as f32;
            model.set_column_selection(from, from_cell, line, cell);
        } else {
            self.select_to(model, line, column);
        }
    }
}
