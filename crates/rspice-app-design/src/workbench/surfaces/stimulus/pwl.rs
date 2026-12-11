//! The two shapes whose parameters are a table rather than a row of fields.
//!
//! An authored `PWL` is a list of points, and a list of points is a table:
//! the kit's table, each cell edited where it stands, with the plot above
//! marking the row the reader is on. The keys are a spreadsheet's: Enter goes
//! down and Tab across, Delete removes the selected rows, Alt+Up and Alt+Down
//! move them, and Ctrl+C and Ctrl+V copy and paste them as two columns. The
//! rows are [`PwlTable`]'s, the model the netlister checks a table with, so a
//! cell this table marks is the cell a run refuses, for the same reason.
//!
//! The authored text is edited token by token rather than reformatted. A time
//! someone wrote as `1m` stays `1m`: the table is a view of the text, and a
//! view that rewrote `1m` as `0.001` would be editing the card behind the
//! reader's back. The text is read into rows once each time it changes, not
//! once a frame, and only the rows in view are drawn.
//!
//! A file the reader picks with Import CSV… replaces the table, read as a
//! paste of the whole table is.

use std::sync::Arc;

use egui::{Key, Modifiers, Ui, Vec2};
use rspice_design::properties::pwl_table::{
    self, Affine, CellRefusal, Move, PointCell, PointProblem, PwlTable, Reading, Severity,
};
use rspice_ui_kit::widgets::table::{
    Cell, CellEditor, Column, DataTable, EditOutcome, LineHeights, RowKey, Selection, TableState,
};
use rspice_ui_kit::widgets::{AnchoredPanel, Button, Problem};

use crate::state::stimulus_library::definition::{StimulusDefinition, StimulusKind};
use crate::state::{PropertySheet, format_engineering_display};
use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};
use crate::workbench::MessageId;
use crate::workbench::design::DesignFeature;
use crate::workbench::framework::feature::Cx;
use crate::workbench::state::point_slot;

use super::super::super::design_system::{
    WorkbenchIcon, icon_button, labeled_icon_button_sized, problem_line,
    property_row_input_with_hint,
};
use super::data_file::{ImportInto, open_import};
use super::program::{field_grid, grid_height, quantity_unit};
use super::{Stage, StageAction};

/// The field an authored PWL table is stored in.
const POINTS_FIELD: &str = "pwl_data";
/// The kit table's id, and the root of what the table keeps between frames.
const TABLE_ID: &str = "workbench.stimulus.pwl.points";
/// The panel that shifts and scales every point.
const SHIFT_PANEL_ID: &str = "workbench.stimulus.pwl.shift";
const SHIFT_PANEL_WIDTH: f32 = 300.0;
/// Height of the bar over the table.
const ROW_HEIGHT: f32 = 24.0;
/// How many points the table shows before it scrolls. The plot above marks
/// the selected one, so the table is for editing a neighbourhood, not for
/// reading a hundred rows at once.
const VISIBLE_ROWS: usize = 8;
/// Air between the table and the scalar fields under it.
const TABLE_FOOT: f32 = 4.0;
/// Inset of the bar's words from the column's edge, a property row's label's.
const INSET: f32 = 10.0;
/// The table's columns, in order: the point's number, its time, its level,
/// and the slope into it.
const TIME_COLUMN: usize = 1;
const LEVEL_COLUMN: usize = 2;
const INDEX_WIDTH: f32 = 40.0;
const VALUE_WIDTH: f32 = 96.0;
const SLOPE_WIDTH: f32 = 96.0;

