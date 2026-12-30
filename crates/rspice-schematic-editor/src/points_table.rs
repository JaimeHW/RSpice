//! An authored PWL table's points as a table: the kit's table, each cell
//! edited where it stands, under a bar that acts on the selected rows.
//!
//! The Stimulus Library and Component Properties both edit a PWL table here.
//! The keys are a spreadsheet's: Enter goes down and Tab across, Delete
//! removes the selected rows, Alt+Up and Alt+Down move them, and Ctrl+C and
//! Ctrl+V copy and paste them as two columns. A right press on a row raises
//! the row menu. The rows are [`PwlTable`]'s, the model the netlister checks
//! a table with, so a cell this table marks is the cell a run refuses, for
//! the same reason.
//!
//! The authored text is edited token by token rather than reformatted. A
//! time someone wrote as `1m` stays `1m`: the table is a view of the text,
//! and a view that rewrote `1m` as `0.001` would be editing the card behind
//! the reader's back. The table draws and its caller owns the text and the
//! cell open for entry: what the reader did comes back as [`PointsEvent`]s.

use std::collections::HashMap;

use egui::{Key, Modifiers, Response, Ui, Vec2};
use rspice_design::properties::pwl_table::{
    self, Affine, CellRefusal, Move, PointCell, PointProblem, PwlTable, Severity,
};
use rspice_ui_kit::panels::{WorkbenchIcon, icon_button, labeled_icon_button_sized};
use rspice_ui_kit::theme::{self, FontWeight};
use rspice_ui_kit::tokens::{self, Tokens};
use rspice_ui_kit::widgets::Problem;
use rspice_ui_kit::widgets::table::{
    Align, CELL_PAD, Cell, CellEditor, Column, DataTable, EditOutcome, LineHeights, RowKey,
    Selection, TABLE_EDGE_INSET, TableResponse, TableState, fitted_standard_width,
};
use rspice_ui_kit::widgets::{menu_popup, menu_popup_at};

/// Height of the bar over the table.
pub const BAR_HEIGHT: f32 = 24.0;
/// Widths of the bar's presses.
const MORE_WIDTH: f32 = 22.0;
const DELETE_WIDTH: f32 = 84.0;
const ADD_WIDTH: f32 = 72.0;
/// The table's columns, in order: the point's number, its time, its level,
/// and any column the caller adds after them.
const TIME_COLUMN: usize = 1;
const LEVEL_COLUMN: usize = 2;

/// The words a table is drawn and announced with, in its caller's language.
pub trait PointsWords {
    /// The time column's head.
    fn time(&self) -> String;
    /// The level column's head.
    fn level(&self) -> String;
    /// The bar's count of `points`.
    fn points(&self, points: usize) -> String;
    /// The bar's press that adds a point.
    fn add(&self) -> String;
    /// The row menu's row that adds a point after the selected ones.
    fn add_after(&self) -> String;
    /// The press and the row that delete the selected points.
    fn delete(&self) -> String;
    /// The bar's press that opens the rest of the row menu.
    fn more(&self) -> String;
    /// Why Delete is greyed with nothing selected.
    fn select_to_delete(&self) -> String;
    /// Why Delete is greyed with every point selected.
    fn keep_one_point(&self) -> String;
    /// Why a move is greyed with nothing selected.
    fn select_first(&self) -> String;
    /// Why Move up is greyed on the first point.
    fn at_top(&self) -> String;
    /// Why Move down is greyed on the last point.
    fn at_bottom(&self) -> String;
    fn move_up(&self) -> String;
    fn move_down(&self) -> String;
    fn sort(&self) -> String;
    fn copy(&self) -> String;
    fn paste(&self) -> String;
    /// Why nothing was pasted.
    fn not_pasted(&self, reason: &str) -> String;
    /// Why what was typed into a `cell` cannot be its value.
    fn entry_refusal(&self, cell: PointCell, refusal: CellRefusal) -> String;
    /// The row that opens the caller's shift-and-scale panel, where it has one.
    fn shift_scale(&self) -> Option<String> {
        None
    }
    /// The bar menu's row that imports a file, where the caller offers one.
    fn import(&self) -> Option<String> {
        None
    }
}

