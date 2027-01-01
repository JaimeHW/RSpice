//! The one table every page reads its rows in.
//!
//! It is the grid of an ADE results view, not a card: dense heads and rows,
//! heads as written (sentence case, no tracking), names in sans, numbers in
//! mono and right-aligned so their digits line up, hairlines between rows and
//! columns. The only colour in a row is a toned cell's — an error in the error
//! tone, a caution in the warning tone — and the accent wash of the rows the
//! reader selected. A problem the reader must notice in a cell is a mark in
//! front of neutral words, never coloured words.
//!
//! The first column's words start on the panel inset and the last column's end
//! on it, so a table's text lines up with the toolbar title above it. Columns
//! that do not fit scroll sideways rather than squeezing their numbers; the
//! leading frozen columns stay put while the rest scroll under them, and band
//! rows over the head name a run of columns once. Only the rows and columns in
//! view are laid out.
//!
//! A page that hands the table a [`TableState`] gets the rest of a results
//! grid: a selection the keyboard moves, a sort a head click sets, foldable
//! group heads, a row filter, type-ahead, Ctrl+C, and a column's right edge
//! that the reader drags to size it; one that asks for
//! [`DataTable::multi_select`] lets the reader select several rows the way a
//! file list does. Enter, F2, Delete, Shift+F10 and the Menu key are reported for the
//! page to act on. Under a coarse pointer such a table puts a mark before
//! each row that a tap toggles, since a finger has no Ctrl to hold, and a
//! press held still on a row asks for its menu. Words a cell cuts short show
//! in full on hover and under that held press. A page that hands it no state
//! gets the rows it asked for, in its own order, and reports clicks.
//!
//! The same table draws a plain list or a tree, for a rail or a library
//! column: [`DataTable::list`] and [`DataTable::tree`] draw no heads, give
//! each row the list row height under the live metrics, and announce the rows
//! as a list's options or a tree's items. A cell may carry a leading icon, a
//! twist and an indent; Left and Right close, open and walk a tree.

mod body;
#[cfg(test)]
mod check_tests;
#[cfg(test)]
mod continue_tests;
mod geometry;
mod head;
#[cfg(test)]
mod head_tests;
#[cfg(test)]
mod list_tests;
mod state;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod tree_tests;

use std::borrow::Cow;
use std::cmp::Ordering;
use std::collections::BTreeSet;

use egui::{Key, Modifiers, Rect, Sense, Ui, pos2, vec2};

use crate::arranged::Noted as _;
use crate::icons::Icon;
use crate::panels::{elide_at_words, elide_middle, elide_path_front};
use crate::theme;
use crate::tokens::Tokens;
use crate::widgets::type_ahead::TypeAhead;
use crate::widgets::{Problem, paint_problem_mark};

pub use geometry::Span;
pub use head::{CHECK_HEAD_ROOM, SORT_MARK_ROOM};
pub use state::{Group, RowKey, Selection, Sort, SortDirection, SortKey, TableState};

use geometry::Columns;
use state::{Line, Step, TreeStep, arrange, step, tree_step};

/// Height of a table's head and of each band row over it at the compact
/// density under a fine pointer, for a page that lines its own bands up with
/// a table's; [`LineHeights`] is what a table takes under the live metrics.
pub const TABLE_HEAD_H: f32 = 20.0;
/// Height of one table row at the compact density under a fine pointer.
pub const TABLE_ROW_H: f32 = 20.0;
/// The fewest whole rows a table in a panel body that does not scroll shows
/// when it must scroll itself: the least that reads as a list to scroll
/// rather than a row cut short.
const LEAST_SCROLLED_ROWS: f32 = 3.0;

/// How a table in a panel body is as tall as it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PanelFit {
    /// Not in a panel body: as tall as the page lets it be.
    Free,
    /// In a panel body that does not scroll: whole rows in the room left.
    WholeRows,
    /// In a pane that scrolls: every row, for the pane scrolls and nothing
    /// scrolls inside it.
    EveryRow,
}
/// Where the first column's words start and the last column's end: the panel
/// inset, so a table's text lines up with the toolbar title over it.
pub const TABLE_EDGE_INSET: f32 = crate::panels::PANEL_INSET;
/// Space between a cell's words and its column's edge on either side, which a
/// page sizing a column to its words adds to them.
pub const CELL_PAD: f32 = 8.0;
/// The narrowest the reader can drag a column: room for a letter and an
/// ellipsis between its pads.
const MIN_COLUMN_W: f32 = 2.0 * CELL_PAD + 16.0;
/// What parts a head's words from its note.
const HEAD_NOTE_GAP: &str = "  ";
/// The widest a table reads the way a phone does: the width the
/// application's own layout turns to bottom navigation at. A table no wider
/// than this freezes its first column only, and shows its pinned column
/// beside it.
const NARROW_W: f32 = 560.0;
/// A problem mark in a cell, and the advance from its left edge to the words:
/// the kit's own, so a marked cell matches every other marked line.
use crate::widgets::{PROBLEM_MARK_ADVANCE as MARK_ADVANCE, PROBLEM_MARK_SIDE as MARK_SIDE};

/// The heights of a table's lines under the live metrics.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LineHeights {
    /// The row of column heads.
    pub head: f32,
    /// One row.
    pub row: f32,
    /// One band row over the head, which names a run of columns and is never
    /// touched.
    pub band: f32,
}

impl LineHeights {
    /// A grid's: the density's grid row; in a composition laid out for a
    /// finger, the touch target, for every line a finger presses.
    pub fn grid(t: &Tokens) -> Self {
        let band = t.metrics.grid_row_h;
        if t.metrics.is_touch() {
            let target = t.metrics.touch_target();
            Self {
                head: target,
                row: target,
                band,
            }
        } else {
            Self {
                head: band,
                row: band,
                band,
            }
        }
    }

    /// A standard table's: a head as tall as a form's section band, so a
    /// head and a band that meet across a split read as one, over rows as
    /// tall as a list row; laid out for a finger, both are the touch target.
    pub fn standard(t: &Tokens) -> Self {
        let row = Self::list(t).row;
        Self {
            head: if t.metrics.is_touch() {
                row
            } else {
                crate::panels::PANEL_SECTION_H
            },
            row,
            band: t.metrics.grid_row_h,
        }
    }

    /// A list's: no head, and each row as tall as a list row under the live
    /// metrics, which laid out for a finger is the touch target.
    pub fn list(t: &Tokens) -> Self {
        Self {
            head: 0.0,
            row: if t.metrics.is_touch() {
                t.metrics.touch_target()
            } else {
                t.metrics.row_h
            },
            band: t.metrics.grid_row_h,
        }
    }
}

/// Which edge of its cell a column's words sit on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Align {
    Left,
    Right,
}

/// One column: its head, how wide it is, and where its words sit.
#[derive(Debug, Clone)]
pub struct Column {
    head: String,
    /// What the head stands for, shown when the pointer rests on it.
    tooltip: Option<String>,
    /// The column's width, or its least width when it takes a share of what
    /// the fixed columns leave.
    width: f32,
    /// Share of the spare width; zero for a fixed column.
    flex: f32,
    /// The column is the table's reading column: it takes the width the
    /// others leave instead of stopping at its fitted width.
    reading: bool,
    /// The widest a flexible column that is not the reading column grows:
    /// its fitted width, which the table measures from its rows.
    fit: Option<f32>,
    align: Align,
    /// Where the head's words sit when not on the column's own edge.
    head_align: Option<Align>,
    /// A head click sorts by this column.
    sortable: bool,
    /// The column is a column of check boxes, and its head holds a box
    /// showing this.
    check: Option<crate::widgets::CheckState>,
    /// Muted words after the head's own, on its line.
    note: Option<String>,
    /// Muted words under the head's own, on a line of their own.
    under: Option<String>,
    /// Words at the head's far end, in the head's tone, and whether they
    /// are figures, set in mono.
    end: Option<(String, bool)>,
    /// The head opens a menu: a column that is a thing the reader names and
    /// removes, as a corner table's corners are.
    menu: bool,
}

impl Column {
    fn with(head: impl Into<String>, width: f32, flex: f32, align: Align) -> Self {
        Self {
            head: head.into(),
            tooltip: None,
            width,
            flex,
            reading: false,
            fit: None,
            align,
            head_align: None,
            sortable: true,
            check: None,
            note: None,
            under: None,
            end: None,
            menu: false,
        }
    }

    /// The same column with `note` muted after its head's words, on their
    /// line: the limit its values are read against, say. Size the column to
    /// [`Column::head_words`].
    pub fn note(mut self, note: impl Into<String>) -> Self {
        self.note = Some(note.into()).filter(|note: &String| !note.trim().is_empty());
        self
    }

    /// The same column with `words` muted on a second line under its head's
    /// own: the limit a column of values is read against, `≥ 1 V`. Every
    /// head of the table then stands two lines tall, its words on the first.
    pub fn under(mut self, words: impl Into<String>) -> Self {
        self.under = Some(words.into()).filter(|words: &String| !words.trim().is_empty());
        self
    }

    /// The same column with `words` at its head's far end, in the head's
    /// tone: what the section the head names says of itself, `trials vary
    /// around it`. Size the column to [`Column::head_words`].
    pub fn end_text(mut self, words: impl Into<String>) -> Self {
        self.end = Some((words.into(), false)).filter(|(words, _)| !words.trim().is_empty());
        self
    }

    /// [`Column::end_text`] for figures, in mono: how many of the rows are
    /// on, `2 of 3 on`.
    pub fn end_number(mut self, figures: impl Into<String>) -> Self {
        self.end = Some((figures.into(), true)).filter(|(figures, _)| !figures.trim().is_empty());
        self
    }

    /// The words the head shows: its own, then its note, then the words at
    /// its far end.
    pub fn head_words(&self) -> String {
        let words = match &self.note {
            Some(note) => format!("{}{HEAD_NOTE_GAP}{note}", self.head),
            None => self.head.clone(),
        };
        match &self.end {
            Some((end, _)) => format!("{words}{HEAD_NOTE_GAP}{end}"),
            None => words,
        }
    }

    /// A column of names: in a grid, as wide as its head and its widest name,
    /// never wider, and narrower down to `min_width` where the table is short
    /// of room, the width the columns leave staying after the last column.
    /// A list's or a tree's names take its pane's width.
    pub fn name(head: impl Into<String>, min_width: f32) -> Self {
        Self::with(head, min_width, 1.0, Align::Left)
    }

    /// The table's reading column: free text read along its line, such as a
    /// message, a description or a long path. It takes the width the other
    /// columns leave, at least `min_width`. A table has one at most.
    pub fn reading(head: impl Into<String>, min_width: f32) -> Self {
        Self {
            reading: true,
            ..Self::with(head, min_width, 1.0, Align::Left)
        }
    }

    /// A fixed-width column of right-aligned numbers, and of limits, which
    /// are numbers the values beside them are read against.
    pub fn number(head: impl Into<String>, width: f32) -> Self {
        Self::with(head, width, 0.0, Align::Right)
    }

    /// A fixed-width column of left-aligned words: a status, a rule.
    pub fn words(head: impl Into<String>, width: f32) -> Self {
        Self::with(head, width, 0.0, Align::Left)
    }

    pub fn tooltip(mut self, tooltip: impl Into<String>) -> Self {
        self.tooltip = Some(tooltip.into());
        self
    }

    /// The same column with its words on `align`'s edge: a flexible column
    /// of numbers, say, that shares the spare width with its siblings.
    pub fn align(mut self, align: Align) -> Self {
        self.align = align;
        self
    }

    /// The same column with its head's words on `align`'s edge while its
    /// cells keep theirs: a column of settings read from the left, under a
    /// head that stands right as the value heads of the tables around it do.
    pub fn head_align(mut self, align: Align) -> Self {
        self.head_align = Some(align);
        self
    }

    /// The edge the head's words sit on.
    fn head_edge(&self) -> Align {
        self.head_align.unwrap_or(self.align)
    }

    /// The words over the column.
    pub fn head(&self) -> &str {
        &self.head
    }

    /// A head click leaves the rows' order alone.
    pub fn unsortable(mut self) -> Self {
        self.sortable = false;
        self
    }

    /// The head answers a secondary press with its menu, and, when the
    /// column does not sort, a press or Enter with it too: a column that is
    /// a thing the reader names and removes, as a corner table's corners
    /// are. The page draws the menu [`TableResponse::head_menu`] asks for.
    pub fn menu(mut self) -> Self {
        self.menu = true;
        self
    }

    /// The same column as a column of check boxes, whose head holds one
    /// more box showing `state`, what its rows hold between them. A press
    /// on that box, or Space on it, asks to tick every row when they are
    /// not all ticked and to clear every row when they are.
    pub fn checks(mut self, state: crate::widgets::CheckState) -> Self {
        self.check = Some(state);
        self
    }
}

/// The least width a table of `columns` shows whole in: every column at its
/// least, in the page's own order. Narrower, it scrolls sideways, and a
/// table that pins a column moves it beside the first. A page that lays a
/// table beside something else gives it this much before it shares out the
/// rest.
pub fn least_width(columns: &[Column]) -> f32 {
    columns
        .iter()
        .map(|column| column.width)
        .sum::<f32>()
        .max(NARROW_W + 1.0)
}

/// The width a table of `columns` whose rows scroll leaves over in `ui`,
/// past its columns' least widths and the room it keeps clear of its scroll
/// bar; negative when it does not fit. A page that would rather leave that
/// width empty than widen a column gives it to an empty column after its
/// last.
pub fn spare_width(ui: &Ui, columns: &[Column]) -> f32 {
    let visible = ui.available_rect_before_wrap().intersect(ui.clip_rect());
    visible.width() - least_width(columns) - scroll_room(ui)
}

/// The room a table whose rows scroll keeps its last column's words clear of
/// the bar that floats over its right edge: the bar at its widest and its
/// margin. A table sized to its rows adds it, so no column gives it back.
pub fn scroll_room(ui: &Ui) -> f32 {
    let bar = ui.spacing().scroll;
    (theme::scroll_thumb_room(ui) + bar.bar_inner_margin - TABLE_EDGE_INSET).max(0.0)
}

/// The width a column headed `head` takes to show each of `cells` whole, as
/// a row lays it out, and never less than its head with room for the sort
/// mark: a column sized from what it holds. A page measures it when its
/// rows change, not on every frame.
pub fn fitted_width<'c>(ui: &Ui, head: &str, cells: impl IntoIterator<Item = &'c Cell>) -> f32 {
    fitted_width_at(ui, head, cells, crate::tokens::FS_0)
}

/// The width a column of a table drawn with [`DataTable::standard_rows`]
/// takes to show each of `cells` whole, at its rows' size.
pub fn fitted_standard_width<'c>(
    ui: &Ui,
    head: &str,
    cells: impl IntoIterator<Item = &'c Cell>,
) -> f32 {
    fitted_width_at(ui, head, cells, crate::tokens::FS_1)
}

/// The width a column of a table that wraps its heads
/// ([`DataTable::wrap_heads`]) takes to show each of `cells` whole: room for
/// its head's longest word and a sort mark, not its whole name, which wraps.
pub fn fitted_wrapping_width<'c>(
    ui: &Ui,
    head: &str,
    cells: impl IntoIterator<Item = &'c Cell>,
) -> f32 {
    let longest = head
        .split_whitespace()
        .map(|word| (word, head_width(ui, word)))
        .max_by(|left, right| left.1.total_cmp(&right.1))
        .map_or("", |(word, _)| word);
    fitted_width_at(ui, longest, cells, crate::tokens::FS_1)
}

/// The font a head's words are set in.
fn head_font() -> egui::FontId {
    theme::sans(crate::tokens::FS_0, theme::FontWeight::Medium)
}

/// How wide `words` stand as a head.
fn head_width(ui: &Ui, words: &str) -> f32 {
    ui.painter()
        .layout_no_wrap(words.to_owned(), head_font(), egui::Color32::PLACEHOLDER)
        .size()
        .x
}

/// How tall one line of a head's words stands.
fn head_line_height(ui: &Ui) -> f32 {
    ui.painter()
        .layout_no_wrap("Ag".to_owned(), head_font(), egui::Color32::PLACEHOLDER)
        .size()
        .y
        .ceil()
}

/// The width a column of a table drawn as [`DataTable::plain_rows`] takes
/// to show each of `cells` whole, at a fact row's size: no head to fit.
pub fn fitted_plain_width<'c>(ui: &Ui, cells: impl IntoIterator<Item = &'c Cell>) -> f32 {
    fitted_width_at(ui, "", cells, crate::tokens::FS_1)
}

fn fitted_width_at<'c>(
    ui: &Ui,
    head: &str,
    cells: impl IntoIterator<Item = &'c Cell>,
    size: f32,
) -> f32 {
    let head = head_width(ui, head).ceil() + SORT_MARK_ROOM + 2.0 * CELL_PAD;
    cells
        .into_iter()
        .map(|cell| body::whole_width(ui, cell, size) + tree_room(ui, cell))
        .fold(head, f32::max)
}

/// The room a tree row's level and its twist take before its words.
fn tree_room(ui: &Ui, cell: &Cell) -> f32 {
    let twist = match cell.twist {
        Twist::None => 0.0,
        Twist::Leaf | Twist::Branch(_) => {
            let metrics = Tokens::get(ui.ctx()).metrics;
            if metrics.is_touch() {
                metrics.touch_target()
            } else {
                crate::widgets::tree::TWIST_ROOM
            }
        }
    };
    f32::from(cell.indent) * crate::widgets::tree::TREE_INDENT + twist
}