/// One change to the rows, asked for by the bar, the row menu or a key.
#[derive(Debug, Clone, PartialEq)]
enum Op {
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

/// The authored text read into rows: made when the text changes and shared by
/// the bar, the table and the height the band is given.
struct Parsed {
    /// Which reading this is: each reading of a changed text gets a new
    /// number, whatever changed the text.
    revision: u64,
    text: String,
    unit: &'static str,
    table: PwlTable,
    /// The mark on each cell a problem is about, by its token's slot.
    marks: std::collections::HashMap<usize, (Problem, String)>,
    slopes: Vec<String>,
    keys: Vec<RowKey>,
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

/// What the table keeps between frames, beside the stimulus's own state.
#[derive(Debug, Clone, Default)]
struct View {
    table: TableState,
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
    reveal: bool,
    /// The shift-and-scale panel's fields: time scale, time shift, level
    /// scale, level shift.
    shift: [String; 4],
}

/// The authored point table.
pub(super) fn points_editor(
    ui: &mut Ui,
    cx: &Cx<'_, DesignFeature>,
    stage: &Stage,
    sheet: &PropertySheet,
    actions: &mut Vec<StageAction>,
) {
    let stimulus = stage.held.id();
    let parsed = parsed(ui.ctx(), stage);
    let view_id = egui::Id::new((TABLE_ID, stimulus));
    let mut view = ui
        .data(|data| data.get_temp::<View>(view_id))
        .unwrap_or_default();
    let rows = parsed.table.len();
    view.table.selection = view.table.selection.take().filter(|lead| lead.row < rows);
    view.table.others.retain(|other| other.row < rows);
    if view.table.selected_row() != stage.selected_point {
        // The plot's marker chose a point: the table follows it.
        match stage.selected_point.filter(|point| *point < rows) {
            Some(point) => view.table.select(point, None),
            None => view.table.selection = None,
        }
        view.table.others.clear();
        view.reveal = true;
    }

    let mut ops = Vec::new();
    let anchor = bar(ui, cx, stage, &parsed, &view, &mut ops);
    if let Some(anchor) = &anchor {
        shift_panel(ui, cx, stage, anchor, &mut view, &mut ops);
    }
    let mut cells = Vec::new();
    table(ui, cx, stage, &parsed, &mut view, &mut cells, &mut ops);
    row_menu(ui, cx, stage, &parsed, &mut view, &mut ops);
    let mut trailing = Vec::new();
    for op in ops {
        run(ui, cx, stage, &parsed, &mut view, op, &mut trailing);
    }
    ui.data_mut(|data| data.insert_temp(view_id, view));
    actions.append(&mut cells);
    ui.add_space(TABLE_FOOT);
    field_grid(ui, cx, stage, &scalar_fields(sheet), actions);
    // A change to the rows goes after every field: a cell left by the same
    // press (a tap presses and releases in one frame) is committed into the
    // table it was typed into, not into whichever point holds its slot once
    // the rows have moved.
    actions.append(&mut trailing);
}

/// What [`points_editor`] will take in a column `width` wide.
pub(super) fn points_height(ui: &Ui, stage: &Stage, sheet: &PropertySheet, width: f32) -> f32 {
    let rows = parsed(ui.ctx(), stage).table.len();
    ROW_HEIGHT
        + table_height(ui, rows)
        + TABLE_FOOT
        + grid_height(ui, stage, &scalar_fields(sheet), width)
}

/// The table's height with `rows` points: its head and the rows it shows
/// before it scrolls.
fn table_height(ui: &Ui, rows: usize) -> f32 {
    let lines = LineHeights::standard(&Tokens::get(ui.ctx()));
    lines.head + rows.clamp(1, VISIBLE_ROWS) as f32 * lines.row + 1.0
}

/// The rows last read, and the working record they were read from.
#[derive(Clone)]
struct HeldRows {
    record: Arc<StimulusDefinition>,
    rows: Arc<Parsed>,
}

/// The stimulus's points as rows, read again only when the text has changed.
///
/// A frame handed the record the rows were read from shares them without
/// looking at the text; a new record with the same points shares them too,
/// after one comparison.
fn parsed(ctx: &egui::Context, stage: &Stage) -> Arc<Parsed> {
    let id = egui::Id::new((TABLE_ID, "parsed", stage.held.id()));
    let unit = quantity_unit(stage.working.kind());
    let held = ctx
        .data(|data| data.get_temp::<HeldRows>(id))
        .filter(|held| held.rows.unit == unit);
    if let Some(held) = &held
        && Arc::ptr_eq(&held.record, &stage.working)
    {
        return Arc::clone(&held.rows);
    }
    let text = stage.field(POINTS_FIELD);
    if let Some(held) = held.filter(|held| held.rows.text == text) {
        ctx.data_mut(|data| {
            data.insert_temp(
                id,
                HeldRows {
                    record: Arc::clone(&stage.working),
                    rows: Arc::clone(&held.rows),
                },
            );
        });
        return held.rows;
    }
    let table = PwlTable::parse(&text);
    let marks = problem_marks(&table.problems());
    let slopes = (0..table.len())
        .map(|point| slope(&table, point, unit))
        .collect();
    let keys = (0..table.len() as u64).map(RowKey::Number).collect();
    static READINGS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let parsed = Arc::new(Parsed {
        revision: READINGS.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        text,
        unit,
        table,
        marks,
        slopes,
        keys,
    });
    ctx.data_mut(|data| {
        data.insert_temp(
            id,
            HeldRows {
                record: Arc::clone(&stage.working),
                rows: Arc::clone(&parsed),
            },
        );
    });
    parsed
}

/// The fields a PWL card carries beside its table, in the sheet's order.
fn scalar_fields(sheet: &PropertySheet) -> Vec<&crate::state::PropertyDefinition> {
    ["td", "repeat", "r"]
        .iter()
        .filter_map(|name| sheet.get(name))
        .collect()
}

/// The selected points, in order.
fn selected_points(table: &TableState, rows: usize) -> Vec<usize> {
    let mut points = table
        .selected_rows()
        .into_iter()
        .filter(|point| *point < rows)
        .collect::<Vec<_>>();
    points.sort_unstable();
    points.dedup();
    points
}

/// Select `points`, the first of them the lead.
fn select_points(view: &mut View, points: impl IntoIterator<Item = usize>) {
    let mut points = points.into_iter().map(|row| Selection {
        row,
        key: Some(RowKey::Number(row as u64)),
        column: None,
    });
    view.table.selection = points.next();
    view.table.others = points.collect();
    view.table.anchor = view.table.selection.clone();
    view.reveal = true;
}

/// Why Delete cannot remove the selected points, if it cannot.
fn delete_refusal(cx: &Cx<'_, DesignFeature>, selected: &[usize], rows: usize) -> Option<String> {
    let messages = cx.wb.messages();
    if selected.is_empty() {
        Some(messages.text(MessageId::StimulusPwlSelectToDelete))
    } else if selected.len() >= rows {
        Some(messages.text(MessageId::StimulusPwlKeepOnePoint))
    } else {
        None
    }
}

/// The bar over the table: how many points, then Add, Delete and the rest.
/// Returns the count's words, which the shift panel hangs from.
fn bar(
    ui: &mut Ui,
    cx: &Cx<'_, DesignFeature>,
    stage: &Stage,
    parsed: &Parsed,
    view: &View,
    ops: &mut Vec<Op>,
) -> Option<egui::Response> {
    let messages = cx.wb.messages();
    let rows = parsed.table.len();
    let selected = selected_points(&view.table, rows);
    let mut anchor = None;
    super::split_row(
        ui,
        ROW_HEIGHT,
        if stage.read_only { 0.0 } else { 204.0 },
        |ui| {
            ui.add_space(INSET);
            anchor = Some(
                ui.add(
                    egui::Label::new(
                        egui::RichText::new(messages.format(
                            MessageId::StimulusPwlPoints,
                            &[("count", &rows.to_string())],
                        ))
                        .font(theme::sans(tokens::FS_0, FontWeight::Medium))
                        .color(Tokens::get(ui.ctx()).color.text_dim),
                    )
                    .truncate(),
                ),
            );
        },
        |ui| {
            if stage.read_only {
                return;
            }
            ui.add_space(INSET);
            let more = icon_button(
                ui,
                WorkbenchIcon::More,
                &messages.text(MessageId::StimulusPwlMore),
                false,
                Vec2::splat(22.0),
            );
            crate::ui::widgets::menu_popup(&more).show(|ui| {
                if let Some(op) = menu_rows(ui, cx, rows, &selected, true) {
                    ops.push(op);
                    ui.close();
                }
            });
            let refusal = delete_refusal(cx, &selected, rows);
            let delete = ui
                .add_enabled_ui(refusal.is_none(), |ui| {
                    labeled_icon_button_sized(
                        ui,
                        WorkbenchIcon::Trash,
                        &messages.text(MessageId::StimulusPwlDelete),
                        false,
                        84.0,
                        22.0,
                    )
                })
                .inner;
            match refusal {
                Some(refusal) => {
                    delete.on_disabled_hover_text(refusal);
                }
                None if delete.clicked() => ops.push(Op::Delete),
                None => {}
            }
            if labeled_icon_button_sized(
                ui,
                WorkbenchIcon::Add,
                &messages.text(MessageId::StimulusPwlAdd),
                false,
                72.0,
                22.0,
            )
            .clicked()
            {
                ops.push(Op::Add);
            }
        },
    );
    anchor
}

/// The rows the bar's More menu and the row menu share. Returns the one the
/// reader chose.
fn menu_rows(
    ui: &mut Ui,
    cx: &Cx<'_, DesignFeature>,
    rows: usize,
    selected: &[usize],
    import: bool,
) -> Option<Op> {
    let messages = cx.wb.messages();
    let mut chosen = None;
    let mut row = |ui: &mut Ui, id: MessageId, keys: &str, refusal: Option<String>, op: Op| {
        let response = ui.add_enabled(
            refusal.is_none(),
            egui::Button::new(messages.text(id)).shortcut_text(keys),
        );
        match refusal {
            Some(refusal) => {
                response.on_disabled_hover_text(refusal);
            }
            None if response.clicked() => chosen = Some(op),
            None => {}
        }
    };
    let nothing = selected
        .is_empty()
        .then(|| messages.text(MessageId::StimulusPwlSelectFirst));
    row(ui, MessageId::StimulusPwlAddAfter, "", None, Op::Add);
    row(
        ui,
        MessageId::StimulusPwlDelete,
        "Del",
        delete_refusal(cx, selected, rows),
        Op::Delete,
    );
    ui.separator();
    let top = (selected.first() == Some(&0)).then(|| messages.text(MessageId::StimulusPwlAtTop));
    let bottom = (selected.last().is_some_and(|last| last + 1 >= rows))
        .then(|| messages.text(MessageId::StimulusPwlAtBottom));
    row(
        ui,
        MessageId::StimulusPwlMoveUp,
        "Alt+Up",
        nothing.clone().or(top),
        Op::Move(Move::Up),
    );
    row(
        ui,
        MessageId::StimulusPwlMoveDown,
        "Alt+Down",
        nothing.or(bottom),
        Op::Move(Move::Down),
    );
    row(ui, MessageId::StimulusPwlSort, "", None, Op::Sort);
    row(
        ui,
        MessageId::StimulusPwlShiftScale,
        "",
        None,
        Op::OpenShift,
    );
    ui.separator();
    row(ui, MessageId::StimulusPwlCopy, "Ctrl+C", None, Op::Copy);
    row(
        ui,
        MessageId::StimulusPwlPaste,
        "Ctrl+V",
        None,
        Op::AskPaste,
    );
    if import {
        ui.separator();
        row(ui, MessageId::StimulusPwlImport, "", None, Op::Import);
    }
    chosen
}

/// The table, and what its keys and cells asked for.
fn table(
    ui: &mut Ui,
    cx: &Cx<'_, DesignFeature>,
    stage: &Stage,
    parsed: &Parsed,
    view: &mut View,
    actions: &mut Vec<StageAction>,
    ops: &mut Vec<Op>,
) {
    let messages = cx.wb.messages();
    let stimulus = stage.held.id();
    let rows = parsed.table.len();
    let open_slot = stage
        .editing_field
        .as_deref()
        .and_then(point_slot)
        .filter(|slot| *slot / 2 < rows.max(1));
    if view
        .refused
        .as_ref()
        .is_some_and(|refused| refused.revision != parsed.revision)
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
        if !stage.read_only && up {
            ops.push(Op::Move(Move::Up));
        }
        if !stage.read_only && down {
            ops.push(Op::Move(Move::Down));
        }
        if copy {
            ops.push(Op::Copy);
        }
    }

