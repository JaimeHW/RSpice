//! Scalable, language-neutral source document model.
//!
//! EGUI's stock `TextEdit` remains useful for small buffers and IME plumbing,
//! but it materializes one galley for the entire document and owns only one
//! selection. This model is the backing authority for the virtualized editor:
//! it keeps large edits logarithmic, represents multiple/column selections,
//! stores fold projection, and makes undo/redo exact and transactional.

use std::ops::Range;

use ropey::Rope;
use unicode_segmentation::{GraphemeCursor, GraphemeIncomplete};

use super::text_editor_commands::veriloga_syntax::{common_prefix, common_suffix};
use crate::state::{TextSnapshot, preferred_newline};
use rspice_core::netlist::DeckTextChange;

/// The text an editor's undo history may keep alive. The oldest steps go
/// once the history holds more, never the newest; typing is grouped, so a
/// day's editing of a deck stays well inside it.
const HISTORY_BYTE_BUDGET: usize = 64 << 20;
/// What a step keeps besides the text it changed: the stretch of the rope
/// the edit copied rather than shared.
const STEP_OVERHEAD_BYTES: usize = 2 << 10;
/// A pause in typing this long starts a new undo step.
const TYPING_PAUSE_SECONDS: f64 = 1.0;
/// Texts the owner's edits can leave behind and still come back to.
const PARKED_HISTORY_LIMIT: usize = 64;
/// Display cells from one tab stop to the next, as terminals, pagers and
/// the vendor model files written for them assume.
pub(crate) const TAB_STOP: usize = 8;

/// The display cells `character` takes when it starts at cell `at`: a tab
/// runs to the next tab stop, a wide glyph takes two cells and a combining
/// mark none.
pub(crate) fn char_cells(character: char, at: usize) -> usize {
    if character == '\t' {
        TAB_STOP - at % TAB_STOP
    } else {
        unicode_width::UnicodeWidthChar::width(character).unwrap_or(1)
    }
}

/// Whether every character of `text` is one cell: no tab and nothing past
/// ASCII, which is most source. The search for a tab is a byte search.
fn one_cell_a_character(text: ropey::RopeSlice<'_>) -> bool {
    text.len_bytes() == text.len_chars()
        && !text.chunks().any(|chunk| chunk.as_bytes().contains(&b'\t'))
}

