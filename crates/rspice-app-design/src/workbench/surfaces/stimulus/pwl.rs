//! The shape whose parameters are a table rather than rows of fields.
//!
//! An authored `PWL` is a list of points, and a list of points is a table:
//! [`rspice_schematic_editor::points_table`], the table Component Properties
//! edits a PWL source's points in, with the plot beside it marking the row the
//! reader is on. The text is read into rows once each time it changes, not
//! once a frame, and only the rows in view are drawn.
//!
//! A file the reader picks with Import CSV… replaces the table, read as a
//! paste of the whole table is.

use std::sync::Arc;

use egui::Ui;
use rspice_design::properties::pwl_table::{
    self, Affine, CellRefusal, PointCell, PwlTable, Reading,
};
use rspice_schematic_editor::points_table::{
    ExtraColumn, PointRows, PointsEvent, PointsOp, PointsTable, PointsView, PointsWords,
};
use rspice_ui_kit::widgets::table::{
    CELL_PAD, Cell, Column, TABLE_EDGE_INSET, fitted_standard_width,
};
use rspice_ui_kit::widgets::{AnchoredPanel, Button, Problem};

use crate::state::format_engineering_display;
use crate::state::stimulus_library::definition::{StimulusDefinition, StimulusKind};
use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens;
use crate::workbench::MessageId;
use crate::workbench::design::DesignFeature;
use crate::workbench::framework::feature::Cx;
use crate::workbench::state::point_slot;

use super::super::super::design_system::{
    PANEL_INSET, panel_bleed, problem_line, property_row_input_with_hint, section_block_gap,
};
use super::data_file::{ImportInto, open_import};
use super::settings::quantity_unit;
use super::{StageAction, Subject};

/// The field an authored PWL table is stored in.
const POINTS_FIELD: &str = "pwl_data";
/// The kit table's id, and the root of what the table keeps between frames.
const TABLE_ID: &str = "workbench.stimulus.pwl.points";
/// The panel that shifts and scales every point.
const SHIFT_PANEL_ID: &str = "workbench.stimulus.pwl.shift";
const SHIFT_PANEL_WIDTH: f32 = 300.0;
/// The authored text read into rows, the slope into each point, and how wide
/// each column has to be for what it holds: made when the text changes.
struct Parsed {
    rows: PointRows,
    slopes: Vec<String>,
    /// The number's, the time's, the level's and the slope's column.
    widths: [f32; 4],
}

impl Parsed {
    /// The columns' widths in a panel `width` wide: each as wide as what it
    /// holds, and what is left over shared by the three columns of values, so
    /// the table fills the panel. A table wider than the panel scrolls
    /// sideways.
    fn widths_in(&self, width: f32) -> [f32; 4] {
        let [number, values @ ..] = self.widths;
        let share = ((width - number - values.iter().sum::<f32>()) / 3.0).max(0.0);
        [
            number,
            values[0] + share,
            values[1] + share,
            values[2] + share,
        ]
    }
}

/// What the table keeps between frames, beside the stimulus's own state.
#[derive(Debug, Clone, Default)]
struct View {
    points: PointsView,
    /// The shift-and-scale panel's fields: time scale, time shift, level
    /// scale, level shift.
    shift: [String; 4],
}

/// The table's words, in the workbench's language.
struct Words<'c, 'x> {
    cx: &'c Cx<'x, DesignFeature>,
    kind: StimulusKind,
}

