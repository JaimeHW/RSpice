//! The pin table: a symbol's pins as rows, edited in place.
//!
//! Every cell edits the field the inspector edits on one pin, by the
//! inspector's own rules. Select rows, edit a cell, and every selected row
//! takes the value as one undo step named for what it did. The rows the
//! table selects are the pins the canvas selects: the two are one
//! selection. The rows stand in netlist order, which Move earlier and Move
//! later change.

use std::collections::BTreeSet;

use egui::{Context, Grid, Key, Modifiers, RichText, ScrollArea, Shape, TextEdit, Ui, Vec2};
use rspice_design::symbol::SymbolDocument;
use rspice_schematic_editor::symbol_editor::pin_table::{
    PinTableColumn, PinTableEdit, move_pins, set_pin_cells,
};
use rspice_schematic_editor::symbol_editor::session::SymbolSelection;

use crate::state::ViewType;
use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};
use crate::ui::widgets::{
    Button, Dialog, DialogChoice, DialogInitialFocus, DialogSize, select_with_response,
};
use crate::workbench::SymbolCommitIntent;
use crate::workbench::app::actions::workspace::read_only_master_message;
use crate::workbench::app::actions::workspace::symbol_document::{
    SymbolUiState, commit_active_symbol_edit, load_active_symbol_editor_metadata,
    record_symbol_edit,
};
use crate::workbench::app_state::Model;
use crate::workbench::state::WorkbenchSession;

/// A cell of the pin table being edited: the rows the edit sets, the
/// column, and the text typed or picked so far. A row is its pin's netlist
/// place.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PinCellEdit {
    pub(crate) rows: Vec<usize>,
    pub(crate) row: usize,
    pub(crate) column: PinTableColumn,
    pub(crate) text: String,
    /// The editor has taken the keyboard, or opened its list.
    pub(crate) begun: bool,
}

/// The pin table while it is open: the rows it selects, the cell the
/// keyboard is on, and the cell being edited.
#[derive(Debug, Clone, Default)]
pub struct PinTableDialogState {
    pub open: bool,
    /// The selected rows, each its pin's netlist place.
    pub(crate) selected_rows: BTreeSet<usize>,
    pub(crate) active_cell: Option<(usize, usize)>,
    pub(crate) focus_cell: Option<(usize, usize)>,
    /// The cell being edited, if any.
    pub pin_edit: Option<PinCellEdit>,
    /// The row a Shift+click selects the run from.
    pub(crate) pin_anchor: Option<usize>,
    pub(crate) error: Option<String>,
}

impl PinTableDialogState {
    pub(crate) fn close(&mut self) {
        *self = Self::default();
    }
}

/// Open the pin table over the symbol in front.
pub fn open_pin_table_dialog(dialog: &mut PinTableDialogState) {
    if !dialog.open {
        *dialog = PinTableDialogState {
            open: true,
            ..PinTableDialogState::default()
        };
    }
}

#[derive(Debug, Clone)]
enum BodyAction {
    /// Set one column of the pins these rows stand for.
    EditPins {
        rows: Vec<usize>,
        column: PinTableColumn,
        text: String,
    },
    /// Move the selected pins one netlist place.
    MovePins { later: bool },
}

/// One pin as a row: each column's cell as the inspector reads the field.
type PinRow = [String; PinTableColumn::ALL.len()];

/// The symbol's pins as rows, in netlist order.
fn pin_rows(document: &SymbolDocument) -> Vec<PinRow> {
    (0..document.pins.len())
        .map(|index| PinTableColumn::ALL.map(|column| column.value(document, index)))
        .collect()
}

/// The rows of the pins the canvas selects.
fn selected_pin_rows(document: &SymbolDocument, selection: &SymbolSelection) -> BTreeSet<usize> {
    document
        .pins
        .iter()
        .enumerate()
        .filter(|(_, pin)| {
            selection
                .pins
                .iter()
                .any(|name| name.eq_ignore_ascii_case(&pin.name))
        })
        .map(|(index, _)| index)
        .collect()
}