/// The authored text read into rows: made when the text changes, and shared
/// by the bar, the table and the height the caller gives them.
#[derive(Debug)]
pub struct PointRows {
    /// Which reading this is: each reading of a changed text gets a new
    /// number, whatever changed the text.
    pub revision: u64,
    pub text: String,
    /// The level's unit, muted in its column's head.
    pub unit: String,
    pub table: PwlTable,
    /// The mark on each cell a problem is about, by its token's slot.
    marks: HashMap<usize, (Problem, String)>,
    keys: Vec<RowKey>,
}

impl PointRows {
    /// Read `text`, whose levels are in `unit`.
    pub fn read(text: &str, unit: &str) -> Self {
        static READINGS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let table = PwlTable::parse(text);
        let marks = problem_marks(&table.problems());
        let keys = (0..table.len() as u64).map(RowKey::Number).collect();
        Self {
            revision: READINGS.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            text: text.to_owned(),
            unit: unit.to_owned(),
            table,
            marks,
            keys,
        }
    }
}

/// A cell whose entry was refused: the table keeps the point as it was, and
/// the cell shows what was typed and why until it is edited again, or until
/// anything else rewrites the rows.
#[derive(Debug, Clone)]
struct Refused {
    slot: usize,
    text: String,
    reason: String,
    /// The reading of the rows it was typed into. A row deleted, added,
    /// moved, sorted or pasted, or an undo, puts another point in its slot.
    revision: u64,
}

/// What the table keeps between frames.
#[derive(Debug, Clone, Default)]
pub struct PointsView {
    pub table: TableState,
    refused: Option<Refused>,
    /// The cell to take the keyboard on the frame it opens.
    focus: Option<usize>,
    /// The table held the keyboard last frame: Ctrl+C, Alt+Up and Alt+Down
    /// are read before the table takes the arrows and the copy.
    focused: bool,
    /// The frame the row menu's Paste asked for the clipboard in.
    paste_asked: Option<u64>,
    /// The row menu, while it is raised: the row it was raised on, and where.
    menu: Option<(usize, egui::Pos2)>,
    /// Scroll the selected row into view on the next frame.
    pub reveal: bool,
}

impl PointsView {
    /// Forget a selection past the last of `rows`.
    pub fn keep_within(&mut self, rows: usize) {
        self.table.selection = self.table.selection.take().filter(|lead| lead.row < rows);
        self.table.others.retain(|other| other.row < rows);
    }

    /// The selected points, in order, of `rows`.
    pub fn selected(&self, rows: usize) -> Vec<usize> {
        let mut points = self
            .table
            .selected_rows()
            .into_iter()
            .filter(|point| *point < rows)
            .collect::<Vec<_>>();
        points.sort_unstable();
        points.dedup();
        points
    }

    /// Select `points`, the first of them the lead.
    pub fn select(&mut self, points: impl IntoIterator<Item = usize>) {
        let mut points = points.into_iter().map(|row| Selection {
            row,
            key: Some(RowKey::Number(row as u64)),
            column: None,
        });
        self.table.selection = points.next();
        self.table.others = points.collect();
        self.table.anchor = self.table.selection.clone();
        self.reveal = true;
    }
}

/// One change to the rows, asked for by the bar, the row menu, a key or the
/// caller.
#[derive(Debug, Clone, PartialEq)]
pub enum PointsOp {
    Add,
    Delete,
    Move(Move),
    Sort,
    Shift(Affine, Affine),
    OpenShift,
    Copy,
    AskPaste,
    Paste(String),
    Import,
}

/// What the reader did, for the caller who owns the text to carry out.
#[derive(Debug, Clone, PartialEq)]
pub enum PointsEvent {
    /// The cell at `slot` is open with `text` typed into it.
    TypeCell { slot: usize, text: String },
    /// The cell at `slot` closed on `text`, which the table takes.
    CommitCell { slot: usize, text: String },
    /// The open cell closed on nothing to write.
    CancelCell,
    /// The rows are now this text.
    SetPoints(String),
    /// The reader is on this point.
    SelectPoint(Option<usize>),
    /// Put this on the clipboard.
    Copy(String),
    /// A change the rows refused, and why.
    Refused { title: &'static str, reason: String },
    /// Say this to the reader.
    Said(String),
    /// Open the caller's shift-and-scale panel.
    OpenShift,
    /// Import a file into the table.
    Import,
}

/// A column the caller adds after the level, with each point's cell.
pub struct ExtraColumn<'a> {
    pub head: String,
    pub width: f32,
    /// Each point's words; an em dash where it has none.
    pub cells: &'a [String],
}