/// The widths `columns` take across `available` points, and the room left
/// after the last of them. Fixed columns stand at their width. The flexible
/// columns share the spare by their share, each growing to its fitted width
/// and no further; the reading column, where the page names one, takes what
/// they leave, and otherwise it stays after the last column, where the head's
/// band and the row rules run on to the table's edge. When the least widths
/// exceed `available`, every column keeps its least width and the table
/// scrolls sideways.
fn column_widths(columns: &[Column], available: f32) -> (Vec<f32>, f32) {
    let least: f32 = columns.iter().map(|column| column.width).sum();
    let mut spare = (available - least).max(0.0);
    let mut widths = columns
        .iter()
        .map(|column| column.width)
        .collect::<Vec<_>>();
    // A flexible column the table has no fit for reads as a reading column.
    let capped = |column: &Column| column.flex > 0.0 && !column.reading && column.fit.is_some();
    let room = |index: usize, widths: &[f32]| {
        let column = &columns[index];
        (column.fit.unwrap_or(0.0).max(column.width) - widths[index]).max(0.0)
    };
    // Each round shares what is left among the columns still short of their
    // fit; a column that reaches its fit hands the rest of its share on.
    loop {
        let open = (0..columns.len())
            .filter(|index| capped(&columns[*index]) && room(*index, &widths) > 0.01)
            .collect::<Vec<_>>();
        let shares: f32 = open.iter().map(|index| columns[*index].flex).sum();
        if open.is_empty() || spare <= 0.01 || shares <= 0.0 {
            break;
        }
        let mut given = 0.0;
        for index in open {
            let give = (spare * columns[index].flex / shares).min(room(index, &widths));
            widths[index] += give;
            given += give;
        }
        spare -= given;
        if given <= 0.01 {
            break;
        }
    }
    let readers = columns
        .iter()
        .filter(|column| column.flex > 0.0 && !capped(column))
        .map(|column| column.flex)
        .sum::<f32>();
    if readers > 0.0 {
        for (width, column) in widths.iter_mut().zip(columns) {
            if column.flex > 0.0 && !capped(column) {
                *width += spare * column.flex / readers;
            }
        }
        spare = 0.0;
    }
    (widths, spare.max(0.0))
}

/// The tone a judged cell's words are inked in, which is also what a sort by
/// its column orders it by.
///
/// An error is painted in the error tone and a caution in the warning tone.
/// A neutral judgement is plain: success is the absence of a problem.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Neutral,
    Caution,
    Error,
}

impl Tone {
    /// How bad it is, for a status sort: the higher, the worse.
    pub const fn severity(self) -> u8 {
        match self {
            Self::Neutral => 0,
            Self::Caution => 1,
            Self::Error => 2,
        }
    }
}

/// How a cell's words are inked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ink {
    Plain,
    /// The secondary register, a step below the primary text: what a row
    /// says about the thing it names, or a unit in a column of its own.
    Secondary,
    /// The metadata register: a value the run does not hold.
    Faint,
    /// The accent: what is new to the reader.
    Accent,
    Toned(Tone),
    /// A problem's mark in front of neutral words.
    Problem(Problem),
    /// How the work the row names last ended, as a mark in front of its
    /// words: a neutral tick, the failure's cross, or a faint dash.
    Outcome(crate::widgets::Outcome),
    /// Work under way, as the busy mark in front of its words.
    Busy,
}

/// One run of a cell's words, for [`Cell::runs`]: a value the reader reads,
/// the unit, range mark or separator around values, which stands back, or a
/// value another takes the place of, struck through.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TextRun {
    /// A value, in the primary text.
    Value(String),
    /// A unit, a range mark or a separator, in the muted text.
    Muted(String),
    /// A value set aside for the one beside it, in the muted text and
    /// struck through: a shared value a test sets its own value in place of.
    Struck(String),
    /// What a search found in the words, as a value is set but in semibold.
    Found(String),
}

impl TextRun {
    /// The run's words.
    #[must_use]
    pub fn text(&self) -> &str {
        match self {
            Self::Value(text) | Self::Muted(text) | Self::Struck(text) | Self::Found(text) => text,
        }
    }
}

/// The mark a cell's words stand behind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mark {
    Problem(Problem),
    Outcome(crate::widgets::Outcome),
    Busy,
}

/// One cell's words and how they are set.
#[derive(Debug, Clone)]
pub struct Cell {
    pub text: String,
    mono: bool,
    ink: Ink,
    /// The cell answers a click by opening for entry.
    editable: bool,
    /// What the cell says when the pointer rests on it.
    hint: Option<String>,
    /// What a sort by its column orders it by, when not its words.
    sort: Option<SortKey>,
    /// What a copied row carries for the cell, when not its words.
    copied: Option<String>,
    /// A mark before the words, after any twist.
    icon: Option<Icon>,
    /// A mark at the cell's right end, after the words.
    trailing: Option<Icon>,
    /// A workbench glyph before the words, after any icon: what kind of
    /// thing the row names.
    glyph: Option<crate::panels::WorkbenchIcon>,
    /// A mark the page paints where a glyph stands, for a kind no workbench
    /// glyph draws.
    mark: Option<CellMark>,
    /// Faint words after the cell's own: what the row is besides its name.
    suffix: Option<String>,
    /// Words at the cell's right end: a state the row is in, behind a
    /// problem's mark when it is one.
    state: Option<(String, Option<Problem>)>,
    /// The row reads the hint out after the words: the words are a problem
    /// and the hint says what it is.
    says_hint: bool,
    /// The problem's mark stands at the cell's right end, not before the
    /// words: the words are a name, which keeps its place among the names
    /// in the rows above and below it.
    mark_at_end: bool,
    /// How many levels of a tree the words step in.
    indent: u8,
    /// The row hangs from the row above, joined to it by a line; true while
    /// the next row hangs from the same row.
    hang: Option<bool>,
    twist: Twist,
    /// A check box before the words, after any twist, ticked while true.
    check: Option<bool>,
    /// Why flipping the check box is refused: it is greyed, saying why on
    /// hover.
    check_refusal: Option<String>,
    /// What the row names has unsaved changes: the document tab's neutral
    /// dot follows the words.
    unsaved: bool,
    /// A fill behind the words, for a cell whose colour states a value.
    wash: Option<egui::Color32>,
    /// The words are a reading whose unit's prefix takes a fixed slot.
    prefix_slot: bool,
    /// The words as values and the words around them, painted apart; empty
    /// for words painted whole.
    runs: Vec<TextRun>,
    /// The row names something switched off: its words are faint.
    dimmed: bool,
    /// The words are set in semibold: a value the row sets, among rows
    /// that leave theirs at a default.
    strong: bool,
    /// A meter under the words: how much of its limit the value uses, from
    /// none to all of it, in its tone.
    meter: Option<(f32, Tone)>,
    /// A progress bar in place of the words, the runs beside it: how far the
    /// work the row names has gone.
    progress: Option<Progress>,
    /// What the page paints in the cell in place of its words.
    painting: Option<CellPainting>,
    /// The words are a button's: an action on what the row names.
    button: bool,
    /// A small button at the cell's right end, with its name: an action on
    /// what the cell holds.
    action: Option<(Icon, String)>,
    /// What the cell's control is called, when not by its words.
    name: Option<String>,
    /// Which part of the text stays visible when the column is narrow.
    elision: Elision,
    /// How many columns after its own the words run on over, left-set.
    over: usize,
}

#[derive(Debug, Clone, Copy)]
enum Elision {
    Words,
    Path,
    Identifier,
}

/// A drawing a page paints in a cell itself, a small plot of the values the
/// row stands for: given a painter clipped to the cell and the room between
/// the cell's pads, a little short of the row's height. True while it joins
/// its row to the rows beside it, drawn over the row's rule.
#[derive(Clone)]
pub struct CellPainting(std::sync::Arc<PaintCell>, bool);

/// What a [`CellPainting`] runs: the painter and the room it draws in.
type PaintCell = dyn Fn(&egui::Painter, Rect) + Send + Sync;

impl std::fmt::Debug for CellPainting {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("CellPainting")
    }
}

/// A mark a page paints before a cell's words, in a glyph's square: given a
/// painter clipped to the cell, the square, and the ink a glyph takes there.
#[derive(Clone)]
struct CellMark(std::sync::Arc<PaintMark>);

/// What a [`CellMark`] runs: the painter, the square and the ink.
type PaintMark = dyn Fn(&egui::Painter, Rect, egui::Color32) + Send + Sync;

impl std::fmt::Debug for CellMark {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("CellMark")
    }
}

/// How far the work a progress cell names has gone, for [`Cell::progress`].
#[derive(Debug, Clone, Copy, PartialEq)]
enum Progress {
    /// This share of it, from 0 to 1.
    Done(f32),
    /// The work does not say: a slow sweep crosses the bar.
    Unknown,
}

/// Whether a cell's row opens and closes in a tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Twist {
    /// No twist, and no room for one.
    None,
    /// No twist, but its room: a row without children among rows with them,
    /// whose words line up with theirs.
    Leaf,
    /// A twist, pointing down when the row is open.
    Branch(bool),
}

impl Cell {
    fn with(text: impl Into<String>, mono: bool, ink: Ink) -> Self {
        Self {
            text: text.into(),
            mono,
            ink,
            editable: false,
            hint: None,
            sort: None,
            copied: None,
            icon: None,
            trailing: None,
            glyph: None,
            mark: None,
            suffix: None,
            state: None,
            says_hint: false,
            mark_at_end: false,
            indent: 0,
            hang: None,
            twist: Twist::None,
            check: None,
            check_refusal: None,
            unsaved: false,
            wash: None,
            prefix_slot: false,
            runs: Vec::new(),
            dimmed: false,
            strong: false,
            meter: None,
            progress: None,
            painting: None,
            button: false,
            action: None,
            name: None,
            elision: Elision::Words,
            over: 0,
        }
    }

    /// Words in sans.
    pub fn text(text: impl Into<String>) -> Self {
        Self::with(text, false, Ink::Plain)
    }

    /// A number in mono.
    pub fn number(text: impl Into<String>) -> Self {
        Self::with(text, true, Ink::Plain)
    }

    /// A reading with its unit in mono (`604.8 mV`), its unit's prefix in a
    /// fixed slot: a reading printed without a prefix leaves the slot blank
    /// before its unit, so in a right-aligned column `1.144 V` sets as
    /// `1.144  V` under `604.8 mV`, digits over digits and unit under unit.
    /// The words are the reading as printed; the slot is room, not a
    /// character.
    pub fn quantity(text: impl Into<String>) -> Self {
        let mut cell = Self::with(text, true, Ink::Plain);
        cell.prefix_slot = true;
        cell
    }

    /// Source text in mono, set on its column's edge as words are: a line
    /// of a deck or a module, whose characters line up from row to row.
    pub fn code(text: impl Into<String>) -> Self {
        Self::with(text, true, Ink::Plain)
    }

    /// A code name whose start and suffix distinguish it from its neighbours.
    /// Shorten only the displayed name, leaving its full spelling for hover,
    /// the screen reader and copy.
    pub fn identifier(text: impl Into<String>) -> Self {
        let mut cell = Self::code(text);
        cell.elision = Elision::Identifier;
        cell
    }

    /// A file's or a folder's path in sans, shortened from the front where
    /// its column cannot hold it, so the end that names what it points at
    /// shows: its folders give way first, then the ellipsis before its name.
    /// The whole path shows under the pointer.
    pub fn path(text: impl Into<String>) -> Self {
        let mut cell = Self::with(text, false, Ink::Plain);
        cell.elision = Elision::Path;
        cell
    }

    /// Words in sans in the faint register: what a row inherits rather
    /// than holds, such as a view list it takes from above.
    pub fn faint(text: impl Into<String>) -> Self {
        Self::with(text, false, Ink::Faint)
    }

    /// Values and the words around them in sans, each value in the primary
    /// text and its units, range marks and separators muted ("10 Hz – 10 GHz
    /// · 20/dec"), so the eye finds the numbers. Built from the runs, never by
    /// parsing words; the cell's text, which a sort, the filter and a copy
    /// read, is the runs joined.
    pub fn runs(runs: Vec<TextRun>) -> Self {
        let text = runs.iter().map(TextRun::text).collect::<String>();
        let mut cell = Self::with(text, false, Ink::Plain);
        cell.runs = runs;
        cell
    }

    /// The same words faint, values and the words around them alike: the row
    /// names something switched off, such as an analysis a run leaves out.
    /// A row is dimmed by dimming each of its cells.
    pub fn dimmed(mut self) -> Self {
        self.dimmed = true;
        self
    }

    /// The same words in the secondary register, a step below the primary
    /// text and above the faint one: what a row says about the thing it
    /// names, such as what kind of part it is, or a unit in a column of its
    /// own. Only plain words change; a judged or marked cell keeps its ink.
    pub fn secondary(mut self) -> Self {
        if self.ink == Ink::Plain {
            self.ink = Ink::Secondary;
        }
        self
    }

    /// The same words in semibold: a value the row sets, which stands out
    /// from the values other rows leave at their defaults.
    pub fn strong(mut self) -> Self {
        self.strong = true;
        self
    }

    /// The same words with each place that reads `searched`, in any case, in
    /// semibold, so the reader sees why a search lists the row.
    pub fn found(mut self, searched: &str) -> Self {
        let searched = searched.trim().to_ascii_lowercase();
        if searched.is_empty() {
            return self;
        }
        let words = self.text.to_ascii_lowercase();
        let mut runs = Vec::new();
        let mut from = 0;
        while let Some(at) = words[from..].find(&searched).map(|at| from + at) {
            let to = at + searched.len();
            if at > from {
                runs.push(TextRun::Value(self.text[from..at].to_owned()));
            }
            runs.push(TextRun::Found(self.text[at..to].to_owned()));
            from = to;
        }
        if runs.is_empty() {
            return self;
        }
        if from < self.text.len() {
            runs.push(TextRun::Value(self.text[from..].to_owned()));
        }
        self.runs = runs;
        self
    }

    /// The same words in the accent: what the row says is new to the reader.
    pub fn accented(mut self) -> Self {
        self.ink = Ink::Accent;
        self
    }

    /// A value the run does not hold: an em dash in the faint register.
    pub fn absent() -> Self {
        Self::with("\u{2014}", true, Ink::Faint)
    }

    /// Nothing at all: a cell a row has no business filling.
    pub fn empty() -> Self {
        Self::text("")
    }

    /// The same words, judged: coloured only when the tone is not neutral,
    /// and sorted by the tone's severity.
    pub fn toned(mut self, tone: Tone) -> Self {
        self.ink = Ink::Toned(tone);
        self
    }

    /// The cell's words run on from its left edge over the next `columns`
    /// cells, which are empty: a sentence about the row in place of the
    /// values it would show there.
    pub fn over_next(mut self, columns: usize) -> Self {
        self.over = columns;
        self
    }

    /// A compact bordered button named by `text`, on its column's edge: an
    /// action on what the row names, such as Locate… on a file that is not
    /// found. A press is reported in [`TableResponse::pressed`], not as a
    /// click on the row, and the row's name leaves the button out.
    pub fn button(text: impl Into<String>) -> Self {
        let mut cell = Self::with(text, false, Ink::Plain);
        cell.button = true;
        cell
    }

    /// The same words with a small `icon` button called `name` at the cell's
    /// right end: an action on what the cell holds, such as clearing it. It
    /// shows on the row under the pointer and on the selected row. In an
    /// empty cell the button stands alone and is always visible. The table
    /// keeps its room on every row. A press is reported in
    /// [`TableResponse::pressed`].
    pub fn action(mut self, icon: Icon, name: impl Into<String>) -> Self {
        self.action = Some((icon, name.into()));
        self
    }

    /// The same cell, its control called `name` where its words alone do not
    /// say what it does or to what: an editable cell's, or a button's.
    pub fn named(mut self, name: impl Into<String>) -> Self {
        self.name = Some(name.into());
        self
    }

    /// Neutral words behind a problem's mark.
    pub fn problem(text: impl Into<String>, problem: Problem) -> Self {
        Self::with(text, false, Ink::Problem(problem))
    }

    /// The same words with a problem's mark, in the face they were set in:
    /// a name that is itself the problem, such as an instance that is not
    /// bound. The mark stands at the cell's right end, so the name keeps its
    /// place among the names above and below it; right-set words keep it
    /// before them, where it moves nothing. The cell's hint says what the
    /// problem is, under the pointer and read out with the row.
    pub fn marked(mut self, problem: Problem) -> Self {
        self.ink = Ink::Problem(problem);
        self.says_hint = true;
        self.mark_at_end = true;
        self
    }

    /// The same words behind `outcome`'s mark: how the work the row names
    /// last ended, "6.2 s" behind a neutral tick, "failed" behind the
    /// failure's cross, "not run" behind a faint dash. A pass is never
    /// green, and the words of work not run are faint.
    pub fn outcome(mut self, outcome: crate::widgets::Outcome) -> Self {
        self.ink = Ink::Outcome(outcome);
        self
    }

    /// The same words behind the busy mark: the work the row names is under
    /// way, "running" behind an arc that turns. The arc stands still under
    /// reduced motion.
    pub fn busy(mut self) -> Self {
        self.ink = Ink::Busy;
        self
    }

    /// The same words with `icon` at the cell's right end: a state of what
    /// the row names, such as a read-only library's lock.
    pub fn trailing(mut self, icon: Icon) -> Self {
        self.trailing = Some(icon);
        self
    }