/// The pins the rows `rows` stand for, in netlist order.
fn pin_names(document: &SymbolDocument, rows: &[usize]) -> Vec<String> {
    let mut indices = rows
        .iter()
        .copied()
        .filter(|index| *index < document.pins.len())
        .collect::<Vec<_>>();
    indices.sort_unstable();
    indices.dedup();
    indices
        .into_iter()
        .map(|index| document.pins[index].name.clone())
        .collect()
}

/// The pin table over the symbol in front, and what its cells edit.
pub struct PinTable<'a> {
    pub(in crate::workbench) dialog: &'a mut PinTableDialogState,
    pub(in crate::workbench) model: &'a mut Model,
    pub(in crate::workbench) symbol: &'a mut SymbolUiState,
    pub(in crate::workbench) workbench: &'a mut WorkbenchSession,
}

impl PinTable<'_> {
    pub fn render_pin_table_dialog(&mut self, ctx: &Context) {
        if !self.dialog.open {
            return;
        }
        // The table is the symbol's in front: with no symbol in front there
        // is nothing for it to show.
        if self.model.workspace.content.active_view_type() != Some(ViewType::Symbol) {
            self.dialog.close();
            return;
        }
        let document = self.model.load_active_symbol_document().unwrap_or_default();
        let rows = pin_rows(&document);
        self.take_canvas_pin_selection(&document);
        let selected_before = self.dialog.selected_rows.clone();

        let mut action = None;
        // A cell edit is kept as it is made, one undo step each, so the
        // table has nothing to apply or cancel: Done closes it.
        let choice = Dialog::new("Pin table", "Done")
            .description(
                "Edit the symbol's pins: select rows, then edit a cell to set it on every \
                 selected pin.",
            )
            .size(DialogSize::WideWorkflow)
            .overlay_scrollbar()
            .initial_focus(DialogInitialFocus::BodyControl)
            // Enter in the table edits a cell or keeps the value typed in it.
            .primary_on_enter(false)
            // The rows take whatever height the surface has and scroll
            // inside it.
            .fill_available_height()
            .manual_body_scroll()
            .show_with_initial_body_focus(ctx, |ui| {
                action = body(ui, &rows, self.dialog);
                // The body is the surface's whole track, so the footer stays
                // at the surface's foot however tall the rows come out.
                ui.expand_to_include_rect(ui.max_rect());
                Some(ui.make_persistent_id("pin-table-first"))
            });

        self.give_canvas_pin_selection(&document, &selected_before);
        match action {
            Some(BodyAction::EditPins { rows, column, text }) => {
                self.edit_symbol_pins(&rows, column, &text);
            }
            Some(BodyAction::MovePins { later }) => self.move_symbol_pins(later),
            None => {}
        }

        match choice {
            // Escape while a cell is edited drops the edit, not the table.
            DialogChoice::Cancelled if self.dialog.pin_edit.is_some() => {
                self.dialog.pin_edit = None;
                self.dialog.focus_cell = self.dialog.active_cell;
            }
            DialogChoice::Primary | DialogChoice::Ghost | DialogChoice::Cancelled => {
                self.dialog.close();
            }
            DialogChoice::Secondary | DialogChoice::None => {}
        }
    }

    /// Before the table draws: its rows select the pins the canvas selects.
    fn take_canvas_pin_selection(&mut self, document: &SymbolDocument) {
        self.dialog.selected_rows =
            selected_pin_rows(document, &self.symbol.editor.effective_selection());
    }

    /// After the table draws: the canvas selects the pins its rows select,
    /// where the reader changed them.
    fn give_canvas_pin_selection(&mut self, document: &SymbolDocument, before: &BTreeSet<usize>) {
        if self.dialog.selected_rows == *before {
            return;
        }
        let pins = self
            .dialog
            .selected_rows
            .iter()
            .filter_map(|index| document.pins.get(*index))
            .map(|pin| pin.name.clone())
            .collect();
        self.symbol.editor.set_selection(SymbolSelection {
            pins,
            ..SymbolSelection::default()
        });
    }

    /// Set `column` of the pins `rows` stand for to `text`.
    fn edit_symbol_pins(&mut self, rows: &[usize], column: PinTableColumn, text: &str) {
        self.apply_pin_table_edit(rows, |document, pins| {
            set_pin_cells(document, pins, column, text)
        });
    }

    /// Move the pins the selected rows stand for one netlist place.
    fn move_symbol_pins(&mut self, later: bool) {
        let rows = self
            .dialog
            .selected_rows
            .iter()
            .copied()
            .collect::<Vec<_>>();
        self.apply_pin_table_edit(&rows, |document, pins| Ok(move_pins(document, pins, later)));
    }

    /// One table edit of the active symbol: recorded as one undo step,
    /// published as the inspector publishes, and left selected.
    fn apply_pin_table_edit(
        &mut self,
        rows: &[usize],
        edit: impl FnOnce(&mut SymbolDocument, &[String]) -> Result<Option<PinTableEdit>, String>,
    ) {
        if self.model.active_view_read_only() {
            self.dialog.error = Some(read_only_master_message(self.model));
            return;
        }
        let loaded = self.model.load_active_symbol_document().and_then(|before| {
            load_active_symbol_editor_metadata(self.model, &before)
                .map(|metadata| (before, metadata))
        });
        let (before, metadata) = match loaded {
            Ok(loaded) => loaded,
            Err(error) => {
                self.dialog.error = Some(error);
                return;
            }
        };
        let pins = pin_names(&before, rows);
        let mut document = before.clone();
        let outcome = match edit(&mut document, &pins) {
            Ok(Some(outcome)) => outcome,
            Ok(None) => {
                self.dialog.error = None;
                return;
            }
            Err(reason) => {
                self.dialog.error = Some(reason);
                return;
            }
        };
        record_symbol_edit(self.symbol, self.model, &before, &outcome.step);
        let intent = SymbolCommitIntent {
            renames: outcome.renames,
        };
        if let Err(error) = commit_active_symbol_edit(
            self.symbol,
            self.model,
            self.workbench,
            &document,
            &metadata,
            &intent,
        ) {
            self.dialog.error = Some(error);
            return;
        }
        self.dialog.error = None;
        self.symbol.editor.set_selection(SymbolSelection {
            pins: outcome.pins.into_iter().collect(),
            ..SymbolSelection::default()
        });
        self.workbench.prompt(outcome.step);
    }
}