    let level_head = match stage.working.kind() {
        StimulusKind::Voltage => messages.text(MessageId::StimulusPwlLevel),
        StimulusKind::Current => messages.text(MessageId::StimulusPwlCurrent),
    };
    let columns = [
        Column::number("#", INDEX_WIDTH).unsortable(),
        Column::name(messages.text(MessageId::StimulusPwlTime), VALUE_WIDTH)
            .note("s")
            .align(rspice_ui_kit::widgets::table::Align::Right)
            .unsortable(),
        Column::name(level_head, VALUE_WIDTH)
            .note(parsed.unit)
            .align(rspice_ui_kit::widgets::table::Align::Right)
            .unsortable(),
        Column::name(messages.text(MessageId::StimulusPwlSlope), SLOPE_WIDTH)
            .align(rspice_ui_kit::widgets::table::Align::Right)
            .unsortable(),
    ];

    let mut open_text = open_slot.map(|slot| {
        cx.state
            .stimulus_editor
            .field_text(stimulus, &slot_field(slot))
            .unwrap_or_default()
            .to_owned()
    });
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
    let read_only = stage.read_only;
    let height = ui.available_height().min(table_height(ui, rows));
    let response = DataTable::new(TABLE_ID, &columns, rows)
        .state(&mut view.table)
        .keys(&parsed.keys)
        .standard_rows()
        .cell_selection()
        .multi_select()
        .max_height(height)
        .reveal_selection(std::mem::take(&mut view.reveal))
        .editing(editor)
        .show(ui, |point| {
            point_cells(parsed, point, refused.as_ref(), read_only)
        });
    view.focused = response.focused;
    // Escape in an open cell is the cell's: it drops what was typed and hands
    // the keyboard back to the table, and is no shortcut.
    if open_slot.is_some()
        && let Some(cell) = ui.memory(|memory| memory.focused())
        && let Some(cell) = ui.ctx().read_response(cell)
    {
        crate::workbench::app_state::report_escape_owner(&cell);
    }

