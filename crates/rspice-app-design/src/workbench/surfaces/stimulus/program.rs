//! What the definition is made of, in the sheet's own words.
//!
//! Two columns. On the left the operating point and the small-signal layer,
//! which every source has and which no waveform family owns; on the right the
//! shape's own fields. Both come from the `PropertySheet` the registry already
//! holds for the component type, in that sheet's declared order, with that
//! sheet's labels, units, defaults and `required` marks. There is no second
//! table of parameter names here, and there must never be one: the sheet is
//! what the property dialog edits, what the netlister reads and what the
//! engine contract audits, so a field this band invented would be a field
//! nothing else in the product knows about. The one exception is a second way
//! of typing the sheet's own fields, a pulse's frequency and duty cycle, which
//! the editor state declares ([`crate::workbench::state::derived_fields`]) and
//! which writes PER and PW and nothing else. A multi-tone sine's added tones
//! are its sheet's one `tones` field, edited as a table of its words
//! ([`super::tones`]), and a bit sequence's jitter is its sheet's "Jitter"
//! group, under "More" as the distortion tones are.
//!
//! An empty field is not an unset field. It means "leave it to the engine",
//! and what the engine does then is the sheet's `default_value` for the ones
//! the netlister fills in and a substitution the engine contract states, on
//! the field itself, for the ones the parser resolves. That is why the hint is
//! the default rather than the word "optional".
//!
//! Every field shows its unit after its value, and what the contract says
//! about it where it is: an error or a warning under the field, in the kit's
//! problem line, and a note behind an information mark after the unit.
//!
//! The band is as tall as what it holds. The shape's fields are laid into a
//! grid of as many columns as the width gives them, so a seven-field pulse is
//! three rows on a laptop rather than a seven-row list in a slot that shows
//! three and a half of them; [`content_height`] states that height before a
//! pixel is painted, from the same arithmetic the painter then follows, and
//! the stage sizes the band to it. The band scrolls only when the stage is
//! too short to give it that, which is the one case a list cannot avoid.

use egui::{Rect, Ui, UiBuilder, Vec2};
use rspice_ui_kit::arranged::Noted as _;

use crate::state::stimulus_library::definition::{
    StimulusDefinition, StimulusFamily, StimulusKind,
};
use crate::state::{PropertyDefinition, PropertySheet, PropertyValue};
use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};
use crate::workbench::MessageId;
use crate::workbench::design::DesignFeature;
use crate::workbench::framework::feature::Cx;
use crate::workbench::state::{TONES_FIELD, derived_fields, read_field, tone_cells};

use super::super::super::design_system::{
    Fact, PANEL_SECTION_H, PROBLEM_MARK_ADVANCE, PROBLEM_MARK_SIDE, Problem, StatusMark,
    fact_row_width, fact_rows_on, fold_is_open, fold_pressed, group_fold_across,
    paint_problem_mark, paint_status_mark, property_row_combo_labelled, property_row_height,
    property_row_input_with_hint_labelled, property_row_switch_labelled,
    property_row_width_for_label, remember_fold, section_header,
};
use super::{Severity, Stage, StageAction};
use super::{data_file, pwl, tones};

/// The sheet group a bit sequence's jitter is in, which the shape column
/// keeps under "More".
const JITTER_CATEGORY: &str = "Jitter";

/// The fields of the operating-point column, whichever family's sheet
/// declares them.
const DC_FIELDS: [&str; 1] = ["dc"];
/// The fields of the small-signal column.
const AC_FIELDS: [&str; 2] = ["ac", "acphase"];
/// The small-signal fields kept under "More": the two distortion tones.
const DISTORTION_FIELDS: [&str; 4] = [
    "distof1_mag",
    "distof1_phase",
    "distof2_mag",
    "distof2_phase",
];
/// The column split. The shape has more fields than the bias, so it takes the
/// larger share; below this width the two stack instead.
const BIAS_FRACTION: f32 = 0.3;
const STACK_BELOW: f32 = 620.0;
/// The narrowest a property column can be and still show a label beside a
/// value. The two-column split is only taken well above twice this, so the
/// clamp is a statement of the contract rather than a fallback.
const MINIMUM_COLUMN: f32 = 200.0;
/// The narrowest one cell of the field grid is drawn, and the most columns a
/// grid is ever given. Below the first a value has no room beside its label;
/// past the second a row of fields stops reading as the card's own order.
const MINIMUM_CELL: f32 = 232.0;
const MAXIMUM_GRID_COLUMNS: usize = 3;
/// Air between two rows of the grid, and under the last one.
const ROW_GAP: f32 = 4.0;
/// Air between a column's head and its first row. With [`ROW_GAP`] under the
/// last row and [`BAND_FOOT`] under that, the fields sit in the band with the
/// same margin above as below; flush under the head they read as hung from it.
const HEAD_GAP: f32 = 6.0;
const BAND_FOOT: f32 = 2.0;
/// Air between a value and its unit, and between the unit and a note's mark.
const UNIT_GAP: f32 = 5.0;
/// The side of a note's information mark.
const NOTE_MARK_SIDE: f32 = 12.0;
/// The room a row leaves at its column's right edge, as wide as the label's
/// room at its left. The column's scroll bar floats over that edge, and a
/// unit or a mark drawn up to it is drawn under the bar.
pub(super) const END_INSET: f32 = 10.0;
/// Air between a field and the problem line under it.
const PROBLEM_GAP: f32 = 2.0;

/// How tall the band is when nothing in it has to scroll.
///
/// The same walk [`show`] makes, adding heights instead of painting: the two
/// must agree to the pixel, because the stage gives the band exactly this and
/// a row the painter added that this did not count is a row under the seam.
pub(super) fn content_height(
    ui: &Ui,
    cx: &Cx<'_, DesignFeature>,
    stage: &Stage,
    width: f32,
) -> f32 {
    let Some(sheet) = cx
        .state
        .property_registry
        .get(stage.working.component_type())
    else {
        return 0.0;
    };
    let bias = bias_height(ui, cx, stage, sheet, bias_width(width).unwrap_or(width));
    let shape = shape_height(
        ui,
        cx,
        stage,
        sheet,
        bias_width(width).map_or(width, |bias| width - bias),
    );
    let columns = if bias_width(width).is_some() {
        bias.max(shape)
    } else {
        bias + shape
    };
    columns + BAND_FOOT
}

/// The bias column's width, or `None` when the band is too narrow for two
/// columns and stacks them.
fn bias_width(width: f32) -> Option<f32> {
    (width >= STACK_BELOW)
        .then(|| (width * BIAS_FRACTION).clamp(MINIMUM_COLUMN, width - MINIMUM_COLUMN))
}