/// The table's body: how many rows there are with the verbs that reorder
/// them, then the rows, which take the height left, and a refusal under
/// them when an edit was refused.
fn body(ui: &mut Ui, rows: &[PinRow], state: &mut PinTableDialogState) -> Option<BodyAction> {
    let tokens = Tokens::get(ui.ctx());
    let count = match rows.len() {
        1 => "1 row".to_owned(),
        count => format!("{count} rows"),
    };
    let selected = !state.selected_rows.is_empty();
    let reorder = heading_row(ui, &count, |ui| reorder_verbs(ui, selected));
    // The rows take the height left, less a line for a refusal under them.
    let error_line = if state.error.is_some() {
        tokens.metrics.ctl_h + ui.spacing().item_spacing.y
    } else {
        0.0
    };
    let height = ui.available_height() - error_line;
    let grid_action = pin_grid(ui, rows, state, height);
    if let Some(error) = &state.error {
        ui.colored_label(tokens.color.err, error);
    }
    grid_action.or(reorder)
}

/// A section's heading, in the kit's subsection face, with its verbs at the
/// row's trailing end.
fn heading_row<R>(ui: &mut Ui, title: &str, verbs: impl FnOnce(&mut Ui) -> R) -> R {
    let tokens = Tokens::get(ui.ctx());
    ui.horizontal(|ui| {
        ui.set_min_height(tokens.metrics.ctl_h);
        ui.label(
            RichText::new(title)
                .font(theme::sans(tokens::FS_0, FontWeight::SemiBold))
                .color(tokens.color.text_faint),
        );
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), verbs)
            .inner
    })
    .inner
}