    // The open cell: what was typed goes to the plot as it is typed, and is
    // committed when the cell closes.
    if let (Some(slot), Some(text)) = (open_slot, open_text.as_ref())
        && response.edited.is_none()
        && Some(text) != typed_before.as_ref()
    {
        actions.push(StageAction::TypeField {
            field: slot_field(slot),
            value: text.clone(),
        });
    }
    let mut next = None;
    match (response.edited, open_slot) {
        (Some(EditOutcome::Commit | EditOutcome::Left), Some(slot)) => {
            let text = open_text.unwrap_or_default();
            match entry_refusal(cx, slot, &text) {
                Some(reason) => {
                    view.refused = Some(Refused {
                        slot,
                        text,
                        reason,
                        revision: parsed.revision,
                    });
                    actions.push(StageAction::CancelField);
                }
                None => {
                    if view
                        .refused
                        .as_ref()
                        .is_some_and(|refused| refused.slot == slot)
                    {
                        view.refused = None;
                    }
                    actions.push(StageAction::CommitField {
                        field: slot_field(slot),
                        value: text,
                    });
                    if response.edited == Some(EditOutcome::Commit) {
                        next = onward(slot, rows, &response);
                    }
                }
            }
        }
        (Some(EditOutcome::Cancel), _) => {
            view.refused = None;
            actions.push(StageAction::CancelField);
        }
        _ => {}
    }
    // A cell opened by a press, Enter, F2 or Tab, or the next one Enter and
    // Tab move on to.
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
                parsed
                    .table
                    .cell(slot / 2, cell_of(slot))
                    .map(str::to_owned)
            })
            .unwrap_or_default();
        actions.push(StageAction::TypeField {
            field: slot_field(slot),
            value: text,
        });
        view.focus = Some(slot);
        view.table.selection = Some(Selection {
            row: slot / 2,
            key: Some(RowKey::Number((slot / 2) as u64)),
            column: Some(column_of(slot)),
        });
        view.table.others.clear();
        view.reveal = true;
    }
    if let Some(point) = view.table.selected_row()
        && stage.selected_point != Some(point)
    {
        actions.push(StageAction::SelectPoint(Some(point)));
    } else if view.table.selection.is_none() && stage.selected_point.is_some() {
        actions.push(StageAction::SelectPoint(None));
    }

    if !read_only && response.delete && open_slot.is_none() {
        ops.push(Op::Delete);
    }
    if let Some(request) = response.context_menu
        && request.cell.row < rows
    {
        if !view.table.is_selected(request.cell.row) {
            select_points(view, [request.cell.row]);
        }
        view.menu = Some((request.cell.row, request.position));
        ui.ctx().request_repaint();
    }
    // A paste goes to an open cell's own field; else to the table when it
    // has the keyboard, or when the row menu's Paste asked for the clipboard.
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
            ops.push(Op::Paste(text));
        }
    }
}