pub(super) fn show(
    ui: &mut Ui,
    cx: &Cx<'_, DesignFeature>,
    stage: &Stage,
    actions: &mut Vec<StageAction>,
) {
    let Some(sheet) = cx
        .state
        .property_registry
        .get(stage.working.component_type())
    else {
        return;
    };
    let band = ui.available_rect_before_wrap();
    let Some(bias_width) = bias_width(band.width()) else {
        egui::ScrollArea::vertical()
            .id_salt("workbench.stimulus.program.stacked")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                bias_column(ui, cx, stage, sheet, actions);
                shape_column(ui, cx, stage, sheet, actions);
            })
            .noted(ui.ctx());
        return;
    };
    // Two measured rectangles rather than two allocations in a row. A column
    // allocated at a fixed width inside a row can be handed less than it asked
    // for, and what is left for the column beside it is then nothing at all —
    // which is not a narrow property row, it is a property row of negative
    // width. Splitting the band makes both columns' widths arithmetic.
    let bias_rect = Rect::from_min_max(
        band.min,
        egui::pos2(band.left() + bias_width, band.bottom()),
    );
    let shape_rect = Rect::from_min_max(egui::pos2(bias_rect.right(), band.top()), band.max);
    ui.painter().vline(
        bias_rect.right(),
        band.y_range(),
        egui::Stroke::new(1.0, Tokens::get(ui.ctx()).color.border),
    );
    column(ui, bias_rect, "bias", |ui| {
        bias_column(ui, cx, stage, sheet, actions);
    });
    column(ui, shape_rect, "shape", |ui| {
        shape_column(ui, cx, stage, sheet, actions);
    });
}

/// One column of the program, scrolling inside its own rectangle.
fn column(ui: &mut Ui, rect: Rect, salt: &'static str, content: impl FnOnce(&mut Ui)) {
    let clip = ui.clip_rect();
    let mut column = ui.new_child(UiBuilder::new().max_rect(rect));
    column.set_clip_rect(clip.intersect(rect));
    column.set_max_size(rect.size());
    egui::ScrollArea::vertical()
        .id_salt(("workbench.stimulus.program", salt))
        .auto_shrink([false, false])
        .show(&mut column, |ui| {
            // Every height in this band is stated, so the spacing between two
            // items is part of those statements rather than added to them.
            ui.spacing_mut().item_spacing.y = 0.0;
            content(ui);
        })
        .noted(ui.ctx());
}

/// The pitch of one grid row: the design system's property row, and the air
/// under it.
pub(super) fn row_pitch(ui: &Ui) -> f32 {
    property_row_height(ui) + ROW_GAP
}

/// How a grid of fields is laid into a width: how many columns, which
/// spelling of the labels, and how wide the label column is in every cell.
#[derive(Debug, Clone, Copy, PartialEq)]
struct GridShape {
    columns: usize,
    compact: bool,
    label_width: f32,
}

/// Air between the widest label and the value column.
const LABEL_AIR: f32 = 6.0;
/// The widest a value's box is drawn: the well an analysis form gives a
/// quantity, a count or a short word.
const VALUE_FIELD_WIDTH: f32 = 140.0;

/// The most columns whose cells still hold every label whole.
///
/// The label column is as wide as the widest label in the grid rather than a
/// share of the cell, so a short label does not strand its value half a cell
/// away and a long one is not cut while its value has room to spare. Column
/// counts are tried from the widest down, and at each the full names before
/// the card's words: a pulse's seven fields spell themselves out in two
/// columns on the smallest window and three on a laptop, and fall back to
/// `V1`, `TD`, `TR` only where the names would not fit. One column holds any
/// label the sheet declares, so the walk always ends on a shape that cuts
/// nothing. Every cell also keeps the grid's trail, its units and marks.
fn grid_shape(
    ui: &Ui,
    fields: &[&PropertyDefinition],
    width: f32,
    most_columns: usize,
    trail: f32,
) -> GridShape {
    let widest = ((width / MINIMUM_CELL).floor() as usize)
        .clamp(1, most_columns.max(1))
        .min(fields.len().max(1));
    for columns in (1..=widest).rev() {
        let cell_width = width / columns as f32;
        for compact in [false, true] {
            let label_width = widest_label(ui, fields, compact);
            if property_row_width_for_label(label_width) + trail <= cell_width {
                return GridShape {
                    columns,
                    compact,
                    label_width,
                };
            }
        }
    }
    GridShape {
        columns: 1,
        compact: true,
        label_width: widest_label(ui, fields, true),
    }
}

/// The most columns whose cells hold every label spelled out, for a grid
/// that never falls back to the card's words: one column holds any label the
/// sheet declares.
fn spelled_out_shape(
    ui: &Ui,
    fields: &[&PropertyDefinition],
    width: f32,
    most_columns: usize,
    trail: f32,
) -> GridShape {
    let label_width = widest_label(ui, fields, false);
    let widest = ((width / MINIMUM_CELL).floor() as usize).clamp(1, most_columns.max(1));
    let columns = (1..=widest)
        .rev()
        .find(|&columns| {
            property_row_width_for_label(label_width) + trail <= width / columns as f32
        })
        .unwrap_or(1);
    GridShape {
        columns,
        compact: false,
        label_width,
    }
}

/// The width of the widest label among the fields that share a cell's width,
/// in one spelling, with the air it keeps from its value.
///
/// One spelling for the whole grid: rows that spelled some names out and
/// abbreviated others would read as two kinds of field. A field that takes the
/// whole row is not asked, because its row is wider than any cell.
fn widest_label(ui: &Ui, fields: &[&PropertyDefinition], compact: bool) -> f32 {
    fields
        .iter()
        .filter(|definition| !spans_the_row(definition))
        .map(|definition| label_width(ui, &row_label(definition, compact)))
        .fold(0.0_f32, f32::max)
        + LABEL_AIR
}

fn label_width(ui: &Ui, label: &str) -> f32 {
    text_width(ui, label)
}

fn text_width(ui: &Ui, text: &str) -> f32 {
    ui.painter()
        .layout_no_wrap(
            text.to_owned(),
            theme::sans(tokens::FS_0, FontWeight::Regular),
            egui::Color32::PLACEHOLDER,
        )
        .size()
        .x
}