/// The pin table's verbs: the selected pins one netlist place earlier or
/// later.
fn reorder_verbs(ui: &mut Ui, selected: bool) -> Option<BodyAction> {
    let later = Button::new("Move later")
        .enabled(selected)
        .show(ui)
        .on_hover_text("Move the selected pins one netlist place later (Alt+Down)")
        .clicked();
    let earlier = Button::new("Move earlier")
        .enabled(selected)
        .show(ui)
        .on_hover_text("Move the selected pins one netlist place earlier (Alt+Up)")
        .clicked();
    if earlier {
        Some(BodyAction::MovePins { later: false })
    } else if later {
        Some(BodyAction::MovePins { later: true })
    } else {
        None
    }
}

/// The pin table's rows, each cell editable: double-click a cell, or press
/// Enter or F2 on it, to edit it; Enter or a click away keeps the value and
/// Escape drops it. A click selects its row, Ctrl+click adds or removes
/// one, Shift+click selects the run from the last row clicked; a click on a
/// selected row keeps the selection, so the cell edits every selected pin.
/// The headings and rows take `height` and the rows scroll inside it.
fn pin_grid(
    ui: &mut Ui,
    rows: &[PinRow],
    state: &mut PinTableDialogState,
    height: f32,
) -> Option<BodyAction> {
    let tokens = Tokens::get(ui.ctx());
    let top = ui.cursor().top();
    if rows.is_empty() {
        ui.label(RichText::new("This symbol has no pins.").color(tokens.color.text_dim));
        return None;
    }

    const CHECK_WIDTH: f32 = 28.0;
    const GAP: f32 = 8.0;
    const CELL_HEIGHT: f32 = 24.0;
    const ROW_STRIDE: f32 = 28.0;
    let headings = PinTableColumn::ALL.map(|column| {
        column.unit().map_or_else(
            || column.label().to_owned(),
            |unit| format!("{} [{unit}]", column.label()),
        )
    });
    let gutter = theme::scroll_thumb_room(ui) + GAP;
    let room = (ui.available_width() - CHECK_WIDTH - GAP * headings.len() as f32 - gutter).max(0.0);
    let column_widths = content_column_widths(ui, rows, &headings, room);
    let mut action = None;
    Grid::new("symbol-pin-table-headings")
        .min_col_width(0.0)
        .spacing(Vec2::new(GAP, 4.0))
        .show(ui, |ui| {
            ui.allocate_exact_size(Vec2::new(CHECK_WIDTH, CELL_HEIGHT), egui::Sense::hover());
            for (heading, width) in headings.iter().zip(&column_widths) {
                table_cell(
                    ui,
                    Vec2::new(*width, CELL_HEIGHT),
                    heading,
                    TableCell::Heading,
                )
                .on_hover_text(heading.as_str());
            }
            ui.end_row();
        });
    let selection_fill = tokens.color.accent.gamma_multiply(0.10);
    // A selected row is tinted across its whole width, gaps and all.
    let row_width = CHECK_WIDTH + column_widths.iter().map(|width| width + GAP).sum::<f32>();
    let draw_rows = |ui: &mut Ui, visible: std::ops::Range<usize>| {
        Grid::new("symbol-pin-table-rows")
            .striped(true)
            .min_col_width(0.0)
            .spacing(Vec2::new(GAP, 4.0))
            .show(ui, |ui| {
                for row_index in visible {
                    let row = &rows[row_index];
                    let row_selected = state.selected_rows.contains(&row_index);
                    let row_fill = ui.painter().add(Shape::Noop);
                    let mut selected = row_selected;
                    let check_cell = ui.allocate_ui_with_layout(
                        Vec2::new(CHECK_WIDTH, CELL_HEIGHT),
                        egui::Layout::left_to_right(egui::Align::Center),
                        |ui| {
                            ui.set_min_size(Vec2::new(CHECK_WIDTH, CELL_HEIGHT));
                            ui.checkbox(&mut selected, "")
                        },
                    );
                    let check = check_cell.inner.on_hover_text("Select the pin");
                    if row_selected {
                        let row_rect = egui::Rect::from_min_size(
                            check_cell.response.rect.min,
                            Vec2::new(row_width, CELL_HEIGHT),
                        );
                        ui.painter()
                            .set(row_fill, Shape::rect_filled(row_rect, 2.0, selection_fill));
                    }
                    if check.changed() {
                        if selected {
                            state.selected_rows.insert(row_index);
                        } else {
                            state.selected_rows.remove(&row_index);
                        }
                        state.pin_anchor = Some(row_index);
                    }
                    for (column_index, ((column, width), text)) in PinTableColumn::ALL
                        .into_iter()
                        .zip(&column_widths)
                        .zip(row)
                        .enumerate()
                    {
                        let size = Vec2::new(*width, CELL_HEIGHT);
                        let editing = state
                            .pin_edit
                            .as_ref()
                            .is_some_and(|edit| edit.row == row_index && edit.column == column);
                        if editing {
                            if let Some(edited) = cell_editor(ui, size, state) {
                                action = Some(edited);
                            }
                            continue;
                        }
                        let active = state.active_cell == Some((row_index, column_index));
                        let response = table_cell(ui, size, text, TableCell::Value { active })
                            .on_hover_text(text);
                        if state.focus_cell == Some((row_index, column_index)) {
                            response.request_focus();
                            state.focus_cell = None;
                        }
                        if response.clicked() {
                            click_row(ui, rows.len(), state, row_index);
                            state.active_cell = Some((row_index, column_index));
                            response.request_focus();
                        }
                        let begin = response.double_clicked()
                            || (response.has_focus()
                                && ui.input(|input| {
                                    input.key_pressed(Key::F2)
                                        || (input.key_pressed(Key::Enter)
                                            && input.modifiers.is_none())
                                }));
                        if begin {
                            if !state.selected_rows.contains(&row_index) {
                                state.selected_rows = BTreeSet::from([row_index]);
                                state.pin_anchor = Some(row_index);
                            }
                            state.active_cell = Some((row_index, column_index));
                            state.pin_edit = Some(PinCellEdit {
                                rows: state.selected_rows.iter().copied().collect(),
                                row: row_index,
                                column,
                                text: text.clone(),
                                begun: false,
                            });
                            continue;
                        }
                        if response.has_focus()
                            && let Some(moved) =
                                cell_keys(ui, rows.len(), state, row_index, column_index)
                        {
                            action = Some(moved);
                        }
                    }
                    ui.end_row();
                }
            });
    };
    let headings_height = ui.cursor().top() - top;
    ScrollArea::vertical()
        .id_salt("symbol-pin-table-rows-scroll")
        .max_height((height - headings_height).max(ROW_STRIDE))
        .auto_shrink([false, true])
        .show_rows(ui, ROW_STRIDE, rows.len(), draw_rows);
    action
}