/// The cell Enter or Tab moves on to from `slot`: Tab across the row and on
/// to the next row's time, Shift+Tab back, Enter down the same column.
fn onward(
    slot: usize,
    rows: usize,
    response: &rspice_ui_kit::widgets::table::TableResponse,
) -> Option<usize> {
    if let Some((row, column)) = response.edit {
        return Some(row * 2 + column.checked_sub(TIME_COLUMN)?);
    }
    match response.tabbed_past {
        Some((row, 1)) => (row + 1 < rows).then_some((row + 1) * 2),
        Some((row, _)) => row.checked_sub(1).map(|row| row * 2 + 1),
        None => (slot / 2 + 1 < rows).then_some(slot + 2),
    }
}

/// The stimulus field one cell is typed into.
fn slot_field(slot: usize) -> String {
    format!("{POINTS_FIELD}.{slot}")
}

/// The table column a token's cell stands in.
const fn column_of(slot: usize) -> usize {
    TIME_COLUMN + slot % 2
}

/// Which of a point's cells a token is.
const fn cell_of(slot: usize) -> PointCell {
    if slot.is_multiple_of(2) {
        PointCell::Time
    } else {
        PointCell::Level
    }
}

/// Why what was typed into a cell cannot be its value, if it cannot. The
/// table keeps the point as it was: a point list has no spelling for an
/// empty cell, and writing `0` in its place would be a value nobody typed.
///
/// The cell takes what [`PwlTable::set`] takes, by the same rule, so a cell
/// that commits is a cell the table writes.
fn entry_refusal(cx: &Cx<'_, DesignFeature>, slot: usize, text: &str) -> Option<String> {
    let messages = cx.wb.messages();
    Some(match pwl_table::cell_refusal(text.trim())? {
        CellRefusal::Empty => {
            let cell = match cell_of(slot) {
                PointCell::Time => messages.text(MessageId::StimulusPwlTimeWord),
                PointCell::Level => messages.text(MessageId::StimulusPwlLevelWord),
            };
            messages.format(MessageId::StimulusPwlEmptyCell, &[("cell", &cell)])
        }
        CellRefusal::Several => messages.text(MessageId::StimulusPwlOneValue),
        CellRefusal::Unclosed(open) => {
            let close = if open == '{' { '}' } else { open };
            messages.format(
                MessageId::StimulusPwlUnclosed,
                &[("mark", &open.to_string()), ("close", &close.to_string())],
            )
        }
        CellRefusal::Stray(mark) => {
            messages.format(MessageId::StimulusPwlStray, &[("mark", &mark.to_string())])
        }
        CellRefusal::Parenthesis => messages.text(MessageId::StimulusPwlParenthesis),
    })
}