/// The room every cell of a grid keeps after its value: the widest unit among
/// the grid's fields, and a note's mark when any field has a note. One width
/// for the whole grid, so every value in it is as wide as its neighbours and
/// every unit starts at the same place.
fn trail_width(ui: &Ui, stage: &Stage, fields: &[&PropertyDefinition]) -> f32 {
    let unit = fields
        .iter()
        .filter_map(|definition| unit_of(definition))
        .map(|unit| text_width(ui, unit))
        .fold(0.0_f32, f32::max);
    let noted = fields.iter().any(|definition| {
        stage
            .field_findings(&definition.name)
            .any(|finding| finding.severity == Severity::Note)
    });
    (if unit > 0.0 { UNIT_GAP + unit } else { 0.0 })
        + if noted {
            UNIT_GAP + NOTE_MARK_SIDE
        } else {
            0.0
        }
}

/// The unit a field is measured in, when it has one.
fn unit_of(definition: &PropertyDefinition) -> Option<&str> {
    definition
        .unit
        .as_deref()
        .map(str::trim)
        .filter(|unit| !unit.is_empty())
}

/// Whether a field takes a whole row of the grid.
///
/// Free text does: a data file's path or a bit pattern is as long as its author
/// made it, and a third of a row shows the first fourteen characters of
/// `meas/bridge_step_c07.csv` and hides the part that tells two files apart.
/// A number is a few characters whatever it is, and so is an expression field
/// that starts out empty.
fn spans_the_row(definition: &PropertyDefinition) -> bool {
    matches!(definition.default_value, PropertyValue::String(_))
        && !matches!(
            definition.prop_type,
            crate::state::PropertyType::Expression | crate::state::PropertyType::Number
        )
}

/// Where each field sits, as `(row, column, columns spanned)`, and how many
/// rows the grid has.
///
/// One walk shared by [`grid_height`] and [`field_grid`], so the height the
/// band was given and the rows the painter fills cannot come apart.
fn grid_cells(
    fields: &[&PropertyDefinition],
    columns: usize,
) -> (Vec<(usize, usize, usize)>, usize) {
    let (mut row, mut column) = (0, 0);
    let mut cells = Vec::with_capacity(fields.len());
    for definition in fields {
        if spans_the_row(definition) {
            if column > 0 {
                row += 1;
            }
            cells.push((row, 0, columns));
            row += 1;
            column = 0;
        } else {
            cells.push((row, column, 1));
            column += 1;
            if column == columns {
                row += 1;
                column = 0;
            }
        }
    }
    (cells, row + usize::from(column > 0))
}

/// A grid of fields measured for one width: its shape, where each cell is,
/// and how tall each row is once the problems under its fields are counted.
struct GridLayout {
    shape: GridShape,
    cells: Vec<(usize, usize, usize)>,
    /// The top of each row, from the grid's top, and the grid's height last.
    row_tops: Vec<f32>,
    trail: f32,
    cell_width: f32,
}

impl GridLayout {
    fn of(
        ui: &Ui,
        stage: &Stage,
        fields: &[&PropertyDefinition],
        width: f32,
        most_columns: usize,
    ) -> Self {
        let width = (width - END_INSET).max(0.0);
        let trail = trail_width(ui, stage, fields);
        let shape = grid_shape(ui, fields, width, most_columns, trail);
        Self::shaped(ui, stage, fields, width, (shape, trail))
    }

    /// `fields` laid in `shape`, each cell keeping `trail`, in a `width`
    /// already clear of the column's end.
    fn shaped(
        ui: &Ui,
        stage: &Stage,
        fields: &[&PropertyDefinition],
        width: f32,
        (shape, trail): (GridShape, f32),
    ) -> Self {
        let (cells, rows) = grid_cells(fields, shape.columns);
        let cell_width = width / shape.columns as f32;
        let mut heights = vec![row_pitch(ui); rows];
        for (definition, (row, _, span)) in fields.iter().zip(&cells) {
            if let Some((_, text)) = field_problem(stage, &definition.name) {
                let extra = problem_height(ui, &text, cell_width * *span as f32);
                heights[*row] = heights[*row].max(row_pitch(ui) + extra);
            }
        }
        let mut row_tops = Vec::with_capacity(rows + 1);
        let mut top = 0.0;
        for height in heights {
            row_tops.push(top);
            top += height;
        }
        row_tops.push(top);
        Self {
            shape,
            cells,
            row_tops,
            trail,
            cell_width,
        }
    }

    fn height(&self) -> f32 {
        self.row_tops.last().copied().unwrap_or(0.0)
    }
}

/// How tall a grid of `fields` is in `width`.
pub(super) fn grid_height(
    ui: &Ui,
    stage: &Stage,
    fields: &[&PropertyDefinition],
    width: f32,
) -> f32 {
    if fields.is_empty() {
        return 0.0;
    }
    GridLayout::of(ui, stage, fields, width, MAXIMUM_GRID_COLUMNS).height()
}

/// Lay `fields` into a grid, in the sheet's order, left to right and then down.
///
/// Every cell is a rectangle this function computed, so the grid is as tall as
/// [`grid_height`] said it would be whatever a row inside it decides to draw.
pub(super) fn field_grid(
    ui: &mut Ui,
    cx: &Cx<'_, DesignFeature>,
    stage: &Stage,
    fields: &[&PropertyDefinition],
    actions: &mut Vec<StageAction>,
) {
    field_grid_of(ui, cx, stage, fields, MAXIMUM_GRID_COLUMNS, actions);
}

/// [`field_grid`] held to `most_columns`.
fn field_grid_of(
    ui: &mut Ui,
    cx: &Cx<'_, DesignFeature>,
    stage: &Stage,
    fields: &[&PropertyDefinition],
    most_columns: usize,
    actions: &mut Vec<StageAction>,
) {
    if fields.is_empty() {
        return;
    }
    let width = ui.available_width();
    let layout = GridLayout::of(ui, stage, fields, width, most_columns);
    lay_grid(ui, cx, stage, fields, &layout, actions);
}