impl PointsWords for Words<'_, '_> {
    fn time(&self) -> String {
        self.cx.wb.messages().text(MessageId::StimulusPwlTime)
    }
    fn level(&self) -> String {
        level_word(self.cx, self.kind)
    }
    fn points(&self, points: usize) -> String {
        self.cx.wb.messages().format(
            MessageId::StimulusPwlPoints,
            &[("count", &points.to_string())],
        )
    }
    fn add(&self) -> String {
        self.cx.wb.messages().text(MessageId::StimulusPwlAdd)
    }
    fn add_after(&self) -> String {
        self.cx.wb.messages().text(MessageId::StimulusPwlAddAfter)
    }
    fn delete(&self) -> String {
        self.cx.wb.messages().text(MessageId::StimulusPwlDelete)
    }
    fn more(&self) -> String {
        self.cx.wb.messages().text(MessageId::StimulusPwlMore)
    }
    fn select_to_delete(&self) -> String {
        self.cx
            .wb
            .messages()
            .text(MessageId::StimulusPwlSelectToDelete)
    }
    fn keep_one_point(&self) -> String {
        self.cx
            .wb
            .messages()
            .text(MessageId::StimulusPwlKeepOnePoint)
    }
    fn select_first(&self) -> String {
        self.cx
            .wb
            .messages()
            .text(MessageId::StimulusPwlSelectFirst)
    }
    fn at_top(&self) -> String {
        self.cx.wb.messages().text(MessageId::StimulusPwlAtTop)
    }
    fn at_bottom(&self) -> String {
        self.cx.wb.messages().text(MessageId::StimulusPwlAtBottom)
    }
    fn move_up(&self) -> String {
        self.cx.wb.messages().text(MessageId::StimulusPwlMoveUp)
    }
    fn move_down(&self) -> String {
        self.cx.wb.messages().text(MessageId::StimulusPwlMoveDown)
    }
    fn sort(&self) -> String {
        self.cx.wb.messages().text(MessageId::StimulusPwlSort)
    }
    fn copy(&self) -> String {
        self.cx.wb.messages().text(MessageId::StimulusPwlCopy)
    }
    fn paste(&self) -> String {
        self.cx.wb.messages().text(MessageId::StimulusPwlPaste)
    }
    fn not_pasted(&self, reason: &str) -> String {
        self.cx
            .wb
            .messages()
            .format(MessageId::StimulusPwlNotPasted, &[("reason", reason)])
    }
    /// Why what was typed into a cell cannot be its value. The table keeps
    /// the point as it was: a point list has no spelling for an empty cell,
    /// and writing `0` in its place would be a value nobody typed.
    fn entry_refusal(&self, cell: PointCell, refusal: CellRefusal) -> String {
        let messages = self.cx.wb.messages();
        match refusal {
            CellRefusal::Empty => {
                let cell = match cell {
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
        }
    }
    fn shift_scale(&self) -> Option<String> {
        Some(self.cx.wb.messages().text(MessageId::StimulusPwlShiftScale))
    }
    fn import(&self) -> Option<String> {
        Some(self.cx.wb.messages().text(MessageId::StimulusPwlImport))
    }
}

/// The level column's head: a voltage's level, or a current.
fn level_word(cx: &Cx<'_, DesignFeature>, kind: StimulusKind) -> String {
    match kind {
        StimulusKind::Voltage => cx.wb.messages().text(MessageId::StimulusPwlLevel),
        StimulusKind::Current => cx.wb.messages().text(MessageId::StimulusPwlCurrent),
    }
}

/// The authored point table.
pub(super) fn points_editor(
    ui: &mut Ui,
    cx: &Cx<'_, DesignFeature>,
    subject: &Subject,
    actions: &mut Vec<StageAction>,
) {
    let stimulus = subject.held.id();
    let words = Words {
        cx,
        kind: subject.working.kind(),
    };
    let parsed = parsed(ui, subject, &words);
    let view_id = egui::Id::new((TABLE_ID, stimulus));
    let mut view = ui
        .data(|data| data.get_temp::<View>(view_id))
        .unwrap_or_default();
    let rows = parsed.rows.table.len();
    view.points.keep_within(rows);
    if view.points.table.selected_row() != subject.selected_point {
        // The plot's marker chose a point: the table follows it.
        match subject.selected_point.filter(|point| *point < rows) {
            Some(point) => view.points.table.select(point, None),
            None => view.points.table.selection = None,
        }
        view.points.table.others.clear();
        view.points.reveal = true;
    }

    let room = panel_bleed(ui, ui.available_rect_before_wrap()).width();
    let [number, time, level, slope] = parsed.widths_in(room);
    let table = PointsTable {
        id: TABLE_ID,
        rows: &parsed.rows,
        words: &words,
        read_only: subject.read_only,
        widths: Some([number, time, level]),
        inset: 0.0,
        extra: Some(ExtraColumn {
            head: slope_word(cx),
            width: slope,
            cells: &parsed.slopes,
        }),
    };
    let mut ops = Vec::new();
    section_block_gap(ui);
    let anchor = table.bar(ui, &view.points, &mut ops);
    if let Some(anchor) = &anchor {
        shift_panel(ui, cx, subject, anchor, &mut view, &mut ops);
    }
    let mut cells = Vec::new();
    points_table(ui, cx, subject, &table, &mut view, &mut cells, &mut ops);
    table.row_menu(ui, &mut view.points, &mut ops);
    let mut trailing = Vec::new();
    for op in ops {
        run(ui, subject, &table, &mut view, op, &mut trailing);
    }
    ui.data_mut(|data| data.insert_temp(view_id, view));
    actions.append(&mut cells);
    // A change to the rows goes after every field: a cell left by the same
    // press (a tap presses and releases in one frame) is committed into the
    // table it was typed into, not into whichever point holds its slot once
    // the rows have moved.
    actions.append(&mut trailing);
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
fn parsed(ui: &Ui, subject: &Subject, words: &Words<'_, '_>) -> Arc<Parsed> {
    let ctx = ui.ctx();
    let id = egui::Id::new((TABLE_ID, "parsed", subject.held.id()));
    let unit = quantity_unit(subject.working.kind());
    let held = ctx
        .data(|data| data.get_temp::<HeldRows>(id))
        .filter(|held| held.rows.rows.unit == unit);
    if let Some(held) = &held
        && Arc::ptr_eq(&held.record, &subject.working)
    {
        return Arc::clone(&held.rows);
    }
    let text = subject.field(POINTS_FIELD);
    if let Some(held) = held.filter(|held| held.rows.rows.text == text) {
        ctx.data_mut(|data| {
            data.insert_temp(
                id,
                HeldRows {
                    record: Arc::clone(&subject.working),
                    rows: Arc::clone(&held.rows),
                },
            );
        });
        return held.rows;
    }
    let rows = PointRows::read(&text, unit);
    let slopes = (0..rows.table.len())
        .map(|point| slope(&rows.table, point, unit))
        .collect::<Vec<_>>();
    let widths = widths(ui, words, &rows, &slopes);
    let parsed = Arc::new(Parsed {
        rows,
        slopes,
        widths,
    });
    ctx.data_mut(|data| {
        data.insert_temp(
            id,
            HeldRows {
                record: Arc::clone(&subject.working),
                rows: Arc::clone(&parsed),
            },
        );
    });
    parsed
}

/// How wide each of the table's columns has to be for what it holds.
///
/// Measured on the longest of each column's words, not on all of them: a
/// table may hold thousands of points, and each is read again as one is typed.
fn widths(ui: &Ui, words: &Words<'_, '_>, rows: &PointRows, slopes: &[String]) -> [f32; 4] {
    let points = rows.table.len();
    let fitted = |head: &str, longest: &str| {
        let head = ui
            .painter()
            .layout_no_wrap(
                head.to_owned(),
                theme::sans(tokens::FS_0, FontWeight::Medium),
                egui::Color32::PLACEHOLDER,
            )
            .size()
            .x
            .ceil();
        // No column of the table sorts, so its head needs no room for a mark.
        fitted_standard_width(ui, "", &[Cell::number(longest.to_owned())])
            .max(head + 2.0 * CELL_PAD)
    };
    let longest = |cell: PointCell| {
        (0..points)
            .filter_map(|point| rows.table.cell(point, cell))
            .max_by_key(|text| text.chars().count())
            .unwrap_or_default()
    };
    let slope = slopes
        .iter()
        .max_by_key(|text| text.chars().count())
        .map_or("", String::as_str);
    [
        // The number stands off the panel's edge as the words over it do.
        fitted("#", &points.to_string()) + TABLE_EDGE_INSET - CELL_PAD,
        fitted(
            &Column::name(words.time(), 0.0).note("s").head_words(),
            longest(PointCell::Time),
        ),
        fitted(
            &Column::name(words.level(), 0.0)
                .note(rows.unit.as_str())
                .head_words(),
            longest(PointCell::Level),
        ),
        fitted(&slope_word(words.cx), slope),
    ]
}

/// The slope column's head.
fn slope_word(cx: &Cx<'_, DesignFeature>) -> String {
    cx.wb.messages().text(MessageId::StimulusPwlSlope)
}

/// The fields a PWL card carries beside its table, in the sheet's order.
pub(super) const SCALAR_FIELDS: [&str; 3] = ["td", "repeat", "r"];

/// The table, with the stimulus's open cell, and what its keys and cells
/// asked for.
fn points_table(
    ui: &mut Ui,
    cx: &Cx<'_, DesignFeature>,
    subject: &Subject,
    table: &PointsTable<'_>,
    view: &mut View,
    actions: &mut Vec<StageAction>,
    ops: &mut Vec<PointsOp>,
) {
    let stimulus = subject.held.id();
    let rows = table.rows.table.len();
    let open_slot = subject
        .editing_field
        .as_deref()
        .and_then(point_slot)
        .filter(|slot| *slot / 2 < rows.max(1));
    let open = open_slot.map(|slot| {
        let text = cx
            .state
            .stimulus_editor
            .field_text(stimulus, &slot_field(slot))
            .unwrap_or_default()
            .to_owned();
        (slot, text)
    });
    let mut events = Vec::new();
    table.table(ui, &mut view.points, open, &mut events, ops);
    // Escape in an open cell is the cell's: it drops what was typed and hands
    // the keyboard back to the table, and is no shortcut.
    if open_slot.is_some()
        && let Some(cell) = ui.memory(|memory| memory.focused())
        && let Some(cell) = ui.ctx().read_response(cell)
    {
        crate::workbench::app_state::report_escape_owner(&cell);
    }
    for event in events {
        match event {
            PointsEvent::TypeCell { slot, text } => actions.push(StageAction::TypeField {
                field: slot_field(slot),
                value: text,
            }),
            PointsEvent::CommitCell { slot, text } => actions.push(StageAction::CommitField {
                field: slot_field(slot),
                value: text,
            }),
            PointsEvent::CancelCell => actions.push(StageAction::CancelField),
            _ => {}
        }
    }
    if let Some(point) = view.points.table.selected_row()
        && subject.selected_point != Some(point)
    {
        actions.push(StageAction::SelectPoint(Some(point)));
    } else if view.points.table.selection.is_none() && subject.selected_point.is_some() {
        actions.push(StageAction::SelectPoint(None));
    }
}

/// The stimulus field one cell is typed into.
fn slot_field(slot: usize) -> String {
    format!("{POINTS_FIELD}.{slot}")
}

/// The panel that shifts and scales every point, while it is open.
fn shift_panel(
    ui: &Ui,
    cx: &Cx<'_, DesignFeature>,
    subject: &Subject,
    anchor: &egui::Response,
    view: &mut View,
    ops: &mut Vec<PointsOp>,
) {
    let messages = cx.wb.messages();
    let panel = AnchoredPanel::new(SHIFT_PANEL_ID, SHIFT_PANEL_WIDTH);
    let level = match subject.working.kind() {
        StimulusKind::Voltage => messages.text(MessageId::StimulusPwlLevel),
        StimulusKind::Current => messages.text(MessageId::StimulusPwlCurrent),
    };
    let unit = quantity_unit(subject.working.kind());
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
                ui.add_space(PANEL_INSET);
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
                ui.add_space(PANEL_INSET);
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
                    chosen = Some(Some(PointsOp::Shift(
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
    subject: &Subject,
    table: &PointsTable<'_>,
    view: &mut View,
    op: PointsOp,
    trailing: &mut Vec<StageAction>,
) {
    let mut events = Vec::new();
    table.run(ui, &mut view.points, op, &mut events);
    for event in events {
        match event {
            PointsEvent::SetPoints(text) => trailing.push(StageAction::SetPoints(text)),
            PointsEvent::SelectPoint(point) => trailing.push(StageAction::SelectPoint(point)),
            PointsEvent::Copy(text) => trailing.push(StageAction::Copy(text)),
            PointsEvent::Refused { title, reason } => {
                trailing.push(StageAction::Refused { title, reason });
            }
            PointsEvent::Said(words) => trailing.push(StageAction::Said(words)),
            PointsEvent::OpenShift => {
                view.shift = ["1", "0", "1", "0"].map(str::to_owned);
                AnchoredPanel::new(SHIFT_PANEL_ID, SHIFT_PANEL_WIDTH).open(ui.ctx());
            }
            PointsEvent::Import => {
                if let Err(reason) = open_import(ui, subject.held.id(), ImportInto::Points) {
                    trailing.push(StageAction::Refused {
                        title: super::data_file::FILE_NOT_IMPORTED,
                        reason,
                    });
                }
            }
            PointsEvent::TypeCell { .. }
            | PointsEvent::CommitCell { .. }
            | PointsEvent::CancelCell => {}
        }
    }
}

/// The slope into one point, as the engine's own ramp between two samples.
///
/// Spelled the way the strip beside this table spells the steepest of them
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