/// A click on a row's cell: the row alone, Ctrl+click toggles it,
/// Shift+click the run from the anchor; a plain click on a selected row
/// keeps the selection, so an edit of its cell reaches every selected pin.
fn click_row(ui: &Ui, row_count: usize, state: &mut PinTableDialogState, row_index: usize) {
    let modifiers = ui.input(|input| input.modifiers);
    if modifiers.command {
        if !state.selected_rows.remove(&row_index) {
            state.selected_rows.insert(row_index);
        }
        state.pin_anchor = Some(row_index);
    } else if modifiers.shift {
        let anchor = state
            .pin_anchor
            .filter(|anchor| *anchor < row_count)
            .unwrap_or(row_index);
        state.selected_rows = (anchor.min(row_index)..=anchor.max(row_index)).collect();
    } else {
        if !state.selected_rows.contains(&row_index) {
            state.selected_rows = BTreeSet::from([row_index]);
        }
        state.pin_anchor = Some(row_index);
    }
}

/// The keys a focused cell answers: arrows, Home and End move between
/// cells, Shift+Space selects the row, Alt+Up and Alt+Down move the selected
/// pins in netlist order.
fn cell_keys(
    ui: &Ui,
    row_count: usize,
    state: &mut PinTableDialogState,
    row_index: usize,
    column_index: usize,
) -> Option<BodyAction> {
    let last_row = row_count.saturating_sub(1);
    let last_column = PinTableColumn::ALL.len() - 1;
    if ui.input_mut(|input| input.consume_key(Modifiers::ALT, Key::ArrowUp)) {
        return Some(BodyAction::MovePins { later: false });
    }
    if ui.input_mut(|input| input.consume_key(Modifiers::ALT, Key::ArrowDown)) {
        return Some(BodyAction::MovePins { later: true });
    }
    let modifiers = ui.input(|input| input.modifiers);
    let target = ui.input(|input| {
        if input.key_pressed(Key::ArrowLeft) {
            Some((row_index, column_index.saturating_sub(1)))
        } else if input.key_pressed(Key::ArrowRight) {
            Some((row_index, (column_index + 1).min(last_column)))
        } else if input.key_pressed(Key::ArrowUp) {
            Some((row_index.saturating_sub(1), column_index))
        } else if input.key_pressed(Key::ArrowDown) {
            Some(((row_index + 1).min(last_row), column_index))
        } else if input.key_pressed(Key::Home) {
            Some((if modifiers.ctrl { 0 } else { row_index }, 0))
        } else if input.key_pressed(Key::End) {
            Some((
                if modifiers.ctrl { last_row } else { row_index },
                last_column,
            ))
        } else {
            None
        }
    });
    if let Some(target) = target {
        state.active_cell = Some(target);
        state.focus_cell = Some(target);
    }
    if modifiers.shift
        && ui.input(|input| input.key_pressed(Key::Space))
        && !state.selected_rows.insert(row_index)
    {
        state.selected_rows.remove(&row_index);
    }
    None
}