/// Draw `fields` in `layout`, measured for the column's whole width.
fn lay_grid(
    ui: &mut Ui,
    cx: &Cx<'_, DesignFeature>,
    stage: &Stage,
    fields: &[&PropertyDefinition],
    layout: &GridLayout,
    actions: &mut Vec<StageAction>,
) {
    if fields.is_empty() {
        return;
    }
    let width = ui.available_width();
    let pitch = row_pitch(ui);
    let row_height = property_row_height(ui);
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, layout.height()), egui::Sense::hover());
    for (definition, &(row, column, span)) in fields.iter().zip(&layout.cells) {
        let top = rect.top() + layout.row_tops[row];
        let cell = Rect::from_min_size(
            egui::pos2(rect.left() + column as f32 * layout.cell_width, top),
            Vec2::new(layout.cell_width * span as f32, pitch),
        );
        // A field with the whole row to itself has room for its name, and its
        // value starts where the column under it starts when the name allows.
        let spelled_out = span > 1 || !layout.shape.compact;
        let label = row_label(definition, !spelled_out);
        let label_column = layout
            .shape
            .label_width
            .max(label_width(ui, &label) + LABEL_AIR);
        // A value is held at a form's field width, with its unit straight
        // after it, however wide the cell: a wide window spreads the grid, it
        // does not stretch a number's box. A field with the row to itself
        // holds a sequence or a path and keeps the row.
        let mut right = cell.right() - layout.trail;
        if span == 1 {
            right = right.min(cell.left() + fact_row_width(label_column, VALUE_FIELD_WIDTH));
        }
        let field = Rect::from_min_max(cell.min, egui::pos2(right, cell.bottom()));
        let mut child = ui.new_child(
            UiBuilder::new()
                .id_salt(("workbench.stimulus.program.cell", definition.name.as_str()))
                .max_rect(field)
                .layout(egui::Layout::top_down(egui::Align::Min)),
        );
        child.set_clip_rect(ui.clip_rect().intersect(field));
        field_row(
            &mut child,
            cx,
            stage,
            definition,
            &label,
            label_column,
            actions,
        );
        let row_band = Rect::from_min_size(cell.min, Vec2::new(cell.width(), row_height));
        paint_trail(ui, stage, definition, row_band, field.right());
        if let Some((severity, text)) = field_problem(stage, &definition.name) {
            paint_problem(
                ui,
                severity,
                &text,
                Rect::from_min_size(
                    egui::pos2(cell.left(), cell.top() + row_height + PROBLEM_GAP),
                    Vec2::new(cell.width(), 0.0),
                ),
            );
        }
    }
}

/// The unit after a value, and the information mark a note stands behind.
fn paint_trail(
    ui: &Ui,
    stage: &Stage,
    definition: &PropertyDefinition,
    row: Rect,
    value_right: f32,
) {
    let tokens = Tokens::get(ui.ctx());
    let mut left = value_right + UNIT_GAP;
    if let Some(unit) = unit_of(definition) {
        let galley = ui.painter().layout_no_wrap(
            unit.to_owned(),
            theme::sans(tokens::FS_0, FontWeight::Regular),
            tokens.color.text_faint,
        );
        let width = galley.size().x;
        ui.painter().with_clip_rect(row).galley(
            egui::pos2(left, row.center().y - galley.size().y * 0.5),
            galley,
            tokens.color.text_faint,
        );
        left += width + UNIT_GAP;
    }
    let notes = stage
        .field_findings(&definition.name)
        .filter(|finding| finding.severity == Severity::Note)
        .map(|finding| finding.message.as_str())
        .collect::<Vec<_>>();
    if notes.is_empty() {
        return;
    }
    // The mark sits at the trail's end, so marks line up down the grid
    // whether or not the field before them has a unit.
    let right = row.right();
    let mark = Rect::from_center_size(
        egui::pos2(right - NOTE_MARK_SIDE * 0.5, row.center().y),
        Vec2::splat(NOTE_MARK_SIDE),
    );
    let _ = left;
    let response = ui.interact(
        mark.expand(3.0),
        ui.id()
            .with(("workbench.stimulus.program.note", definition.name.as_str())),
        egui::Sense::hover(),
    );
    let text = notes.join("\n");
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::WidgetType::Label, true, format!("Note: {text}"))
    });
    paint_status_mark(
        ui.painter(),
        mark,
        StatusMark::Info,
        if response.hovered() {
            tokens.color.text
        } else {
            tokens.color.text_dim
        },
    );
    response.on_hover_text(text);
}

/// The worst problem the contract states at a field, and every problem of
/// that severity there, one to a line: what goes under the field.
fn field_problem(stage: &Stage, field: &str) -> Option<(Severity, String)> {
    let worst = stage
        .field_findings(field)
        .map(|finding| finding.severity)
        .filter(|severity| *severity != Severity::Note)
        .min()?;
    let text = stage
        .field_findings(field)
        .filter(|finding| finding.severity == worst)
        .map(|finding| finding.message.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    Some((worst, text))
}

/// The problem line's words laid out for a cell `width` wide.
fn problem_galley(ui: &Ui, text: &str, width: f32) -> std::sync::Arc<egui::Galley> {
    ui.painter().layout(
        text.to_owned(),
        theme::sans(tokens::FS_0, FontWeight::Regular),
        Tokens::get(ui.ctx()).color.text_dim,
        (width - 2.0 * NOTE_INSET - PROBLEM_MARK_ADVANCE).max(40.0),
    )
}

/// What a problem line under a field adds to its row.
fn problem_height(ui: &Ui, text: &str, width: f32) -> f32 {
    PROBLEM_GAP + problem_text_height(ui, text, width) + ROW_GAP
}

/// How tall a problem line's words are in a cell `width` wide.
pub(super) fn problem_text_height(ui: &Ui, text: &str, width: f32) -> f32 {
    problem_galley(ui, text, width).size().y
}

/// A problem stated under its field, as the kit states one on its own line:
/// the mark in the problem's colour, then the words in the secondary tone.
/// `at` is the cell the field stands in; the mark sits where the field's
/// label starts.
pub(super) fn paint_problem(ui: &Ui, severity: Severity, text: &str, at: Rect) {
    let problem = if severity == Severity::Error {
        Problem::Failure
    } else {
        Problem::Warning
    };
    let tokens = Tokens::get(ui.ctx());
    let galley = problem_galley(ui, text, at.width());
    let left = at.left() + NOTE_INSET;
    let first_line = galley
        .rows
        .first()
        .map_or(galley.size().y * 0.5, |row| row.rect().center().y);
    let area = Rect::from_min_size(
        egui::pos2(left, at.top()),
        Vec2::new(at.width() - NOTE_INSET, galley.size().y),
    );
    let response = ui.interact(
        area,
        ui.id().with(("workbench.stimulus.program.problem", text)),
        egui::Sense::hover(),
    );
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::WidgetType::Label, true, problem.announce(text))
    });
    paint_problem_mark(
        ui.painter(),
        Rect::from_center_size(
            egui::pos2(left + PROBLEM_MARK_SIDE * 0.5, at.top() + first_line),
            Vec2::splat(PROBLEM_MARK_SIDE),
        ),
        problem,
    );
    ui.painter().galley(
        egui::pos2(left + PROBLEM_MARK_ADVANCE, at.top()),
        galley,
        tokens.color.text_dim,
    );
}