/// The mark on each cell a problem is about, by its token's slot.
fn problem_marks(problems: &[PointProblem]) -> std::collections::HashMap<usize, (Problem, String)> {
    let mut marks = std::collections::HashMap::new();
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

/// One row's cells.
fn point_cells(
    parsed: &Parsed,
    point: usize,
    refused: Option<&Refused>,
    read_only: bool,
) -> Vec<Cell> {
    let value = |cell: PointCell| {
        let slot = point * 2 + usize::from(cell == PointCell::Level);
        let mut shown = match refused.filter(|refused| refused.slot == slot) {
            Some(refused) => Cell::number(refused.text.clone())
                .marked(Problem::Failure)
                .hint(refused.reason.clone()),
            None => {
                let shown = Cell::number(parsed.table.cell(point, cell).unwrap_or_default());
                match parsed.marks.get(&slot) {
                    Some((mark, message)) => shown.marked(*mark).hint(message.as_str()),
                    None => shown,
                }
            }
        };
        if !read_only {
            shown = shown.editable();
        }
        shown
    };
    vec![
        Cell::faint((point + 1).to_string()),
        value(PointCell::Time),
        value(PointCell::Level),
        match parsed.slopes.get(point) {
            Some(slope) if slope != "\u{2014}" => Cell::number(slope.clone()).dimmed(),
            _ => Cell::faint("\u{2014}"),
        },
    ]
}

/// The row menu, while it is raised.
fn row_menu(
    ui: &Ui,
    cx: &Cx<'_, DesignFeature>,
    stage: &Stage,
    parsed: &Parsed,
    view: &mut View,
    ops: &mut Vec<Op>,
) {
    let Some((_, position)) = view.menu else {
        return;
    };
    if stage.read_only {
        view.menu = None;
        return;
    }
    let rows = parsed.table.len();
    let selected = selected_points(&view.table, rows);
    let menu_id = egui::Id::new((TABLE_ID, "menu"));
    let mut open = true;
    let mut chosen = None;
    crate::ui::widgets::menu_popup_at(
        menu_id,
        ui.ctx().clone(),
        egui::PopupAnchor::Position(position),
        // The layer it opens from, so a greyed row's reason shows on hover.
        ui.layer_id(),
    )
    .open_bool(&mut open)
    .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
    .show(|ui| {
        chosen = menu_rows(ui, cx, rows, &selected, false);
    });
    if !open || chosen.is_some() {
        view.menu = None;
    }
    ops.extend(chosen);
}

/// The panel that shifts and scales every point, while it is open.
fn shift_panel(
    ui: &Ui,
    cx: &Cx<'_, DesignFeature>,
    stage: &Stage,
    anchor: &egui::Response,
    view: &mut View,
    ops: &mut Vec<Op>,
) {
    let messages = cx.wb.messages();
    let panel = AnchoredPanel::new(SHIFT_PANEL_ID, SHIFT_PANEL_WIDTH);
    let level = match stage.working.kind() {
        StimulusKind::Voltage => messages.text(MessageId::StimulusPwlLevel),
        StimulusKind::Current => messages.text(MessageId::StimulusPwlCurrent),
    };
    let unit = quantity_unit(stage.working.kind());
    let labels = [
        messages.text(MessageId::StimulusPwlTimeScale),
        messages.format(MessageId::StimulusPwlTimeShift, &[("unit", "s")]),
        messages.format(MessageId::StimulusPwlLevelScale, &[("level", &level)]),
        messages.format(
            MessageId::StimulusPwlLevelShift,
            &[("level", &level), ("unit", unit)],
        ),
    ];
    let read = |text: &str, unset: f64| match text.trim() {
        "" => Some(unset),
        text => match pwl_table::reading(text) {
            Reading::Number(value) if value.is_finite() => Some(value),
            _ => None,
        },
    };
    // The fields are typed into in the body and read by Apply in the footer.
    let fields = std::cell::RefCell::new(&mut view.shift);
    let shown = panel.show(
        ui,
        anchor,
        |ui| {
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                ui.add_space(INSET);
                // The rule is the title's hover: under the fields it took the
                // room the window leaves below the bar, and the fields scrolled.
                ui.label(
                    egui::RichText::new(messages.text(MessageId::StimulusPwlShiftTitle))
                        .font(theme::sans(tokens::FS_0, FontWeight::Medium)),
                )
                .on_hover_text(messages.text(MessageId::StimulusPwlShiftNote));
            });
            ui.add_space(4.0);
        },
        |ui| {
            let mut fields = fields.borrow_mut();
            let scale = read(&fields[0], 1.0).and_then(pwl_table::time_scale_refusal);
            for (index, label) in labels.iter().enumerate() {
                let unset = if index.is_multiple_of(2) { "1" } else { "0" };
                let invalid =
                    read(&fields[index], 0.0).is_none() || (index == 0 && scale.is_some());
                property_row_input_with_hint(ui, label, &mut fields[index], unset, invalid);
            }
            if let Some(refusal) = &scale {
                problem_line(ui, Problem::Failure, refusal);
            }
        },
        |ui| {
            let fields = fields.borrow();
            let values = [
                read(&fields[0], 1.0),
                read(&fields[1], 0.0),
                read(&fields[2], 1.0),
                read(&fields[3], 0.0),
            ];
            let mut chosen = None;
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.add_space(INSET);
                let takes = values.iter().all(Option::is_some)
                    && values[0].and_then(pwl_table::time_scale_refusal).is_none();
                let apply = Button::new(&messages.text(MessageId::StimulusPwlApply))
                    .enabled(takes)
                    .show(ui);
                if apply.clicked()
                    && let [
                        Some(time_scale),
                        Some(time_shift),
                        Some(level_scale),
                        Some(level_shift),
                    ] = values
                {
                    chosen = Some(Some(Op::Shift(
                        Affine {
                            scale: time_scale,
                            offset: time_shift,
                        },
                        Affine {
                            scale: level_scale,
                            offset: level_shift,
                        },
                    )));
                }
                if Button::new(&messages.text(MessageId::StimulusPwlCancel))
                    .show(ui)
                    .clicked()
                {
                    chosen = Some(None);
                }
            });
            ui.add_space(6.0);
            chosen
        },
    );
    if let Some((_, _, Some(chosen))) = shown {
        egui::Popup::close_id(ui.ctx(), egui::Id::new(SHIFT_PANEL_ID));
        ops.extend(chosen);
    }
}