/// A PWL table's bar, table and row menu, drawn over the caller's rows.
pub struct PointsTable<'a> {
    /// The kit table's id.
    pub id: &'a str,
    pub rows: &'a PointRows,
    pub words: &'a dyn PointsWords,
    pub read_only: bool,
    /// The widths of the point numbers', the time and the level columns, for
    /// a caller that has measured them; each sized to what it holds when
    /// `None`, the widest point number then starting `inset` in.
    pub widths: Option<[f32; 3]>,
    pub extra: Option<ExtraColumn<'a>>,
    /// How far in from the table's edges its words stand: the bar's count
    /// on the left and its presses' end on the right, and the point
    /// numbers when the columns are sized to what they hold. A caller sets
    /// its own label column, so the words line up with what is drawn over
    /// and under the table; the head's band and the row rules still reach
    /// the edges.
    pub inset: f32,
}

impl PointsTable<'_> {
    /// The table's height with its rows: its head and every point.
    pub fn table_height(ui: &Ui, rows: usize) -> f32 {
        let lines = LineHeights::standard(&Tokens::get(ui.ctx()));
        lines.head + rows.max(1) as f32 * lines.row + 1.0
    }

    /// Why Delete cannot remove the selected points, if it cannot.
    fn delete_refusal(&self, selected: &[usize]) -> Option<String> {
        if selected.is_empty() {
            Some(self.words.select_to_delete())
        } else if selected.len() >= self.rows.table.len() {
            Some(self.words.keep_one_point())
        } else {
            None
        }
    }

    /// The bar over the table: how many points, then Add, Delete and the
    /// rest. Returns the count's words, which a caller's panel hangs from.
    pub fn bar(&self, ui: &mut Ui, view: &PointsView, ops: &mut Vec<PointsOp>) -> Option<Response> {
        let rows = self.rows.table.len();
        let selected = view.selected(rows);
        let mut anchor = None;
        let count = egui::RichText::new(self.words.points(rows))
            .font(theme::sans(tokens::FS_0, FontWeight::Medium))
            .color(Tokens::get(ui.ctx()).color.text_dim);
        // More, Delete and Add with the gaps between them, inside the inset.
        // A bar too narrow for them and the count's words shows Delete as its
        // mark alone.
        let presses_with =
            |delete: f32| MORE_WIDTH + delete + ADD_WIDTH + 2.0 * ui.spacing().item_spacing.x;
        let counted = ui
            .painter()
            .layout_no_wrap(
                self.words.points(rows),
                theme::sans(tokens::FS_0, FontWeight::Medium),
                egui::Color32::PLACEHOLDER,
            )
            .size()
            .x;
        let worded =
            2.0 * self.inset + counted + presses_with(DELETE_WIDTH) <= ui.available_width();
        let presses = presses_with(if worded { DELETE_WIDTH } else { MORE_WIDTH });
        split_row(
            ui,
            BAR_HEIGHT,
            if self.read_only {
                0.0
            } else {
                self.inset + presses
            },
            |ui| {
                ui.add_space(self.inset);
                anchor = Some(ui.add(egui::Label::new(count).truncate()));
            },
            |ui| {
                if self.read_only {
                    return;
                }
                ui.add_space(self.inset);
                let more = icon_button(
                    ui,
                    WorkbenchIcon::More,
                    &self.words.more(),
                    false,
                    Vec2::splat(MORE_WIDTH),
                );
                menu_popup(&more).show(|ui| {
                    if let Some(op) = self.menu_rows(ui, &selected, true) {
                        ops.push(op);
                        ui.close();
                    }
                });
                let refusal = self.delete_refusal(&selected);
                let delete = ui
                    .add_enabled_ui(refusal.is_none(), |ui| {
                        let words = self.words.delete();
                        if worded {
                            labeled_icon_button_sized(
                                ui,
                                WorkbenchIcon::Trash,
                                &words,
                                false,
                                DELETE_WIDTH,
                                22.0,
                            )
                        } else {
                            let side = Vec2::splat(MORE_WIDTH);
                            icon_button(ui, WorkbenchIcon::Trash, &words, false, side)
                        }
                    })
                    .inner;
                match refusal {
                    Some(refusal) => {
                        delete.on_disabled_hover_text(refusal);
                    }
                    None if delete.clicked() => ops.push(PointsOp::Delete),
                    None => {}
                }
                if labeled_icon_button_sized(
                    ui,
                    WorkbenchIcon::Add,
                    &self.words.add(),
                    false,
                    ADD_WIDTH,
                    22.0,
                )
                .clicked()
                {
                    ops.push(PointsOp::Add);
                }
            },
        );
        anchor
    }

    /// The rows the bar's More menu and the row menu share. Returns the one
    /// the reader chose.
    fn menu_rows(&self, ui: &mut Ui, selected: &[usize], bar: bool) -> Option<PointsOp> {
        let rows = self.rows.table.len();
        let words = self.words;
        let mut chosen = None;
        let mut row = |ui: &mut Ui, label: String, keys: &str, refusal: Option<String>, op| {
            let response = ui.add_enabled(
                refusal.is_none(),
                egui::Button::new(label).shortcut_text(keys),
            );
            match refusal {
                Some(refusal) => {
                    response.on_disabled_hover_text(refusal);
                }
                None if response.clicked() => chosen = Some(op),
                None => {}
            }
        };
        let nothing = selected.is_empty().then(|| words.select_first());
        row(ui, words.add_after(), "", None, PointsOp::Add);
        row(
            ui,
            words.delete(),
            "Del",
            self.delete_refusal(selected),
            PointsOp::Delete,
        );
        ui.separator();
        let top = (selected.first() == Some(&0)).then(|| words.at_top());
        let bottom =
            (selected.last().is_some_and(|last| last + 1 >= rows)).then(|| words.at_bottom());
        row(
            ui,
            words.move_up(),
            "Alt+Up",
            nothing.clone().or(top),
            PointsOp::Move(Move::Up),
        );
        row(
            ui,
            words.move_down(),
            "Alt+Down",
            nothing.or(bottom),
            PointsOp::Move(Move::Down),
        );
        row(ui, words.sort(), "", None, PointsOp::Sort);
        if let Some(shift) = words.shift_scale() {
            row(ui, shift, "", None, PointsOp::OpenShift);
        }
        ui.separator();
        row(ui, words.copy(), "Ctrl+C", None, PointsOp::Copy);
        row(ui, words.paste(), "Ctrl+V", None, PointsOp::AskPaste);
        if bar && let Some(import) = words.import() {
            ui.separator();
            row(ui, import, "", None, PointsOp::Import);
        }
        chosen
    }

    /// The table, with the cell `open` holds open for entry, and what its
    /// keys and cells asked for.
    ///
    /// Returns the table's response, and whether the open cell was left as
    /// it was.
    pub fn table(
        &self,
        ui: &mut Ui,
        view: &mut PointsView,
        open: Option<(usize, String)>,
        events: &mut Vec<PointsEvent>,
        ops: &mut Vec<PointsOp>,
    ) -> TableResponse {
        let rows = self.rows.table.len();
        let read_only = self.read_only;
        let (open_slot, mut open_text) = match open {
            Some((slot, text)) if slot / 2 < rows.max(1) => (Some(slot), Some(text)),
            _ => (None, None),
        };
        if view
            .refused
            .as_ref()
            .is_some_and(|refused| refused.revision != self.rows.revision)
        {
            view.refused = None;
        }

        // Keys the table would take as something else: read first, while the
        // table held the keyboard last frame and no cell is open.
        if view.focused && open_slot.is_none() {
            let (up, down, copy) = ui.input_mut(|input| {
                let up = input.consume_key(Modifiers::ALT, Key::ArrowUp);
                let down = input.consume_key(Modifiers::ALT, Key::ArrowDown);
                let copy_event = input
                    .events
                    .iter()
                    .any(|event| matches!(event, egui::Event::Copy));
                input
                    .events
                    .retain(|event| !matches!(event, egui::Event::Copy));
                let copy_key = input.consume_key(Modifiers::COMMAND, Key::C);
                (up, down, copy_event || copy_key)
            });
            if !read_only && up {
                ops.push(PointsOp::Move(Move::Up));
            }
            if !read_only && down {
                ops.push(PointsOp::Move(Move::Down));
            }
            if copy {
                ops.push(PointsOp::Copy);
            }
        }

        let columns = self.columns(ui);
        let typed_before = open_text.clone();
        let focus = open_slot.is_some() && view.focus.is_some() && view.focus == open_slot;
        if focus {
            view.focus = None;
        }
        let editor = open_slot
            .zip(open_text.as_mut())
            .map(|(slot, text)| CellEditor {
                row: slot / 2,
                column: column_of(slot),
                text,
                focus,
            });
        let refused = view.refused.clone();
        // As tall as its points, in a pane that scrolls.
        let height = Self::table_height(ui, rows);
        let response = DataTable::new(self.id, &columns, rows)
            .state(&mut view.table)
            .keys(&self.rows.keys)
            .standard_rows()
            .cell_selection()
            .multi_select()
            .takes_paste(!read_only)
            .max_height(height)
            .reveal_selection(std::mem::take(&mut view.reveal))
            .editing(editor)
            .show(ui, |point| self.point_cells(point, refused.as_ref()));
        view.focused = response.focused;

        // The open cell: what was typed goes to the caller as it is typed,
        // and is committed when the cell closes.
        if let (Some(slot), Some(text)) = (open_slot, open_text.as_ref())
            && response.edited.is_none()
            && Some(text) != typed_before.as_ref()
        {
            events.push(PointsEvent::TypeCell {
                slot,
                text: text.clone(),
            });
        }
        let mut next = None;
        match (response.edited, open_slot) {
            (Some(EditOutcome::Commit | EditOutcome::Left), Some(slot)) => {
                let text = open_text.unwrap_or_default();
                match pwl_table::cell_refusal(text.trim()) {
                    Some(refusal) => {
                        view.refused = Some(Refused {
                            slot,
                            text,
                            reason: self.words.entry_refusal(cell_of(slot), refusal),
                            revision: self.rows.revision,
                        });
                        events.push(PointsEvent::CancelCell);
                    }
                    None => {
                        if view
                            .refused
                            .as_ref()
                            .is_some_and(|refused| refused.slot == slot)
                        {
                            view.refused = None;
                        }
                        events.push(PointsEvent::CommitCell { slot, text });
                        if response.edited == Some(EditOutcome::Commit) {
                            next = onward(slot, rows, &response);
                        }
                    }
                }
            }
            (Some(EditOutcome::Cancel), _) => {
                view.refused = None;
                events.push(PointsEvent::CancelCell);
            }
            _ => {}
        }
        // A cell opened by a press, Enter, F2 or Tab, or the next one Enter
        // and Tab move on to.
        let opened = response
            .edit
            .filter(|(_, column)| matches!(*column, TIME_COLUMN | LEVEL_COLUMN))
            .map(|(row, column)| row * 2 + column - TIME_COLUMN);
        if !read_only && let Some(slot) = next.or(opened).filter(|slot| *slot / 2 < rows) {
            let text = view
                .refused
                .as_ref()
                .filter(|refused| refused.slot == slot)
                .map(|refused| refused.text.clone())
                .or_else(|| {
                    self.rows
                        .table
                        .cell(slot / 2, cell_of(slot))
                        .map(str::to_owned)
                })
                .unwrap_or_default();
            events.push(PointsEvent::TypeCell { slot, text });
            view.focus = Some(slot);
            view.table.selection = Some(Selection {
                row: slot / 2,
                key: Some(RowKey::Number((slot / 2) as u64)),
                column: Some(column_of(slot)),
            });
            view.table.others.clear();
            view.reveal = true;
        }

        if !read_only && response.delete && open_slot.is_none() {
            ops.push(PointsOp::Delete);
        }
        if let Some(request) = response.context_menu.as_ref()
            && request.cell.row < rows
        {
            if !view.table.is_selected(request.cell.row) {
                view.select([request.cell.row]);
            }
            view.menu = Some((request.cell.row, request.position));
            ui.ctx().request_repaint();
        }
        // A paste goes to an open cell's own field; else to the table when
        // it has the keyboard, or when the row menu's Paste asked for the
        // clipboard.
        let frame = ui.ctx().cumulative_frame_nr();
        let asked = view.paste_asked.is_some_and(|asked| frame <= asked + 2);
        if !asked {
            view.paste_asked = None;
        }
        if !read_only && open_slot.is_none() && (response.focused || asked) {
            let pasted = ui.input_mut(|input| {
                let text = input.events.iter().find_map(|event| match event {
                    egui::Event::Paste(text) => Some(text.clone()),
                    _ => None,
                });
                if text.is_some() {
                    input
                        .events
                        .retain(|event| !matches!(event, egui::Event::Paste(_)));
                }
                text
            });
            if let Some(text) = pasted {
                view.paste_asked = None;
                ops.push(PointsOp::Paste(text));
            }
        }
        response
    }

    /// The table's columns: the point's number, its time and its level, each
    /// head with its unit muted after it, then the caller's. A column of
    /// names is as wide as its head and its widest cell, never wider, so the
    /// columns pack to the left and what the row leaves stays after the last.
    fn columns(&self, ui: &Ui) -> Vec<Column> {
        let time = |width| {
            Column::name(self.words.time(), width)
                .note("s")
                .align(Align::Right)
                .unsortable()
        };
        let level = |width| {
            Column::name(self.words.level(), width)
                .note(self.rows.unit.as_str())
                .align(Align::Right)
                .unsortable()
        };
        let [index_width, time_width, level_width] = match self.widths {
            Some(widths) => widths,
            None => {
                let rows = self.rows.table.len();
                let fitted = |head: &str, cell: PointCell| {
                    let cells = (0..rows)
                        .map(|point| {
                            Cell::number(self.rows.table.cell(point, cell).unwrap_or_default())
                        })
                        .collect::<Vec<_>>();
                    fitted_standard_width(ui, head, &cells)
                };
                [
                    self.index_width(ui, rows),
                    fitted(&time(0.0).head_words(), PointCell::Time),
                    fitted(&level(0.0).head_words(), PointCell::Level),
                ]
            }
        };
        let mut columns = vec![
            Column::number("#", index_width).unsortable(),
            time(time_width),
            level(level_width),
        ];
        if let Some(extra) = &self.extra {
            columns.push(
                Column::name(extra.head.as_str(), extra.width)
                    .align(Align::Right)
                    .unsortable(),
            );
        }
        columns
    }

    /// The point numbers' column, wide enough that its widest words, the
    /// head or a number, start `inset` in: they stand on the column's right
    /// edge, as every count does.
    fn index_width(&self, ui: &Ui, rows: usize) -> f32 {
        let width = |text: String, font: egui::FontId| {
            ui.painter()
                .layout_no_wrap(text, font, egui::Color32::PLACEHOLDER)
                .size()
                .x
        };
        // The kit's head and standard-row fonts.
        let head = width(
            "#".to_owned(),
            theme::sans(tokens::FS_0, FontWeight::Medium),
        );
        let widest = (1..=rows.max(1))
            .map(|point| {
                width(
                    point.to_string(),
                    theme::sans(tokens::FS_1, FontWeight::Regular),
                )
            })
            .fold(head, f32::max);
        self.inset.max(TABLE_EDGE_INSET) + widest + CELL_PAD
    }

    /// One row's cells.
    fn point_cells(&self, point: usize, refused: Option<&Refused>) -> Vec<Cell> {
        let rows = self.rows;
        let value = |cell: PointCell| {
            let slot = point * 2 + usize::from(cell == PointCell::Level);
            let mut shown = match refused.filter(|refused| refused.slot == slot) {
                Some(refused) => Cell::number(refused.text.clone())
                    .marked(Problem::Failure)
                    .hint(refused.reason.clone()),
                None => {
                    let shown = Cell::number(rows.table.cell(point, cell).unwrap_or_default());
                    match rows.marks.get(&slot) {
                        Some((mark, message)) => shown.marked(*mark).hint(message.as_str()),
                        None => shown,
                    }
                }
            };
            if !self.read_only {
                shown = shown.editable();
            }
            shown
        };
        let mut cells = vec![
            Cell::faint((point + 1).to_string()),
            value(PointCell::Time),
            value(PointCell::Level),
        ];
        if let Some(extra) = &self.extra {
            cells.push(match extra.cells.get(point) {
                Some(words) if words != "\u{2014}" => Cell::number(words.clone()).dimmed(),
                _ => Cell::faint("\u{2014}"),
            });
        }
        cells
    }

    /// The row menu, while it is raised.
    pub fn row_menu(&self, ui: &Ui, view: &mut PointsView, ops: &mut Vec<PointsOp>) {
        let Some((_, position)) = view.menu else {
            return;
        };
        if self.read_only {
            view.menu = None;
            return;
        }
        let selected = view.selected(self.rows.table.len());
        let menu_id = egui::Id::new((self.id, "menu"));
        let mut open = true;
        let mut chosen = None;
        menu_popup_at(
            menu_id,
            ui.ctx().clone(),
            egui::PopupAnchor::Position(position),
            // The layer it opens from, so a greyed row's reason shows on
            // hover.
            ui.layer_id(),
        )
        .open_bool(&mut open)
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .show(|ui| {
            chosen = self.menu_rows(ui, &selected, false);
        });
        if !open || chosen.is_some() {
            view.menu = None;
        }
        ops.extend(chosen);
    }

    /// Carry out one change to the rows.
    pub fn run(&self, ui: &Ui, view: &mut PointsView, op: PointsOp, events: &mut Vec<PointsEvent>) {
        let rows = self.rows.table.len();
        let selected = view.selected(rows);
        let mut table = self.rows.table.clone();
        match op {
            PointsOp::Add => {
                let after = selected.last().copied().or(rows.checked_sub(1));
                let at = table.insert_after(after);
                set_rows(events, view, &table, vec![at]);
            }
            PointsOp::Delete => {
                if selected.is_empty() {
                    return;
                }
                // Delete is greyed with this on screen; the key says it too.
                if selected.len() >= rows {
                    events.push(PointsEvent::Said(self.words.keep_one_point()));
                    return;
                }
                table.remove(&selected);
                let at = selected[0].min(table.len().saturating_sub(1));
                set_rows(events, view, &table, vec![at]);
            }
            PointsOp::Move(to) => {
                let moved = table.move_points(&selected, to);
                if table != self.rows.table {
                    set_rows(events, view, &table, moved);
                }
            }
            PointsOp::Sort => match table.sort_by_time() {
                Ok(()) if table != self.rows.table => set_rows(events, view, &table, Vec::new()),
                Ok(()) => {}
                Err(reason) => events.push(PointsEvent::Refused {
                    title: "Points not sorted",
                    reason,
                }),
            },
            PointsOp::Shift(time, level) => match table.transform(time, level) {
                Ok(()) if table != self.rows.table => set_rows(events, view, &table, selected),
                Ok(()) => {}
                Err(reason) => events.push(PointsEvent::Refused {
                    title: "Points not shifted",
                    reason,
                }),
            },
            PointsOp::OpenShift => events.push(PointsEvent::OpenShift),
            PointsOp::Copy => {
                let points = if selected.is_empty() {
                    (0..rows).collect()
                } else {
                    selected
                };
                events.push(PointsEvent::Copy(table.copied(&points)));
            }
            PointsOp::AskPaste => {
                view.paste_asked = Some(ui.ctx().cumulative_frame_nr());
                rspice_ui_kit::input::request_paste(ui.ctx());
            }
            PointsOp::Paste(text) => match pwl_table::pasted_points(&text) {
                Ok(points) => {
                    // Every row selected is the whole table replaced; else
                    // the points go over the rows from the first selected
                    // down, or after the last row when none is.
                    let range = if !selected.is_empty() && selected.len() == rows {
                        let count = points.len();
                        table = PwlTable::of(points);
                        0..count
                    } else {
                        table.paste(selected.first().copied().unwrap_or(rows), points)
                    };
                    set_rows(events, view, &table, range.collect());
                }
                Err(reason) => events.push(PointsEvent::Refused {
                    title: "Nothing pasted",
                    reason: self.words.not_pasted(&reason),
                }),
            },
            PointsOp::Import => events.push(PointsEvent::Import),
        }
    }
}