/// The operating point, the small-signal layer, and the distortion tones
/// under "More".
fn bias_column(
    ui: &mut Ui,
    cx: &Cx<'_, DesignFeature>,
    stage: &Stage,
    sheet: &PropertySheet,
    actions: &mut Vec<StageAction>,
) {
    let messages = cx.wb.messages();
    let dc = fields_of(sheet, &DC_FIELDS);
    let ac = fields_of(sheet, &AC_FIELDS);
    if dc.is_empty() && ac.is_empty() {
        section_header(ui, &messages.text(MessageId::StimulusDcColumn), None);
        ui.add_space(HEAD_GAP);
        note(ui, &messages.text(MessageId::StimulusNoBiasFields));
        return;
    }
    // One column whatever the width: fields side by side would be read as one
    // pair, and they are separate layers of a source.
    let distortion = fields_of(sheet, &DISTORTION_FIELDS);
    let open = !distortion.is_empty() && more_is_open(ui, stage);
    let [dc_layout, ac_layout, tones_layout] = bias_layouts(
        ui,
        stage,
        [&dc, &ac, shown_tones(&distortion, open)],
        ui.available_width(),
    );
    if !dc.is_empty() {
        section_header(ui, &messages.text(MessageId::StimulusDcColumn), None);
        ui.add_space(HEAD_GAP);
        lay_grid(ui, cx, stage, &dc, &dc_layout, actions);
    }
    if !ac.is_empty() {
        section_header(ui, &messages.text(MessageId::StimulusAcColumn), None);
        ui.add_space(HEAD_GAP);
        lay_grid(ui, cx, stage, &ac, &ac_layout, actions);
    }
    if distortion.is_empty() {
        return;
    }
    let response = more_fold(
        ui,
        &messages.text(MessageId::StimulusMore),
        &messages.text(MessageId::StimulusMoreDistortion),
        open,
    );
    if fold_pressed(&response) {
        remember_fold(ui, more_id(), !open);
    }
    if open {
        ui.add_space(HEAD_GAP);
        lay_grid(ui, cx, stage, &distortion, &tones_layout, actions);
    }
}

/// The distortion tones while "More" shows them, and nothing while it is
/// folded.
fn shown_tones<'a, 'b>(
    distortion: &'a [&'b PropertyDefinition],
    open: bool,
) -> &'a [&'b PropertyDefinition] {
    if open { distortion } else { &[] }
}

/// The bias column's grids, laid out as one column cut at its heads: the same
/// label column, trail and spelling, so the operating point's value stands
/// over the small-signal values, and the distortion tones under both while
/// "More" shows them. Folded, the tones lend their names to nothing: names
/// that long would strand the values above them half a column from their
/// labels.
fn bias_layouts(
    ui: &Ui,
    stage: &Stage,
    shown: [&[&PropertyDefinition]; 3],
    width: f32,
) -> [GridLayout; 3] {
    let all: Vec<&PropertyDefinition> = shown
        .iter()
        .flat_map(|fields| fields.iter().copied())
        .collect();
    let width = (width - END_INSET).max(0.0);
    let trail = trail_width(ui, stage, &all);
    let shape = grid_shape(ui, &all, width, 1, trail);
    shown.map(|fields| GridLayout::shaped(ui, stage, fields, width, (shape, trail)))
}

/// A "More" fold: its band across the whole column, its words clear of the
/// column's right edge by [`END_INSET`], as the grid's units are.
fn more_fold(ui: &mut Ui, title: &str, meta: &str, open: bool) -> egui::Response {
    let room = ui.available_rect_before_wrap();
    let words = Rect::from_min_max(
        room.min,
        egui::pos2((room.right() - END_INSET).max(room.left()), room.bottom()),
    );
    ui.scope_builder(UiBuilder::new().max_rect(words), |ui| {
        group_fold_across(ui, title, Some(meta), open, room.x_range())
    })
    .inner
}

/// The fold that keeps the distortion tones.
fn more_id() -> egui::Id {
    egui::Id::new("workbench.stimulus.program.more")
}

/// Whether "More" is open: as the reader left it, and always while a field
/// under it has something to say, so a problem is never folded away.
fn more_is_open(ui: &Ui, stage: &Stage) -> bool {
    fold_is_open(ui, more_id(), false)
        || DISTORTION_FIELDS.iter().any(|field| {
            stage
                .field_findings(field)
                .any(|finding| finding.severity != Severity::Note)
        })
}

/// The fields of `names` this sheet declares, in that order.
fn fields_of<'a>(sheet: &'a PropertySheet, names: &[&str]) -> Vec<&'a PropertyDefinition> {
    names.iter().filter_map(|name| sheet.get(name)).collect()
}

/// What [`bias_column`] will take.
fn bias_height(
    ui: &Ui,
    cx: &Cx<'_, DesignFeature>,
    stage: &Stage,
    sheet: &PropertySheet,
    width: f32,
) -> f32 {
    let dc = fields_of(sheet, &DC_FIELDS);
    let ac = fields_of(sheet, &AC_FIELDS);
    if dc.is_empty() && ac.is_empty() {
        return PANEL_SECTION_H
            + HEAD_GAP
            + note_height(
                ui,
                &cx.wb.messages().text(MessageId::StimulusNoBiasFields),
                width,
            );
    }
    let distortion = fields_of(sheet, &DISTORTION_FIELDS);
    let open = !distortion.is_empty() && more_is_open(ui, stage);
    let [dc_layout, ac_layout, tones_layout] =
        bias_layouts(ui, stage, [&dc, &ac, shown_tones(&distortion, open)], width);
    let grid = |fields: &[&PropertyDefinition], layout: &GridLayout| {
        if fields.is_empty() {
            0.0
        } else {
            PANEL_SECTION_H + HEAD_GAP + layout.height()
        }
    };
    let more = if distortion.is_empty() {
        0.0
    } else if open {
        PANEL_SECTION_H + HEAD_GAP + tones_layout.height()
    } else {
        PANEL_SECTION_H
    };
    grid(&dc, &dc_layout) + grid(&ac, &ac_layout) + more
}

/// What [`shape_column`] will take.
fn shape_height(
    ui: &Ui,
    cx: &Cx<'_, DesignFeature>,
    stage: &Stage,
    sheet: &PropertySheet,
    width: f32,
) -> f32 {
    PANEL_SECTION_H
        + HEAD_GAP
        + match stage.working.family() {
            StimulusFamily::Dc => note_height(
                ui,
                &cx.wb.messages().text(MessageId::StimulusDcShapeNote),
                width,
            ),
            StimulusFamily::Pwl => pwl::points_height(ui, stage, sheet, width),
            StimulusFamily::PwlFile => data_file::file_height(ui, cx, stage, sheet, width),
            StimulusFamily::WaveFile => data_file::wave_height(ui, cx, stage, sheet, width),
            StimulusFamily::MultiTone => {
                grid_height(ui, stage, &grid_fields(sheet, stage), width)
                    + tones::tones_height(ui, stage, width)
            }
            StimulusFamily::Prbs => {
                let main = grid_fields(sheet, stage);
                let jitter = jitter_fields(sheet);
                let (main_layout, jitter_layout) =
                    bit_sequence_layouts(ui, stage, &main, &jitter, width);
                main_layout.height() + jitter_height(ui, stage, &jitter, &jitter_layout)
            }
            _ => grid_height(ui, stage, &grid_fields(sheet, stage), width),
        }
}