/// Carry out one change to the rows.
fn run(
    ui: &Ui,
    cx: &Cx<'_, DesignFeature>,
    stage: &Stage,
    parsed: &Parsed,
    view: &mut View,
    op: Op,
    trailing: &mut Vec<StageAction>,
) {
    let messages = cx.wb.messages();
    let rows = parsed.table.len();
    let selected = selected_points(&view.table, rows);
    let mut table = parsed.table.clone();
    match op {
        Op::Add => {
            let after = selected.last().copied().or(rows.checked_sub(1));
            let at = table.insert_after(after);
            set_rows(trailing, view, &table, vec![at]);
        }
        Op::Delete => {
            if selected.is_empty() {
                return;
            }
            // Delete is greyed with this on screen; the key says it too.
            if selected.len() >= rows {
                trailing.push(StageAction::Said(
                    messages.text(MessageId::StimulusPwlKeepOnePoint),
                ));
                return;
            }
            table.remove(&selected);
            let at = selected[0].min(table.len().saturating_sub(1));
            set_rows(trailing, view, &table, vec![at]);
        }
        Op::Move(to) => {
            let moved = table.move_points(&selected, to);
            if table != parsed.table {
                set_rows(trailing, view, &table, moved);
            }
        }
        Op::Sort => match table.sort_by_time() {
            Ok(()) if table != parsed.table => set_rows(trailing, view, &table, Vec::new()),
            Ok(()) => {}
            Err(reason) => trailing.push(StageAction::Refused {
                title: "Points not sorted",
                reason,
            }),
        },
        Op::Shift(time, level) => match table.transform(time, level) {
            Ok(()) if table != parsed.table => set_rows(trailing, view, &table, selected),
            Ok(()) => {}
            Err(reason) => trailing.push(StageAction::Refused {
                title: "Points not shifted",
                reason,
            }),
        },
        Op::OpenShift => {
            view.shift = ["1", "0", "1", "0"].map(str::to_owned);
            AnchoredPanel::new(SHIFT_PANEL_ID, SHIFT_PANEL_WIDTH).open(ui.ctx());
        }
        Op::Copy => {
            let points = if selected.is_empty() {
                (0..rows).collect()
            } else {
                selected
            };
            trailing.push(StageAction::Copy(table.copied(&points)));
        }
        Op::AskPaste => {
            view.paste_asked = Some(ui.ctx().cumulative_frame_nr());
            ui.ctx()
                .send_viewport_cmd(egui::ViewportCommand::RequestPaste);
        }
        Op::Paste(text) => match pwl_table::pasted_points(&text) {
            Ok(points) => {
                // Every row selected is the whole table replaced; else the
                // points go over the rows from the first selected down, or
                // after the last row when none is.
                let range = if !selected.is_empty() && selected.len() == rows {
                    let count = points.len();
                    table = PwlTable::of(points);
                    0..count
                } else {
                    table.paste(selected.first().copied().unwrap_or(rows), points)
                };
                set_rows(trailing, view, &table, range.collect());
            }
            Err(reason) => trailing.push(StageAction::Refused {
                title: "Nothing pasted",
                reason: messages.format(MessageId::StimulusPwlNotPasted, &[("reason", &reason)]),
            }),
        },
        Op::Import => {
            if let Err(reason) = open_import(ui, stage.held.id(), ImportInto::Points) {
                trailing.push(StageAction::Refused {
                    title: super::data_file::FILE_NOT_IMPORTED,
                    reason,
                });
            }
        }
    }
}