    /// The same words followed by `suffix` in the faint register, after a
    /// middle dot: what the row is besides its name, such as a view's type
    /// where its name does not say it. The row reads it after the words.
    pub fn suffix(mut self, suffix: impl Into<String>) -> Self {
        self.suffix = Some(suffix.into());
        self
    }

    /// The same words with `state` at the cell's right end, dim, behind
    /// `problem`'s mark when it is one: a state the row is in, such as a
    /// view's unsaved edits or a file changed on disk. The cell's own words
    /// give way to it, and the row reads it after them.
    pub fn state(mut self, state: impl Into<String>, problem: Option<Problem>) -> Self {
        self.state = Some((state.into(), problem));
        self
    }

    /// The same words, opened for entry by a click.
    pub fn editable(mut self) -> Self {
        self.editable = true;
        self
    }

    /// The same words, saying `hint` when the pointer rests on them.
    pub fn hint(mut self, hint: impl Into<String>) -> Self {
        self.hint = Some(hint.into());
        self
    }

    /// The same words, sorted by `key`: the value a formatted number stands
    /// for, a status's severity.
    pub fn sort_by(mut self, key: SortKey) -> Self {
        self.sort = Some(key);
        self
    }

    /// The same words, copied as `text`: what the row holds, where the words
    /// say more or less than it.
    pub fn copied_as(mut self, text: impl Into<String>) -> Self {
        self.copied = Some(text.into());
        self
    }

    /// The same words behind `icon`.
    pub fn icon(mut self, icon: Icon) -> Self {
        self.icon = Some(icon);
        self
    }

    /// The same words behind a workbench glyph, such as an analysis
    /// family's: what kind of thing the row names, where a lead icon stands.
    pub fn glyph(mut self, glyph: crate::panels::WorkbenchIcon) -> Self {
        self.glyph = Some(glyph);
        self
    }

    /// The same words behind a mark the page paints where a glyph stands:
    /// what kind of thing the row names when no workbench glyph draws it,
    /// such as a stimulus type's wave. `paint` is given a painter clipped to
    /// the cell, the glyph's square, and the ink a glyph takes in the row.
    pub fn mark(
        mut self,
        paint: impl Fn(&egui::Painter, Rect, egui::Color32) + Send + Sync + 'static,
    ) -> Self {
        self.mark = Some(CellMark(std::sync::Arc::new(paint)));
        self
    }

    /// The same words stepped in `level` levels, as a tree's child is.
    pub fn indent(mut self, level: u8) -> Self {
        self.indent = level;
        self
    }

    /// The same words behind a twist: the row has children, shown while
    /// `open`. A click on the twist, and Left and Right, ask to close or
    /// open it.
    pub fn twist(mut self, open: bool) -> Self {
        self.twist = Twist::Branch(open);
        self
    }

    /// The same words behind a twist's room but no twist: a row without
    /// children whose words line up with its siblings that have them.
    pub fn leaf(mut self) -> Self {
        self.twist = Twist::Leaf;
        self
    }

    /// The same words hung one level in under the row above, which the row
    /// depends on, and joined to it by a thin line: down from under the row
    /// above's lead, then in to this row's. `more` while the next row hangs
    /// from the same row, so the line runs on past this one. The keys and the
    /// selection treat the row as any other.
    pub fn hung(mut self, more: bool) -> Self {
        self.indent = self.indent.saturating_add(1);
        self.hang = Some(more);
        self
    }

    /// The same words behind a check box, ticked while `on`: whether what
    /// the row names takes part, such as an analysis a run includes. A click
    /// on the box, and Space on the selected row, ask to flip it.
    pub fn check(mut self, on: bool) -> Self {
        self.check = Some(on);
        self
    }

    /// The same check box greyed for `reason`, when there is one, which is
    /// its hover. A click on it, and Space on the row, still ask to flip it,
    /// so the refusal also answers where the press is answered.
    pub fn check_refused(mut self, reason: Option<String>) -> Self {
        self.check_refusal = reason;
        self
    }

    /// The same words followed by the document tab's neutral dot: what the
    /// row names has unsaved changes. The dot says nothing is wrong, only
    /// that the saved version differs.
    pub fn unsaved(mut self) -> Self {
        self.unsaved = true;
        self
    }

    /// The same words over `wash`: a heat map's cell, whose colour states
    /// its magnitude. The words keep their ink, so the wash must stay faint
    /// enough to read them on.
    pub fn wash(mut self, wash: egui::Color32) -> Self {
        self.wash = Some(wash);
        self
    }

    /// The same words over a meter: a thin faint track under them across the
    /// room the column gives its words, the same in every row, `used` of it
    /// drawn over the track from its left in `tone`, from nothing at 0 to all
    /// of it at 1. How much of its limit a value uses.
    pub fn meter(mut self, used: f32, tone: Tone) -> Self {
        self.meter = Some((used.clamp(0.0, 1.0), tone));
        self
    }

    /// A progress bar across the cell with `figures` beside it: `done` of
    /// the bar filled from its left, from nothing at 0 to all of it at 1, or,
    /// while the work does not say how far it is, a slow sweep crossing it,
    /// drawn again only while it shows. The figures are the share as a value
    /// and a muted unit ("4" and "%"), or a word ("Stopping"); without them
    /// the bar has the whole cell. Beside a share they keep the room of the
    /// widest, "100%", so the bar holds its length as the share grows.
    /// `words` are what the row reads out, the filter finds, a copy takes and
    /// a sort orders by ("Running, 4%"). A dimmed cell's bar is dimmed: work
    /// being stopped.
    pub fn progress(words: impl Into<String>, done: Option<f32>, figures: Vec<TextRun>) -> Self {
        let mut cell = Self::with(words, false, Ink::Plain);
        cell.runs = figures;
        cell.progress = Some(done.map_or(Progress::Unknown, |done| {
            Progress::Done(done.clamp(0.0, 1.0))
        }));
        cell
    }

    /// The cell drawn by the page in place of its words: `paint` is given a
    /// painter clipped to the cell and the room it may fill. The words say
    /// what the drawing shows, for a reader, a copy and the filter.
    pub fn painted(mut self, paint: impl Fn(&egui::Painter, Rect) + Send + Sync + 'static) -> Self {
        self.painting = Some(CellPainting(std::sync::Arc::new(paint), false));
        self
    }

    /// The cell drawn by the page as a mark that joins its row to the rows
    /// beside it, such as the bracket that pairs rows: as [`Self::painted`],
    /// but drawn over the row's rule, so the mark runs on unbroken from row
    /// to row.
    pub fn painted_across(
        mut self,
        paint: impl Fn(&egui::Painter, Rect) + Send + Sync + 'static,
    ) -> Self {
        self.painting = Some(CellPainting(std::sync::Arc::new(paint), true));
        self
    }

    /// The row's level in a tree and, when it has children, whether they
    /// show.
    fn branch(&self) -> (u8, Option<bool>) {
        (
            self.indent,
            match self.twist {
                Twist::Branch(open) => Some(open),
                Twist::None | Twist::Leaf => None,
            },
        )
    }

    /// What a sort orders this cell by: the key it was given; else a judged
    /// cell's severity; else its words, and nothing for a cell with no value.
    pub fn sort_key(&self) -> SortKey {
        if let Some(key) = &self.sort {
            return key.clone();
        }
        match self.ink {
            Ink::Toned(tone) => SortKey::Status(tone.severity()),
            Ink::Faint => SortKey::Missing,
            _ if self.text.trim().is_empty() => SortKey::Missing,
            _ => SortKey::Text(self.text.clone()),
        }
    }

    /// Whether the cell's words contain `needle`, which is lower case.
    pub fn contains(&self, needle: &str) -> bool {
        self.text.to_lowercase().contains(needle)
    }
}

/// The one cell open for entry: where it is and what has been typed.
pub struct CellEditor<'a> {
    pub row: usize,
    pub column: usize,
    pub text: &'a mut String,
    /// Set on the frame the cell opens: the field takes the keyboard, with
    /// its words selected so the first keystroke replaces them.
    pub focus: bool,
}

/// The one column head open for entry, a column's name typed where it
/// stands: which column, in the page's order, and what has been typed.
pub struct HeadEditor<'a> {
    pub column: usize,
    pub text: &'a mut String,
    /// Set on the frame the head opens: the field takes the keyboard, with
    /// its words selected so the first keystroke replaces them.
    pub focus: bool,
}

/// How an open cell was closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditOutcome {
    /// Enter or Tab: apply what was typed, and carry on to what comes next.
    Commit,
    /// The field let go of the keyboard some other way, most often to a
    /// click elsewhere: apply what was typed, and open nothing after it.
    Left,
    /// Escape: leave the value as it was.
    Cancel,
}

impl EditOutcome {
    /// How a field that let go of the keyboard this frame was closed: by
    /// Escape, by Enter, or some other way, a click elsewhere most often.
    pub(crate) fn of_lost_focus(ui: &Ui) -> Self {
        ui.input(|input| {
            if input.key_pressed(Key::Escape) {
                Self::Cancel
            } else if input.key_pressed(Key::Enter) {
                Self::Commit
            } else {
                Self::Left
            }
        })
    }
}

/// A cell, by its row in the page's own order and, when the reader pointed
/// at one, its column.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CellRef {
    pub row: usize,
    pub column: Option<usize>,
}

/// The reader asked for a row's context menu: the page draws it at
/// `position`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ContextRequest {
    pub cell: CellRef,
    pub position: egui::Pos2,
}

impl TableResponse {
    /// The cell that closed this frame, taken out of `open`, and how. A click
    /// on another cell closes the one open for entry and opens the other in
    /// one frame, so the closed cell is answered with this first, and only
    /// then is the cell [`Self::edit`] names put in `open`.
    pub fn take_closed<T>(&self, open: &mut Option<T>) -> Option<(T, EditOutcome)> {
        let outcome = self.edited?;
        Some((open.take()?, outcome))
    }
}

/// What a table reported back this frame.
#[derive(Debug, Clone, Copy, Default)]
pub struct TableResponse {
    /// The row the reader clicked.
    pub clicked: Option<usize>,
    /// The editable cell the reader opened, by a click, Enter, F2 or Tab, as
    /// (row, column).
    pub edit: Option<(usize, usize)>,
    /// Where the cell [`Self::edit`] opened is drawn, when its row showed
    /// this frame: a page that answers the open with a menu draws the menu
    /// under the cell.
    pub edit_rect: Option<Rect>,
    /// How the open cell was closed this frame, if it was.
    pub edited: Option<EditOutcome>,
    /// Tab (1) or Shift+Tab (-1) closed the open cell, and its row has no
    /// editable cell after it (before it): the row, and the way the reader
    /// moved. A page whose rows are edited as one grid opens the next row's
    /// first (the last row's last) editable cell.
    pub tabbed_past: Option<(usize, isize)>,
    /// The row, and the cell, the reader double-clicked.
    pub double_clicked: Option<CellRef>,
    /// The reader asked for a row's context menu.
    pub context_menu: Option<ContextRequest>,
    /// The selection in the table's state changed this frame.
    pub selection_changed: bool,
    /// The table has the keyboard: a key the page gives a meaning to beyond
    /// the ones reported here is the page's to read.
    pub focused: bool,
    /// The row whose primary action the reader asked for: Enter on a row
    /// with no editable cell, or a double-click.
    pub activate: Option<usize>,
    /// F2 on a row with no editable cell: the page renames what the lead
    /// row names.
    pub rename: Option<usize>,
    /// Delete while the table has the keyboard and a row is selected: the
    /// page deletes what the selected rows name.
    pub delete: bool,
    /// The row a twist click, Left or Right asked to open (true) or close
    /// (false); the page shows or hides its children.
    pub expand: Option<(usize, bool)>,
    /// The row whose check box a click or Space asked to tick (true) or
    /// clear (false); the page changes what the row names.
    pub checked: Option<(usize, bool)>,
    /// The column, in the page's order, of the box [`Self::checked`]
    /// reports: a row may hold a box in several columns.
    pub checked_column: Option<usize>,
    /// The column, in the page's order, whose head box asked to tick (true)
    /// or clear (false) every row; the page changes them all.
    pub checked_all: Option<(usize, bool)>,
    /// The button cell ([`Cell::button`]) the reader pressed, as (row,
    /// column).
    pub pressed: Option<(usize, usize)>,
    /// Left (-1) or Right (1) while the table has the keyboard, when the key
    /// neither opens, closes nor moves within it: a page whose lists stand
    /// side by side, as a column browser's do, moves to the neighbouring one.
    pub across: Option<isize>,
    /// A row dragged out of a table was let go over this row: this row,
    /// and the one dragged.
    pub dropped: Option<(usize, RowDrag)>,
    /// The reader asked for a column head's menu, on a table that offers
    /// them: the column, in the page's order, and where to draw the menu.
    pub head_menu: Option<(usize, egui::Pos2)>,
    /// How the open column head was closed this frame, if it was.
    pub head_edited: Option<EditOutcome>,
    /// Where the row of column heads stands, on a table that has one: a page
    /// puts the control of the section it heads there.
    pub head_rect: Option<Rect>,
}

/// What a table is drawn as, and announced as.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// Rows of cells under heads.
    Grid,
    /// A plain list.
    List,
    /// A list whose rows nest.
    Tree,
}

/// What a copied row carries that no column shows: a head and a value for
/// each, after the page's column `after`.
pub struct CopiedOnly<'a> {
    pub after: usize,
    pub heads: &'a [&'a str],
    /// The values of a row, by its place in the page's order.
    pub words: &'a dyn Fn(usize) -> Vec<String>,
}

/// One table: its columns, its rows, and where it may grow.
pub struct DataTable<'a> {
    id: &'a str,
    /// The columns in the order they show, which is the page's order unless a
    /// narrow table moved its pinned column forward.
    columns: Cow<'a, [Column]>,
    /// The column a narrow table shows directly after the first, in the
    /// page's order.
    pinned: Option<usize>,
    /// The page's column under each shown column, when they differ.
    order: Option<Vec<usize>>,
    rows: usize,
    selected: Option<usize>,
    clickable: bool,
    max_height: f32,
    /// How a table in a panel body is as tall as it is.
    panel: PanelFit,
    editor: Option<CellEditor<'a>>,
    /// What the open cell's field shows faint while it is empty.
    editing_hint: Option<&'a str>,
    /// The open cell's field holds its words as the cell shows them.
    edits_as_read: bool,
    editor_refusal: Option<&'a str>,
    /// The height of the line that says it, under its row's cells.
    refusal_room: f32,
    state: Option<&'a mut TableState>,
    keys: Option<&'a [RowKey]>,
    frozen: usize,
    bands: &'a [Vec<Span>],
    groups: &'a [Group],
    band_words: Option<&'a mut BandWords<'a>>,
    cell_selection: bool,
    multi: bool,
    pastes: bool,
    /// The room before the first column's words that the selection marks
    /// take under a coarse pointer; none elsewhere.
    lead_gutter: f32,
    edge: f32,
    /// The room after the last column's words: the edge inset, or the
    /// scroll bar's reach and its margin for a table whose rows scroll.
    trailing: f32,
    kind: Kind,
    /// Drawn as a panel's rows of facts are: no rule between its rows or
    /// its columns, its words at a fact row's size and its rows at their
    /// height.
    plain_rows: bool,
    /// Drawn as a list a page reads on its own: standard rows under a head
    /// in the section band's grey and height, its words a size up.
    standard: bool,
    /// Drawn as a section of a popover: its head a band darker than the
    /// popover, its words regular weight.
    popover: bool,
    /// A rule stands between the heads, where they are drawn.
    head_rules: bool,
    /// A head wider than its column wraps onto a second line.
    wrap_heads: bool,
    /// This pass's heads stand two lines tall: one of them wraps, or has a
    /// line of its own under its words.
    two_line_heads: bool,
    /// The table takes the keyboard this frame.
    focus: bool,
    /// A row can be dragged out under a fine pointer.
    drags: bool,
    /// A row takes a row dragged onto it.
    drops: bool,
    /// Bring the selected row into view this frame.
    reveal: bool,
    /// Show the rows from the first this frame.
    from_the_top: bool,
    /// The revision of the rows' contents, when the page keeps one.
    revision: Option<u64>,
    /// The page puts the rows in the order its state's sort asks for.
    ordered: bool,
    /// What follows the table draws a rule along its bottom edge.
    ends_on_rule: bool,
    /// The table drawn above this one this frame, whose columns this one
    /// continues.
    continues: Option<&'a str>,
    /// Copy the selected rows this frame, as Ctrl+C does.
    copy: bool,
    /// What a copied row carries that no column shows.
    copied_only: Option<CopiedOnly<'a>>,
    /// A column head answers a press, or a secondary press, with its menu.
    /// The column head open for entry, painted as a field in its place.
    head_editor: Option<HeadEditor<'a>>,
    /// Every row's height, when not the table's line height; group bands
    /// keep the line height.
    row_height: Option<f32>,
    /// Rows taller than the rest, by their place in the page's order.
    tall_rows: &'a [(usize, f32)],
    /// A line under a row about one of its cells: the row, the column, in
    /// the page's order, and the sentence.
    notes: &'a [(usize, usize, String)],
    /// The first group's band and rows stay under the head while the rest
    /// scroll.
    pin_first_group: bool,
    /// A group's facts end where its columns end, not at the table's edge.
    facts_by_columns: bool,
}

/// Draws a group band's words in place of its label: given the group and
/// the room between the fold mark and the band's facts. Returns where the
/// words end, which the band's count follows.
pub type BandWords<'a> = dyn FnMut(&mut Ui, usize, Rect) -> f32 + 'a;

