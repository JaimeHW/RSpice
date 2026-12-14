//! A property sheet's PWL points: the shared points table, and a faint
//! summary of the spans under it.

use egui::Ui;

use rspice_design::properties::pwl_table::{CellRefusal, PointCell};
use rspice_ui_kit::theme::{self, FontWeight};
use rspice_ui_kit::tokens::{self, Tokens};
use rspice_ui_kit::widgets::{Problem, problem_line};

use super::data::format_engineering_quantity;
use super::state::PwlEditorState;
use crate::points_table::{BAR_HEIGHT, PointsEvent, PointsTable, PointsWords};

/// Result of PWL editor interaction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PwlEditorResult {
    /// No change.
    None,
    /// Data was modified.
    Modified,
}

/// The kit table's id.
const TABLE_ID: &str = "schematic.properties.pwl.points";

/// The words a sheet's table is drawn with.
struct SheetWords;

impl PointsWords for SheetWords {
    fn time(&self) -> String {
        "Time".to_owned()
    }
    fn level(&self) -> String {
        "Value".to_owned()
    }
    fn points(&self, points: usize) -> String {
        format!("Points \u{b7} {points}")
    }
    fn add(&self) -> String {
        "Add".to_owned()
    }
    fn add_after(&self) -> String {
        "Add point after".to_owned()
    }
    fn delete(&self) -> String {
        "Delete".to_owned()
    }
    fn more(&self) -> String {
        "More point table actions".to_owned()
    }
    fn select_to_delete(&self) -> String {
        "Select the points to delete".to_owned()
    }
    fn keep_one_point(&self) -> String {
        "A PWL table keeps at least one point; select fewer points to delete".to_owned()
    }
    fn select_first(&self) -> String {
        "Select the points to move".to_owned()
    }
    fn at_top(&self) -> String {
        "The first selected point is already at the top".to_owned()
    }
    fn at_bottom(&self) -> String {
        "The last selected point is already at the bottom".to_owned()
    }
    fn move_up(&self) -> String {
        "Move up".to_owned()
    }
    fn move_down(&self) -> String {
        "Move down".to_owned()
    }
    fn sort(&self) -> String {
        "Sort by time".to_owned()
    }
    fn copy(&self) -> String {
        "Copy".to_owned()
    }
    fn paste(&self) -> String {
        "Paste".to_owned()
    }
    fn not_pasted(&self, reason: &str) -> String {
        format!("Nothing was pasted: {reason}")
    }
    fn entry_refusal(&self, cell: PointCell, refusal: CellRefusal) -> String {
        match refusal {
            CellRefusal::Empty => {
                let cell = match cell {
                    PointCell::Time => "time",
                    PointCell::Level => "value",
                };
                format!("A point needs a {cell}; type one, or delete the point")
            }
            CellRefusal::Several => {
                "A cell holds one value; to paste rows, close the cell and paste into the table"
                    .to_owned()
            }
            CellRefusal::Unclosed(open) => {
                let close = if open == '{' { '}' } else { open };
                format!("The {open} is never closed; add a {close} after the expression")
            }
            CellRefusal::Stray(mark) => format!("The {mark} closes nothing; delete it"),
            CellRefusal::Parenthesis => {
                "A parenthesis outside braces splits the point list; put the expression in braces"
                    .to_owned()
            }
        }
    }
}

/// Render the PWL editor widget: the bar, the table and the summary across
/// `reach`, the pane's own width, as a section band reaches past the form's
/// inset to the pane's edges.
///
/// Returns `PwlEditorResult::Modified` if the points changed.
pub fn render_pwl_editor(
    ui: &mut Ui,
    state: &mut PwlEditorState,
    read_only: bool,
    reach: egui::Rangef,
) -> PwlEditorResult {
    let given = ui.available_rect_before_wrap();
    // As tall as the block will be, whatever the scrolled form has left in
    // view: the form scrolls, and the table shows every point.
    let rows = state.rows().table.len();
    let tall = BAR_HEIGHT + PointsTable::table_height(ui, rows, None) + SAID_ROOM;
    let block = egui::Rect::from_min_size(
        egui::pos2(reach.min, given.top()),
        egui::vec2(reach.span(), tall),
    );
    let mut child = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(block)
            .layout(egui::Layout::top_down(egui::Align::Min)),
    );
    // The pane's width, not the form's inset: the block reaches its edges,
    // and is cut where the scrolled form is.
    child.set_clip_rect(egui::Rect::from_x_y_ranges(reach, ui.clip_rect().y_range()));
    child.spacing_mut().item_spacing.y = 0.0;
    // The table's words stand on the form's label column: the form's own
    // inset inside the pane.
    let words = ui.max_rect().left() - reach.min;
    let result = points_block(&mut child, state, read_only, words);
    let height = child.min_rect().height();
    ui.advance_cursor_after_rect(egui::Rect::from_min_size(
        given.left_top(),
        egui::vec2(given.width(), height),
    ));
    result
}