/// The waveform's own fields, or the editor that replaces them.
fn shape_column(
    ui: &mut Ui,
    cx: &Cx<'_, DesignFeature>,
    stage: &Stage,
    sheet: &PropertySheet,
    actions: &mut Vec<StageAction>,
) {
    let messages = cx.wb.messages();
    let family = stage.working.family();
    section_header(
        ui,
        &messages.format(
            MessageId::StimulusShapeColumn,
            &[("family", family.plain_name())],
        ),
        None,
    );
    ui.add_space(HEAD_GAP);
    match family {
        StimulusFamily::Dc => {
            note(ui, &messages.text(MessageId::StimulusDcShapeNote));
        }
        StimulusFamily::Pwl => pwl::points_editor(ui, cx, stage, sheet, actions),
        StimulusFamily::PwlFile => data_file::file_editor(ui, cx, stage, sheet, actions),
        StimulusFamily::WaveFile => data_file::wave_editor(ui, cx, stage, sheet, actions),
        StimulusFamily::MultiTone => {
            field_grid(ui, cx, stage, &grid_fields(sheet, stage), actions);
            tones::tones_editor(ui, cx, stage, actions);
        }
        StimulusFamily::Prbs => {
            let main = grid_fields(sheet, stage);
            let jitter = jitter_fields(sheet);
            let (main_layout, jitter_layout) =
                bit_sequence_layouts(ui, stage, &main, &jitter, ui.available_width());
            lay_grid(ui, cx, stage, &main, &main_layout, actions);
            jitter_more(ui, cx, stage, (&jitter, &jitter_layout), actions);
        }
        _ => field_grid(ui, cx, stage, &grid_fields(sheet, stage), actions),
    }
}

/// A bit sequence's fields and its jitter fields, laid out as one grid cut in
/// two: the same columns, label column, trail and spelling, so the jitter
/// under More lines up with the fields above it, and every name spelled out
/// at every width.
fn bit_sequence_layouts(
    ui: &Ui,
    stage: &Stage,
    main: &[&PropertyDefinition],
    jitter: &[&PropertyDefinition],
    width: f32,
) -> (GridLayout, GridLayout) {
    let all: Vec<&PropertyDefinition> = main.iter().chain(jitter).copied().collect();
    let width = (width - END_INSET).max(0.0);
    let trail = trail_width(ui, stage, &all);
    let shape = spelled_out_shape(ui, &all, width, MAXIMUM_GRID_COLUMNS, trail);
    (
        GridLayout::shaped(ui, stage, main, width, (shape, trail)),
        GridLayout::shaped(ui, stage, jitter, width, (shape, trail)),
    )
}

/// A bit sequence's jitter fields, in the sheet's order.
fn jitter_fields(sheet: &PropertySheet) -> Vec<&PropertyDefinition> {
    sheet
        .iter()
        .filter(|definition| definition.category == JITTER_CATEGORY)
        .collect()
}

/// The fold that keeps a bit sequence's jitter.
fn jitter_id() -> egui::Id {
    egui::Id::new("workbench.stimulus.program.more.jitter")
}

/// Whether the jitter fold is open: as the reader left it, and always while
/// a jitter field has something to say.
fn jitter_is_open(ui: &Ui, stage: &Stage, fields: &[&PropertyDefinition]) -> bool {
    fold_is_open(ui, jitter_id(), false)
        || fields.iter().any(|definition| {
            stage
                .field_findings(&definition.name)
                .any(|finding| finding.severity != Severity::Note)
        })
}

/// The jitter under "More": none unless the reader asks for it, which is
/// what a bit sequence for a link test usually starts as.
fn jitter_more(
    ui: &mut Ui,
    cx: &Cx<'_, DesignFeature>,
    stage: &Stage,
    (fields, layout): (&[&PropertyDefinition], &GridLayout),
    actions: &mut Vec<StageAction>,
) {
    if fields.is_empty() {
        return;
    }
    let messages = cx.wb.messages();
    let open = jitter_is_open(ui, stage, fields);
    let response = more_fold(
        ui,
        &messages.text(MessageId::StimulusMore),
        &messages.text(MessageId::StimulusMoreJitter),
        open,
    );
    if fold_pressed(&response) {
        remember_fold(ui, jitter_id(), !open);
    }
    if open {
        ui.add_space(HEAD_GAP);
        lay_grid(ui, cx, stage, fields, layout, actions);
    }
}

/// What [`jitter_more`] will take.
fn jitter_height(
    ui: &Ui,
    stage: &Stage,
    fields: &[&PropertyDefinition],
    layout: &GridLayout,
) -> f32 {
    if fields.is_empty() {
        0.0
    } else if jitter_is_open(ui, stage, fields) {
        PANEL_SECTION_H + HEAD_GAP + layout.height()
    } else {
        PANEL_SECTION_H
    }
}

/// The shape grid's fields: the sheet's, then the family's other ways of
/// typing them.
fn grid_fields<'a>(sheet: &'a PropertySheet, stage: &Stage) -> Vec<&'a PropertyDefinition> {
    let mut fields = shape_fields(sheet, stage);
    fields.extend(derived_fields(stage.working.family()));
    fields
}

/// The sheet's own fields for this family's waveform, in its declared order.
///
/// Which categories those are is derived from the sheet rather than listed:
/// the family's primary field is the first positional argument of its card, so
/// the category that field sits in is the card's own group. Two families put
/// the positional tail of the same card in a second group — `PWL FILE`'s
/// import transform and `TRNOISE`'s random-telegraph triple — and those are
/// named, because nothing in the sheet says they belong to the card above
/// them.
pub fn shape_fields<'a>(sheet: &'a PropertySheet, stage: &Stage) -> Vec<&'a PropertyDefinition> {
    shape_fields_of(sheet, &stage.working)
}