/// Where a table's columns stood the frame it last drew, for a table that
/// continues it.
#[derive(Debug, Clone)]
struct Continued {
    widths: Vec<f32>,
    /// The room after its last column.
    trail: f32,
    frozen: usize,
    scrolls_x: bool,
    offset: f32,
    /// Its group bands carry fold marks, so their labels stand after a
    /// mark's room.
    folds: bool,
}

/// The fitted widths a table measured, under the key of what they were
/// measured from, and the rows it drew last.
#[derive(Debug, Clone)]
struct FitMemory {
    key: u64,
    widths: Vec<f32>,
    drawn: Vec<usize>,
}

/// Where the table built as `DataTable::new(table, ..)` leaves its columns.
fn continued_id(table: &str) -> egui::Id {
    egui::Id::new(("rspice.table.columns", table))
}

/// A row dragged out of a table: the table, by the name it was built with,
/// and the row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RowDrag {
    table: egui::Id,
    pub row: usize,
}

impl RowDrag {
    /// Whether the row came from the table built as `DataTable::new(table, ..)`.
    pub fn is_from(&self, table: &str) -> bool {
        self.table == egui::Id::new(table)
    }
}

/// Where the body is seen from this frame, in screen points: the viewport's
/// left edge and width, and how far the scrolled columns are scrolled.
#[derive(Debug, Clone, Copy)]
struct View {
    left: f32,
    width: f32,
    offset: f32,
}

impl View {
    /// The frozen columns' strip and the scrolled columns' strip over `y`.
    fn regions(&self, geometry: &Columns, y: egui::Rangef) -> (Rect, Rect) {
        let edge = self.left + geometry.freeze_edge().min(self.width);
        (
            Rect::from_x_y_ranges(self.left..=edge, y),
            Rect::from_x_y_ranges(edge..=self.left + self.width, y),
        )
    }

    /// Column `column`'s cell over `y`, and the strip it shows in.
    fn cell(&self, geometry: &Columns, column: usize, y: egui::Rangef) -> (Rect, Rect) {
        let left = self.left + geometry.left_at(column, self.offset);
        let rect = Rect::from_x_y_ranges(left..=left + geometry.width(column), y);
        let (frozen, scrolled) = self.regions(geometry, y);
        (
            rect,
            if column < geometry.frozen() {
                frozen
            } else {
                scrolled
            },
        )
    }
}

/// What the table remembers about its own view between frames, which the page
/// has no reason to keep: where the body was scrolled to and how tall it was,
/// for Page Up and Down and for bringing the selection into view, and the
/// letters typed so far for type-ahead.
#[derive(Debug, Clone, Default)]
struct ViewMemory {
    offset_y: f32,
    height: f32,
    /// The sort changed: bring the selection into view on the next frame.
    reveal: bool,
    typed: TypeAhead,
    /// When the held press that last asked for a menu began, so one press
    /// asks once.
    held_press: Option<f64>,
    /// The table held the keyboard under an open menu or list in the last
    /// pass, so the Escape that closes it hands the keyboard back.
    focused_under_popup: bool,
}

impl ViewMemory {
    fn load(ctx: &egui::Context, id: egui::Id) -> Self {
        ctx.data(|data| data.get_temp::<Self>(id))
            .unwrap_or_default()
    }

    fn store(self, ctx: &egui::Context, id: egui::Id) {
        ctx.data_mut(|data| data.insert_temp(id, self));
    }
}

/// What the keyboard asked of a focused table this frame.
#[derive(Debug, Clone, Default)]
struct Keys {
    step: Option<Step>,
    /// Shift was held with the step: extend the selection to where it lands.
    extend: bool,
    /// Left or right by one cell.
    across: Option<isize>,
    /// Space, left with the input: it flips a checked row, and is a letter
    /// of type-ahead otherwise.
    space: bool,
    enter: bool,
    f2: bool,
    delete: bool,
    /// Ctrl+A in a table that selects several rows.
    all: bool,
    copy: bool,
    menu: bool,
    /// The letters typed this frame, for type-ahead.
    typed: String,
}

impl Keys {
    /// Read and take the keys a focused table answers; Shift with a step and
    /// Ctrl+A only when it selects several rows.
    fn read(ui: &Ui, multi: bool) -> Self {
        // Read before the input is held: it asks the context's memory.
        let menu_key = crate::input::menu_key_pressed(ui.ctx());
        let delete = crate::input::take_delete_key(ui.ctx());
        ui.input_mut(|input| {
            let mut step = None;
            let mut extend = false;
            for (key, to) in [
                (Key::ArrowUp, Step::Up),
                (Key::ArrowDown, Step::Down),
                (Key::PageUp, Step::PageUp),
                (Key::PageDown, Step::PageDown),
                (Key::Home, Step::Home),
                (Key::End, Step::End),
            ] {
                // Shift first: a key taken without modifiers is taken with
                // Shift held too.
                if multi && input.consume_key(Modifiers::SHIFT, key) {
                    step = step.or(Some(to));
                    extend = true;
                }
                if input.consume_key(Modifiers::NONE, key) {
                    step = step.or(Some(to));
                }
            }
            let mut take = |key| input.consume_key(Modifiers::NONE, key);
            let left = take(Key::ArrowLeft);
            let right = take(Key::ArrowRight);
            let across = match (left, right) {
                (true, false) => Some(-1),
                (false, true) => Some(1),
                _ => None,
            };
            let enter = take(Key::Enter);
            let f2 = take(Key::F2);
            let space = input.modifiers.is_none() && input.key_pressed(Key::Space);
            let all = input.consume_key(Modifiers::COMMAND, Key::A) && multi;
            let menu = input.consume_key(Modifiers::SHIFT, Key::F10) || menu_key;
            let typed = input
                .events
                .iter()
                .filter_map(|event| match event {
                    egui::Event::Text(text) => Some(text.as_str()),
                    _ => None,
                })
                .collect::<String>();
            input
                .events
                .retain(|event| !matches!(event, egui::Event::Text(_)));
            let copy_event = input
                .events
                .iter()
                .any(|event| matches!(event, egui::Event::Copy));
            input
                .events
                .retain(|event| !matches!(event, egui::Event::Copy));
            let copy_key = input.consume_key(Modifiers::COMMAND, Key::C);
            Self {
                step,
                extend,
                across,
                space,
                enter,
                f2,
                delete,
                all,
                copy: copy_event || copy_key,
                menu,
                typed,
            }
        })
    }
}

/// Whether a popup was open in the last pass, a menu or a drop-down list,
/// other than the one `ui` is drawn in: one opened over the table, from it
/// or from anything else.
fn popup_open_over(ui: &Ui) -> bool {
    let own = ui.layer_id().id;
    ui.ctx().viewport(|viewport| {
        viewport
            .prev_pass
            .layers
            .values()
            .any(|layer| layer.open_popups.iter().any(|popup| *popup != own))
    })
}

/// The rows of a table with every row's cells read: a sort and a filter look
/// at all of them. Rows are read on first use otherwise, so a table that only
/// shows its rows reads only the rows in view.
struct Rows<'f, 'c> {
    /// The rows this frame read, by index: only the ones it needed, so a
    /// table of a million rows costs what its viewport shows.
    read: std::collections::HashMap<usize, Cow<'c, [Cell]>>,
    rows: usize,
    row_at: &'f mut dyn FnMut(usize) -> Cow<'c, [Cell]>,
}

impl<'f, 'c> Rows<'f, 'c> {
    fn new(rows: usize, row_at: &'f mut dyn FnMut(usize) -> Cow<'c, [Cell]>) -> Self {
        Self {
            read: std::collections::HashMap::new(),
            rows,
            row_at,
        }
    }

    fn get(&mut self, row: usize) -> &[Cell] {
        if row >= self.rows {
            return &[];
        }
        let row_at = &mut self.row_at;
        self.read.entry(row).or_insert_with(|| row_at(row))
    }

    /// The cells a frame already read for `row`, without reading it.
    fn known(&self, row: usize) -> Option<&[Cell]> {
        self.read.get(&row).map(|cells| &**cells)
    }
}

/// The lines a table shows and the rows among them, in the order shown, kept
/// under the key of what they were arranged from.
struct Arrangement {
    key: u64,
    lines: Vec<Line>,
    shown: Vec<usize>,
}

/// How tall a table's lines are: a group's band, a row, and the rows taller
/// than the rest.
#[derive(Debug, Clone, Copy)]
struct LineHeightsOf<'h> {
    band: f32,
    row: f32,
    tall: &'h [(usize, f32)],
}

/// Where each of a run of lines stands from the first's top: every line at
/// one height, or each line's own top where heights differ.
struct LineTops {
    count: usize,
    uniform: f32,
    /// One more than there are lines, the last the run's bottom; empty when
    /// every line is `uniform` tall.
    tops: Vec<f32>,
}

impl LineTops {
    fn new(lines: &[Line], heights: LineHeightsOf<'_>) -> Self {
        let height = |line: &Line| match *line {
            Line::Group { .. } => heights.band,
            Line::Row(row) => heights
                .tall
                .iter()
                .find(|(tall, _)| *tall == row)
                .map_or(heights.row, |(_, height)| *height),
        };
        let uniform = (heights.band - heights.row).abs() < f32::EPSILON
            || !lines.iter().any(|line| matches!(line, Line::Group { .. }));
        if uniform && heights.tall.is_empty() {
            return Self {
                count: lines.len(),
                uniform: heights.row,
                tops: Vec::new(),
            };
        }
        let mut tops = Vec::with_capacity(lines.len() + 1);
        let mut top = 0.0;
        tops.push(top);
        for line in lines {
            top += height(line);
            tops.push(top);
        }
        Self {
            count: lines.len(),
            uniform: heights.row,
            tops,
        }
    }

    /// Line `line`'s top; the run's bottom for one past the last.
    fn top(&self, line: usize) -> f32 {
        let line = line.min(self.count);
        if self.tops.is_empty() {
            line as f32 * self.uniform
        } else {
            self.tops[line]
        }
    }

    fn height(&self, line: usize) -> f32 {
        self.top(line + 1) - self.top(line)
    }

    fn total(&self) -> f32 {
        self.top(self.count)
    }

    /// The line at `y`, or the last when `y` is past them all.
    fn at(&self, y: f32) -> usize {
        let line = if self.tops.is_empty() {
            (y.max(0.0) / self.uniform.max(1.0)).floor() as usize
        } else {
            self.tops.partition_point(|top| *top <= y).saturating_sub(1)
        };
        line.min(self.count)
    }

    /// How many lines start above `y`: the end of the run a view down to
    /// `y` shows.
    fn end(&self, y: f32) -> usize {
        if self.tops.is_empty() {
            ((y.max(0.0) / self.uniform.max(1.0)).ceil() as usize).min(self.count)
        } else {
            self.tops[..self.count].partition_point(|top| *top < y)
        }
    }
}

/// What an arrangement was made from: the row count, the groups and which
/// are folded, the filter, the sort and the rows' revision.
fn arrangement_key(
    rows: usize,
    groups: &[Group],
    folded: &BTreeSet<String>,
    filter: Option<&str>,
    sort: Option<Sort>,
    revision: Option<u64>,
) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    rows.hash(&mut hasher);
    for group in groups {
        group.label.hash(&mut hasher);
        group.first_row.hash(&mut hasher);
    }
    folded.hash(&mut hasher);
    filter.hash(&mut hasher);
    sort.map(|sort| (sort.column, sort.direction == SortDirection::Ascending))
        .hash(&mut hasher);
    revision.hash(&mut hasher);
    hasher.finish()
}

impl<'a> DataTable<'a> {
    pub fn new(id: &'a str, columns: &'a [Column], rows: usize) -> Self {
        Self {
            id,
            columns: Cow::Borrowed(columns),
            pinned: None,
            order: None,
            rows,
            selected: None,
            clickable: false,
            max_height: f32::INFINITY,
            panel: PanelFit::Free,
            editor: None,
            editing_hint: None,
            edits_as_read: false,
            editor_refusal: None,
            refusal_room: 0.0,
            state: None,
            keys: None,
            frozen: 0,
            bands: &[],
            groups: &[],
            band_words: None,
            cell_selection: false,
            multi: false,
            pastes: false,
            lead_gutter: 0.0,
            edge: TABLE_EDGE_INSET,
            trailing: TABLE_EDGE_INSET,
            kind: Kind::Grid,
            plain_rows: false,
            standard: false,
            popover: false,
            head_rules: true,
            wrap_heads: false,
            two_line_heads: false,
            copied_only: None,
            focus: false,
            drags: false,
            drops: false,
            reveal: false,
            from_the_top: false,
            revision: None,
            ordered: false,
            ends_on_rule: false,
            continues: None,
            copy: false,
            head_editor: None,
            row_height: None,
            tall_rows: &[],
            notes: &[],
            pin_first_group: false,
            facts_by_columns: false,
        }
    }

    /// Rows `height` tall, for rows that carry a small plot: the group
    /// bands keep the table's own line height.
    pub fn row_height(mut self, height: f32) -> Self {
        self.row_height = Some(height);
        self
    }

    /// Some rows taller than the rest: each `(row, height)`, by the row's
    /// place in the page's order.
    pub fn tall_rows(mut self, rows: &'a [(usize, f32)]) -> Self {
        self.tall_rows = rows;
        self
    }

    /// A note in each of these rows about one of its cells, `(row, column,
    /// sentence)` by the page's order, on the row's own line: the cell's
    /// words ringed in the error's colour, then the problem mark and the
    /// sentence after them, to the cell's right edge where a column follows
    /// it and to the table's right edge from the last column. A sentence
    /// that does not fit is cut, and its hover says it whole; the note is
    /// read out whole as an error. The row keeps its height.
    pub fn row_notes(mut self, notes: &'a [(usize, usize, String)]) -> Self {
        self.notes = notes;
        self
    }

    /// Where the rows a pinned first group holds end: none when no group is
    /// pinned.
    fn pinned_rows_end(&self) -> usize {
        match self.groups {
            [first, ..] if self.pin_first_group && first.first_row == 0 => self
                .groups
                .get(1)
                .map_or(self.rows, |next| next.first_row.min(self.rows)),
            _ => 0,
        }
    }

    /// The first group's band and its rows stay under the head while the
    /// rest scroll, as a spreadsheet's frozen rows do: a block of facts
    /// about the columns, read beside whichever rows are in view. Its rows
    /// keep the page's order; a sort orders the rows that scroll.
    pub fn pin_first_group(mut self) -> Self {
        self.pin_first_group = true;
        self
    }

    /// The column head open for entry, painted as a field in its place; how
    /// it closed is [`TableResponse::head_edited`].
    pub fn editing_head(mut self, editor: Option<HeadEditor<'a>>) -> Self {
        self.head_editor = editor;
        self
    }

    /// The same table continued under `first`, a table drawn above it this
    /// frame with the same columns: no head of its own, and its columns
    /// stand where `first`'s stand, at the widths `first` gave them, the
    /// reader's sizing included, and scrolled sideways with it. Its group
    /// bands' labels stand where `first`'s do, after a fold mark's room
    /// where `first`'s bands fold, though its own may not. Two blocks of
    /// rows read as one table: a corner table's axes, then its points.
    pub fn continues(mut self, first: &'a str) -> Self {
        self.continues = Some(first);
        self
    }

    /// Start the first column's words and end the last column's `inset` from
    /// the table's sides, where the rows over it keep one of their own, as a
    /// form's fields do. The page adds `inset - CELL_PAD` to the outer
    /// columns' widths.
    pub fn edge_inset(mut self, inset: f32) -> Self {
        self.edge = inset;
        self.trailing = inset;
        self
    }

    /// The table ends on a rule of what follows it, as a dialog's body ends
    /// on its footer's: a row whose bottom meets the body's bottom edge
    /// leaves its own rule off, so the two do not stand as one line twice as
    /// thick.
    pub fn ends_on_rule(mut self) -> Self {
        self.ends_on_rule = true;
        self
    }

    /// The cell open for entry, painted as a field in its place.
    pub fn editing(mut self, editor: Option<CellEditor<'a>>) -> Self {
        self.editor = editor;
        self
    }

    /// The open cell's field holds its words in the face, at the size and in
    /// the place the cell shows them, for names that are words. Without it
    /// the field is in mono, as values are typed.
    pub fn edits_as_read(mut self) -> Self {
        self.edits_as_read = true;
        self
    }

    /// What the open cell's field shows faint while it is empty: the value
    /// the cell takes when nothing is typed, such as an inherited one.
    pub fn editing_hint(mut self, hint: &'a str) -> Self {
        self.editing_hint = Some(hint).filter(|hint| !hint.is_empty());
        self
    }

    /// Why the text in the open cell was refused, when it was: the field
    /// stays open with the text, ringed in the error's colour, and the
    /// problem mark and the sentence stand under the row's cells, in a line
    /// as wide as the table, which the row grows by. A sentence longer than
    /// the line wraps under itself, so all of it is read. The page passes it
    /// only while the text is the one refused.
    pub fn editor_refusal(mut self, refusal: Option<&'a str>) -> Self {
        self.editor_refusal = refusal.filter(|refusal| !refusal.is_empty());
        self
    }

    /// The tallest the table may be, head included; its rows scroll inside.
    pub fn max_height(mut self, max_height: f32) -> Self {
        self.max_height = max_height;
        self
    }

    /// The page's memory of this table: its selection, sort, filter, folded
    /// groups and sideways scroll. Rows answer a click, and the table takes
    /// the keyboard.
    pub fn state(mut self, state: &'a mut TableState) -> Self {
        self.state = Some(state);
        self.clickable = true;
        self
    }