/// Write `table` as the points and select `points` in it.
fn set_rows(
    events: &mut Vec<PointsEvent>,
    view: &mut PointsView,
    table: &PwlTable,
    points: Vec<usize>,
) {
    events.push(PointsEvent::SetPoints(table.text()));
    events.push(PointsEvent::SelectPoint(points.first().copied()));
    view.select(points);
}

/// The cell Enter or Tab moves on to from `slot`: Tab across the row and on
/// to the next row's time, Shift+Tab back, Enter down the same column.
fn onward(slot: usize, rows: usize, response: &TableResponse) -> Option<usize> {
    if let Some((row, column)) = response.edit {
        return Some(row * 2 + column.checked_sub(TIME_COLUMN)?);
    }
    match response.tabbed_past {
        Some((row, 1)) => (row + 1 < rows).then_some((row + 1) * 2),
        Some((row, _)) => row.checked_sub(1).map(|row| row * 2 + 1),
        None => (slot / 2 + 1 < rows).then_some(slot + 2),
    }
}

/// The table column a token's cell stands in.
const fn column_of(slot: usize) -> usize {
    TIME_COLUMN + slot % 2
}

/// Which of a point's cells a token is.
pub const fn cell_of(slot: usize) -> PointCell {
    if slot.is_multiple_of(2) {
        PointCell::Time
    } else {
        PointCell::Level
    }
}