/// The editor in the cell being edited: a list of the column's values, or
/// a text field. Returns the edit once a value is picked or kept.
fn cell_editor(ui: &mut Ui, size: Vec2, state: &mut PinTableDialogState) -> Option<BodyAction> {
    let edit = state.pin_edit.as_mut()?;
    let column = edit.column;
    let salt = format!("symbol-pin-table-{}-{}", edit.row, column.id());
    if let Some(choices) = column.choices() {
        let options = choices.into_iter().map(str::to_owned).collect::<Vec<_>>();
        let popup = ui.make_persistent_id(("rspice.select", salt.as_str()));
        let opening = !edit.begun;
        if opening {
            egui::Popup::open_id(ui.ctx(), popup);
            edit.begun = true;
        }
        let output = select_with_response(ui, &salt, column.label(), &edit.text, &options, size.x);
        if opening {
            output.response.request_focus();
        }
        if let Some(picked) = output.picked {
            let edit = state.pin_edit.take()?;
            return Some(BodyAction::EditPins {
                rows: edit.rows,
                column,
                text: options[picked].clone(),
            });
        }
        if !opening && !egui::Popup::is_id_open(ui.ctx(), popup) {
            // The list closed with nothing picked: Escape, or a click away.
            state.pin_edit = None;
            state.focus_cell = state.active_cell;
        }
        return None;
    }
    let response = ui.add_sized(
        size,
        TextEdit::singleline(&mut edit.text)
            .id_salt(&salt)
            .font(theme::field_sans()),
    );
    if !edit.begun {
        // The value is selected whole, so typing replaces it.
        response.request_focus();
        let mut text_state =
            egui::text_edit::TextEditState::load(ui.ctx(), response.id).unwrap_or_default();
        text_state
            .cursor
            .set_char_range(Some(egui::text::CCursorRange::two(
                egui::text::CCursor::new(0),
                egui::text::CCursor::new(edit.text.chars().count()),
            )));
        text_state.store(ui.ctx(), response.id);
        edit.begun = true;
        return None;
    }
    if response.lost_focus() {
        let edit = state.pin_edit.take()?;
        state.focus_cell = state.active_cell;
        return Some(BodyAction::EditPins {
            rows: edit.rows,
            column,
            text: edit.text,
        });
    }
    None
}