    /// Each row's key, in the page's row order, so the selection finds its
    /// row again when the rows change.
    pub fn keys(mut self, keys: &'a [RowKey]) -> Self {
        self.keys = Some(keys);
        self
    }

    /// The first `columns` stay put while the rest scroll sideways.
    pub fn freeze(mut self, columns: usize) -> Self {
        self.frozen = columns;
        self
    }

    /// On a narrow table, column `column` shows directly after the first
    /// column and stays put with it while the rest scroll, so the reader
    /// reads what matters most about a row without scrolling sideways. A
    /// table with bands keeps its order: its spans name runs of columns.
    pub fn pin_when_narrow(mut self, column: usize) -> Self {
        self.pinned = Some(column);
        self
    }

    /// Band rows over the head, top first, each a list of spans.
    pub fn bands(mut self, bands: &'a [Vec<Span>]) -> Self {
        self.bands = bands;
        self
    }

    /// Group heads between the rows, in row order.
    pub fn groups(mut self, groups: &'a [Group]) -> Self {
        self.groups = groups;
        self
    }

    /// Each group's facts end where the columns end, over the last of them,
    /// and run on past it only as far as they need to clear the group's
    /// words: a table whose columns fit their values, leaving the rest of
    /// its width empty, keeps what a band says of its rows beside them.
    pub fn facts_by_columns(mut self) -> Self {
        self.facts_by_columns = true;
        self
    }

    /// Bands whose words the page draws, for what a group is of that is
    /// edited where it stands, such as the bias a curve was taken at. The
    /// group's label still names it to a screen reader.
    pub fn band_words(mut self, words: &'a mut BandWords<'a>) -> Self {
        self.band_words = Some(words);
        self
    }

    /// A click, and Left and Right, select a cell within the selected row.
    pub fn cell_selection(mut self) -> Self {
        self.cell_selection = true;
        self
    }

    /// The reader may select several rows, as in a file list: Ctrl+click
    /// toggles a row, Shift+click and Shift with the arrow keys extend from
    /// the anchor, Ctrl+A selects every row shown. A context press on a
    /// selected row keeps the selection, so its menu acts on all of them.
    pub fn multi_select(mut self) -> Self {
        self.multi = true;
        self
    }

    /// The caller pastes into the table while it holds the keyboard, so the
    /// key that pastes is the table's own then, as Copy is.
    #[must_use]
    pub fn takes_paste(mut self, pastes: bool) -> Self {
        self.pastes = pastes;
        self
    }

    /// Draw as a plain list: no heads and no bands, each row as tall as a
    /// list row under the live metrics, announced as a list's options.
    pub fn list(mut self) -> Self {
        self.kind = Kind::List;
        self
    }

    /// Draw as a tree: a list whose rows announce as a tree's items, with
    /// their level and, for a row with a twist, whether it is open.
    pub fn tree(mut self) -> Self {
        self.kind = Kind::Tree;
        self
    }

    /// Draw a list's or a tree's rows as a panel's fact rows read: no rule
    /// under a row or between the columns, which no heads name, and the
    /// words at a fact row's size and each row at its height, so the rows
    /// read on from the facts around them. Size its columns with
    /// [`fitted_plain_width`].
    pub fn plain_rows(mut self) -> Self {
        self.plain_rows = true;
        self
    }

    /// Draw a grid's rows at the standard row height ([`LineHeights::standard`])
    /// under a head as tall as a form's section band and in its grey: a list a
    /// page reads on its own, beside a form, rather than a dense results grid.
    /// Its words are a size up, so size its columns with
    /// [`fitted_standard_width`]. It draws no frozen edge
    /// ([`DataTable::freeze`]), the head's rule standing where its frozen
    /// columns end.
    /// Dense grids keep their height: this is an option, not the default.
    pub fn standard_rows(mut self) -> Self {
        self.standard = true;
        self
    }

    /// Draw the table as one section of a popover that stacks several, as
    /// the run chip's does: its head a band in the panel's tone, a step
    /// darker than the popover's own fill, its words at regular weight, so
    /// the sections' heads read as heads and not as titles.
    pub fn in_popover(mut self) -> Self {
        self.popover = true;
        self
    }

    /// Let a head wider than its column wrap onto a second line at its
    /// spaces. When one does, every head stands two lines tall, so the row
    /// keeps one height; a head too long for two lines is cut short and
    /// names itself in full on hover. [`fitted_wrapping_width`] sizes a
    /// column for it: to its values and its head's longest word.
    pub fn wrap_heads(mut self) -> Self {
        self.wrap_heads = true;
        self
    }

    /// Draw no rule between the heads: a narrow panel's list, whose columns
    /// are not resized, reads its head as one band, ruled above and below.
    pub fn without_head_rules(mut self) -> Self {
        self.head_rules = false;
        self
    }

    /// Copy the selected rows this frame under their heads, as Ctrl+C does:
    /// a row menu's Copy, whose choice the page learns after the table is
    /// drawn and so asks for the frame after. Only a table with state has a
    /// selection to copy.
    pub fn copy_selection(mut self, now: bool) -> Self {
        self.copy = now;
        self
    }

    /// A copied row carries `only` too: what the page says of the row beside
    /// the table rather than in a column of it.
    pub fn copied_only(mut self, only: CopiedOnly<'a>) -> Self {
        self.copied_only = Some(only);
        self
    }

    /// Take the keyboard this frame, as a column browser's list does when
    /// the reader moves into it from its neighbour. Only a table with state
    /// holds the keyboard.
    pub fn focus(mut self, take: bool) -> Self {
        self.focus = take;
        self
    }

    /// A row pressed and moved under a fine pointer is dragged out, a chip
    /// with its name following the pointer, for another table that takes
    /// drops to receive. A finger's press keeps its long-press menu.
    pub fn drag_rows(mut self) -> Self {
        self.drags = true;
        self
    }

    /// A row takes a row dragged onto it: it is outlined while one is held
    /// over it, and the release is reported as [`TableResponse::dropped`].
    pub fn drops(mut self) -> Self {
        self.drops = true;
        self
    }

    /// Bring the selected row into view this frame, as a keyboard move does:
    /// for a page that chose the row itself, or that changed which rows the
    /// table shows or how tall it is.
    pub fn reveal_selection(mut self, reveal: bool) -> Self {
        self.reveal = reveal;
        self
    }

    /// Show the rows from the first this frame: for a page whose rows just
    /// became the answer to another question, best first.
    pub fn from_the_top(mut self, top: bool) -> Self {
        self.from_the_top = top;
        self
    }

    /// The revision of the rows' contents, which the page moves whenever a
    /// row's words change. A sorted or filtered table reads every row once
    /// per revision, sort and filter rather than on every frame, so a table
    /// of a run's events costs only its viewport while the reader looks at
    /// it. A page that gives none is read again each frame it is sorted.
    pub fn revision(mut self, revision: impl Into<u64>) -> Self {
        self.revision = Some(revision.into());
        self
    }

    /// The page puts its rows in the order the state's sort asks for: the
    /// heads show the sort and a press on one changes it, and the rows are
    /// drawn as they are given. For rows a sort of the whole table would
    /// part, such as a line and the lines it unfolds to, and for a table too
    /// long to read every row of.
    pub fn ordered(mut self) -> Self {
        self.ordered = true;
        self
    }

    pub fn show(self, ui: &mut Ui, mut row_at: impl FnMut(usize) -> Vec<Cell>) -> TableResponse {
        self.show_rows(ui, move |row| Cow::Owned(row_at(row)))
    }

    /// Show rows whose cells the page keeps, as they stand: for rows of
    /// several hundred columns, which take longer to make than a frame.
    pub fn show_kept(
        self,
        ui: &mut Ui,
        mut row_at: impl FnMut(usize) -> &'a [Cell],
    ) -> TableResponse {
        self.show_rows(ui, move |row| Cow::Borrowed(row_at(row)))
    }