/// The mark on each cell a problem is about, by its token's slot.
fn problem_marks(problems: &[PointProblem]) -> HashMap<usize, (Problem, String)> {
    let mut marks = HashMap::new();
    for problem in problems {
        let slot = problem.point * 2 + usize::from(problem.cell == PointCell::Level);
        let mark = match problem.severity {
            Severity::Error => Problem::Failure,
            Severity::Warning => Problem::Warning,
        };
        marks
            .entry(slot)
            .or_insert_with(|| (mark, problem.message.clone()));
    }
    marks
}

/// A row `height` tall: `leading` from its left edge, and `trailing`, given
/// `trailing_width`, from its right edge.
fn split_row(
    ui: &mut Ui,
    height: f32,
    trailing_width: f32,
    leading: impl FnOnce(&mut Ui),
    trailing: impl FnOnce(&mut Ui),
) {
    use egui::{Rect, Sense, UiBuilder};
    let available = ui.available_rect_before_wrap();
    if available.width() <= 1.0 || available.height() <= 1.0 {
        return;
    }
    let height = height.min(available.height());
    let (rect, _) = ui.allocate_exact_size(Vec2::new(available.width(), height), Sense::hover());
    // A trailing group narrower than one icon button is not a group, so the
    // row keeps its leading half whole and drops it rather than handing it a
    // sliver nothing fits in.
    let trailing_width = trailing_width.clamp(0.0, (rect.width() - 48.0).max(0.0));
    let trailing_width = if trailing_width < 24.0 {
        0.0
    } else {
        trailing_width
    };
    let lead = Rect::from_min_max(
        rect.min,
        egui::pos2(rect.right() - trailing_width, rect.bottom()),
    );
    let tail = Rect::from_min_max(egui::pos2(lead.right(), rect.top()), rect.max);
    let clip = ui.clip_rect();
    let mut lead_ui = ui.new_child(UiBuilder::new().max_rect(lead));
    lead_ui.set_clip_rect(clip.intersect(lead));
    lead_ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), leading);
    if tail.width() < 24.0 {
        return;
    }
    let mut tail_ui = ui.new_child(UiBuilder::new().max_rect(tail));
    tail_ui.set_clip_rect(clip.intersect(tail));
    tail_ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), trailing);
}