/// Room a table cell keeps between its text and each of its edges.
const TABLE_CELL_PAD: f32 = 4.0;

fn table_cell_font(ui: &Ui, kind: TableCell) -> egui::FontId {
    match kind {
        TableCell::Heading => theme::sans(tokens::FS_0, FontWeight::SemiBold),
        TableCell::Value { .. } => egui::TextStyle::Body.resolve(ui.style()),
    }
}

/// Rows a column's width is measured over. Past this a table is a list to
/// search rather than read, and measuring every row each frame would cost
/// more than the rows it saves from elision.
const MEASURED_ROWS: usize = 512;

/// Every column as wide as its widest heading or value, so nothing is cut
/// while the table has room. Room left over is spread evenly; a table wider
/// than its room gives it up in proportion to width.
fn content_column_widths(ui: &Ui, rows: &[PinRow], headings: &[String], room: f32) -> Vec<f32> {
    let measure = |text: &str, kind: TableCell| {
        ui.painter()
            .layout_no_wrap(
                text.to_owned(),
                table_cell_font(ui, kind),
                egui::Color32::PLACEHOLDER,
            )
            .size()
            .x
    };
    let content = headings
        .iter()
        .enumerate()
        .map(|(column, heading)| {
            let widest_value = rows
                .iter()
                .take(MEASURED_ROWS)
                .map(|row| measure(&row[column], TableCell::Value { active: false }))
                .fold(0.0_f32, f32::max);
            (measure(heading, TableCell::Heading).max(widest_value) + 2.0 * TABLE_CELL_PAD).ceil()
        })
        .collect::<Vec<_>>();
    let total = content.iter().sum::<f32>().max(1.0);
    if total <= room {
        let extra = (room - total) / content.len().max(1) as f32;
        content
            .iter()
            .map(|width| (width + extra).floor())
            .collect()
    } else {
        content
            .iter()
            .map(|width| (width * room / total).floor())
            .collect()
    }
}

/// What a table cell holds.
#[derive(Clone, Copy)]
enum TableCell {
    /// A column's heading.
    Heading,
    /// A row's value, `active` while it is the cell the keyboard is on.
    Value { active: bool },
}

/// One cell of the table, exactly its column's share wide: its text from
/// the column's left edge, elided to the share, as a heading or as a value
/// that can be pressed and focused.
fn table_cell(ui: &mut Ui, size: Vec2, text: &str, kind: TableCell) -> egui::Response {
    const PAD: f32 = TABLE_CELL_PAD;
    let tokens = Tokens::get(ui.ctx());
    let sense = match kind {
        TableCell::Heading => egui::Sense::hover(),
        TableCell::Value { .. } => egui::Sense::click(),
    };
    let (rect, response) = ui.allocate_exact_size(size, sense);
    let font = table_cell_font(ui, kind);
    let color = match kind {
        TableCell::Heading => tokens.color.text_dim,
        TableCell::Value { .. } => tokens.color.text,
    };
    if let TableCell::Value { active } = kind {
        response.widget_info(|| {
            egui::WidgetInfo::selected(egui::WidgetType::Button, ui.is_enabled(), active, text)
        });
        let fill = if active {
            Some(tokens.color.accent.gamma_multiply(0.16))
        } else if response.hovered() {
            Some(tokens.color.bg_hover)
        } else {
            None
        };
        if let Some(fill) = fill {
            ui.painter().rect_filled(rect, 2.0, fill);
        }
        theme::paint_focus_ring(ui, &response, rect);
    } else {
        response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Label, true, text));
    }
    let mut job = egui::text::LayoutJob::simple_singleline(text.to_owned(), font, color);
    job.wrap = egui::text::TextWrapping::truncate_at_width((size.x - 2.0 * PAD).max(0.0));
    let galley = ui.painter().layout_job(job);
    ui.painter().galley(
        egui::pos2(rect.left() + PAD, rect.center().y - galley.size().y * 0.5),
        galley,
        color,
    );
    response
}