    fn show_rows(
        mut self,
        ui: &mut Ui,
        mut row_at: impl FnMut(usize) -> Cow<'a, [Cell]>,
    ) -> TableResponse {
        // A table on a panel body's inset runs to the panel's edges, as the
        // body's bands do: its edge inset is the panel's, so its first and
        // last columns' words stand where the rows around it stand theirs.
        // It rules its own edges, so it sits flush under the section header
        // above it and the next header sits flush under it.
        let given = ui.available_rect_before_wrap();
        let bled = crate::panels::panel_bleed(ui, given);
        if bled != given {
            let mut edge = ui.new_child(egui::UiBuilder::new().max_rect(bled).layout(*ui.layout()));
            let scrolls = ui
                .stack()
                .iter()
                .any(|node| node.kind() == Some(egui::UiKind::ScrollArea));
            self.panel = if scrolls {
                PanelFit::EveryRow
            } else {
                PanelFit::WholeRows
            };
            let response = self.show_rows(&mut edge, row_at);
            let height = edge.min_rect().height();
            ui.advance_cursor_after_rect(Rect::from_min_size(
                given.left_top(),
                vec2(given.width(), height),
            ));
            crate::panels::end_flush_band(ui);
            return response;
        }
        let t = Tokens::get(ui.ctx());
        let LineHeights {
            head: head_h,
            row: row_h,
            band: band_h,
        } = if self.kind == Kind::Grid && self.standard {
            let standard = LineHeights::standard(&t);
            LineHeights {
                head: crate::panels::grid_row(ui).unwrap_or(standard.head),
                ..standard
            }
        } else if self.kind == Kind::Grid {
            LineHeights::grid(&t)
        } else {
            self.bands = &[];
            LineHeights::list(&t)
        };
        // A table that continues another has no head of its own.
        let head_h = if self.continues.is_some() {
            self.bands = &[];
            0.0
        } else {
            head_h
        };
        // Plain rows stand among a panel's fact rows, as tall as they are.
        let row_h = if self.plain_rows {
            crate::panels::property_row_height(ui)
        } else {
            row_h
        };
        let mut editor = self.editor.take();
        let mut head_editor = self.head_editor.take();
        let mut band_words = self.band_words.take();
        let mut state = self.state.take();
        let mut response = TableResponse::default();
        if let (Some(state), Some(keys)) = (state.as_deref_mut(), self.keys) {
            state.follow_keys(keys);
        }

        // A narrow table moves its pinned column beside the first. Everything
        // below works in the shown order; the page's memory and the response
        // speak the page's, so they are turned on the way in and back on the
        // way out.
        let visible = ui.available_rect_before_wrap().intersect(ui.clip_rect());
        let available = visible.width().max(1.0);
        let narrow = available <= NARROW_W;
        self.order = self
            .pinned
            .filter(|_| narrow && self.bands.is_empty())
            .and_then(|pinned| pinned_order(self.columns.len(), pinned));
        if let Some(order) = self.order.clone() {
            self.columns = Cow::Owned(
                order
                    .iter()
                    .map(|column| self.columns[*column].clone())
                    .collect(),
            );
            let shown = |column: usize| order.iter().position(|page| *page == column);
            if let Some(state) = state.as_deref_mut() {
                state.remap_columns(shown);
            }
            if let Some(editor) = editor.as_mut() {
                editor.column = shown(editor.column).unwrap_or(editor.column);
            }
        }
        // A finger selects several rows by a mark before each, in a square
        // as tall as its row: the first column grows by the mark's room, so
        // its words keep theirs.
        if self.multi && state.is_some() && t.touch && !self.columns.is_empty() {
            self.lead_gutter = row_h;
            self.columns.to_mut()[0].width += self.lead_gutter - self.edge;
        }
        let order = self.order.clone();
        let mut shown_row = move |row: usize| {
            let cells = row_at(row);
            match &order {
                Some(order) => Cow::Owned(in_order(cells.into_owned(), order)),
                None => cells,
            }
        };
        let mut rows = Rows::new(self.rows, &mut shown_row);
        // Each flexible column of a grid but the reading one grows to its
        // fitted width and no further. A list or a tree is its pane's one
        // column of names, which pushes nothing aside, so it keeps the pane's
        // width; a table that continues another stands on its columns.
        let fit_memory = if self.kind == Kind::Grid && self.continues.is_none() {
            let view = ui.clip_rect().height().min(self.max_height);
            let first_view = (view / row_h.max(1.0)).ceil() as usize + 1;
            let memory = self.fits(ui, &mut rows, first_view);
            let columns = self.columns.to_mut();
            for (column, fit) in columns.iter_mut().zip(&memory.widths) {
                column.fit = (column.flex > 0.0 && !column.reading).then_some(*fit);
            }
            Some(memory)
        } else {
            None
        };
        // A column the reader sized keeps that width, whatever share of the
        // spare it was given: the flexible columns left share what is over.
        if let Some(state) = state.as_deref()
            && !state.widths.is_empty()
        {
            let sized = (0..self.columns.len())
                .filter_map(|shown| Some((shown, *state.widths.get(&self.page_column(shown))?)))
                .collect::<Vec<_>>();
            let columns = self.columns.to_mut();
            for (shown, width) in sized {
                columns[shown].width = width.max(MIN_COLUMN_W);
                columns[shown].flex = 0.0;
            }
        }
        // A table whose rows scroll keeps its last column's words clear of
        // the bar that floats over its right edge, at the bar's widest and
        // its margin, whether or not it shows: a value never moves as rows
        // come and go, and the bar never covers one. Where the columns leave
        // that much room after the last of them the bar floats over it.
        // Otherwise the last column grows by the bar's room, so its words
        // keep theirs, and a table that fitted its width still does: the
        // widest flexible column gives the room back, or, with none, the
        // room the columns left. A table in a pane that scrolls shows every
        // row and its words keep the pane's inset.
        if self.panel != PanelFit::EveryRow && !self.columns.is_empty() {
            let wanted = (scroll_room(ui) + TABLE_EDGE_INSET - self.edge).max(0.0);
            let (_, trail) = column_widths(&self.columns, available);
            let columns = self.columns.to_mut();
            let least = columns.iter().map(|column| column.width).sum::<f32>();
            let fitted = least <= available + 0.5;
            let flexible = columns.iter().any(|column| column.flex > 0.0);
            let grant = if trail + 0.5 >= wanted {
                0.0
            } else if fitted && !flexible {
                wanted.min((available - least).max(0.0))
            } else {
                wanted
            };
            self.trailing = self.edge + grant;
            if let Some(last) = columns.last_mut() {
                last.width += grant;
                last.fit = last.fit.map(|fit| fit + grant);
            }
            if fitted
                && least + grant > available + 0.5
                && let Some(widest) = columns
                    .iter_mut()
                    .filter(|column| column.flex > 0.0)
                    .max_by(|left, right| left.width.total_cmp(&right.width))
            {
                widest.width = (widest.width - grant).max(MIN_COLUMN_W);
            }
        }
        // Heads that wrap stand a line taller when one of them needs the
        // second line, and heads with a line under their words always do.
        self.two_line_heads = head_h > 0.0
            && (self.columns.iter().any(|column| column.under.is_some())
                || (self.wrap_heads && self.a_head_wraps(ui, available)));
        let head_h = if self.two_line_heads {
            head_h + head_line_height(ui)
        } else {
            head_h
        };

        // Which rows show, in what order. The order is kept between frames
        // under what it was made from, so reading every row to sort or filter
        // it happens when the rows, the sort or the filter change, never on
        // a frame that changes none of them.
        let filter = state
            .as_deref()
            .map(|state| state.filter.trim().to_lowercase())
            .filter(|filter| !filter.is_empty());
        let sort = state
            .as_deref()
            .and_then(|state| state.sort)
            .filter(|sort| {
                self.columns
                    .get(sort.column)
                    .is_some_and(|column| column.sortable)
            });
        let no_folds = BTreeSet::new();
        let folded = state.as_deref().map_or(&no_folds, |state| &state.folded);
        // What the heads show, and what the table itself orders its rows by.
        let shown_sort = sort;
        let sort = sort.filter(|_| !self.ordered);
        let reads_cells = filter.is_some() || sort.is_some();
        let arrangement_key = (!reads_cells || self.revision.is_some()).then(|| {
            arrangement_key(
                self.rows,
                self.groups,
                folded,
                filter.as_deref(),
                sort,
                self.revision,
            )
        });
        let arrangement_id = ui.id().with((self.id, "arrangement"));
        let kept = arrangement_key.and_then(|key| {
            ui.ctx()
                .data(|data| data.get_temp::<std::sync::Arc<Arrangement>>(arrangement_id))
                .filter(|kept| kept.key == key)
        });
        let arrangement = match kept {
            Some(kept) => kept,
            None => {
                if reads_cells {
                    for row in 0..self.rows {
                        let _ = rows.get(row);
                    }
                }
                let sort_keys = sort.map(|sort| {
                    let keys = (0..self.rows)
                        .map(|row| {
                            rows.known(row)
                                .and_then(|cells| cells.get(sort.column))
                                .map_or(SortKey::Missing, Cell::sort_key)
                        })
                        .collect::<Vec<_>>();
                    (keys, sort.direction)
                });
                // Pinned rows keep the page's order.
                let pinned_end = self.pinned_rows_end();
                let order = sort_keys.as_ref().map(|(keys, direction)| {
                    move |left: usize, right: usize| {
                        if left < pinned_end && right < pinned_end {
                            Ordering::Equal
                        } else {
                            keys[left].order(&keys[right], *direction)
                        }
                    }
                });
                let lines = arrange(
                    self.rows,
                    self.groups,
                    folded,
                    |row| {
                        filter.as_deref().is_none_or(|needle| {
                            rows.known(row)
                                .is_some_and(|cells| cells.iter().any(|cell| cell.contains(needle)))
                        })
                    },
                    order
                        .as_ref()
                        .map(|order| order as &dyn Fn(usize, usize) -> Ordering),
                );
                let shown = lines
                    .iter()
                    .filter_map(|line| match line {
                        Line::Row(row) => Some(*row),
                        Line::Group { .. } => None,
                    })
                    .collect::<Vec<_>>();
                let made = std::sync::Arc::new(Arrangement {
                    key: arrangement_key.unwrap_or_default(),
                    lines,
                    shown,
                });
                if arrangement_key.is_some() {
                    ui.ctx()
                        .data_mut(|data| data.insert_temp(arrangement_id, made.clone()));
                }
                made
            }
        };
        // The first group's lines stay under the head; the rest scroll.
        let pinned = if self.pinned_rows_end() > 0
            && matches!(
                arrangement.lines.first(),
                Some(Line::Group { group: 0, .. })
            ) {
            1 + arrangement.lines[1..]
                .iter()
                .take_while(|line| matches!(line, Line::Row(_)))
                .count()
        } else {
            0
        };
        let (pinned_lines, lines) = arrangement.lines.split_at(pinned);
        let shown = &arrangement.shown;
        // A band is a line tall; a row, the page's height for its rows.
        let band_line_h = row_h;
        let row_h = self.row_height.unwrap_or(row_h);
        // The row of a refused cell has the line that says why under its
        // cells.
        let mut tall = std::borrow::Cow::Borrowed(self.tall_rows);
        if let (Some(open), Some(reason)) = (&editor, self.editor_refusal) {
            let words = self.refusal_words(ui, 0.0, available.max(1.0));
            self.refusal_room =
                crate::widgets::form::RefusalLine::new(ui, words.span(), reason).height();
            let own = tall
                .iter()
                .find(|(row, _)| *row == open.row)
                .map_or(row_h, |(_, height)| *height);
            tall.to_mut().insert(0, (open.row, own + self.refusal_room));
        }
        let heights = LineHeightsOf {
            band: band_line_h,
            row: row_h,
            tall: &tall,
        };
        let pinned_tops = LineTops::new(pinned_lines, heights);
        let tops = LineTops::new(lines, heights);

        // Where the columns go. The upright bar floats over the last column's
        // trailing room, which holds no words, so the columns keep their width
        // whether it shows or not.
        let viewport_w = available.max(1.0);
        let least: f32 = self.columns.iter().map(|column| column.width).sum();
        let scrolls_x = least > viewport_w + 0.5;
        // A narrow table holds the first column only, and the pinned one
        // beside it: a wider freeze leaves the values a sliver, or none.
        let frozen = if narrow {
            self.frozen.min(1) + usize::from(self.order.is_some())
        } else {
            self.frozen
        };
        let continued = self
            .continues
            .and_then(|first| {
                ui.ctx()
                    .data(|data| data.get_temp::<std::sync::Arc<Continued>>(continued_id(first)))
            })
            .filter(|first| first.widths.len() == self.columns.len());
        let (geometry, scrolls_x) = match &continued {
            Some(first) => (
                Columns::new(first.widths.clone(), first.frozen, viewport_w).trail(first.trail),
                first.scrolls_x,
            ),
            None => {
                let (widths, trail) = column_widths(&self.columns, viewport_w.max(least));
                (
                    Columns::new(widths, frozen, viewport_w).trail(trail),
                    scrolls_x,
                )
            }
        };

        // And the lines.
        let bands_h = band_h * self.bands.len() as f32;
        let pinned_h = pinned_tops.total();
        let mut body_max = (self.max_height - bands_h - head_h - pinned_h).max(row_h);
        // The level bar floats over the foot of the rows, so where there is one
        // they end clear of it and it covers none of them.
        let bar_h = if scrolls_x {
            theme::scroll_thumb_room(ui)
        } else {
            0.0
        };
        let lines_h = tops.total() + bar_h;
        // A table in a pane that scrolls shows every row. One in a panel
        // body that does not is as tall as its rows when they fit in what
        // the page gave it and the panel leaves it; when they do not, it
        // shows whole rows, at least the fewest a reader scrolls, so its
        // last row ends on its edge, where the next section's rule meets it.
        let panel_body_h = match self.panel {
            PanelFit::Free => None,
            PanelFit::EveryRow => {
                body_max = lines_h.max(row_h);
                Some(lines_h)
            }
            PanelFit::WholeRows => {
                let room = (ui.available_height() - bands_h - head_h - pinned_h)
                    .max(LEAST_SCROLLED_ROWS * row_h)
                    .min(body_max);
                if lines_h > room + 0.5 {
                    body_max = (room / row_h).floor().max(1.0) * row_h;
                    Some(body_max)
                } else {
                    Some(lines_h)
                }
            }
        };

        // The keyboard, before anything is painted, so a move shows at once.
        let table_id = ui.id().with((self.id, "table"));
        let mut memory = ViewMemory::load(ui.ctx(), table_id);
        let mut scroll_x = state.as_deref().map(|state| state.scroll_x);
        let mut reveal = (std::mem::take(&mut memory.reveal) || self.reveal)
            .then(|| state.as_deref().and_then(TableState::selected_row))
            .flatten();
        let focused = state.is_some() && ui.memory(|memory| memory.has_focus(table_id));
        // Escape closes a menu or list open over the focused table and
        // nothing more: egui lets go of the focus on Escape before any widget
        // runs, so the table takes the keyboard back, as a list keeps it when
        // its menu is dismissed, and Delete or an arrow still reaches it.
        let escaped_popup = state.is_some()
            && !focused
            && memory.focused_under_popup
            && ui.input(|input| input.key_pressed(Key::Escape));
        if escaped_popup {
            ui.memory_mut(|memory| memory.request_focus(table_id));
        }
        let focused = focused || escaped_popup;
        memory.focused_under_popup = focused && !escaped_popup && popup_open_over(ui);
        response.focused = focused;
        // A band folds in a table with state; a continuation's bands keep
        // the room of the folds of the table it continues.
        let bands_fold = state.is_some() && !self.groups.is_empty();
        let fold_room = bands_fold || continued.as_ref().is_some_and(|first| first.folds);
        let mut keyed_menu = false;
        let mut copy = self.copy;
        if let Some(state) = state.as_deref_mut()
            && focused
        {
            ui.memory_mut(|memory| {
                memory.set_focus_lock_filter(
                    table_id,
                    egui::EventFilter {
                        horizontal_arrows: true,
                        vertical_arrows: true,
                        tab: false,
                        escape: false,
                    },
                );
            });
            // Copy and Select all are the table's own while it holds the
            // keyboard, as in a focused list on the Mac: Select all selects
            // every row where several select and does nothing where one
            // does, never reaching the drawing behind. The shell's other
            // keys held with Command, Undo first, still act.
            crate::input::claim_command_keys(
                ui.ctx(),
                table_id,
                crate::input::CommandKeys::Only(if self.pastes {
                    &[Key::A, Key::C, Key::V]
                } else {
                    &[Key::A, Key::C]
                }),
            );
            // A menu or a list open over the table owns the keyboard: the
            // table reads none of its keys until it closes.
            let mut keys = if popup_open_over(ui) {
                Keys::default()
            } else {
                Keys::read(ui, self.multi)
            };
            // Space flips the selected row's check box, unless the reader is
            // part-way through typing a name, where it is one more letter.
            let typing = memory.typed.is_typing(ui.input(|input| input.time));
            // With a cell selected, it is that cell's box; else the row's
            // first.
            if keys.space
                && !typing
                && let Some(row) = state.selected_row().filter(|row| shown.contains(row))
                && let Some((column, on)) = {
                    let cells = rows.get(row);
                    let in_column = |column: usize| {
                        cells
                            .get(column)
                            .and_then(|cell| cell.check)
                            .map(|on| (column, on))
                    };
                    state
                        .selected_column()
                        .and_then(in_column)
                        .or_else(|| (0..cells.len()).find_map(in_column))
                }
            {
                response.checked = Some((row, !on));
                response.checked_column = Some(column);
                keys.typed = keys.typed.replacen(' ', "", 1);
                ui.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Space));
            }
            if keys.step.is_some() || keys.across.is_some() {
                // The arrows moved the selection, not the keyboard focus:
                // the frame the table took focus it had no filter yet.
                ui.memory_mut(|memory| memory.move_focus(egui::FocusDirection::None));
                // The keyboard moves the cell cursor: from here the table
                // shows its focus, as it does where Tab brought it.
                theme::note_keyboard_focus(ui.ctx());
            }
            if let Some(step_by) = keys.step {
                let page = ((memory.height.max(row_h) / row_h).floor() as usize).max(1);
                if let Some(row) = step(shown, state.selected_row(), step_by, page) {
                    let lead = self.selection_at(row, state.selected_column());
                    response.selection_changed |= if keys.extend {
                        let range = self.range(state, shown, row);
                        state.extend(lead, range, false)
                    } else {
                        state.select_only(lead)
                    };
                    reveal = Some(row);
                }
            }
            if keys.all
                && let Some(first) = shown.first()
            {
                let lead = state
                    .selected_row()
                    .filter(|row| shown.contains(row))
                    .unwrap_or(*first);
                let lead = self.selection_at(lead, state.selected_column());
                let every = shown
                    .iter()
                    .map(|row| self.selection_at(*row, None))
                    .collect();
                response.selection_changed |= state.extend(lead, every, false);
            }
            if !keys.typed.is_empty() {
                let column = self.text_column();
                let found = memory.typed.find(
                    &keys.typed,
                    ui.input(|input| input.time),
                    shown,
                    state.selected_row(),
                    |row| {
                        rows.get(row)
                            .get(column)
                            .map_or_else(String::new, |cell| cell.text.to_lowercase())
                    },
                );
                if let Some(row) = found {
                    let lead = self.selection_at(row, state.selected_column());
                    response.selection_changed |= state.select_only(lead);
                    reveal = Some(row);
                }
            }
            if let (Some(by), false) = (keys.across, self.cell_selection)
                && let Some(lead) = state.selected_row()
            {
                match tree_step(shown, lead, by, |row| {
                    rows.get(row).first().map_or((0, None), Cell::branch)
                }) {
                    TreeStep::Expand(open) => response.expand = Some((lead, open)),
                    TreeStep::Move(row) => {
                        let lead = self.selection_at(row, None);
                        response.selection_changed |= state.select_only(lead);
                        reveal = Some(row);
                    }
                    TreeStep::Stay => response.across = Some(by),
                }
            }
            if let (Some(by), true) = (keys.across, self.cell_selection)
                && let Some(selection) = state.selection.as_mut()
                && !self.columns.is_empty()
            {
                let last = self.columns.len() - 1;
                let column = selection
                    .column
                    .map_or(0, |column| column.saturating_add_signed(by).min(last));
                response.selection_changed |= selection.column != Some(column);
                selection.column = Some(column);
                scroll_x = Some(geometry.reveal(column, state.scroll_x, viewport_w));
            }
            if (keys.enter || keys.f2)
                && let Some(selection) = &state.selection
                && shown.contains(&selection.row)
            {
                let cells = rows.get(selection.row);
                let editable =
                    |column: &usize| cells.get(*column).is_some_and(|cell| cell.editable);
                let column = selection
                    .column
                    .filter(editable)
                    .or_else(|| (0..cells.len()).find(editable));
                if let Some(column) = column {
                    response.edit = Some((selection.row, column));
                    scroll_x = Some(geometry.reveal(column, state.scroll_x, viewport_w));
                    reveal = Some(selection.row);
                } else if keys.enter {
                    response.activate = Some(selection.row);
                } else {
                    response.rename = Some(selection.row);
                }
            }
            response.delete = keys.delete && state.selection.is_some();
            copy |= keys.copy;
            keyed_menu = keys.menu && state.selection.is_some();
        }
        // The selected cell is boxed while the keyboard moved the table's
        // focus, Tab or the arrows, so the box says what Enter opens; a cell
        // a pointer chose is marked by its row alone.
        let cursor_shown = focused && theme::keyboard_moved_focus_last(ui.ctx());
        // Ctrl+C, or the page's own Copy, copies the selected rows under
        // their heads.
        if copy
            && let Some(state) = state.as_deref()
            && state.selection.is_some()
        {
            let (named, heads) = self.copied_heads();
            let lines = shown
                .iter()
                .filter(|row| state.is_selected(**row))
                .map(|row| self.copied_line(&named, *row, rows.get(*row)))
                .collect::<Vec<_>>();
            ui.ctx().copy_text(
                heads
                    .into_iter()
                    .chain(lines)
                    .collect::<Vec<_>>()
                    .join("\n"),
            );
        }
        let reveal_line =
            reveal.and_then(|row| lines.iter().position(|line| *line == Line::Row(row)));
        let reveal_y = reveal_line.and_then(|line| {
            let (top, row_h) = (tops.top(line), tops.height(line));
            let height = if memory.height > 0.0 {
                memory.height
            } else {
                body_max
            };
            if top < memory.offset_y {
                Some(top)
            } else if top + row_h > memory.offset_y + height {
                Some(top + row_h - height)
            } else {
                None
            }
        });

        // The head, painted after the body has settled the scroll. The body
        // sits flush under it; the page's own spacing follows the body.
        let spacing = ui.spacing().item_spacing;
        ui.spacing_mut().item_spacing.y = 0.0;
        let (head_block, head_response) =
            ui.allocate_exact_size(vec2(available, bands_h + head_h), Sense::hover());
        response.head_rect = (head_h > 0.0).then(|| {
            Rect::from_x_y_ranges(
                head_block.x_range(),
                head_block.bottom() - head_h..=head_block.bottom(),
            )
        });
        let pinned_block = (pinned_h > 0.0).then(|| {
            ui.allocate_exact_size(vec2(available, pinned_h), Sense::hover())
                .0
        });
        ui.spacing_mut().item_spacing = spacing;
        let viewport_left = head_block.left();

        // The body.
        let mut scroll = egui::ScrollArea::new([scrolls_x, true])
            .id_salt((self.id, "rows"))
            .max_height(body_max)
            .auto_shrink([false, true]);
        if let Some(shown) = panel_body_h {
            scroll = scroll.min_scrolled_height(shown);
        }
        let every_row = self.panel == PanelFit::EveryRow;
        if !scrolls_x {
            scroll = scroll.horizontal_scroll_offset(0.0);
        } else if let Some(first) = &continued {
            scroll = scroll.horizontal_scroll_offset(first.offset);
        } else if let Some(offset) = scroll_x {
            scroll = scroll.horizontal_scroll_offset(offset);
        }
        if let Some(offset) = reveal_y.or(self.from_the_top.then_some(0.0)) {
            scroll = scroll.vertical_scroll_offset(offset);
        }
        let selected = match state.as_deref() {
            Some(state) => state.selection.clone(),
            None => self.selected.map(|row| Selection {
                row,
                key: None,
                column: None,
            }),
        };
        // Every selected row, the lead among them, as the frame began.
        let chosen = state
            .as_deref()
            .map(|state| state.selected_rows().into_iter().collect::<BTreeSet<_>>())
            .unwrap_or_default();
        let modifiers = ui.input(|input| input.modifiers);
        let mut folds = Vec::new();
        let mut take_focus = false;
        // The table's one stop holds its rows for a reader: made before
        // them, so they find it.
        if state.is_some() {
            ui.ctx().accesskit_node_builder(table_id, |_| ());
        }
        // The rows drawn this frame, which are measured again for the fits.
        let mut drawn = Vec::new();
        let state_is_kept = state.is_some();
        let open_line = editor.as_ref().and_then(|editor| {
            lines
                .iter()
                .position(|line| matches!(line, Line::Row(index) if *index == editor.row))
        });
        let output = scroll.show_viewport(ui, |ui, viewport| {
            ui.spacing_mut().item_spacing = egui::Vec2::ZERO;
            ui.set_min_width(geometry.content_width());
            ui.set_height(lines_h);
            // A table that shows every row in a pane that scrolls lays out
            // only those the pane shows: it may hold thousands.
            let viewport = if every_row {
                let top = ui.max_rect().top();
                let clip = ui.clip_rect();
                let shown_top = (clip.top() - top).clamp(viewport.min.y, viewport.max.y);
                let shown_bottom = (clip.bottom() - top).clamp(shown_top, viewport.max.y);
                Rect::from_x_y_ranges(viewport.x_range(), shown_top..=shown_bottom)
            } else {
                viewport
            };
            let total = lines.len();
            let mut first = tops.at(viewport.min.y);
            let mut last = tops.end(viewport.max.y) + 1;
            if last > total {
                let span = last.saturating_sub(first);
                last = total;
                first = total.saturating_sub(span);
            }
            let view = View {
                left: viewport_left,
                width: viewport_w,
                offset: viewport.min.x,
            };
            let top = ui.max_rect().top();
            let band = Rect::from_x_y_ranges(
                ui.max_rect().x_range(),
                top + tops.top(first)..=top + tops.top(last),
            );
            // The rows belong to the table's one keyboard stop, so a reader
            // hears them as its rows.
            let mut builder = egui::UiBuilder::new().max_rect(band);
            if state_is_kept {
                builder = builder.accessibility_parent(table_id);
            }
            let mut show_line = |ui: &mut Ui, at: usize| {
                let line_h = tops.height(at);
                match lines[at] {
                    Line::Group { group, rows: count } => {
                        let label = &self.groups[group].label;
                        let head = body::GroupHead {
                            label,
                            rows: self.groups[group]
                                .counted
                                .then(|| self.groups[group].count.unwrap_or(count)),
                            folded: state.as_deref().is_some_and(|state| state.is_folded(label)),
                            foldable: state.is_some(),
                            fold_room,
                            facts: (&self.groups[group].facts, self.groups[group].facts_tone),
                        };
                        let words = band_words.as_deref_mut().map(|words| (group, words));
                        if self.group_head(ui, view, &geometry, line_h, head, words) {
                            folds.push(label.clone());
                        }
                    }
                    Line::Row(index) => {
                        drawn.push(index);
                        let cells = rows.get(index);
                        let open = editor.as_mut().filter(|editor| editor.row == index);
                        let marked = selected.as_ref().filter(|selection| selection.row == index);
                        let mut row = self.row(
                            ui,
                            body::RowPlace {
                                index,
                                view,
                                geometry: &geometry,
                                height: line_h,
                                selected: marked.is_some() || chosen.contains(&index),
                                cursor_column: marked
                                    .and_then(|selection| selection.column)
                                    .filter(|_| cursor_shown),
                                stateful: state.is_some(),
                                bottom: top + viewport.max.y,
                            },
                            cells,
                            open,
                        );
                        if let Some(drag) = row.dropped {
                            response.dropped = Some((index, drag));
                        }
                        if let Some((start, origin)) = row.held
                            && memory.held_press != Some(start)
                        {
                            memory.held_press = Some(start);
                            row.context = row.context.or(Some(origin));
                        }
                        take_focus |= self.answer(
                            &mut response,
                            state.as_deref_mut(),
                            Pressed {
                                index,
                                modifiers,
                                shown,
                            },
                            row,
                        );
                        if let Some((opened, column)) = response.edit
                            && opened == index
                            && response.edit_rect.is_none()
                        {
                            let y = row.rect.y_range();
                            response.edit_rect = Some(view.cell(&geometry, column, y).0);
                        }
                        if keyed_menu && selected.as_ref().is_some_and(|s| s.row == index) {
                            response.context_menu = Some(ContextRequest {
                                cell: CellRef {
                                    row: index,
                                    column: selected.as_ref().and_then(|s| s.column),
                                },
                                position: pos2(viewport_left + TABLE_EDGE_INSET, row.rect.bottom()),
                            });
                        }
                    }
                }
            };
            ui.scope_builder(builder, |ui| {
                ui.skip_ahead_auto_ids(first);
                for at in first..last {
                    show_line(ui, at);
                }
            });
            // The line with the open cell stays drawn in its place, clipped
            // away, while it is scrolled out of view, so the field keeps the
            // keyboard and what is typed in it.
            if let Some(at) = open_line.filter(|at| !(first..last).contains(at)) {
                let place = Rect::from_x_y_ranges(
                    ui.max_rect().x_range(),
                    top + tops.top(at)..=top + tops.top(at) + tops.height(at),
                );
                let mut builder = egui::UiBuilder::new().max_rect(place);
                if state_is_kept {
                    builder = builder.accessibility_parent(table_id);
                }
                ui.scope_builder(builder, |ui| {
                    ui.skip_ahead_auto_ids(at);
                    show_line(ui, at);
                });
            }
            view
        });
        let output = output.noted(ui.ctx());
        let view = View {
            offset: if scrolls_x {
                output.state.offset.x
            } else {
                0.0
            },
            ..output.inner
        };
        memory.offset_y = output.state.offset.y;
        memory.height = output.inner_rect.height();
        // A table that shows every row has nothing of its own to scroll: the
        // pane around it brings the row into view.
        if every_row && let Some(line) = reveal_line {
            let top = output.inner_rect.top() + tops.top(line);
            let row =
                Rect::from_x_y_ranges(output.inner_rect.x_range(), top..=top + tops.height(line));
            ui.scroll_to_rect(row, None);
        }
        // The pinned lines, under the head, scrolled sideways with the body.
        if let Some(block) = pinned_block {
            let content = Rect::from_min_size(
                pos2(viewport_left - view.offset, block.top()),
                vec2(geometry.content_width(), block.height()),
            );
            let mut pinned_ui = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(content)
                    .layout(egui::Layout::top_down(egui::Align::Min)),
            );
            pinned_ui.set_clip_rect(block.intersect(ui.clip_rect()));
            pinned_ui.spacing_mut().item_spacing = egui::Vec2::ZERO;
            for (at, line) in pinned_lines.iter().enumerate() {
                let line_h = pinned_tops.height(at);
                match *line {
                    Line::Group { group, rows: count } => {
                        let label = &self.groups[group].label;
                        let head = body::GroupHead {
                            label,
                            rows: self.groups[group]
                                .counted
                                .then(|| self.groups[group].count.unwrap_or(count)),
                            folded: state.as_deref().is_some_and(|state| state.is_folded(label)),
                            foldable: state.is_some(),
                            fold_room,
                            facts: (&self.groups[group].facts, self.groups[group].facts_tone),
                        };
                        let words = band_words.as_deref_mut().map(|words| (group, words));
                        if self.group_head(&mut pinned_ui, view, &geometry, line_h, head, words) {
                            folds.push(label.clone());
                        }
                    }
                    Line::Row(index) => {
                        drawn.push(index);
                        let marked = selected.as_ref().filter(|selection| selection.row == index);
                        let row = self.row(
                            &mut pinned_ui,
                            body::RowPlace {
                                index,
                                view,
                                geometry: &geometry,
                                height: line_h,
                                selected: marked.is_some() || chosen.contains(&index),
                                cursor_column: marked
                                    .and_then(|selection| selection.column)
                                    .filter(|_| cursor_shown),
                                stateful: state.is_some(),
                                bottom: block.bottom(),
                            },
                            rows.get(index),
                            None,
                        );
                        take_focus |= self.answer(
                            &mut response,
                            state.as_deref_mut(),
                            Pressed {
                                index,
                                modifiers,
                                shown,
                            },
                            row,
                        );
                    }
                }
            }
        }
        if let Some(memory) = fit_memory {
            self.refit(ui, &rows, &drawn, memory);
        }
        if let Some(state) = state.as_deref_mut() {
            state.scroll_x = view.offset;
            for label in &folds {
                state.toggle_fold(label);
            }
        }

        if self.kind == Kind::Grid {
            ui.ctx().data_mut(|data| {
                data.insert_temp(
                    continued_id(self.id),
                    std::sync::Arc::new(Continued {
                        widths: (0..geometry.len())
                            .map(|column| geometry.width(column))
                            .collect(),
                        trail: geometry.trailing_room(),
                        frozen: geometry.frozen(),
                        scrolls_x,
                        offset: view.offset,
                        folds: bands_fold,
                    }),
                );
            });
        }
        if self.kind == Kind::Grid && self.continues.is_none() {
            let answer = self.head(
                ui,
                head::HeadPlace {
                    block: head_block,
                    response: &head_response,
                    height: head_h,
                    band_height: band_h,
                    view,
                    geometry: &geometry,
                    sort: shown_sort,
                    sortable: state.is_some(),
                    editor: head_editor.as_mut(),
                },
            );
            response.checked_all = answer.check_all;
            response.head_menu = answer.menu;
            response.head_edited = answer.edited;
            if let Some(state) = state.as_deref_mut() {
                if let Some(column) = answer.sort {
                    state.cycle_sort(column);
                    memory.reveal = true;
                }
                if let Some((column, width)) = answer.resize {
                    state
                        .widths
                        .insert(self.page_column(column), width.max(MIN_COLUMN_W));
                    ui.ctx().request_repaint();
                }
            }
        }
        // Columns are ruled in the head alone, the frozen edge with them: a
        // standard table draws none, its head's rule standing where its
        // frozen columns end.
        if geometry.frozen() > 0 && !self.standard {
            let edge = viewport_left + geometry.freeze_edge();
            ui.painter().vline(
                edge,
                head_block.y_range(),
                egui::Stroke::new(1.0, t.color.border_strong),
            );
        }
        if self.order.is_some() {
            let page = |column: usize| self.page_column(column);
            if let Some(state) = state.as_deref_mut() {
                state.remap_columns(|column| Some(page(column)));
            }
            if let Some((_, column)) = response.edit.as_mut() {
                *column = page(*column);
            }
            if let Some((_, column)) = response.pressed.as_mut() {
                *column = page(*column);
            }
            response.checked_column = response.checked_column.map(page);
            if let Some((column, _)) = response.checked_all.as_mut() {
                *column = page(*column);
            }
            for cell in [
                response.double_clicked.as_mut(),
                response.context_menu.as_mut().map(|menu| &mut menu.cell),
            ]
            .into_iter()
            .flatten()
            {
                cell.column = cell.column.map(page);
            }
        }
        if state.is_some() {
            // egui reports the room the body was offered, not the height it
            // shrank to under rows that fit: the focus frame hugs the rows,
            // and what a page draws below a short table stays outside it.
            let body = Rect::from_min_size(
                output.inner_rect.min,
                vec2(
                    output.inner_rect.width(),
                    output.inner_rect.height().min(output.content_size.y),
                ),
            );
            self.focus_target(
                ui,
                table_id,
                head_block.union(body),
                selected.as_ref(),
                state
                    .as_deref()
                    .map_or(0, |state| state.selected_rows().len()),
            );
            // Taken after the focus target has been seen, so a press that
            // lands on a row is not read as a press elsewhere.
            if take_focus || self.focus {
                ui.memory_mut(|memory| memory.request_focus(table_id));
            }
        }
        memory.store(ui.ctx(), table_id);
        response
    }

    /// Row `row` as a selection, keeping `column` when cells are selected.
    fn selection_at(&self, row: usize, column: Option<usize>) -> Selection {
        Selection {
            row,
            key: self.keys.and_then(|keys| keys.get(row).cloned()),
            column: if self.cell_selection { column } else { None },
        }
    }

    /// The rows from the anchor to `to`, in the order they show; `to` alone
    /// when the anchor is not shown.
    fn range(&self, state: &TableState, shown: &[usize], to: usize) -> Vec<Selection> {
        let anchor = state
            .anchor
            .as_ref()
            .map(|anchor| anchor.row)
            .or_else(|| state.selected_row())
            .unwrap_or(to);
        let at = |row: usize| shown.iter().position(|shown| *shown == row);
        match (at(anchor), at(to)) {
            (Some(from), Some(to)) => shown[from.min(to)..=from.max(to)]
                .iter()
                .map(|row| self.selection_at(*row, None))
                .collect(),
            _ => vec![self.selection_at(to, None)],
        }
    }

    /// The column type-ahead reads: the first whose words sit on the left,
    /// a name rather than a number.
    fn text_column(&self) -> usize {
        self.columns
            .iter()
            .position(|column| column.align == Align::Left)
            .unwrap_or(0)
    }

    /// Fold one row's report into the table's, and move the selection to
    /// where the reader pointed. Returns whether the table takes the
    /// keyboard: a row was pressed, or an open cell closed.
    fn answer(
        &self,
        response: &mut TableResponse,
        state: Option<&mut TableState>,
        pressed: Pressed<'_>,
        row: body::RowResponse,
    ) -> bool {
        let Pressed {
            index,
            modifiers,
            shown,
        } = pressed;
        if row.clicked || row.edit.is_some() {
            response.clicked = Some(index);
        }
        if let Some(column) = row.edit {
            response.edit = Some((index, column));
        }
        response.edited = response.edited.or(row.edited);
        if let Some(onward) = row.tabbed_past {
            response.tabbed_past = Some((index, onward));
        }
        if let Some(open) = row.twist {
            response.expand = Some((index, open));
        }
        if let Some((column, on)) = row.check {
            response.checked = Some((index, on));
            response.checked_column = Some(column);
        }
        if let Some(column) = row.pressed {
            response.pressed = Some((index, column));
        }
        if row.double_clicked {
            response.double_clicked = Some(CellRef {
                row: index,
                column: row.column,
            });
            response.activate = Some(index);
        }
        if let Some(position) = row.context {
            response.context_menu = Some(ContextRequest {
                cell: CellRef {
                    row: index,
                    column: row.column,
                },
                position,
            });
        }
        let Some(state) = state else {
            return false;
        };
        let pressed = row.clicked || row.edit.is_some() || row.context.is_some() || row.marked;
        if pressed {
            let selection = self.selection_at(index, row.edit.or(row.column));
            response.selection_changed |= if row.marked {
                state.toggle(selection)
            } else if !self.multi || row.edit.is_some() {
                state.select_only(selection)
            } else if row.context.is_some() {
                state.lead_to(selection)
            } else if modifiers.shift {
                let range = self.range(state, shown, index);
                state.extend(selection, range, modifiers.command)
            } else if modifiers.command {
                state.toggle(selection)
            } else {
                state.select_only(selection)
            };
        }
        // A closed cell hands the keyboard back to the table.
        pressed || (row.edited.is_some() && row.edit.is_none())
    }

    /// The keyboard's place in a table with state: one stop for the whole
    /// table, where Tab lands and the arrow keys act, framed by the selected
    /// row while focus is shown.
    fn focus_target(
        &self,
        ui: &Ui,
        table_id: egui::Id,
        rect: Rect,
        selected: Option<&Selection>,
        chosen: usize,
    ) {
        let focus = ui.interact(rect, table_id, Sense::focusable_noninteractive());
        focus.widget_info(|| {
            egui::WidgetInfo::labeled(
                egui::WidgetType::Other,
                ui.is_enabled(),
                format!(
                    "{}, {} rows{}",
                    match self.kind {
                        Kind::Grid => "Table",
                        Kind::List => "List",
                        Kind::Tree => "Tree",
                    },
                    self.rows,
                    match (selected, chosen) {
                        (_, 2..) => format!(", {chosen} rows selected"),
                        (Some(selection), _) => format!(", row {} selected", selection.row + 1),
                        (None, _) => String::new(),
                    }
                ),
            )
        });
        ui.ctx().accesskit_node_builder(focus.id, |node| {
            node.set_role(match self.kind {
                Kind::Grid => egui::accesskit::Role::Grid,
                Kind::List => egui::accesskit::Role::ListBox,
                Kind::Tree => egui::accesskit::Role::Tree,
            });
            if self.multi {
                node.set_multiselectable();
            }
        });
        if theme::focus_is_visible(ui.ctx(), &focus) {
            theme::paint_focus_ring(ui, &focus, rect);
        }
    }

    /// The columns Ctrl+C copies, and their heads as one tab-separated line
    /// over the rows: the columns that have a head in a grid; every column,
    /// under no head line, in a list.
    fn copied_heads(&self) -> (Vec<usize>, Option<String>) {
        if self.kind != Kind::Grid {
            return ((0..self.columns.len()).collect(), None);
        }
        let named = self
            .columns
            .iter()
            .enumerate()
            .filter(|(_, column)| !column.head.trim().is_empty())
            .map(|(index, _)| index)
            .collect::<Vec<_>>();
        let mut heads = Vec::with_capacity(named.len());
        for index in &named {
            heads.push(self.columns[*index].head.as_str());
            if let Some(only) = self.copied_after(*index) {
                heads.extend(only.heads);
            }
        }
        let heads = heads.join("\t");
        (named, Some(heads))
    }

    /// What a copied row carries after shown column `column`.
    fn copied_after(&self, column: usize) -> Option<&CopiedOnly<'a>> {
        self.copied_only
            .as_ref()
            .filter(|only| only.after == self.page_column(column))
    }

    /// One row's words under the `named` columns, tab-separated; a value the
    /// row does not hold is empty, and in a grid a check box alone in its
    /// cell reads `yes` or `no`.
    fn copied_line(&self, named: &[usize], row: usize, cells: &[Cell]) -> String {
        let copied = |cell: &Cell| match (&cell.copied, cell.check) {
            (Some(copied), _) => copied.clone(),
            (None, Some(on)) if cell.text.is_empty() && self.kind == Kind::Grid => {
                if on { "yes" } else { "no" }.to_owned()
            }
            (None, _) if cell.ink == Ink::Faint => String::new(),
            (None, _) => cell.text.clone(),
        };
        let mut words = Vec::with_capacity(named.len());
        for index in named {
            words.push(cells.get(*index).map_or_else(String::new, copied));
            if let Some(only) = self.copied_after(*index) {
                words.extend((only.words)(row));
            }
        }
        words.join("\t")
    }

    /// The page's column under shown column `column`.
    fn page_column(&self, column: usize) -> usize {
        self.order
            .as_ref()
            .and_then(|order| order.get(column).copied())
            .unwrap_or(column)
    }

    /// Every column's fitted width: its head's words with a sort mark's room
    /// and the widest cell it has drawn, each with the kit's padding, and
    /// never less than its least. Only the rows a view shows are measured,
    /// so a table costs what its viewport shows. Before it lays a frame out,
    /// a table measures the rows it drew last, so a cell that grew in place
    /// stands whole on the frame it grew; drawn for the first time, or since
    /// its heads or its rows' revision changed, it measures its first
    /// `first_view` rows instead. The rows each frame draws widen the fits
    /// for the next ([`Self::refit`]), as a wider name scrolls into view.
    fn fits(&self, ui: &Ui, rows: &mut Rows<'_, '_>, first_view: usize) -> FitMemory {
        let key = self.fit_key(ui);
        let kept = ui
            .ctx()
            .data(|data| data.get_temp::<std::sync::Arc<FitMemory>>(self.fit_id(ui)))
            .filter(|kept| kept.key == key && kept.widths.len() == self.columns.len());
        let (mut memory, view) = match kept {
            Some(kept) => {
                let view = kept.drawn.clone();
                ((*kept).clone(), view)
            }
            None => (
                FitMemory {
                    key,
                    widths: self.head_fits(ui),
                    drawn: Vec::new(),
                },
                (0..first_view.min(self.rows)).collect(),
            ),
        };
        if self
            .columns
            .iter()
            .any(|column| column.flex > 0.0 && !column.reading)
        {
            for row in view.into_iter().filter(|row| *row < self.rows) {
                self.widen(ui, &mut memory.widths, rows.get(row));
            }
        }
        memory
    }

    /// Measure the rows this frame drew, and keep any fit they widen for the
    /// next frame, which is asked for.
    fn refit(&self, ui: &Ui, rows: &Rows<'_, '_>, drawn: &[usize], mut memory: FitMemory) {
        let before = memory.widths.clone();
        for row in drawn {
            if let Some(cells) = rows.known(*row) {
                self.widen(ui, &mut memory.widths, cells);
            }
        }
        let widened = memory.widths != before;
        memory.drawn = drawn.to_vec();
        let id = self.fit_id(ui);
        ui.ctx()
            .data_mut(|data| data.insert_temp(id, std::sync::Arc::new(memory)));
        if widened {
            ui.ctx().request_repaint();
        }
    }

    fn fit_id(&self, ui: &Ui) -> egui::Id {
        ui.id().with((self.id, "fit"))
    }

    /// What a table's fits are measured under: its heads, the size its rows
    /// are set at, the rows' revision and the display's scale.
    fn fit_key(&self, ui: &Ui) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        for column in self.columns.iter() {
            column.head_words().hash(&mut hasher);
            column.under.hash(&mut hasher);
            column.sortable.hash(&mut hasher);
        }
        self.order.hash(&mut hasher);
        (self.kind == Kind::Grid, self.kind == Kind::Tree).hash(&mut hasher);
        (self.plain_rows, self.standard, self.wrap_heads).hash(&mut hasher);
        self.lead_gutter.to_bits().hash(&mut hasher);
        self.edge.to_bits().hash(&mut hasher);
        self.revision.hash(&mut hasher);
        ui.ctx().pixels_per_point().to_bits().hash(&mut hasher);
        hasher.finish()
    }

    /// Each column's fit from its head alone, and its least width: the
    /// widths the rows then widen.
    fn head_fits(&self, ui: &Ui) -> Vec<f32> {
        let heads = self.kind == Kind::Grid && !self.plain_rows;
        self.columns
            .iter()
            .enumerate()
            .map(|(index, column)| {
                let words = if !heads {
                    0.0
                } else if self.wrap_heads {
                    column
                        .head
                        .split_whitespace()
                        .map(|word| head_width(ui, word))
                        .fold(0.0, f32::max)
                } else {
                    head_width(ui, &column.head_words())
                };
                let words = match column.under.as_deref().filter(|_| heads) {
                    Some(under) => words.max(head_width(ui, under)),
                    None => words,
                };
                let mark = if heads && column.sortable {
                    SORT_MARK_ROOM
                } else {
                    0.0
                };
                let fit = if words > 0.0 {
                    words.ceil() + mark + 2.0 * CELL_PAD + self.edge_room(index)
                } else {
                    0.0
                };
                fit.max(column.width)
            })
            .collect()
    }

    /// The room an outer column keeps past a cell's padding: the first
    /// column's words start on the table's edge inset, or after the
    /// selection marks.
    fn edge_room(&self, column: usize) -> f32 {
        if column == 0 {
            (self.edge.max(self.lead_gutter) - CELL_PAD).max(0.0)
        } else if column + 1 == self.columns.len() {
            (self.edge - CELL_PAD).max(0.0)
        } else {
            0.0
        }
    }

    /// Widen each flexible column's fit in `widths` to show `cells` whole.
    fn widen(&self, ui: &Ui, widths: &mut [f32], cells: &[Cell]) {
        let size = if self.plain_rows || self.standard {
            crate::tokens::FS_1
        } else {
            crate::tokens::FS_0
        };
        for (index, (column, width)) in self.columns.iter().zip(widths.iter_mut()).enumerate() {
            if column.flex <= 0.0 || column.reading {
                continue;
            }
            // Words that run over the cells after their own are no measure
            // of their column.
            if let Some(cell) = cells.get(index).filter(|cell| cell.over == 0) {
                let whole =
                    body::whole_width(ui, cell, size) + tree_room(ui, cell) + self.edge_room(index);
                *width = width.max(whole.ceil());
            }
        }
    }

    /// The horizontal span a column's words may occupy: the cell less its
    /// padding, with the table's outer columns held to the panel inset, and
    /// the first column's words after the selection marks when it has them.
    /// Whether a head is wider than the room for its words in its column,
    /// the columns laid across `available` points, keeping a sort mark's
    /// room in a column that sorts so a sort does not change the heads'
    /// height.
    fn a_head_wraps(&self, ui: &Ui, available: f32) -> bool {
        let least: f32 = self.columns.iter().map(|column| column.width).sum();
        let (widths, _) = column_widths(&self.columns, available.max(least));
        self.columns
            .iter()
            .zip(&widths)
            .enumerate()
            .any(|(index, (column, width))| {
                let span = self.text_span(
                    index,
                    Rect::from_min_size(pos2(0.0, 0.0), vec2(*width, 0.0)),
                );
                let mark = if column.sortable { SORT_MARK_ROOM } else { 0.0 };
                head_width(ui, &column.head) > span.span() - mark + 0.5
            })
    }

    fn text_span(&self, column: usize, cell: Rect) -> egui::Rangef {
        let left = if column == 0 {
            self.edge.max(self.lead_gutter)
        } else {
            CELL_PAD
        };
        let right = if column + 1 == self.columns.len() {
            self.trailing
        } else {
            CELL_PAD
        };
        egui::Rangef::new(
            cell.left() + left,
            (cell.right() - right).max(cell.left() + left),
        )
    }
}