fn shape_fields_of<'a>(
    sheet: &'a PropertySheet,
    record: &StimulusDefinition,
) -> Vec<&'a PropertyDefinition> {
    let primary =
        crate::properties::property_bridge::get_primary_property_name(record.component_type());
    let mut categories = sheet
        .get(primary)
        .map(|definition| definition.category.clone())
        .into_iter()
        .collect::<Vec<_>>();
    match record.family() {
        StimulusFamily::PwlFile => categories.push("Scaling".to_owned()),
        StimulusFamily::Trnoise => categories.push("Random telegraph".to_owned()),
        _ => {}
    }
    sheet
        .iter()
        .filter(|definition| categories.contains(&definition.category))
        .filter(|definition| !is_bias_field(&definition.name))
        .filter(|definition| !["name", "symbol", TONES_FIELD].contains(&definition.name.as_str()))
        .collect()
}

fn is_bias_field(name: &str) -> bool {
    DC_FIELDS.contains(&name) || AC_FIELDS.contains(&name) || DISTORTION_FIELDS.contains(&name)
}

/// Every field this band edits for `record`, as the stage checks the text in
/// each: the bias column's, the shape's and the family's other ways of typing
/// them.
pub(super) fn editable_fields(
    sheet: &PropertySheet,
    record: &StimulusDefinition,
) -> Vec<PropertyDefinition> {
    let mut fields = fields_of(sheet, &DC_FIELDS);
    fields.extend(fields_of(sheet, &AC_FIELDS));
    fields.extend(fields_of(sheet, &DISTORTION_FIELDS));
    fields.extend(shape_fields_of(sheet, record));
    fields.extend(derived_fields(record.family()));
    if record.family() == StimulusFamily::Prbs {
        fields.extend(jitter_fields(sheet));
    }
    let mut fields: Vec<PropertyDefinition> = fields.into_iter().cloned().collect();
    if record.family() == StimulusFamily::MultiTone {
        fields.extend(tone_cells(record));
    }
    fields
}

/// The field an engine sentence is about: the first of the sheet's fields
/// whose card word (`TD`, `NT`, `R`) the sentence names as a word of its own.
pub(super) fn field_named_in(sheet: &PropertySheet, sentence: &str) -> Option<String> {
    let words = sentence
        .split(|c: char| !c.is_ascii_alphanumeric())
        .enumerate()
        .filter(|(_, word)| !word.is_empty())
        .collect::<Vec<_>>();
    sheet
        .iter()
        .filter_map(|definition| {
            let word = card_word(&definition.display_name)?;
            let at = words.iter().find(|(_, spoken)| *spoken == word)?.0;
            Some((at, definition.name.clone()))
        })
        .min_by_key(|(at, _)| *at)
        .map(|(_, name)| name)
}

/// One field, in whichever control its declared type calls for.
///
/// A row narrower than its own two columns is skipped rather than painted:
/// the property rows derive their value column by subtracting the label
/// column from the row, and below this width that subtraction is negative.
/// The instrument's own geometry never gets there — both program columns are
/// at least [`MINIMUM_COLUMN`] wide — so this is about a host that hands the
/// stage less than the workspace's smallest supported viewport.
fn field_row(
    ui: &mut Ui,
    cx: &Cx<'_, DesignFeature>,
    stage: &Stage,
    definition: &PropertyDefinition,
    label: &str,
    label_column: f32,
    actions: &mut Vec<StageAction>,
) {
    if ui.available_width() < 96.0 {
        return;
    }
    // The grid chose a shape every label fits; a host narrower than that still
    // gets an ellipsis rather than a label sliced at the column's edge.
    let label = RowLabel {
        text: crate::workbench::design_system::elide_text(
            ui,
            label,
            &theme::sans(tokens::FS_0, FontWeight::Regular),
            label_column,
        ),
        column: label_column,
    };
    match &definition.default_value {
        PropertyValue::Enum { options, .. } => {
            enum_row(ui, stage, definition, &label, options, actions);
        }
        PropertyValue::Boolean(_) => {
            boolean_row(ui, stage, definition, &label, actions);
        }
        _ => text_row(ui, cx, stage, definition, &label, actions),
    }
}

/// What a row paints for its name, and the width of the column it paints it in.
struct RowLabel {
    text: String,
    column: f32,
}

/// The label a row carries: the sheet's display name, marked when the field is
/// one the card cannot be written without.
///
/// `compact` is the spelling for a cell too narrow for that name: the card's
/// own word for the field, which the sheet already states in parentheses
/// (`Rise Time (TR)` is `TR`). It is read out of the display name rather than
/// kept in a list here, so a field the sheet renames is renamed in both
/// spellings, and a name with no such word keeps the name it has. The full
/// name stays what the field announces and what its hover leads with.
fn row_label(definition: &PropertyDefinition, compact: bool) -> String {
    let name = if compact {
        card_word(&definition.display_name).unwrap_or(&definition.display_name)
    } else {
        &definition.display_name
    };
    if definition.required {
        format!("{name} *")
    } else {
        name.to_owned()
    }
}

/// The card's word for a field, where its display name ends with one.
fn card_word(display_name: &str) -> Option<&str> {
    let inner = display_name.trim_end().strip_suffix(')')?;
    let word = &inner[inner.rfind('(')? + 1..];
    (!word.is_empty()).then_some(word)
}

/// A free-text field, hinted with what the engine does when it is empty.
fn text_row(
    ui: &mut Ui,
    cx: &Cx<'_, DesignFeature>,
    stage: &Stage,
    definition: &PropertyDefinition,
    label: &RowLabel,
    actions: &mut Vec<StageAction>,
) {
    let field = definition.name.as_str();
    if stage.read_only {
        read_only_row(ui, stage, definition, label);
        return;
    }
    let editing = stage.editing_field.as_deref() == Some(field);
    let mut text = if editing {
        cx.state
            .stimulus_editor
            .field_text(stage.held.id(), field)
            .unwrap_or_default()
            .to_owned()
    } else {
        stage.field(field)
    };
    // Red for an error at the field, from whichever source: text the editor
    // cannot read as a value, a value outside the sheet's range, or one the
    // engine refuses.
    let refused = stage
        .field_findings(field)
        .any(|finding| finding.blocking());
    let response = property_row_input_with_hint_labelled(
        ui,
        &label.text,
        &mut text,
        &default_hint(definition),
        refused,
        label.column,
    );
    // A finding followed from the Problems page lands here, ready to type.
    if stage.focus_field.as_deref() == Some(field) {
        response.request_focus();
        response.scroll_to_me(None);
    }
    // Escape is the field's: it drops what was typed, and is no shortcut.
    crate::workbench::app_state::report_escape_owner(&response);
    warning_outline(ui, stage, field, &response, refused);
    // Whatever the cell had room to paint, the field is announced by its name.
    let announced = row_label(definition, false);
    let abbreviated = announced != label.text;
    ui.ctx().accesskit_node_builder(response.id, |node| {
        node.set_label(announced.as_str());
    });
    let response = match hover_text(stage, definition, abbreviated) {
        Some(hint) => response.on_hover_text(hint),
        None => response,
    };
    if response.lost_focus() {
        actions.push(left_field(ui, field, text));
    } else if response.changed() || response.gained_focus() {
        actions.push(StageAction::TypeField {
            field: field.to_owned(),
            value: text,
        });
    }
}