/// The display cells `text`, from a line's start, takes.
fn line_cells(text: ropey::RopeSlice<'_>) -> usize {
    if one_cell_a_character(text) {
        return text.len_chars();
    }
    text.chars()
        .fold(0, |cell, character| cell + char_cells(character, cell))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextEncoding {
    Utf8,
    Utf8Bom,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SourceTextError {
    #[error("source is not valid UTF-8 (first invalid byte at offset {valid_up_to})")]
    InvalidUtf8 { valid_up_to: usize },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TextSelection {
    pub anchor: usize,
    pub cursor: usize,
}

impl TextSelection {
    pub const fn caret(char_index: usize) -> Self {
        Self {
            anchor: char_index,
            cursor: char_index,
        }
    }

    pub fn range(self) -> Range<usize> {
        self.anchor.min(self.cursor)..self.anchor.max(self.cursor)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FoldRegion {
    /// Zero-based logical header line. The header remains visible.
    pub start_line: usize,
    /// Exclusive logical end line.
    pub end_line: usize,
}

impl FoldRegion {
    const fn hidden_line_count(self) -> usize {
        self.end_line.saturating_sub(self.start_line + 1)
    }
}

/// The lines an edit replaced: `first..old_end` of the text before it became
/// `first..new_end` of the text after. An edit that only puts whole lines
/// before `first` replaces none.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct LineChange {
    first: usize,
    old_end: usize,
    new_end: usize,
}

impl LineChange {
    /// The lines `after` has in place of those of `before`.
    fn between(before: &Rope, after: &Rope) -> Self {
        let first = before.byte_to_line(common_prefix(before, after));
        let most = before.len_bytes().min(after.len_bytes()) - before.line_to_byte(first);
        let shared = common_suffix(before, after).min(most);
        let starts_line = |text: &Rope| {
            let at = text.len_bytes() - shared;
            text.line_to_byte(text.byte_to_line(at)) == at
        };
        let within = usize::from(!starts_line(before) || !starts_line(after));
        let end = |text: &Rope| text.byte_to_line(text.len_bytes() - shared) + within;
        Self {
            first,
            old_end: end(before),
            new_end: end(after),
        }
    }

    const fn keeps_line_count(self) -> bool {
        self.old_end == self.new_end
    }

    /// The change that takes this one back.
    const fn reversed(self) -> Self {
        Self {
            first: self.first,
            old_end: self.new_end,
            new_end: self.old_end,
        }
    }

    /// Where the change leaves `fold`: moved with its lines when they are
    /// below it, longer or shorter when it is inside. `None` opens the fold:
    /// the change took in its first line or took away its last.
    fn moved(self, fold: FoldRegion) -> Option<FoldRegion> {
        let below = |line: usize| line - self.old_end + self.new_end;
        if fold.end_line <= self.first {
            return Some(fold);
        }
        if fold.start_line >= self.old_end {
            return Some(FoldRegion {
                start_line: below(fold.start_line),
                end_line: below(fold.end_line),
            });
        }
        let inside = fold.start_line < self.first && self.old_end <= fold.end_line;
        let end_went = self.old_end == fold.end_line && self.new_end == self.first;
        (inside && !end_went).then(|| FoldRegion {
            start_line: fold.start_line,
            end_line: below(fold.end_line),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ViewportLine {
    pub visible_row: usize,
    pub logical_line: usize,
    pub first_column: usize,
    /// The display cell `first_column` starts at.
    pub first_cell: usize,
    pub text: String,
    pub total_columns: usize,
    pub folded_line_count: usize,
}

#[derive(Debug, Clone)]
struct HistoryEntry {
    before: Rope,
    before_selections: Vec<TextSelection>,
    after: Rope,
    after_selections: Vec<TextSelection>,
    /// The lines the step changed, each change against the text the one
    /// before it left.
    lines: Vec<LineChange>,
    /// The text the step keeps alive that no other step shares: what it
    /// removed and inserted, and the rope it copied to do so.
    bytes: usize,
}

/// A keystroke's edit: typing, or deleting a character either way.
/// Keystrokes of one kind, each where the last one left the carets and
/// without a pause between them, are one undo step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Keystroke {
    Typing,
    DeletingBackward,
    DeletingForward,
}

/// The undo step keystrokes are still being added to.
#[derive(Debug, Clone)]
struct OpenStep {
    keystroke: Keystroke,
    /// When the last keystroke of the step was made, in seconds.
    at: f64,
    /// The last character typed, which decides whether a space starts a
    /// new step.
    last_typed: Option<char>,
    /// The carets the step left, which the next keystroke must start from.
    carets: Vec<TextSelection>,
}

/// The history of a text the document's owner replaced, kept for the moment
/// the owner takes that step back.
#[derive(Debug, Clone)]
struct ParkedHistory {
    text: Rope,
    undo: Vec<HistoryEntry>,
    redo: Vec<HistoryEntry>,
}

/// The text the document's owner last published, as the editor had it then:
/// its history, and the selections from just before the first edit made
/// since. `revision` is the model's revision when it was kept.
#[derive(Debug, Clone)]
struct PublishedText {
    text: Rope,
    undo: Vec<HistoryEntry>,
    redo: Vec<HistoryEntry>,
    selections: Vec<TextSelection>,
    revision: u64,
}

#[derive(Debug, Clone, Copy)]
struct FoldProjection {
    visible_start: usize,
    cumulative_hidden: usize,
}

/// Rope-backed source bytes plus all language-neutral editor state.
#[derive(Debug, Clone)]
pub struct TextDocumentModel {
    text: Rope,
    #[cfg(test)]
    encoding: TextEncoding,
    preferred_newline: &'static str,
    selections: Vec<TextSelection>,
    folds: Vec<FoldRegion>,
    fold_projection: Vec<FoldProjection>,
    undo: Vec<HistoryEntry>,
    redo: Vec<HistoryEntry>,
    parked: Vec<ParkedHistory>,
    published: Option<PublishedText>,
    history_byte_budget: usize,
    open_step: Option<OpenStep>,
    /// How many undo steps the edits have made: a keystroke that joins the
    /// step before it adds none.
    steps_made: u64,
    revision: u64,
    /// Where the text changed since the revision the owner last took, or
    /// since the one before the last edit: a reader of the snapshot that
    /// holds that revision reads again only what changed.
    edit: Option<TextEdit>,
}

/// The text of revision `to` is the text of revision `from` after `change`.
#[derive(Debug, Clone, Copy)]
struct TextEdit {
    from: u64,
    to: u64,
    change: DeckTextChange,
}

/// `first` then `then`, the change after it, as one change.
fn composed(first: DeckTextChange, then: DeckTextChange) -> DeckTextChange {
    // The span both touched, in the text between them.
    let start = first.start.min(then.start);
    let end = first.new_end.max(then.old_end);
    DeckTextChange {
        start,
        old_end: end - first.new_end + first.old_end,
        new_end: end - then.old_end + then.new_end,
    }
}

impl TextDocumentModel {
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, SourceTextError> {
        let (encoding, payload) = if let Some(payload) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
            (TextEncoding::Utf8Bom, payload)
        } else {
            (TextEncoding::Utf8, bytes)
        };
        let source =
            std::str::from_utf8(payload).map_err(|error| SourceTextError::InvalidUtf8 {
                valid_up_to: error.valid_up_to()
                    + usize::from(encoding == TextEncoding::Utf8Bom) * 3,
            })?;
        let text = Rope::from_str(source);
        let preferred_newline = preferred_newline(&text);
        Ok(Self {
            text,
            #[cfg(test)]
            encoding,
            preferred_newline,
            selections: vec![TextSelection::caret(0)],
            folds: Vec::new(),
            fold_projection: Vec::new(),
            undo: Vec::new(),
            redo: Vec::new(),
            parked: Vec::new(),
            published: None,
            history_byte_budget: HISTORY_BYTE_BUDGET,
            open_step: None,
            steps_made: 0,
            edit: None,
            revision: if source.is_empty() {
                TextSnapshot::default().revision()
            } else {
                TextSnapshot::next_revision()
            },
        })
    }

    pub fn from_source(source: &str) -> Self {
        Self::from_bytes(source.as_bytes()).expect("Rust strings are valid UTF-8")
    }

    #[cfg(test)]
    pub const fn encoding(&self) -> TextEncoding {
        self.encoding
    }

    pub const fn preferred_newline(&self) -> &'static str {
        self.preferred_newline
    }

    /// The revision of the text the model holds. No other text in the
    /// process carries it.
    pub const fn revision(&self) -> u64 {
        self.revision
    }

    /// The text as it stands, shared with the model rather than copied.
    pub fn snapshot(&self) -> TextSnapshot {
        let snapshot = TextSnapshot::from_rope(self.text.clone(), self.revision);
        match self.edit {
            Some(edit) if edit.to == self.revision => snapshot.edited_from(edit.from, edit.change),
            _ => snapshot,
        }
    }

    pub fn len_chars(&self) -> usize {
        self.text.len_chars()
    }

    pub fn char_at(&self, char_index: usize) -> Option<char> {
        (char_index < self.text.len_chars()).then(|| self.text.char(char_index))
    }

    /// The place after the character at `at`, as a reader counts them: past
    /// `\r\n` whole, a letter with its combining marks, or an emoji made of
    /// several code points.
    pub fn next_character(&self, at: usize) -> usize {
        let length = self.text.len_chars();
        if at + 1 >= length {
            return length;
        }
        let next = self.text.char(at + 1);
        if next.is_ascii() && next != '\n' {
            return at + 1;
        }
        self.cluster_boundary(at, true)
    }

    /// The place before the character that ends at `at`, as
    /// [`Self::next_character`] counts them.
    pub fn previous_character(&self, at: usize) -> usize {
        let at = at.min(self.text.len_chars());
        if at <= 1 {
            return 0;
        }
        let previous = self.text.char(at - 1);
        if previous.is_ascii() && previous != '\n' {
            return at - 1;
        }
        self.cluster_boundary(at, false)
    }

    /// Where the grapheme cluster on one side of `at` starts or ends, which
    /// lies inside the text.
    fn cluster_boundary(&self, at: usize, forward: bool) -> usize {
        let piece_at = |byte: usize| {
            let (piece, start, _, _) = self.text.chunk_at_byte(byte);
            (piece, start)
        };
        let from = self.text.char_to_byte(at);
        let mut cursor = GraphemeCursor::new(from, self.text.len_bytes(), true);
        let (mut piece, mut start) = piece_at(from);
        loop {
            let found = if forward {
                cursor.next_boundary(piece, start)
            } else {
                cursor.prev_boundary(piece, start)
            };
            match found {
                Ok(Some(boundary)) => return self.text.byte_to_char(boundary),
                Err(GraphemeIncomplete::NextChunk) => {
                    (piece, start) = piece_at(start + piece.len());
                }
                Err(GraphemeIncomplete::PrevChunk) => (piece, start) = piece_at(start - 1),
                Err(GraphemeIncomplete::PreContext(end)) => {
                    let (context, at) = piece_at(end - 1);
                    cursor.provide_context(context, at);
                }
                Ok(None) | Err(GraphemeIncomplete::InvalidOffset) => {
                    return if forward { at + 1 } else { at - 1 };
                }
            }
        }
    }

    pub fn line_count(&self) -> usize {
        self.text.len_lines()
    }

    #[cfg(test)]
    pub fn maximum_line_cells(&self) -> usize {
        self.maximum_line_cells_in_range(0, self.line_count())
    }

    /// The display cells the widest of `line_count` lines from `start_line`
    /// takes. Most source is ASCII with no tab and no line break but `\n`, a
    /// cell a byte: its lines are measured by the distances between their
    /// breaks, a piece of the text at a time, and each piece is looked
    /// through many bytes at a time, so the editor's scan of a long text's
    /// lines costs a fraction of a millisecond a frame. From the first piece
    /// that is not, the lines left are measured character by character.
    pub fn maximum_line_cells_in_range(&self, start_line: usize, line_count: usize) -> usize {
        let lines = self.line_count();
        if start_line >= lines || line_count == 0 {
            return 0;
        }
        let end_line = start_line + line_count.min(lines - start_line);
        let start = self.text.line_to_byte(start_line);
        let end = if end_line < lines {
            self.text.line_to_byte(end_line)
        } else {
            self.text.len_bytes()
        };
        let (mut widest, mut line, mut width) = (0, start_line, 0);
        for piece in self.text.byte_slice(start..end).chunks() {
            // A byte past ASCII, a tab, or a line break other than `\n`
            // (`\x0B` to `\r`). Folded with no early way out, the look
            // takes many bytes at a time.
            let other = piece.bytes().fold(false, |other, byte| {
                other | (byte >= 0x80) | ((byte.wrapping_sub(b'\t') < 5) & (byte != b'\n'))
            });
            if other {
                return widest.max(self.measured_line_cells(line, end_line - line));
            }
            let mut rest = piece;
            while let Some(at) = rest.find('\n') {
                widest = widest.max(width + at);
                width = 0;
                line += 1;
                rest = &rest[at + 1..];
            }
            width += rest.len();
        }
        widest.max(width)
    }

    /// The display cells the widest of `line_count` lines from `start_line`
    /// takes, each line measured character by character.
    fn measured_line_cells(&self, start_line: usize, line_count: usize) -> usize {
        self.text
            .lines_at(start_line)
            .take(line_count)
            .map(|line| {
                line_cells(line.slice(..line.len_chars() - trailing_line_break_chars(line)))
            })
            .max()
            .unwrap_or(0)
    }

    pub fn maximum_selected_line_cells(&self) -> usize {
        self.selections
            .iter()
            .map(|selection| {
                let first = self.line_column_for_char(selection.range().start).0;
                let last = self.line_column_for_char(selection.range().end).0;
                self.maximum_line_cells_in_range(first, last.saturating_sub(first) + 1)
            })
            .max()
            .unwrap_or(0)
    }

    /// The display cell column `column` of `line` starts at. A column past
    /// the line's end is a cell a column past it.
    pub fn cell_at(&self, line: usize, column: usize) -> usize {
        let Some(content) = self.line_content_char_range(line) else {
            return column;
        };
        let within = column.min(content.len());
        line_cells(self.text.slice(content.start..content.start + within)) + (column - within)
    }

    /// The line `char_index` is on and the display cell it starts at.
    pub fn line_cell_for_char(&self, char_index: usize) -> (usize, usize) {
        let (line, column) = self.line_column_for_char(char_index);
        (line, self.cell_at(line, column))
    }

    /// The column of `line` whose start is nearest `cell`, a fraction of a
    /// cell being where in it a pointer is. Past the line's end it is the
    /// line's end.
    pub fn column_nearest_cell(&self, line: usize, cell: f32) -> usize {
        let Some(content) = self.line_content_char_range(line) else {
            return 0;
        };
        let text = self.text.slice(content.clone());
        if one_cell_a_character(text) {
            return (cell.round().max(0.0) as usize).min(content.len());
        }
        let mut at = 0;
        for (column, character) in text.chars().enumerate() {
            let cells = char_cells(character, at);
            if cell < at as f32 + cells as f32 * 0.5 {
                return column;
            }
            at += cells;
        }
        content.len()
    }

    /// The column of `line` whose character covers `cell`, and the cell it
    /// starts at. Past the line's end it is the line's end and its cell.
    fn column_covering_cell(&self, line: usize, cell: usize) -> (usize, usize) {
        let Some(content) = self.line_content_char_range(line) else {
            return (0, 0);
        };
        let text = self.text.slice(content.clone());
        if one_cell_a_character(text) {
            let column = cell.min(content.len());
            return (column, column);
        }
        let mut at = 0;
        for (column, character) in text.chars().enumerate() {
            let next = at + char_cells(character, at);
            if cell < next {
                return (column, at);
            }
            at = next;
        }
        (content.len(), at)
    }

    pub fn selections(&self) -> &[TextSelection] {
        &self.selections
    }

    pub fn folds(&self) -> &[FoldRegion] {
        &self.folds
    }

    /// The whole text as one string: a copy, for tests to compare.
    #[cfg(any(test, feature = "test-support"))]
    pub fn to_source(&self) -> String {
        self.text.to_string()
    }

    /// Accept a text the document's owner published. External replacement
    /// is deliberately not added to the local undo stack: the
    /// project/document service owns undo and conflict semantics across that
    /// boundary. The new text starts with no history of its own, and the
    /// history of the text it replaced is kept: when the owner takes its step
    /// back and that exact text returns, so do the edits made in it. The text
    /// the owner last published, published again over edits made since, is
    /// the owner refusing them: the refused edits are dropped, and the
    /// history and the selections are what they were before the first of
    /// them. Otherwise cursor locations are retained and clamped when
    /// possible. The model takes the snapshot's storage and revision, so
    /// owner and editor share one copy of the text.
    pub fn adopt(&mut self, snapshot: &TextSnapshot) -> bool {
        let source = snapshot.rope();
        if snapshot.revision() == self.revision || *source == self.text {
            self.keep_published();
            return false;
        }
        self.move_folds_to(source);
        if let Some(published) = self
            .published
            .take()
            .filter(|published| published.text == *source)
        {
            self.undo = published.undo;
            self.redo = published.redo;
            self.selections = published.selections;
            self.text = source.clone();
        } else {
            let left = ParkedHistory {
                text: std::mem::replace(&mut self.text, source.clone()),
                undo: std::mem::take(&mut self.undo),
                redo: std::mem::take(&mut self.redo),
            };
            if !left.undo.is_empty() || !left.redo.is_empty() {
                self.parked.push(left);
                if self.parked.len() > PARKED_HISTORY_LIMIT {
                    self.parked.remove(0);
                }
            }
            if let Some(index) = self
                .parked
                .iter()
                .rposition(|parked| parked.text == self.text)
            {
                let returned = self.parked.remove(index);
                self.undo = returned.undo;
                self.redo = returned.redo;
            }
        }
        self.open_step = None;
        self.edit = None;
        self.preferred_newline = snapshot.newline();
        self.selections = normalize_selections(std::mem::take(&mut self.selections), &self.text);
        self.revision = snapshot.revision();
        self.prune_invalid_folds();
        self.keep_published();
        true
    }

    /// [`TextDocumentModel::adopt`] for a text an owner holds as a string.
    #[cfg(any(test, feature = "test-support"))]
    pub fn synchronize_source(&mut self, source: &str) -> bool {
        self.adopt(&TextSnapshot::new(source))
    }

    /// Keep the text as the owner published it, with its history and the
    /// selections; nothing is copied when neither changed since it was last
    /// kept.
    fn keep_published(&mut self) {
        if self
            .published
            .as_ref()
            .is_some_and(|published| published.revision == self.revision)
        {
            return;
        }
        self.published = Some(PublishedText {
            text: self.text.clone(),
            undo: self.undo.clone(),
            redo: self.redo.clone(),
            selections: self.selections.clone(),
            revision: self.revision,
        });
    }

    /// Before the first change to the text since the owner published it,
    /// keep the selections the editor had then, which a refusal returns to.
    fn keep_selections_before_change(
        published: &mut Option<PublishedText>,
        revision: u64,
        selections: &[TextSelection],
    ) {
        if let Some(published) = published
            && published.revision == revision
        {
            published.selections = selections.to_vec();
        }
    }

    #[cfg(test)]
    pub fn encoded_bytes(&self) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(
            self.text.len_bytes() + usize::from(self.encoding == TextEncoding::Utf8Bom) * 3,
        );
        if self.encoding == TextEncoding::Utf8Bom {
            bytes.extend_from_slice(&[0xEF, 0xBB, 0xBF]);
        }
        for chunk in self.text.chunks() {
            bytes.extend_from_slice(chunk.as_bytes());
        }
        bytes
    }

    pub fn char_to_byte(&self, char_index: usize) -> usize {
        self.text
            .char_to_byte(char_index.min(self.text.len_chars()))
    }

    pub fn set_selections(&mut self, selections: Vec<TextSelection>) {
        self.selections = normalize_selections(selections, &self.text);
    }

    pub fn selected_text(&self, selection: TextSelection) -> String {
        self.text.slice(selection.range()).to_string()
    }

    pub fn text_range(&self, range: Range<usize>) -> String {
        let start = range.start.min(self.text.len_chars());
        let end = range.end.min(self.text.len_chars()).max(start);
        self.text.slice(start..end).to_string()
    }

    pub fn add_cursor(&mut self, char_index: usize) {
        let mut selections = self.selections.clone();
        selections.push(TextSelection::caret(char_index.min(self.text.len_chars())));
        self.selections = normalize_selections(selections, &self.text);
    }

    /// Create one selection per logical line between the two endpoints, at
    /// the same display cells on every line, each end at the character
    /// boundary nearest its cell and before the line ending.
    pub fn set_column_selection(
        &mut self,
        anchor_line: usize,
        anchor_cell: f32,
        cursor_line: usize,
        cursor_cell: f32,
    ) {
        let last_line = self.line_count().saturating_sub(1);
        let first = anchor_line.min(cursor_line).min(last_line);
        let last = anchor_line.max(cursor_line).min(last_line);
        let forward =
            cursor_line > anchor_line || (cursor_line == anchor_line && cursor_cell >= anchor_cell);
        let mut selections = Vec::with_capacity(last.saturating_sub(first) + 1);
        for line in first..=last {
            let anchor =
                self.char_at_line_column(line, self.column_nearest_cell(line, anchor_cell));
            let cursor =
                self.char_at_line_column(line, self.column_nearest_cell(line, cursor_cell));
            selections.push(if forward {
                TextSelection { anchor, cursor }
            } else {
                TextSelection {
                    anchor: cursor,
                    cursor: anchor,
                }
            });
        }
        self.selections = normalize_selections(selections, &self.text);
    }

    /// Replace every disjoint selection with the same text as one undoable
    /// transaction. Overlapping selections are merged before mutation.
    pub fn insert_at_selections(&mut self, inserted: &str) -> bool {
        self.replace_at_selections(&[inserted.to_owned()])
    }

    /// Replace disjoint selections with either one shared replacement or one
    /// replacement per selection as a single undo transaction.
    pub fn replace_at_selections(&mut self, replacements: &[String]) -> bool {
        let selections = normalize_selections(self.selections.clone(), &self.text);
        let edits = selections
            .iter()
            .copied()
            .map(TextSelection::range)
            .collect::<Vec<_>>();
        self.replace_ranges(edits, replacements, None)
    }

    /// Delete the IME's character counts on either side of each selection.
    /// Adjacent cursors can request the same characters. Remove them once,
    /// keeping the selected text and the direction of every selection.
    pub(super) fn delete_surrounding(&mut self, before_chars: usize, after_chars: usize) {
        let mut edits = Vec::new();
        let mut mapped = Vec::with_capacity(self.selections.len());
        let mut removed = 0;
        let mut end = 0;
        for (index, selection) in self.selections.iter().enumerate() {
            let range = selection.range();
            let start = range.start.saturating_sub(before_chars).max(end);
            if start < range.start {
                edits.push(start..range.start);
                removed += range.start - start;
            }
            mapped.push(TextSelection {
                anchor: selection.anchor - removed,
                cursor: selection.cursor - removed,
            });
            let limit = self
                .selections
                .get(index + 1)
                .map_or_else(|| self.len_chars(), |next| next.range().start);
            end = range.end.saturating_add(after_chars).min(limit);
            if range.end < end {
                edits.push(range.end..end);
                removed += end - range.end;
            }
        }
        self.replace_ranges(edits, &[String::new()], Some(mapped));
    }

    fn replace_ranges(
        &mut self,
        edits: Vec<Range<usize>>,
        replacements: &[String],
        mapped: Option<Vec<TextSelection>>,
    ) -> bool {
        if edits.is_empty()
            || (replacements.len() != 1 && replacements.len() != edits.len())
            || (replacements.iter().all(String::is_empty) && edits.iter().all(Range::is_empty))
        {
            return false;
        }

        let before = self.text.clone();
        let before_selections = self.selections.clone();
        let mut bytes = STEP_OVERHEAD_BYTES;
        let mut lines = Vec::with_capacity(edits.len());
        // The bytes from the first edit's start to the last one's end, and
        // what the edits add to them.
        let start = before.char_to_byte(edits.iter().map(|range| range.start).min().unwrap_or(0));
        let old_end = before.char_to_byte(edits.iter().map(|range| range.end).max().unwrap_or(0));
        let mut added = 0isize;
        for (index, range) in edits.iter().enumerate().rev() {
            let replacement = if replacements.len() == 1 {
                &replacements[0]
            } else {
                &replacements[index]
            };
            bytes += replacement.len();
            added += replacement.len() as isize;
            if !range.is_empty() {
                let removed = self.text.slice(range.clone()).len_bytes();
                bytes += removed;
                added -= removed as isize;
            }
            lines.push(self.replace_characters(range.clone(), replacement));
        }

        if let Some(mapped) = mapped {
            self.selections = normalize_selections(mapped, &self.text);
        } else {
            let mut cumulative_delta = 0_isize;
            let mut after_selections = Vec::with_capacity(edits.len());
            for (index, range) in edits.into_iter().enumerate() {
                let replacement = if replacements.len() == 1 {
                    &replacements[0]
                } else {
                    &replacements[index]
                };
                let inserted_chars = replacement.chars().count();
                let start = range.start.saturating_add_signed(cumulative_delta);
                let cursor = start + inserted_chars;
                after_selections.push(TextSelection::caret(cursor));
                cumulative_delta += inserted_chars as isize - range.len() as isize;
            }
            self.selections = after_selections;
        }
        let change = DeckTextChange {
            start,
            old_end,
            new_end: old_end.saturating_add_signed(added),
        };
        self.commit_history(before, before_selections, bytes, change, lines);
        true
    }

    /// Put `replacement` in place of the characters `range` of the text, and
    /// say which lines that changed.
    fn replace_characters(&mut self, range: Range<usize>, replacement: &str) -> LineChange {
        let starts_line = |text: &Rope, at: usize| text.line_to_char(text.char_to_line(at)) == at;
        let first = self.text.char_to_line(range.start);
        let last = self.text.char_to_line(range.end);
        let last_kept = starts_line(&self.text, range.end);
        let (count, length) = (self.text.len_lines(), self.text.len_chars());
        if !range.is_empty() {
            self.text.remove(range.clone());
        }
        if !replacement.is_empty() {
            self.text.insert(range.start, replacement);
        }
        // The text after the edit still starts a line of its own.
        let after = range.end + self.text.len_chars() - length;
        let old_end = last + usize::from(!last_kept || !starts_line(&self.text, after));
        LineChange {
            first,
            old_end,
            new_end: old_end + self.text.len_lines() - count,
        }
    }

    /// Replace the characters `range` with `replacement` as one exact undo
    /// step, with the selections the caller mapped onto the result: a
    /// structural edit that rewrote only the lines it touched.
    pub fn replace_range_transaction(
        &mut self,
        range: Range<usize>,
        replacement: &str,
        selections: Vec<TextSelection>,
    ) -> bool {
        let range = range.start.min(self.text.len_chars())..range.end.min(self.text.len_chars());
        if self.text.slice(range.clone()) == replacement {
            self.set_selections(selections);
            return false;
        }
        let before = self.text.clone();
        let before_selections = self.selections.clone();
        let bytes =
            STEP_OVERHEAD_BYTES + self.text.slice(range.clone()).len_bytes() + replacement.len();
        let start = self.text.char_to_byte(range.start);
        let change = DeckTextChange {
            start,
            old_end: self.text.char_to_byte(range.end),
            new_end: start + replacement.len(),
        };
        let lines = self.replace_characters(range, replacement);
        self.selections = normalize_selections(selections, &self.text);
        self.commit_history(before, before_selections, bytes, change, vec![lines]);
        true
    }

    pub fn delete_backward(&mut self) -> bool {
        let selections = self
            .selections
            .iter()
            .copied()
            .map(|selection| {
                if !selection.range().is_empty() || selection.cursor == 0 {
                    return selection;
                }
                TextSelection {
                    anchor: self.previous_character(selection.cursor),
                    cursor: selection.cursor,
                }
            })
            .collect();
        self.set_selections(selections);
        self.insert_at_selections("")
    }

    pub fn delete_forward(&mut self) -> bool {
        let length = self.text.len_chars();
        let selections = self
            .selections
            .iter()
            .copied()
            .map(|selection| {
                if !selection.range().is_empty() || selection.cursor >= length {
                    return selection;
                }
                TextSelection {
                    anchor: selection.cursor,
                    cursor: self.next_character(selection.cursor),
                }
            })
            .collect();
        self.set_selections(selections);
        self.insert_at_selections("")
    }

    /// One keystroke's edit at `at` seconds: `text` typed at every caret,
    /// or a character deleted either way. It joins the undo step the last
    /// keystroke made when it is of the same kind, starts where that one
    /// left the carets and follows it without a pause. A space typed after
    /// a word starts a step, so Undo takes typing back a word at a time.
    pub fn keystroke(&mut self, keystroke: Keystroke, text: &str, at: f64) -> bool {
        let carets = self.selections.clone();
        let open = self.open_step.take();
        let changed = match keystroke {
            Keystroke::Typing => self.insert_at_selections(text),
            Keystroke::DeletingBackward => self.delete_backward(),
            Keystroke::DeletingForward => self.delete_forward(),
        };
        if !changed {
            self.selections = carets;
            self.open_step = open;
            return false;
        }
        let typed = (keystroke == Keystroke::Typing)
            .then(|| text.chars().last())
            .flatten();
        let joins = open.as_ref().is_some_and(|open| {
            let space_after_word = text.starts_with(char::is_whitespace)
                && open.last_typed.is_some_and(|last| !last.is_whitespace());
            open.keystroke == keystroke
                && open.carets == carets
                && at - open.at < TYPING_PAUSE_SECONDS
                && !space_after_word
        });
        if joins
            && self.undo.len() >= 2
            && let Some(step) = self.undo.pop()
            && let Some(previous) = self.undo.last_mut()
        {
            // Undoing a run of deletions selects all it deleted, as undoing
            // one deletion selects the character it took.
            if let ([first], [next]) = (
                previous.before_selections.as_mut_slice(),
                step.before_selections.as_slice(),
            ) {
                match keystroke {
                    Keystroke::Typing => {}
                    Keystroke::DeletingBackward => first.anchor = next.range().start,
                    Keystroke::DeletingForward => first.cursor += next.range().len(),
                }
            }
            previous.after = step.after;
            previous.after_selections = step.after_selections;
            // A word typed on one line changes the same line at each letter.
            let repeats = step.lines.iter().all(|change| change.keeps_line_count())
                && previous.lines.ends_with(&step.lines);
            if !repeats {
                previous.lines.extend(step.lines);
            }
            previous.bytes += step.bytes.saturating_sub(STEP_OVERHEAD_BYTES);
            self.steps_made -= 1;
        }
        self.open_step = Some(OpenStep {
            keystroke,
            at,
            last_typed: typed,
            carets: self.selections.clone(),
        });
        true
    }

    /// Move each caret `by` characters within the typing step: the caret
    /// typing leaves between the two characters of a pair, or takes over a
    /// closing character that already stands there. The step, undone and
    /// redone, puts the caret back where this leaves it.
    pub fn move_carets_typing(&mut self, by: isize) {
        let continues = self
            .open_step
            .as_ref()
            .is_some_and(|open| open.carets == self.selections);
        let moved = self
            .selections
            .iter()
            .map(|selection| TextSelection::caret(selection.cursor.saturating_add_signed(by)))
            .collect();
        self.set_selections(moved);
        if continues && let Some(open) = self.open_step.as_mut() {
            open.carets = self.selections.clone();
            if let Some(step) = self.undo.last_mut() {
                step.after_selections = self.selections.clone();
            }
        }
    }

    /// How many undo steps the edits have made. An edit that leaves it as it
    /// was joined the step before it, as the next letter of a word does.
    pub const fn steps_made(&self) -> u64 {
        self.steps_made
    }

    /// Whether the history has a step to undo.
    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    /// Whether the history has a step to redo.
    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    pub fn undo(&mut self) -> bool {
        let Some(entry) = self.undo.pop() else {
            return false;
        };
        self.open_step = None;
        Self::keep_selections_before_change(&mut self.published, self.revision, &self.selections);
        self.text = entry.before.clone();
        self.selections = entry.before_selections.clone();
        for change in entry.lines.iter().rev() {
            self.move_folds(change.reversed());
        }
        self.redo.push(entry);
        self.revision = TextSnapshot::next_revision();
        self.edit = None;
        self.prune_invalid_folds();
        true
    }

    pub fn redo(&mut self) -> bool {
        let Some(entry) = self.redo.pop() else {
            return false;
        };
        self.open_step = None;
        Self::keep_selections_before_change(&mut self.published, self.revision, &self.selections);
        self.text = entry.after.clone();
        self.selections = entry.after_selections.clone();
        for change in &entry.lines {
            self.move_folds(*change);
        }
        self.undo.push(entry);
        self.revision = TextSnapshot::next_revision();
        self.edit = None;
        self.prune_invalid_folds();
        true
    }

    pub fn fold_lines(&mut self, start_line: usize, end_line: usize) -> bool {
        if start_line + 1 >= end_line || end_line > self.line_count() {
            return false;
        }
        let before = self.folds.clone();
        let mut candidate = FoldRegion {
            start_line,
            end_line,
        };
        let mut retained = Vec::with_capacity(self.folds.len() + 1);
        for fold in self.folds.drain(..) {
            if candidate.start_line < fold.end_line && fold.start_line < candidate.end_line {
                candidate.start_line = candidate.start_line.min(fold.start_line);
                candidate.end_line = candidate.end_line.max(fold.end_line);
            } else {
                retained.push(fold);
            }
        }
        retained.push(candidate);
        retained.sort_by_key(|fold| fold.start_line);
        if retained == before {
            self.folds = before;
            return false;
        }
        self.folds = retained;
        self.rebuild_fold_projection();
        true
    }

    pub fn unfold_at_line(&mut self, logical_line: usize) -> bool {
        let before = self.folds.len();
        self.folds
            .retain(|fold| !(fold.start_line <= logical_line && logical_line < fold.end_line));
        if self.folds.len() == before {
            return false;
        }
        self.rebuild_fold_projection();
        true
    }

    pub fn unfold_all(&mut self) -> bool {
        if self.folds.is_empty() {
            return false;
        }
        self.folds.clear();
        self.fold_projection.clear();
        true
    }

    pub fn visible_line_count(&self) -> usize {
        let hidden = self
            .fold_projection
            .last()
            .map_or(0, |projection| projection.cumulative_hidden);
        self.line_count().saturating_sub(hidden)
    }

    pub fn logical_line_for_visible_row(&self, visible_row: usize) -> Option<usize> {
        if visible_row >= self.visible_line_count() {
            return None;
        }
        let projection_count = self
            .fold_projection
            .partition_point(|projection| projection.visible_start < visible_row);
        let hidden = projection_count
            .checked_sub(1)
            .map_or(0, |index| self.fold_projection[index].cumulative_hidden);
        Some(visible_row + hidden)
    }

    pub fn visible_row_for_logical_line(&self, logical_line: usize) -> Option<usize> {
        if logical_line >= self.line_count() {
            return None;
        }
        for fold in &self.folds {
            if fold.start_line < logical_line && logical_line < fold.end_line {
                return None;
            }
        }
        let hidden = self
            .folds
            .iter()
            .take_while(|fold| fold.end_line <= logical_line)
            .map(|fold| fold.hidden_line_count())
            .sum::<usize>();
        Some(logical_line.saturating_sub(hidden))
    }

    /// Return the row that visually represents a logical source line.
    ///
    /// A line hidden inside a fold is represented by that fold's visible
    /// header. This is used by accessibility geometry and reveal operations so
    /// a retained caret cannot be projected onto an unrelated first row.
    pub fn projected_visible_row_for_logical_line(&self, logical_line: usize) -> Option<usize> {
        self.visible_row_for_logical_line(logical_line).or_else(|| {
            self.folds
                .iter()
                .find(|fold| fold.start_line < logical_line && logical_line < fold.end_line)
                .and_then(|fold| self.visible_row_for_logical_line(fold.start_line))
        })
    }

    /// Materialize only a bounded vertical/horizontal viewport, its width in
    /// display cells. Overscan is caller-controlled and remains bounded
    /// independently of source size.
    pub fn viewport(
        &self,
        first_visible_row: usize,
        row_count: usize,
        first_cell: usize,
        cell_count: usize,
        row_overscan: usize,
        column_overscan: usize,
    ) -> Vec<ViewportLine> {
        let first_row = first_visible_row.saturating_sub(row_overscan);
        let end_row = first_visible_row
            .saturating_add(row_count)
            .saturating_add(row_overscan)
            .min(self.visible_line_count());
        let first_cell = first_cell.saturating_sub(column_overscan);
        let cell_count = cell_count.saturating_add(column_overscan.saturating_mul(2));
        (first_row..end_row)
            .filter_map(|visible_row| {
                let logical_line = self.logical_line_for_visible_row(visible_row)?;
                let content = self.line_content_char_range(logical_line)?;
                let total_columns = content.len();
                let (start, start_cell) = self.column_covering_cell(logical_line, first_cell);
                // A character is at least a cell wide, so as many characters
                // as cells cover the window.
                let end = start.saturating_add(cell_count).min(total_columns);
                let text = self
                    .text
                    .slice((content.start + start)..(content.start + end))
                    .to_string();
                let folded_line_count = self
                    .folds
                    .binary_search_by_key(&logical_line, |fold| fold.start_line)
                    .ok()
                    .map_or(0, |index| self.folds[index].hidden_line_count());
                Some(ViewportLine {
                    visible_row,
                    logical_line,
                    first_column: start,
                    first_cell: start_cell,
                    text,
                    total_columns,
                    folded_line_count,
                })
            })
            .collect()
    }

    /// Push onto `breaks`, in order, the columns where `line` breaks to fit
    /// rows `width` cells wide. A row ends after the last blank that fits,
    /// or, in a run without one, after the last character that fits. Blanks
    /// hang past the edge rather than start a row.
    pub fn wrap_columns(&self, line: usize, width: usize, breaks: &mut Vec<usize>) {
        let Some(content) = self.line_content_char_range(line) else {
            return;
        };
        let width = width.max(1);
        let text = self.text.slice(content.clone());
        if content.len() <= width && one_cell_a_character(text) {
            return;
        }
        let (mut start, mut start_cell) = (0, 0);
        let mut after_blank: Option<(usize, usize)> = None;
        let mut at = 0;
        for (column, character) in text.chars().enumerate() {
            let cells = char_cells(character, at);
            let blank = character.is_whitespace();
            while !blank && column > start && at + cells - start_cell > width {
                let (column_break, cell_break) = after_blank
                    .take()
                    .filter(|(after, _)| *after > start)
                    .unwrap_or((column, at));
                breaks.push(column_break);
                start = column_break;
                start_cell = cell_break;
            }
            if blank {
                after_blank = Some((column + 1, at + cells));
            }
            at += cells;
        }
    }

    /// Row `row` of a wrapped view: columns `columns` of `logical_line`.
    pub fn wrapped_row(
        &self,
        row: usize,
        logical_line: usize,
        columns: Range<usize>,
    ) -> Option<ViewportLine> {
        let content = self.line_content_char_range(logical_line)?;
        let total_columns = content.len();
        let start = columns.start.min(total_columns);
        let end = columns.end.clamp(start, total_columns);
        let folded_line_count = if start == 0 {
            self.folds
                .binary_search_by_key(&logical_line, |fold| fold.start_line)
                .ok()
                .map_or(0, |index| self.folds[index].hidden_line_count())
        } else {
            0
        };
        Some(ViewportLine {
            visible_row: row,
            logical_line,
            first_column: start,
            first_cell: self.cell_at(logical_line, start),
            text: self
                .text
                .slice((content.start + start)..(content.start + end))
                .to_string(),
            total_columns,
            folded_line_count,
        })
    }

    pub fn line_column_for_char(&self, char_index: usize) -> (usize, usize) {
        let char_index = char_index.min(self.text.len_chars());
        let line = self.text.char_to_line(char_index);
        (
            line,
            char_index.saturating_sub(self.text.line_to_char(line)),
        )
    }

    pub fn char_at_line_column(&self, line: usize, column: usize) -> usize {
        self.line_content_char_range(line)
            .map_or(self.text.len_chars(), |range| {
                range.start + column.min(range.len())
            })
    }

    pub fn line_content_char_range(&self, line: usize) -> Option<Range<usize>> {
        if line >= self.line_count() {
            return None;
        }
        let start = self.text.line_to_char(line);
        let raw_end = if line + 1 < self.line_count() {
            self.text.line_to_char(line + 1)
        } else {
            self.text.len_chars()
        };
        let slice = self.text.slice(start..raw_end);
        let break_chars = trailing_line_break_chars(slice);
        Some(start..raw_end.saturating_sub(break_chars))
    }

    pub fn line_slices(&self) -> impl Iterator<Item = ropey::RopeSlice<'_>> + '_ {
        self.text.lines()
    }

    /// The text, for a reader that compares it with a copy it kept: a clone
    /// shares the text's storage, so keeping one costs little.
    pub const fn rope(&self) -> &Rope {
        &self.text
    }

    fn commit_history(
        &mut self,
        before: Rope,
        before_selections: Vec<TextSelection>,
        bytes: usize,
        change: DeckTextChange,
        lines: Vec<LineChange>,
    ) {
        // An edit before the owner took the text the last one left is one
        // edit with it, from the revision the owner holds.
        let published = self.published.as_ref().map(|published| published.revision);
        let from = self.revision;
        let edit = match self.edit.take() {
            Some(last) if last.to == from && published != Some(from) => TextEdit {
                from: last.from,
                to: 0,
                change: composed(last.change, change),
            },
            _ => TextEdit {
                from,
                to: 0,
                change,
            },
        };
        Self::keep_selections_before_change(&mut self.published, self.revision, &before_selections);
        self.open_step = None;
        self.steps_made += 1;
        for change in &lines {
            self.move_folds(*change);
        }
        self.undo.push(HistoryEntry {
            before,
            before_selections,
            after: self.text.clone(),
            after_selections: self.selections.clone(),
            lines,
            bytes,
        });
        // The oldest steps give way to the newest; the newest is always kept.
        let mut kept = self.undo.iter().map(|entry| entry.bytes).sum::<usize>();
        let dropped = self
            .undo
            .iter()
            .take(self.undo.len() - 1)
            .take_while(|entry| {
                let over = kept > self.history_byte_budget;
                if over {
                    kept -= entry.bytes;
                }
                over
            })
            .count();
        self.undo.drain(..dropped);
        self.redo.clear();
        self.revision = TextSnapshot::next_revision();
        self.edit = Some(TextEdit {
            to: self.revision,
            ..edit
        });
        self.prune_invalid_folds();
    }

    /// Keep each fold on the lines it covers through `change`.
    fn move_folds(&mut self, change: LineChange) {
        self.folds = self
            .folds
            .iter()
            .filter_map(|fold| change.moved(*fold))
            .collect();
    }

    /// Keep each fold on the lines it covers in `text`, which the document's
    /// owner puts in place of this one. A replacement that keeps the lines'
    /// number, as a renamed net does, opens only the folds whose first line
    /// it changed.
    fn move_folds_to(&mut self, text: &Rope) {
        if self.folds.is_empty() {
            return;
        }
        let change = LineChange::between(&self.text, text);
        let stands = |fold: &FoldRegion| {
            change.keeps_line_count()
                && self.text.line(fold.start_line) == text.line(fold.start_line)
        };
        self.folds = self
            .folds
            .iter()
            .filter_map(|fold| {
                if stands(fold) {
                    Some(*fold)
                } else {
                    change.moved(*fold)
                }
            })
            .collect();
    }

    fn prune_invalid_folds(&mut self) {
        let line_count = self.line_count();
        self.folds
            .retain(|fold| fold.start_line + 1 < fold.end_line && fold.end_line <= line_count);
        self.rebuild_fold_projection();
    }

    fn rebuild_fold_projection(&mut self) {
        self.fold_projection.clear();
        let mut cumulative_hidden = 0;
        for fold in &self.folds {
            let visible_start = fold.start_line.saturating_sub(cumulative_hidden);
            cumulative_hidden += fold.hidden_line_count();
            self.fold_projection.push(FoldProjection {
                visible_start,
                cumulative_hidden,
            });
        }
        self.project_selections_to_visible_lines();
    }

    fn project_selections_to_visible_lines(&mut self) {
        let selections = self
            .selections
            .iter()
            .map(|selection| TextSelection {
                anchor: self.project_char_to_visible_line(selection.anchor),
                cursor: self.project_char_to_visible_line(selection.cursor),
            })
            .collect();
        self.selections = normalize_selections(selections, &self.text);
    }

    fn project_char_to_visible_line(&self, char_index: usize) -> usize {
        let (logical_line, column) = self.line_column_for_char(char_index);
        let Some(visible_row) = self.projected_visible_row_for_logical_line(logical_line) else {
            return char_index.min(self.text.len_chars());
        };
        let Some(projected_line) = self.logical_line_for_visible_row(visible_row) else {
            return char_index.min(self.text.len_chars());
        };
        if projected_line == logical_line {
            char_index.min(self.text.len_chars())
        } else {
            self.char_at_line_column(projected_line, column)
        }
    }
}

/// `selections` in the order they have in `text`, those that overlap made
/// one. Each end is in the text, and none is between the two characters of
/// a `\r\n`, where typing would part them.
fn normalize_selections(selections: Vec<TextSelection>, text: &Rope) -> Vec<TextSelection> {
    let settled = |at: usize| {
        let at = at.min(text.len_chars());
        let parts_line_break = (1..text.len_chars()).contains(&at)
            && text.char(at) == '\n'
            && text.char(at - 1) == '\r';
        at - usize::from(parts_line_break)
    };
    let mut ranges = selections
        .into_iter()
        .map(|selection| {
            let selection = TextSelection {
                anchor: settled(selection.anchor),
                cursor: settled(selection.cursor),
            };
            (selection.range(), selection.anchor > selection.cursor)
        })
        .collect::<Vec<_>>();
    if ranges.is_empty() {
        return vec![TextSelection::caret(0)];
    }
    ranges.sort_by_key(|(range, _)| (range.start, range.end));
    let mut merged: Vec<(Range<usize>, bool)> = Vec::with_capacity(ranges.len());
    for (range, reverse) in ranges {
        if let Some((previous, _)) = merged.last_mut()
            && (range.start < previous.end
                || (range.start == range.end
                    && previous.start == previous.end
                    && range.start == previous.start))
        {
            previous.end = previous.end.max(range.end);
            continue;
        }
        merged.push((range, reverse));
    }
    merged
        .into_iter()
        .map(|(range, reverse)| {
            if reverse {
                TextSelection {
                    anchor: range.end,
                    cursor: range.start,
                }
            } else {
                TextSelection {
                    anchor: range.start,
                    cursor: range.end,
                }
            }
        })
        .collect()
}

pub(crate) fn trailing_line_break_chars(slice: ropey::RopeSlice<'_>) -> usize {
    let length = slice.len_chars();
    match length.checked_sub(1).map(|index| slice.char(index)) {
        Some('\n') => {
            1 + usize::from(
                length
                    .checked_sub(2)
                    .is_some_and(|index| slice.char(index) == '\r'),
            )
        }
        Some('\r' | '\u{000B}' | '\u{000C}' | '\u{0085}' | '\u{2028}' | '\u{2029}') => 1,
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Type `text` a character a keystroke, `gap` seconds apart from `at`.
    fn type_out(model: &mut TextDocumentModel, text: &str, at: f64, gap: f64) -> f64 {
        let mut now = at;
        for character in text.chars() {
            assert!(model.keystroke(Keystroke::Typing, &character.to_string(), now));
            now += gap;
        }
        now
    }

    /// Undo once at a time, keeping the text each step leaves.
    fn undo_all(model: &mut TextDocumentModel) -> Vec<String> {
        let mut texts = Vec::new();
        while model.undo() {
            texts.push(model.to_source());
        }
        texts
    }

    #[test]
    fn typing_is_undone_a_word_at_a_time() {
        let mut model = TextDocumentModel::from_source("");
        type_out(&mut model, "R1 in out 1k", 0.0, 0.1);
        assert_eq!(
            undo_all(&mut model),
            ["R1 in out", "R1 in", "R1", ""],
            "each word goes with the space before it"
        );
        while model.redo() {}
        assert_eq!(model.to_source(), "R1 in out 1k");
    }

    #[test]
    fn a_pause_or_a_caret_move_starts_a_new_step() {
        let mut model = TextDocumentModel::from_source("");
        let now = type_out(&mut model, "vdd", 0.0, 0.1);
        type_out(&mut model, "1", now + TYPING_PAUSE_SECONDS, 0.1);
        model.set_selections(vec![TextSelection::caret(0)]);
        type_out(&mut model, "V", now + TYPING_PAUSE_SECONDS + 0.2, 0.1);
        assert_eq!(undo_all(&mut model), ["vdd1", "vdd", ""]);
    }

    #[test]
    fn deleting_a_word_a_key_at_a_time_is_one_step_and_typing_after_it_another() {
        let mut model = TextDocumentModel::from_source("C1 a b 10p");
        model.set_selections(vec![TextSelection::caret(10)]);
        for step in 0..3 {
            assert!(model.keystroke(Keystroke::DeletingBackward, "", f64::from(step) * 0.1));
        }
        type_out(&mut model, "1n", 0.4, 0.1);
        assert_eq!(model.to_source(), "C1 a b 1n");
        assert_eq!(undo_all(&mut model), ["C1 a b ", "C1 a b 10p"]);
        assert_eq!(
            model.selections(),
            [TextSelection {
                anchor: 7,
                cursor: 10
            }],
            "undoing the deletions selects what they took"
        );
    }

    #[test]
    fn nothing_typed_at_normal_sizes_is_dropped_from_the_history() {
        let mut model = TextDocumentModel::from_source("");
        let mut now = 0.0;
        for word in 0..5_000 {
            now = type_out(&mut model, &format!("w{word} "), now, 0.05);
            // Each line a step of its own, as a caret move makes it.
            model.set_selections(model.selections().to_vec());
            now += TYPING_PAUSE_SECONDS;
        }
        let mut steps = 0;
        while model.undo() {
            steps += 1;
        }
        assert_eq!(model.to_source(), "", "every word typed can be undone");
        assert!(steps >= 5_000, "{steps} steps");
    }

    #[test]
    fn the_history_is_bounded_by_the_text_it_keeps_and_keeps_the_newest_step() {
        let mut model = TextDocumentModel::from_source("");
        model.history_byte_budget = 64 << 10;
        let block = "x".repeat(16 << 10);
        for _ in 0..8 {
            model.set_selections(vec![TextSelection::caret(model.len_chars())]);
            assert!(model.insert_at_selections(&block));
        }
        let kept = model.undo.iter().map(|entry| entry.bytes).sum::<usize>();
        assert!(kept <= 64 << 10, "{kept} bytes kept");
        assert_eq!(model.undo.len(), 3, "the oldest steps went first");
        assert!(model.undo());
        assert_eq!(
            model.len_chars(),
            7 * (16 << 10),
            "the newest step is undone"
        );

        model.history_byte_budget = 1;
        model.set_selections(vec![TextSelection::caret(0)]);
        assert!(model.insert_at_selections(&block));
        assert_eq!(
            model.undo.len(),
            1,
            "a step larger than the budget is still kept"
        );
    }

    /// The line ending a new line is written with is the one most lines end
    /// with; ties go to the pair, then to the line feed.
    #[test]
    fn a_new_line_ends_the_way_most_lines_already_do() {
        for (text, newline) in [
            ("one\ntwo\n", "\n"),
            ("one", "\n"),
            ("one\r\ntwo\r\nthree\n", "\r\n"),
            ("one\r\ntwo\nthree\n", "\n"),
            ("one\r\ntwo\n", "\r\n"),
            ("one\rtwo\rthree\n", "\r"),
            ("one\rtwo\nthree\r\n", "\r\n"),
        ] {
            assert_eq!(
                preferred_newline(&Rope::from_str(text)),
                newline,
                "{text:?}"
            );
        }
    }

    #[test]
    fn bom_and_mixed_line_endings_round_trip_exactly() {
        let bytes = b"\xEF\xBB\xBFone\r\ntwo\nthree\r";
        let model = TextDocumentModel::from_bytes(bytes).unwrap();
        assert_eq!(model.encoding(), TextEncoding::Utf8Bom);
        assert_eq!(model.preferred_newline(), "\r\n");
        assert_eq!(model.encoded_bytes(), bytes);
    }

    #[test]
    fn invalid_utf8_reports_the_physical_byte_offset() {
        let error = TextDocumentModel::from_bytes(b"\xEF\xBB\xBFok\xFF").unwrap_err();
        assert_eq!(error, SourceTextError::InvalidUtf8 { valid_up_to: 5 });
    }

    #[test]
    fn multicursor_edit_is_one_exact_undoable_transaction() {
        let mut model = TextDocumentModel::from_source("alpha\nbeta\n");
        model.set_selections(vec![TextSelection::caret(0), TextSelection::caret(6)]);
        assert!(model.insert_at_selections("# "));
        assert_eq!(model.to_source(), "# alpha\n# beta\n");
        assert_ne!(
            model.revision(),
            TextDocumentModel::from_source("alpha\nbeta\n").revision(),
            "every text takes a revision of its own"
        );
        assert!(model.undo());
        assert_eq!(model.to_source(), "alpha\nbeta\n");
        assert!(model.redo());
        assert_eq!(model.to_source(), "# alpha\n# beta\n");
    }

    #[test]
    fn distinct_multicursor_replacements_preserve_order_and_one_step_undo() {
        let mut model = TextDocumentModel::from_source("one two three");
        model.set_selections(vec![
            TextSelection {
                anchor: 0,
                cursor: 3,
            },
            TextSelection {
                anchor: 8,
                cursor: 13,
            },
        ]);
        assert!(model.replace_at_selections(&["1".to_owned(), "3".to_owned()]));
        assert_eq!(model.to_source(), "1 two 3");
        assert!(model.undo());
        assert_eq!(model.to_source(), "one two three");
    }

    #[test]
    fn deletion_treats_crlf_as_one_editor_line_break() {
        let mut backward = TextDocumentModel::from_source("a\r\nb");
        backward.set_selections(vec![TextSelection::caret(3)]);
        assert!(backward.delete_backward());
        assert_eq!(backward.to_source(), "ab");

        let mut forward = TextDocumentModel::from_source("a\r\nb");
        forward.set_selections(vec![TextSelection::caret(1)]);
        assert!(forward.delete_forward());
        assert_eq!(forward.to_source(), "ab");
    }

    #[test]
    fn a_character_is_crossed_and_deleted_whole() {
        let family = "\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}";
        for character in [
            "\r\n",
            "\n",
            "e\u{301}",
            family,
            "\u{1F1EB}\u{1F1F7}",
            "é",
            "x",
        ] {
            let length = character.chars().count();
            // A flag before it: a pair of letters is a flag of its own.
            let before = "* \u{1F1E9}\u{1F1EA}";
            let start = before.chars().count();
            let source = format!("{before}{character}z");
            let mut model = TextDocumentModel::from_source(&source);
            assert_eq!(model.next_character(start), start + length, "{character:?}");
            assert_eq!(
                model.previous_character(start + length),
                start,
                "{character:?}"
            );

            model.set_selections(vec![TextSelection::caret(start + length)]);
            assert!(model.delete_backward());
            assert_eq!(model.to_source(), format!("{before}z"));
            assert!(model.undo());
            model.set_selections(vec![TextSelection::caret(start)]);
            assert!(model.delete_forward());
            assert_eq!(model.to_source(), format!("{before}z"));
        }
    }

    #[test]
    fn no_caret_rests_inside_a_windows_line_ending() {
        let mut model = TextDocumentModel::from_source("a\r\nb\r\n");
        model.set_selections(vec![TextSelection::caret(2)]);
        assert_eq!(model.selections(), [TextSelection::caret(1)]);
        assert!(model.insert_at_selections(";"));
        assert_eq!(model.to_source(), "a;\r\nb\r\n");
        // Another text put in place of this one leaves the caret whole too.
        model.set_selections(vec![TextSelection::caret(4)]);
        assert!(model.synchronize_source("abc\r\nd"));
        assert_eq!(model.selections(), [TextSelection::caret(3)]);
    }

    #[test]
    fn external_synchronization_clamps_selection_and_clears_local_history() {
        let mut model = TextDocumentModel::from_source("long source");
        model.set_selections(vec![TextSelection::caret(11)]);
        assert!(model.insert_at_selections("!"));
        assert!(model.synchronize_source("new"));
        assert_eq!(model.selections(), &[TextSelection::caret(3)]);
        assert!(!model.undo());
        assert_eq!(model.to_source(), "new");
        assert!(!model.synchronize_source("new"));
    }

    #[test]
    fn an_owner_step_taken_back_returns_the_history_of_the_text_it_replaced() {
        let mut model = TextDocumentModel::from_source("a");
        model.set_selections(vec![TextSelection::caret(1)]);
        model.insert_at_selections("b");
        assert_eq!(model.to_source(), "ab");

        // The owner formats the document: the new text has no history.
        assert!(model.synchronize_source(
            "a b
"
        ));
        assert!(!model.undo());

        // The owner undoes the format: the typing is undoable again, then
        // redoable, and the format's text finds what it had in turn.
        assert!(model.synchronize_source("ab"));
        assert!(model.undo());
        assert_eq!(model.to_source(), "a");
        assert!(model.redo());
        assert_eq!(model.to_source(), "ab");
    }

    #[test]
    fn an_edit_the_owner_refuses_leaves_the_history_and_the_selections_as_they_were() {
        let mut model = TextDocumentModel::from_source("a");
        model.set_selections(vec![TextSelection::caret(1)]);
        model.insert_at_selections("b");
        assert!(!model.synchronize_source("ab"), "the owner takes the edit");

        // The caret moves, then two edits the owner refuses.
        model.set_selections(vec![TextSelection::caret(0)]);
        model.insert_at_selections("q");
        model.insert_at_selections("r");
        assert_eq!(model.to_source(), "qrab");
        assert!(
            model.synchronize_source("ab"),
            "the owner publishes its text again"
        );

        assert_eq!(model.to_source(), "ab");
        assert_eq!(model.selections(), &[TextSelection::caret(0)]);
        assert!(
            model.undo(),
            "the edit before the refusal is still undoable"
        );
        assert_eq!(model.to_source(), "a");
        assert!(model.redo());
        assert_eq!(model.to_source(), "ab");
        assert!(!model.redo(), "the refused edits are gone");
    }

    #[test]
    fn a_refused_undo_leaves_undo_and_redo_as_they_were() {
        let mut model = TextDocumentModel::from_source("");
        model.insert_at_selections("a");
        model.insert_at_selections("b");
        assert!(!model.synchronize_source("ab"));
        assert!(model.undo());
        assert!(!model.synchronize_source("a"), "the owner takes the undo");

        assert!(model.undo());
        assert_eq!(model.to_source(), "");
        assert!(
            model.synchronize_source("a"),
            "the owner refuses the second"
        );
        assert!(model.redo(), "the first undo is still redoable");
        assert_eq!(model.to_source(), "ab");
        assert!(model.undo());
        assert!(model.undo(), "and the typing before it undoable");
        assert_eq!(model.to_source(), "");
    }

    #[test]
    fn the_owner_publishing_its_text_again_unchanged_copies_nothing() {
        let mut model = TextDocumentModel::from_source("a");
        model.set_selections(vec![TextSelection::caret(1)]);
        model.insert_at_selections("b");
        assert!(!model.synchronize_source("ab"));
        let kept = model
            .published
            .as_ref()
            .map(|published| published.undo.as_ptr());
        assert!(kept.is_some(), "the published text is kept");

        assert!(!model.synchronize_source("ab"));
        assert_eq!(
            model
                .published
                .as_ref()
                .map(|published| published.undo.as_ptr()),
            kept,
            "an unchanged text and history are not copied again"
        );
    }

    #[test]
    fn the_widest_line_measures_alike_by_its_bytes_and_by_its_characters() {
        // ASCII lines longer than a piece of the rope, then a tab, a wide
        // glyph and a carriage return further down.
        let mut source = String::new();
        for width in [3, 2_000, 70, 5_000, 12] {
            source.push_str(&"a".repeat(width));
            source.push('\n');
        }
        source.push_str("x\ty\n\u{4E2D}\u{4E2D}\nend\r\nlast");
        let model = TextDocumentModel::from_source(&source);
        let lines = model.line_count();
        for start in 0..lines {
            for count in 0..=lines - start {
                assert_eq!(
                    model.maximum_line_cells_in_range(start, count),
                    model.measured_line_cells(start, count),
                    "{count} lines from line {start}"
                );
            }
        }
        assert_eq!(model.maximum_line_cells(), 5_000);
    }

    #[test]
    fn a_tab_runs_to_the_next_stop_and_a_wide_glyph_takes_two_cells() {
        let model = TextDocumentModel::from_source("a\tb\n\u{4E2D}x\n\t\t.end\n");
        assert_eq!(model.cell_at(0, 1), 1);
        assert_eq!(model.cell_at(0, 2), TAB_STOP, "b starts at the tab stop");
        assert_eq!(model.cell_at(1, 1), 2, "x after the wide glyph");
        assert_eq!(model.cell_at(2, 2), 2 * TAB_STOP);
        assert_eq!(model.cell_at(1, 5), 6, "past the end, a cell a column");
        assert_eq!(model.maximum_line_cells(), 2 * TAB_STOP + 4);
        // A pointer goes to the nearer edge of the character it is over.
        assert_eq!(model.column_nearest_cell(0, 4.0), 1);
        assert_eq!(model.column_nearest_cell(0, 5.0), 2);
        assert_eq!(model.column_nearest_cell(1, 0.9), 0);
        assert_eq!(model.column_nearest_cell(1, 1.1), 1);
        assert_eq!(model.column_nearest_cell(1, 9.0), 2);
    }

    #[test]
    fn a_column_selection_takes_the_same_cells_on_every_line() {
        let mut model = TextDocumentModel::from_source("\tR1 a\n        R2 b\n");
        model.set_column_selection(0, 8.0, 1, 10.0);
        assert_eq!(
            model.selections(),
            &[
                TextSelection {
                    anchor: 1,
                    cursor: 3
                },
                TextSelection {
                    anchor: 14,
                    cursor: 16
                },
            ],
            "R1 after the tab and R2 after eight spaces"
        );
    }

    #[test]
    fn column_selection_clamps_each_line_before_its_line_ending() {
        let mut model = TextDocumentModel::from_source("a\nlong\nxy\n");
        model.set_column_selection(0, 1.0, 2, 3.0);
        assert_eq!(
            model.selections(),
            &[
                TextSelection {
                    anchor: 1,
                    cursor: 1
                },
                TextSelection {
                    anchor: 3,
                    cursor: 5
                },
                TextSelection {
                    anchor: 8,
                    cursor: 9
                },
            ]
        );
        assert!(model.insert_at_selections("_"));
        assert_eq!(model.to_source(), "a_\nl_g\nx_\n");
    }

    #[test]
    fn folding_maps_visible_rows_to_logical_lines_without_materializing_hidden_text() {
        let mut model = TextDocumentModel::from_source("0\n1\n2\n3\n4\n5\n6\n");
        model.set_selections(vec![TextSelection::caret(model.char_at_line_column(3, 1))]);
        assert!(model.fold_lines(2, 5));
        assert_eq!(model.visible_line_count(), 6);
        assert_eq!(model.logical_line_for_visible_row(2), Some(2));
        assert_eq!(model.logical_line_for_visible_row(3), Some(5));
        assert_eq!(model.visible_row_for_logical_line(3), None);
        assert_eq!(model.projected_visible_row_for_logical_line(3), Some(2));
        assert_eq!(model.projected_visible_row_for_logical_line(5), Some(3));
        assert_eq!(
            model.line_column_for_char(model.selections()[0].cursor),
            (2, 1),
            "folding must not retain an invisible caret"
        );
        let viewport = model.viewport(1, 3, 0, 20, 0, 0);
        assert_eq!(
            viewport
                .iter()
                .map(|line| (
                    line.logical_line,
                    line.text.as_str(),
                    line.folded_line_count
                ))
                .collect::<Vec<_>>(),
            vec![(1, "1", 0), (2, "2", 2), (5, "5", 0)]
        );
        assert!(model.unfold_at_line(3));
        assert_eq!(model.visible_line_count(), model.line_count());
    }

    /// Ten numbered lines, of which `4` to `6` are folded under `3`.
    fn folded() -> TextDocumentModel {
        let text = (0..10).map(|line| format!("{line}\n")).collect::<String>();
        let mut model = TextDocumentModel::from_source(&text);
        assert!(model.fold_lines(3, 7));
        model
    }

    /// The first line and the last of each fold, as they read.
    fn folded_lines(model: &TextDocumentModel) -> Vec<(String, String)> {
        let line = |line: usize| model.text.line(line).to_string().trim_end().to_owned();
        model
            .folds()
            .iter()
            .map(|fold| (line(fold.start_line), line(fold.end_line - 1)))
            .collect()
    }

    /// Put `text` in place of the characters `range` of line `line`.
    fn edit(model: &mut TextDocumentModel, line: usize, range: Range<usize>, text: &str) {
        let start = model.text.line_to_char(line);
        model.set_selections(vec![TextSelection {
            anchor: start + range.start,
            cursor: start + range.end,
        }]);
        assert!(model.insert_at_selections(text));
    }

    #[test]
    fn a_fold_moves_with_its_lines_through_edits_undo_and_redo() {
        let stands = vec![("3".to_owned(), "6".to_owned())];
        // Lines added above it, at the end of the line before it, right
        // before its first line, and below it; lines taken away above it.
        for (line, range, text) in [
            (0, 1..1, "\nnew\nnew"),
            (2, 1..1, "\n"),
            (3, 0..0, "whole\nlines\n"),
            (7, 0..1, "a\nb"),
            (1, 0..4, ""),
            (0, 0..3, "x"),
        ] {
            let mut model = folded();
            edit(&mut model, line, range.clone(), text);
            assert_eq!(folded_lines(&model), stands, "{text:?} at {line}:{range:?}");
            assert!(model.undo());
            assert_eq!(folded_lines(&model), stands, "undone {text:?} at {line}");
            assert_eq!(model.folds()[0].start_line, 3);
            assert!(model.redo());
            assert_eq!(folded_lines(&model), stands, "redone {text:?} at {line}");
        }

        // Several carets change several places as one step.
        let mut model = folded();
        let start = |line: usize| model.text.line_to_char(line);
        let carets = [0, 1, 8].map(|line| TextSelection::caret(start(line)));
        model.set_selections(carets.to_vec());
        assert!(model.insert_at_selections("n\n"));
        assert_eq!(
            (folded_lines(&model), model.folds()[0].start_line),
            (stands.clone(), 5)
        );
        assert!(model.undo());
        assert_eq!(
            (folded_lines(&model), model.folds()[0].start_line),
            (stands.clone(), 3)
        );

        // Line breaks typed one after another are one step of the history.
        let mut model = folded();
        model.set_selections(vec![TextSelection::caret(0)]);
        for at in [0.0, 0.1, 0.2] {
            assert!(model.keystroke(Keystroke::Typing, "\n", at));
        }
        assert_eq!(
            (folded_lines(&model), model.folds()[0].start_line),
            (stands.clone(), 6)
        );
        assert!(model.undo());
        assert_eq!(
            (folded_lines(&model), model.folds()[0].start_line),
            (stands, 3)
        );
        assert!(!model.can_undo());
    }

    #[test]
    fn an_edit_of_a_folds_first_line_opens_it_and_one_inside_changes_its_length() {
        for (line, range, text) in [
            (3, 0..1, "x"),
            (3, 1..1, "\n"),
            (2, 1..2, ""),
            (2, 0..4, "x"),
            (6, 0..2, ""),
        ] {
            let mut model = folded();
            // Unfolded lines cannot hold a caret; a replacement reaches them.
            let start = model.text.line_to_char(line);
            let range = start + range.start..start + range.end;
            assert!(model.replace_range_transaction(range, text, vec![TextSelection::caret(0)]));
            assert!(model.folds().is_empty(), "{text:?} at line {line}");
        }

        let mut model = folded();
        let start = model.text.line_to_char(5);
        let caret = || vec![TextSelection::caret(0)];
        assert!(model.replace_range_transaction(start..start + 1, "a\nb\nc", caret()));
        assert_eq!(folded_lines(&model), [("3".to_owned(), "6".to_owned())]);
        assert_eq!(model.visible_line_count(), 8);
        assert!(model.undo());
        assert_eq!(folded_lines(&model), [("3".to_owned(), "6".to_owned())]);
        assert_eq!(model.visible_line_count(), 8);
    }

    #[test]
    fn a_text_its_owner_replaces_keeps_the_folds_on_their_lines() {
        let stands = [("3".to_owned(), "6".to_owned())];
        let mut model = folded();
        let source = model.to_source();
        assert!(model.synchronize_source(&format!("new\nlines\n{source}")));
        assert_eq!(folded_lines(&model), stands);
        // Every line but the fold's first changed, and none came or went.
        let renamed = source.replace(['0', '5', '9'], "z");
        assert!(model.synchronize_source(&source));
        assert!(model.synchronize_source(&renamed));
        assert_eq!(folded_lines(&model), stands);
        assert!(model.synchronize_source(&renamed.replace('3', "z")));
        assert!(model.folds().is_empty());
    }

    #[test]
    fn viewport_bounds_work_to_requested_rows_and_columns() {
        let source = (0..20)
            .map(|line| format!("{line:02}-abcdefghijklmnopqrstuvwxyz\n"))
            .collect::<String>();
        let model = TextDocumentModel::from_source(&source);
        let viewport = model.viewport(10, 4, 8, 5, 1, 2);
        assert_eq!(viewport.len(), 6);
        assert_eq!(viewport.first().unwrap().logical_line, 9);
        assert_eq!(viewport.last().unwrap().logical_line, 14);
        assert!(viewport.iter().all(|line| line.text.chars().count() <= 9));
        assert_eq!(model.maximum_line_cells_in_range(10, 4), 29);
        assert_eq!(model.maximum_line_cells_in_range(99, 4), 0);
    }

    #[test]
    fn five_million_line_document_materializes_only_four_hundred_visible_rows() {
        let source = "x\n".repeat(5_000_000);
        let model = TextDocumentModel::from_source(&source);
        assert_eq!(model.line_count(), 5_000_001);
        let viewport = model.viewport(2_499_800, 400, 0, 80, 0, 0);
        assert_eq!(viewport.len(), 400);
        assert_eq!(viewport.first().unwrap().logical_line, 2_499_800);
        assert_eq!(viewport.last().unwrap().logical_line, 2_500_199);
    }

    #[test]
    fn a_line_wraps_after_the_last_blank_that_fits_and_a_long_word_where_it_must() {
        let model = TextDocumentModel::from_source(
            "alpha beta gamma delta\nabcdefghijklmnopqrstuvwxy\nshort\n",
        );
        let breaks = |line| {
            let mut breaks = Vec::new();
            model.wrap_columns(line, 10, &mut breaks);
            breaks
        };
        // "alpha beta " | "gamma " | "delta": a blank hangs past the edge.
        assert_eq!(breaks(0), vec![11, 17]);
        assert_eq!(breaks(1), vec![10, 20], "a word wider than a row is cut");
        assert!(breaks(2).is_empty(), "a line that fits stays whole");
        let row = model.wrapped_row(1, 0, 11..17).expect("a row of the line");
        assert_eq!((row.text.as_str(), row.first_cell), ("gamma ", 11));
    }

    /// The bytes before `change.start`, and after its ends, are the same in
    /// the two texts, and no end splits a character.
    fn assert_covers(before: &TextSnapshot, after: &TextSnapshot, change: DeckTextChange) {
        let (before, after) = (before.rope().to_string(), after.rope().to_string());
        let (head, tail) = (before.get(..change.start), after.get(change.new_end..));
        assert!(
            head.is_some() && tail.is_some(),
            "{change:?} splits a character"
        );
        assert_eq!(head, after.get(..change.start), "{change:?}");
        assert_eq!(before.get(change.old_end..), tail, "{change:?}");
    }

    #[test]
    fn a_snapshot_says_where_it_changed_since_the_text_its_owner_holds() {
        let mut model = TextDocumentModel::from_source("R1 a b 1k\nC1 b 0 10\u{b5}\nV1 a 0 5\n");
        let held = model.snapshot();
        assert_eq!(held.edit(), None, "a text no edit made says nothing");
        model.adopt(&held);

        // Typing, then a replacement at two selections before the owner
        // takes what the typing left: one change, from the text it holds.
        model.set_selections(vec![TextSelection::caret(8)]);
        type_out(&mut model, "00", 0.0, 0.1);
        let typed = model.snapshot();
        let (from, change) = typed.edit().expect("typing says where");
        assert_eq!(from, held.revision());
        assert_covers(&held, &typed, change);
        model.set_selections(vec![
            TextSelection {
                anchor: 21,
                cursor: 22,
            },
            TextSelection::caret(26),
        ]);
        assert!(model.replace_at_selections(&["u".to_owned(), "x ".to_owned()]));
        let replaced = model.snapshot();
        assert_eq!(
            replaced.rope().to_string(),
            "R1 a b 100k\nC1 b 0 10u\nV1 x a 0 5\n"
        );
        let (from, change) = replaced.edit().expect("a replacement says where");
        assert_eq!(
            from,
            held.revision(),
            "the owner still holds the first text"
        );
        assert_covers(&held, &replaced, change);

        // Once the owner takes the text, the next edit is from it.
        model.adopt(&replaced);
        assert!(model.replace_range_transaction(0..2, "R9", vec![TextSelection::caret(2)]));
        let renamed = model.snapshot();
        let (from, change) = renamed.edit().expect("a transaction says where");
        assert_eq!(from, replaced.revision());
        assert_covers(&replaced, &renamed, change);
        assert!(change.old_end <= 2, "{change:?} is the name alone");

        // A step back is not an edit the snapshot can describe.
        assert!(model.undo());
        assert_eq!(model.snapshot().edit(), None);
    }
}