/// Where a row was pressed: its index, the modifiers held, and the rows in
/// the order they show, which a Shift press extends across.
struct Pressed<'s> {
    index: usize,
    modifiers: Modifiers,
    shown: &'s [usize],
}

/// The page's columns in the order a narrow table shows them, the pinned one
/// directly after the first: the page's column under each shown one. None
/// when the pin names no column past the first.
fn pinned_order(columns: usize, pinned: usize) -> Option<Vec<usize>> {
    (pinned > 0 && pinned < columns).then(|| {
        std::iter::once(0)
            .chain(std::iter::once(pinned))
            .chain((1..columns).filter(|column| *column != pinned))
            .collect()
    })
}

/// A row's cells in the shown order; a cell the row leaves out stays empty.
fn in_order(cells: Vec<Cell>, order: &[usize]) -> Vec<Cell> {
    let mut cells = cells.into_iter().map(Some).collect::<Vec<_>>();
    order
        .iter()
        .map(|column| {
            cells
                .get_mut(*column)
                .and_then(Option::take)
                .unwrap_or_else(Cell::empty)
        })
        .collect()
}

/// How one cell's words are set.
struct Words<'a> {
    text: &'a str,
    font: egui::FontId,
    align: Align,
    color: egui::Color32,
    problem: Option<Mark>,
    /// Room kept blank before the words' unit: a blank prefix slot.
    slot: f32,
}