/// Write `table` as the stimulus's points and select `points` in it.
fn set_rows(
    trailing: &mut Vec<StageAction>,
    view: &mut View,
    table: &PwlTable,
    points: Vec<usize>,
) {
    trailing.push(StageAction::SetPoints(table.text()));
    trailing.push(StageAction::SelectPoint(points.first().copied()));
    select_points(view, points);
}

/// The slope into one point, as the engine's own ramp between two samples.
///
/// Spelled the way the strip above this table spells the steepest of them
/// (`5 kV/s`): the two numbers are on one screen, and the same quantity
/// written two ways there reads as two quantities.
fn slope(table: &PwlTable, point: usize, unit: &str) -> String {
    let Some(before) = point.checked_sub(1) else {
        return "\u{2014}".to_owned();
    };
    let (Some(t0), Some(v0), Some(t1), Some(v1)) = (
        table.number(before, PointCell::Time),
        table.number(before, PointCell::Level),
        table.number(point, PointCell::Time),
        table.number(point, PointCell::Level),
    ) else {
        return "\u{2014}".to_owned();
    };
    // Two points at one time are a step; a time that goes back has no
    // slope, and its cell already says why.
    let step = t1 - t0;
    if step == 0.0 {
        return "step".to_owned();
    }
    if step < 0.0 {
        return "\u{2014}".to_owned();
    }
    crate::ui::plot::tick_with_unit(
        &format_engineering_display((v1 - v0) / step),
        &format!("{unit}/s"),
    )
}