/// The bar, the table and what is said under it.
fn points_block(
    ui: &mut Ui,
    state: &mut PwlEditorState,
    read_only: bool,
    words: f32,
) -> PwlEditorResult {
    let rows = state.rows();
    let table = PointsTable {
        id: TABLE_ID,
        rows: &rows,
        words: &SheetWords,
        read_only,
        visible_rows: None,
        widths: None,
        extra: None,
        inset: words,
    };
    state.view.keep_within(rows.table.len());
    let mut ops = Vec::new();
    let mut events = Vec::new();
    table.bar(ui, &state.view, &mut ops);
    let open = state.open.take();
    table.table(ui, &mut state.view, open.clone(), &mut events, &mut ops);
    // A cell still open with nothing said of it stays open with what it held.
    if !events.iter().any(|event| {
        matches!(
            event,
            PointsEvent::TypeCell { .. } | PointsEvent::CommitCell { .. } | PointsEvent::CancelCell
        )
    }) {
        state.open = open;
    }
    table.row_menu(ui, &mut state.view, &mut ops);
    for op in ops {
        table.run(ui, &mut state.view, op, &mut events);
    }
    let copied = events.iter().find_map(|event| match event {
        PointsEvent::Copy(text) => Some(text.clone()),
        _ => None,
    });
    if let Some(text) = copied {
        ui.ctx().copy_text(text);
    }
    let changed = state.apply(events);
    // What the run would refuse, else what the table last refused to do.
    if let Some(problem) = state.validation_error.as_ref().or(state.note.as_ref()) {
        ui.add_space(SAID_GAP);
        inset(ui, words, |ui| {
            problem_line(ui, Problem::Failure, problem);
        });
    }
    render_summary(ui, state, words);
    if changed {
        PwlEditorResult::Modified
    } else {
        PwlEditorResult::None
    }
}

/// Space between the table and a line said under it.
const SAID_GAP: f32 = 6.0;
/// Room under the table for what is said there: a problem of a few lines
/// and the summary.
const SAID_ROOM: f32 = 120.0;

/// `add` `words` in, on the column the table's words start on.
fn inset(ui: &mut Ui, words: f32, add: impl FnOnce(&mut Ui)) {
    ui.horizontal(|ui| {
        ui.add_space(words);
        ui.vertical(add);
    });
}

/// The spans of the points' times and values, faint under the table. No
/// point count: the bar over the table states it. The spans are what a
/// glance at a long table does not give.
fn render_summary(ui: &mut Ui, state: &mut PwlEditorState, words: f32) {
    let rows = state.rows();
    let span = |cell: PointCell| {
        let numbers = (0..rows.table.len())
            .filter_map(|point| rows.table.number(point, cell))
            .collect::<Vec<_>>();
        let low = numbers.iter().copied().reduce(f64::min)?;
        let high = numbers.iter().copied().reduce(f64::max)?;
        Some((low, high))
    };
    let mut parts = Vec::new();
    if let Some((low, high)) = span(PointCell::Time) {
        parts.push(format!(
            "{} \u{2192} {}",
            format_engineering_quantity(low, "s"),
            format_engineering_quantity(high, "s")
        ));
    }
    if let Some((low, high)) = span(PointCell::Level) {
        parts.push(format!(
            "{} \u{2192} {}",
            format_engineering_quantity(low, &state.value_unit),
            format_engineering_quantity(high, &state.value_unit)
        ));
    }
    if parts.is_empty() {
        return;
    }
    let c = Tokens::get(ui.ctx()).color;
    ui.add_space(SAID_GAP);
    inset(ui, words, |ui| {
        ui.label(
            egui::RichText::new(parts.join(", "))
                .font(theme::mono(tokens::FS_0, FontWeight::Regular))
                .color(c.text_faint),
        );
    });
}