/// The room a blank prefix slot keeps in a reading set in `font`: one
/// prefix glyph's advance when the reading's unit takes a prefix and the
/// reading prints none (`1.144 V`), else none.
pub fn prefix_slot_width(ui: &Ui, text: &str, font: &egui::FontId) -> f32 {
    if !leaves_prefix_slot_blank(text) {
        return 0.0;
    }
    ui.fonts_mut(|fonts| fonts.glyph_width(font, 'm'))
}

/// The number formatter's rule for a blank prefix slot. The formatter comes
/// with the `plot` feature, and with the kit's own tests as a dev-dependency;
/// a kit built without it has no formatter to have set the reading, so it
/// keeps no slot.
#[cfg(any(feature = "plot", test))]
fn leaves_prefix_slot_blank(text: &str) -> bool {
    rspice_results::number_format::leaves_prefix_slot_blank(text)
}

#[cfg(not(any(feature = "plot", test)))]
fn leaves_prefix_slot_blank(_text: &str) -> bool {
    false
}

/// Where a reading's unit starts, by the number formatter's rule; after its
/// last space in a kit built without the formatter.
#[cfg(any(feature = "plot", test))]
fn reading_unit_start(text: &str) -> Option<usize> {
    rspice_results::number_format::reading_unit_start(text)
}

#[cfg(not(any(feature = "plot", test)))]
fn reading_unit_start(text: &str) -> Option<usize> {
    text.rfind(' ').map(|space| space + 1)
}

/// [`prefix_slot_width`] for a cell that asked for a slot
/// ([`Cell::quantity`]); none for any other.
fn prefix_slot_room(ui: &Ui, text: &str, font: &egui::FontId, prefix_slot: bool) -> f32 {
    if prefix_slot {
        prefix_slot_width(ui, text, font)
    } else {
        0.0
    }
}

/// A printed reading as runs: its number in the value's ink and its unit,
/// prefix and all, muted, so `4.121 kHz` reads as a bright `4.121` and a
/// muted `kHz`. The unit starts where [`reading_layout`] starts it (a
/// qualifier such as `rms` stays with it), and a unit that stands against
/// its number (`24.27°`) starts where its text does. A reading with no unit
/// is one value.
pub fn reading_runs(text: &str, unit: &str) -> Vec<TextRun> {
    if unit.is_empty() {
        return vec![TextRun::Value(text.to_owned())];
    }
    let number_end = reading_unit_start(text)
        .map(|start| text[..start].trim_end().len())
        .or_else(|| text.strip_suffix(unit).map(|stem| stem.trim_end().len()));
    match number_end {
        Some(end) if end > 0 && end < text.len() => vec![
            TextRun::Value(text[..end].to_owned()),
            TextRun::Muted(text[end..].to_owned()),
        ],
        _ => vec![TextRun::Value(text.to_owned())],
    }
}

/// A reading's layout with `slot` of blank room before its unit: `1.144 V`
/// set as `1.144  V`, so it ends its digits where `604.8 mV` ends its own
/// and its unit stands under theirs. The words stay as printed. A zero slot
/// lays the words out as they are; `wrap` is the width they wrap at.
pub fn reading_layout(
    text: &str,
    font: egui::FontId,
    color: egui::Color32,
    slot: f32,
    wrap: f32,
) -> egui::text::LayoutJob {
    let format = egui::TextFormat::simple(font, color);
    let mut job = egui::text::LayoutJob::default();
    match reading_unit_start(text).filter(|_| slot > 0.0) {
        Some(start) => {
            job.append(&text[..start], 0.0, format.clone());
            job.append(&text[start..], slot, format);
        }
        None => job.append(text, 0.0, format),
    }
    job.wrap.max_width = wrap;
    job
}

/// Where a cell's words landed, and whether they were cut short to fit.
#[derive(Debug, Clone, Copy)]
struct Painted {
    landed: Rect,
    elided: bool,
}

/// Paint one cell's words on its line, elided to `span` and clipped to
/// `clip`, and return where they landed.
fn paint_words(
    ui: &Ui,
    cell: Rect,
    clip: Rect,
    span: egui::Rangef,
    words: Words<'_>,
) -> Option<Painted> {
    paint_cell_words(ui, cell, clip, span, words, Elision::Words)
}

fn paint_cell_words(
    ui: &Ui,
    cell: Rect,
    clip: Rect,
    span: egui::Rangef,
    words: Words<'_>,
    elision: Elision,
) -> Option<Painted> {
    let Words {
        text,
        font,
        align,
        color,
        problem,
        slot,
    } = words;
    if text.is_empty() && problem.is_none() {
        return None;
    }
    let mark_room = if problem.is_some() { MARK_ADVANCE } else { 0.0 };
    let room = (span.span() - mark_room - slot).max(0.0);
    let shown = match elision {
        Elision::Words => elide_at_words(ui, text, &font, room),
        Elision::Path => elide_path_front(ui, text, &font, room),
        Elision::Identifier => elide_middle(ui, text, &font, room),
    };
    let elided = shown != text;
    let slot = if elided { 0.0 } else { slot };
    let galley = ui
        .painter()
        .layout_job(reading_layout(&shown, font, color, slot, f32::INFINITY));
    let landed = land(ui, (cell, clip), span, galley, (align, problem), color);
    Some(Painted { landed, elided })
}

/// Paint a head's words on as many as two lines within `span`, wrapped at
/// their spaces and centred on the cell's height, each line on the column's
/// edge; the second line cut short where two do not hold them.
fn paint_wrapped(
    ui: &Ui,
    cell: Rect,
    clip: Rect,
    span: egui::Rangef,
    words: Words<'_>,
) -> Option<Painted> {
    let Words {
        text,
        font,
        align,
        color,
        ..
    } = words;
    if text.is_empty() {
        return None;
    }
    let mut job = egui::text::LayoutJob::simple(text.to_owned(), font, color, span.span().max(0.0));
    job.wrap.max_rows = 2;
    job.wrap.overflow_character = Some('\u{2026}');
    job.halign = match align {
        Align::Left => egui::Align::LEFT,
        Align::Right => egui::Align::RIGHT,
    };
    let galley = ui.painter().layout_job(job);
    let size = galley.rect.size();
    let left = match align {
        Align::Left => span.min,
        Align::Right => span.max - size.x,
    };
    let landed = Rect::from_min_size(pos2(left, (cell.center().y - size.y * 0.5).round()), size);
    let elided = galley.elided;
    ui.painter()
        .with_clip_rect(clip)
        .galley(landed.min - galley.rect.min.to_vec2(), galley, color);
    Some(Painted { landed, elided })
}

/// `font`'s face in semibold.
fn semibold(font: &egui::FontId) -> egui::FontId {
    let mono = [
        theme::FontWeight::Regular,
        theme::FontWeight::Medium,
        theme::FontWeight::SemiBold,
    ]
    .into_iter()
    .any(|weight| theme::mono(font.size, weight).family == font.family);
    if mono {
        theme::mono(font.size, theme::FontWeight::SemiBold)
    } else {
        theme::sans(font.size, theme::FontWeight::SemiBold)
    }
}

/// A cell's runs one after another in `font`, its values in the first colour
/// and the words around them in the second.
fn runs_layout(
    runs: &[TextRun],
    font: &egui::FontId,
    (color, muted): (egui::Color32, egui::Color32),
) -> egui::text::LayoutJob {
    let mut job = egui::text::LayoutJob::default();
    for run in runs {
        let format = match run {
            TextRun::Value(_) => egui::TextFormat::simple(font.clone(), color),
            TextRun::Muted(_) => egui::TextFormat::simple(font.clone(), muted),
            TextRun::Struck(_) => egui::TextFormat {
                strikethrough: egui::Stroke::new(1.0, muted),
                ..egui::TextFormat::simple(font.clone(), muted)
            },
            TextRun::Found(_) => egui::TextFormat::simple(semibold(font), color),
        };
        job.append(run.text(), 0.0, format);
    }
    job
}

/// Paint a cell's runs on its line, its values in `words`' colour and the
/// words around them in `muted`, cut with an ellipsis where they overflow
/// `span`, and return where they landed.
fn paint_runs(
    ui: &Ui,
    cell: Rect,
    clip: Rect,
    span: egui::Rangef,
    words: Words<'_>,
    runs: &[TextRun],
    muted: egui::Color32,
) -> Option<Painted> {
    let Words {
        text,
        font,
        align,
        color,
        problem,
        ..
    } = words;
    if text.is_empty() {
        return None;
    }
    let mark_room = if problem.is_some() { MARK_ADVANCE } else { 0.0 };
    let mut job = runs_layout(runs, &font, (color, muted));
    job.wrap.max_width = (span.span() - mark_room).max(0.0);
    job.wrap.max_rows = 1;
    job.wrap.break_anywhere = true;
    job.wrap.overflow_character = Some('\u{2026}');
    let galley = ui.painter().layout_job(job);
    let elided = galley.elided;
    let landed = land(ui, (cell, clip), span, galley, (align, problem), color);
    Some(Painted { landed, elided })
}

/// Set laid-out words on a cell's line within `span`, behind their mark when
/// they have one, clipped to the cell, and return where they landed.
fn land(
    ui: &Ui,
    (cell, clip): (Rect, Rect),
    span: egui::Rangef,
    galley: std::sync::Arc<egui::Galley>,
    (align, problem): (Align, Option<Mark>),
    color: egui::Color32,
) -> Rect {
    let mark_room = if problem.is_some() { MARK_ADVANCE } else { 0.0 };
    let text_width = galley.size().x;
    let left = match align {
        Align::Left => span.min + mark_room,
        Align::Right => span.max - text_width,
    };
    let top = cell.center().y - galley.size().y * 0.5;
    let painter = ui
        .painter()
        .with_clip_rect(cell.intersect(clip).intersect(ui.clip_rect()));
    if let Some(mark) = problem {
        let rect = Rect::from_center_size(
            pos2(left - mark_room + MARK_SIDE * 0.5, cell.center().y),
            egui::Vec2::splat(MARK_SIDE),
        );
        match mark {
            Mark::Problem(problem) => paint_problem_mark(&painter, rect, problem),
            Mark::Outcome(outcome) => crate::widgets::paint_outcome_mark(&painter, rect, outcome),
            Mark::Busy => crate::widgets::paint_busy_mark(&painter, rect),
        }
    }
    let landed = Rect::from_min_size(pos2(left, top), galley.size());
    painter.galley(landed.min, galley, color);
    landed
}