/// What leaving a text field asks: Escape drops what was typed, and any
/// other way out commits it.
pub(super) fn left_field(ui: &Ui, field: &str, text: String) -> StageAction {
    if ui.input(|input| input.key_pressed(egui::Key::Escape)) {
        StageAction::CancelField
    } else {
        StageAction::CommitField {
            field: field.to_owned(),
            value: text,
        }
    }
}

/// A field of a project open read-only, drawn as the fact it is: what the
/// stimulus holds, or the default the engine takes when it holds nothing.
fn read_only_row(ui: &mut Ui, stage: &Stage, definition: &PropertyDefinition, label: &RowLabel) {
    let held = read_field(&stage.held, &definition.name);
    let value = if held.trim().is_empty() {
        default_hint(definition)
    } else {
        held
    };
    let _ = fact_rows_on(ui, &[Fact::code(&label.text, &value)], label.column);
}

/// A field whose sheet declares its choices.
fn enum_row(
    ui: &mut Ui,
    stage: &Stage,
    definition: &PropertyDefinition,
    label: &RowLabel,
    options: &[String],
    actions: &mut Vec<StageAction>,
) {
    let field = definition.name.as_str();
    if stage.read_only {
        read_only_row(ui, stage, definition, label);
        return;
    }
    let current = stage.field(field);
    let mut selected = if current.trim().is_empty() {
        options.first().cloned().unwrap_or_default()
    } else {
        current
    };
    let choices = options
        .iter()
        .map(|option| (option.clone(), option.clone()))
        .collect::<Vec<_>>();
    if property_row_combo_labelled(
        ui,
        &label.text,
        ("workbench.stimulus.program.enum", field),
        &mut selected,
        &choices,
        true,
        label.column,
    ) {
        actions.push(StageAction::CommitField {
            field: field.to_owned(),
            value: selected,
        });
    }
}

/// An on/off field, as the kit's switch: a press writes the other state.
fn boolean_row(
    ui: &mut Ui,
    stage: &Stage,
    definition: &PropertyDefinition,
    label: &RowLabel,
    actions: &mut Vec<StageAction>,
) {
    let field = definition.name.as_str();
    let authored = stage.field(field);
    let default_on = matches!(definition.default_value, PropertyValue::Boolean(true));
    let on = if authored.trim().is_empty() {
        default_on
    } else {
        authored.eq_ignore_ascii_case("true") || authored.trim() == "1"
    };
    let response =
        property_row_switch_labelled(ui, &label.text, on, !stage.read_only, label.column);
    if response.changed() {
        actions.push(StageAction::CommitField {
            field: field.to_owned(),
            value: (!on).to_string(),
        });
    }
}

/// Outline a field the contract warns about.
///
/// The same mark the kit already paints for a refusal, one tone down: a field
/// carries its own state, red for "this will not run" and amber for "this runs
/// and does something you may not have meant". A note is not outlined: it is
/// a remark, not a state the field is in.
///
/// Painted here rather than asked of the kit because the kit's row takes a
/// refusal as a flag, and widening that to a tone would move every property
/// row in the product for the sake of one band.
fn warning_outline(
    ui: &Ui,
    stage: &Stage,
    field: &str,
    response: &egui::Response,
    already_marked: bool,
) {
    if already_marked
        || !stage
            .field_findings(field)
            .any(|finding| finding.severity == Severity::Warning)
    {
        return;
    }
    let tokens = Tokens::get(ui.ctx());
    ui.painter().rect_stroke(
        response.rect,
        tokens.radius,
        egui::Stroke::new(1.0, tokens.color.warn),
        egui::StrokeKind::Inside,
    );
}

/// What the engine does with this field when it is left empty.
///
/// The sheet's own default, which is what the netlister writes into the card's
/// positional slot; the parser's own substitutions are stated at the field,
/// from the engine contract.
pub(super) fn default_hint(definition: &PropertyDefinition) -> String {
    match &definition.default_value {
        PropertyValue::Expression(expression) => expression.clone(),
        other => other.display_string(),
    }
}

/// The hover text a field carries: its name when the cell abbreviated it, and
/// its own description. What the contract says is on the field already, under
/// it or behind its mark.
fn hover_text(stage: &Stage, definition: &PropertyDefinition, abbreviated: bool) -> Option<String> {
    let _ = stage;
    let mut lines = Vec::new();
    if abbreviated {
        lines.push(definition.display_name.clone());
    }
    if !definition.description.trim().is_empty() {
        lines.push(definition.description.clone());
    }
    (!lines.is_empty()).then(|| lines.join("\n"))
}

/// Inset of a note from its column's edges, matching a property row's label.
pub(super) const NOTE_INSET: f32 = 10.0;
const NOTE_PAD: f32 = 4.0;

/// One line of prose inside a column, where a field would otherwise stand.
///
/// Painted into a rectangle [`note_height`] measured, so a note that wraps
/// takes the height the band was told it would.
pub(super) fn note(ui: &mut Ui, text: &str) {
    let tokens = Tokens::get(ui.ctx());
    let width = ui.available_width();
    let galley = note_galley(ui, text, width);
    let (rect, response) = ui.allocate_exact_size(
        Vec2::new(width, galley.size().y + 2.0 * NOTE_PAD),
        egui::Sense::hover(),
    );
    response
        .widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Label, ui.is_enabled(), text));
    ui.painter().galley(
        egui::pos2(rect.left() + NOTE_INSET, rect.top() + NOTE_PAD),
        galley,
        tokens.color.text_dim,
    );
}

/// What [`note`] will take in a column `width` wide.
pub(super) fn note_height(ui: &Ui, text: &str, width: f32) -> f32 {
    note_galley(ui, text, width).size().y + 2.0 * NOTE_PAD
}

fn note_galley(ui: &Ui, text: &str, width: f32) -> std::sync::Arc<egui::Galley> {
    ui.painter().layout(
        text.to_owned(),
        theme::sans(tokens::FS_0, FontWeight::Regular),
        Tokens::get(ui.ctx()).color.text_dim,
        (width - 2.0 * NOTE_INSET).max(40.0),
    )
}

/// The unit a definition of this kind is measured in.
pub(super) const fn quantity_unit(kind: StimulusKind) -> &'static str {
    match kind {
        StimulusKind::Voltage => "V",
        StimulusKind::Current => "A",
    }
}
