//! Specifications: every specification of the plan, judged against the run.
//!
//! One row per specification, in plan order — under a head naming the
//! analysis that produces it when the plan names more than one — led by its
//! mark where it has something to say, with its limit, the value at the
//! nominal point, the worst value over a meter of how much of the limit it
//! uses, the margin the worst value leaves, its yield when trials answered
//! it, and where the worst value was. The table is Corners' own: standard
//! rows, numbers bright and units muted, every column as wide as what it
//! holds and the last words column taking the rest. Every value is the
//! verification sheet's; this view only lays it out. A run that cannot answer
//! the plan's limits keeps the same rows, with dashes where a value would be,
//! and the summary says why.
//!
//! Every column sorts from its head. A row's menu shows the specification in
//! Corners, opens its worst point in Results, duplicates it or deletes it;
//! Enter opens the worst point and Delete deletes the row.
//!
//! The name and the limit are typed into their cells; everything else about a
//! specification is the inspector's. Every edit is one plan change through
//! [`super::specification_edit`], and the run is judged again the frame it
//! lands.

use egui::{Key, Modifiers, Ui};
use rspice_results::family_measurements::FamilyMemberId;
use rspice_results::number_format::grouped_count;
use rspice_results::specification::SpecificationComparison;
use rspice_results::verification::{
    Cell as SheetCell, CellStatus, Evidence, LimitsSinceRun, Row, RowStatus, Sheet,
};

use crate::product::AnalysisInstanceId;
use crate::state::{SpecEntry, SpecPointScope, SpecificationDefinition, VerificationPage};
use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};
use crate::ui::widgets::{MenuRowReason, Outcome, Problem};
use crate::workbench::app_state::Model;
use crate::workbench::design_system::elide_text;
use crate::workbench::framework::feature::Cx;
use crate::workbench::simulate::SimulateFeature;
use crate::workbench::state::{
    SpecificationCell, SpecificationCellDraft, SpecificationsMenu, SpecificationsMenuKind,
};
use crate::workbench::surfaces::open_in_results as hop;

use super::corners::{
    MARK_COLUMN_W, SelectedPoint, failure_wash, limit_runs_cell, reading, reading_cell,
    shown_points, shown_specifications, turned_selection, waiver_words,
};
use super::specification_edit::{
    definition_index, edit_specifications, limit_spelling, parse_limit, set_limit,
};
use super::toolbar::{PageToolbar, RunChoice, Summary, TestChoice, ToolbarAction, empty_line};
use super::{
    difference_text, record_action, verification_plan_id, verification_run, verification_run_held,
};
use crate::ui::widgets::table::{
    CELL_PAD, Cell, CellEditor, Column, DataTable, EditOutcome, Group, RowKey, SortKey,
    TABLE_EDGE_INSET, TextRun, fitted_standard_width,
};

/// Why nothing here can be edited.
const NO_TEST: &str = "No test is open.";
/// Why a specification is not shown in Corners.
const ONE_POINT: &str = "Corners shows a run of more than one point.";

const TABLE_ID: &str = "verify.specifications";
const MENU_W: f32 = 240.0;

fn menu_id() -> egui::Id {
    egui::Id::new("workbench.verify.specifications.menu")
}

/// Whether the table held the keyboard when the last frame ended. Escape
/// takes the keyboard from a widget before the frame is drawn, so the table
/// asks what it held then.
fn focus_mark() -> egui::Id {
    egui::Id::new("workbench.verify.specifications.focused")
}

/// A column the view can show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Col {
    /// The row's mark, where it has something to say: the home of what a
    /// status column would spell.
    Mark,
    Specification,
    Limit,
    Nominal,
    Worst,
    Margin,
    Yield,
    At,
}

impl Col {
    /// The words over the column; the mark's column has none.
    const fn head(self) -> &'static str {
        match self {
            Self::Mark => "",
            Self::Specification => "Specification",
            Self::Limit => "Limit",
            Self::Nominal => "Nominal",
            Self::Worst => "Worst",
            Self::Margin => "Margin",
            Self::Yield => "Yield",
            Self::At => "At",
        }
    }

    /// The column `width` wide; the last words column, `rest`, takes the
    /// width the others leave.
    fn column(self, width: f32, rest: bool) -> Column {
        let column = match self {
            Self::Mark => Column::words("", MARK_COLUMN_W),
            Self::Specification | Self::At if rest => Column::name(self.head(), width),
            Self::Specification | Self::At => Column::words(self.head(), width),
            _ => Column::number(self.head(), width),
        };
        match self {
            Self::Limit => column.tooltip(
                "Select a row, then click its limit or press F2: \u{2265} 40 dB, \u{2264} 1.2 mA, \
                 10M..20M, 50 \u{b1} 1.",
            ),
            Self::Margin => column.tooltip(
                "Room the worst value leaves to the limit, in its unit; negative once broken.",
            ),
            _ => column,
        }
    }
}

/// One row as the table shows it.
struct RowView {
    /// Its place in the sheet.
    at: usize,
    measurement: String,
    name: String,
    unit: String,
    comparison: SpecificationComparison,
    cells: Vec<Cell>,
}

/// The sheet laid out for one frame: rows in the order they are shown, with
/// their keys and group heads, and the columns the run calls for.
struct SheetView {
    /// The plan can take an edit.
    editable: bool,
    columns: Vec<Col>,
    rows: Vec<RowView>,
    keys: Vec<RowKey>,
    groups: Vec<Group>,
    summary: Option<Summary>,
}

impl SheetView {
    fn column(&self, col: Col) -> Option<usize> {
        self.columns.iter().position(|shown| *shown == col)
    }

    fn row(&self, measurement: &str) -> Option<usize> {
        self.rows
            .iter()
            .position(|row| row.measurement.eq_ignore_ascii_case(measurement))
    }
}

pub(super) fn specifications(ui: &mut Ui, cx: &mut Cx<'_, SimulateFeature>) {
    {
        let model = &mut *cx.model;
        model
            .simulation
            .refresh_verification(&model.sim_setup, &model.workspace.content);
    }
    let selected = cx.state.selected_specification.clone();
    let wash = failure_wash(&Tokens::get(ui.ctx()));
    let view = sheet_view(cx.model, selected.as_deref(), wash);
    // Escape closes an open menu, and only that.
    let menu_open = cx.state.verification.specifications_menu.is_some();
    menus(ui, cx, &view);

    let toolbar_top = ui.cursor().top();
    let actions = [
        ToolbarAction::new("Add specification")
            .enabled(view.editable)
            .disabled_reason(NO_TEST),
        ToolbarAction::new("Export CSV")
            .enabled(!view.rows.is_empty())
            .disabled_reason("There are no specifications to export."),
    ];
    let output = PageToolbar {
        title: VerificationPage::Specifications.label(),
        tests: TestChoice::of(cx.model),
        runs: &RunChoice::default(),
        summary: view.summary.clone(),
        actions: &actions,
        views: None,
    }
    .show(ui);
    let toolbar_bottom = ui.cursor().top().max(toolbar_top);
    match output.action {
        Some(0) => {
            let x = ui
                .ctx()
                .input(|input| input.pointer.interact_pos())
                .map_or(ui.max_rect().right() - MENU_W, |pointer| pointer.x);
            cx.state.verification.specifications_menu = Some(SpecificationsMenu {
                kind: SpecificationsMenuKind::Add,
                position: egui::pos2(x, toolbar_bottom),
            });
            ui.ctx().request_repaint();
        }
        Some(1) => {
            if let Some(sheet) = cx.model.simulation.verification_sheet() {
                let session = &mut cx.state.verification;
                let text = sheet_csv(sheet, &view, &session.specifications_table.filter);
                super::export::save(
                    ui.ctx(),
                    session,
                    super::export::SPECIFICATIONS,
                    text.into_bytes(),
                );
            }
        }
        _ => {}
    }
    if output.summary_action {
        cx.execute(crate::workbench::simulate::commands::SimulateCommand::Run.key());
    }
    if let Some(problem) = &cx.state.verification.action_problem {
        let _ = crate::ui::widgets::problem_line(ui, Problem::Failure, problem);
    }

    if view.rows.is_empty() {
        cx.state.verification.specification_cell_draft = None;
        let text = if view.editable {
            "No specifications in this test. Add one from the run's measurements."
        } else {
            "No test is open, so there are no specifications."
        };
        let _ = empty_line(ui, text, None);
        return;
    }

    table(ui, cx, &view, menu_open);
}

/// The table, and what the reader did in it.
fn table(ui: &mut Ui, cx: &mut Cx<'_, SimulateFeature>, view: &SheetView, menu_open: bool) {
    let table_id = ui.id().with((TABLE_ID, "table"));
    let focused = ui.memory(|memory| memory.has_focus(table_id));
    let had_focus = ui
        .ctx()
        .data(|data| data.get_temp::<bool>(focus_mark()))
        .unwrap_or(false);

    // The table selects what every surface has selected.
    let session = &mut cx.state.verification;
    let selected_row = cx
        .state
        .selected_specification
        .as_deref()
        .and_then(|measurement| view.row(measurement));
    match selected_row {
        Some(row) if session.specifications_table.selected_row() != Some(row) => {
            session
                .specifications_table
                .select(row, Some(view.keys[row].clone()));
        }
        None => session.specifications_table.selection = None,
        Some(_) => {}
    }
    session.specifications_table.filter = cx.wb.navigator_filter().to_owned();

    let mut draft = session
        .specification_cell_draft
        .take()
        .filter(|draft| view.editable && view.row(&draft.measurement).is_some());
    let delete = draft.is_none() && focused && crate::ui::input::take_delete_key(ui.ctx());
    let enter = draft.is_none()
        && focused
        && !menu_open
        && ui.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Enter));
    let deselect = draft.is_none()
        && had_focus
        && !focused
        && !menu_open
        && ui.input(|input| input.key_pressed(Key::Escape));

    // Every column as wide as the widest of its head and its cells, the last
    // with the wider pad the table keeps at its edge; the last words column
    // takes the rest.
    let rest = view
        .columns
        .iter()
        .rposition(|col| matches!(col, Col::Specification | Col::At));
    let columns = view
        .columns
        .iter()
        .enumerate()
        .map(|(index, col)| {
            let width = fitted_standard_width(
                ui,
                col.head(),
                view.rows.iter().filter_map(|row| row.cells.get(index)),
            );
            let edge = if index + 1 == view.columns.len() {
                TABLE_EDGE_INSET - CELL_PAD
            } else {
                0.0
            };
            col.column(width + edge, rest == Some(index))
        })
        .collect::<Vec<_>>();
    let editor = draft.as_mut().and_then(|draft| {
        Some(CellEditor {
            row: view.row(&draft.measurement)?,
            column: view.column(match draft.cell {
                SpecificationCell::Name => Col::Specification,
                SpecificationCell::Limit => Col::Limit,
            })?,
            text: &mut draft.text,
            focus: std::mem::take(&mut draft.focus),
        })
    });
    let response = DataTable::new(TABLE_ID, &columns, view.rows.len())
        .state(&mut cx.state.verification.specifications_table)
        .keys(&view.keys)
        .groups(&view.groups)
        .freeze(2)
        .cell_selection()
        .standard_rows()
        .max_height(ui.available_height())
        .editing(editor)
        .show(ui, |index| view.rows[index].cells.clone());
    let holds_focus = ui.memory(|memory| memory.has_focus(table_id));
    ui.ctx()
        .data_mut(|data| data.insert_temp(focus_mark(), holds_focus));

    if response.selection_changed {
        cx.state.selected_specification = cx
            .state
            .verification
            .specifications_table
            .selected_row()
            .map(|row| view.rows[row].measurement.clone());
    }
    if deselect {
        cx.state.verification.specifications_table.selection = None;
        cx.state.selected_specification = None;
    }

    match response.edited {
        Some(EditOutcome::Cancel) => draft = None,
        Some(EditOutcome::Commit | EditOutcome::Left) => {
            if let Some(open) = draft.take()
                && open.text.trim() != open.seed.trim()
                && let Some(index) = view.row(&open.measurement)
            {
                if let Err(problem) = apply_cell(cx, &view.rows[index], &open) {
                    record_action(&mut cx.state.verification, Err(problem));
                    draft = Some(SpecificationCellDraft {
                        focus: true,
                        ..open
                    });
                } else {
                    record_action(&mut cx.state.verification, Ok(()));
                    ui.ctx().request_repaint();
                }
            }
        }
        None => {}
    }
    if let Some((index, column)) = response.edit {
        let row = &view.rows[index];
        let cell = if Some(column) == view.column(Col::Limit) {
            SpecificationCell::Limit
        } else {
            SpecificationCell::Name
        };
        let seed = match cell {
            SpecificationCell::Name => row.name.clone(),
            SpecificationCell::Limit => limit_spelling(
                &row.comparison,
                &row.unit,
                cx.model.preferences.quantity_presentation_policy(),
                cx.wb.number_locale,
            ),
        };
        draft = Some(SpecificationCellDraft {
            measurement: row.measurement.clone(),
            cell,
            text: seed.clone(),
            seed,
            focus: true,
        });
    }
    cx.state.verification.specification_cell_draft = draft;

    if let Some(cell) = response.double_clicked {
        let measurement = view.rows[cell.row].measurement.clone();
        match cell.column.and_then(|column| view.columns.get(column)) {
            Some(Col::Nominal) => {
                open_value(cx, &measurement, |_, row| row.nominal.as_ref()?.evidence);
            }
            Some(Col::Worst | Col::At | Col::Margin | Col::Yield) => {
                open_worst_point(cx, &measurement);
            }
            _ => {}
        }
    }
    if enter && let Some(row) = cx.state.verification.specifications_table.selected_row() {
        let measurement = view.rows[row].measurement.clone();
        open_worst_point(cx, &measurement);
    }
    if let Some(request) = response.context_menu {
        cx.state.verification.specifications_menu = Some(SpecificationsMenu {
            kind: SpecificationsMenuKind::Row(view.rows[request.cell.row].measurement.clone()),
            position: request.position,
        });
        ui.ctx().request_repaint();
    }
    if delete && let Some(row) = cx.state.verification.specifications_table.selected_row() {
        let measurement = view.rows[row].measurement.clone();
        delete_specification(cx, &measurement);
    }
}

/// Apply what the reader typed into one cell: a new name, or a new limit.
fn apply_cell(
    cx: &mut Cx<'_, SimulateFeature>,
    row: &RowView,
    open: &SpecificationCellDraft,
) -> Result<(), String> {
    let measurement = open.measurement.clone();
    match open.cell {
        SpecificationCell::Name => {
            let name = open.text.trim().to_owned();
            if name.is_empty() {
                return Err(format!(
                    "{} keeps its name: a name cannot be empty.",
                    row.name
                ));
            }
            edit_specifications(cx, |definitions| {
                let index = definition_index(definitions, None, &measurement)
                    .ok_or_else(|| format!("{measurement} is no longer in the test"))?;
                let definition = &mut definitions[index];
                let detail = format!(
                    "Renamed specification {} to {name}.",
                    definition.requirement_name
                );
                definition.requirement_name = name;
                Ok(detail)
            })
            .map(|_| ())
            .map_err(|problem| format!("{} was not renamed: {problem}.", row.name))
        }
        SpecificationCell::Limit => {
            let comparison = parse_limit(
                &open.text,
                &row.unit,
                &row.comparison,
                cx.model.preferences.quantity_presentation_policy(),
                cx.wb.number_locale,
            )
            .map_err(|problem| format!("The limit of {} was not set: {problem}.", row.name))?;
            edit_specifications(cx, |definitions| {
                let index = definition_index(definitions, None, &measurement)
                    .ok_or_else(|| format!("{measurement} is no longer in the test"))?;
                Ok(set_limit(&mut definitions[index], comparison))
            })
            .map(|_| ())
            .map_err(|problem| format!("The limit of {} was not set: {problem}.", row.name))
        }
    }
}

/// Take `measurement`'s specification out of the plan, as one plan change,
/// and say on the status line what went.
fn delete_specification(cx: &mut Cx<'_, SimulateFeature>, measurement: &str) {
    let deleted = edit_specifications(cx, |definitions| {
        let index = definition_index(definitions, None, measurement)
            .ok_or_else(|| format!("{measurement} is no longer in the test"))?;
        let definition = definitions.remove(index);
        Ok(format!(
            "Deleted specification {}.",
            definition.requirement_name
        ))
    });
    match deleted {
        Ok(line) => {
            cx.state.verification.specification_cell_draft = None;
            cx.state.verification.specification_draft = None;
            cx.state.selected_specification = None;
            record_action(&mut cx.state.verification, Ok(()));
            cx.wb.prompt(line);
        }
        Err(problem) => record_action(
            &mut cx.state.verification,
            Err(format!("{measurement} was not deleted: {problem}.")),
        ),
    }
}

/// The plan's specification judged under `measurement`.
fn plan_definition(model: &Model, measurement: &str) -> Option<SpecificationDefinition> {
    let plan = verification_plan_id(model)?;
    let definitions = &model
        .workspace
        .content
        .plan_data(plan)?
        .specification_definitions;
    definition_index(definitions, None, measurement).map(|index| definitions[index].clone())
}

/// Whether a duplicate of the specification under `measurement` would be
/// judged: one limiting a plan output reads that output under any name, while
/// a measurement the run writes answers to its own name only.
fn duplicable(model: &Model, measurement: &str) -> bool {
    plan_definition(model, measurement).is_some_and(|definition| definition.output.is_some())
}

/// The name `name` numbered past every name already `taken`: `gain 2`,
/// `gain 3`.
fn numbered_name(name: &str, taken: &[String]) -> String {
    (2..)
        .map(|number| format!("{name} {number}"))
        .find(|candidate| {
            !taken
                .iter()
                .any(|taken| taken.eq_ignore_ascii_case(candidate))
        })
        .unwrap_or_else(|| name.to_owned())
}

/// Duplicate the specification under `measurement` as one plan change, and
/// select the copy: the same output, limit, unit, role, scope, guard band,
/// producer and reference table, under its own identity, requirement key and
/// measurement name, and a name numbered past the plan's. A copy is the
/// engineer's own, so it carries no imported requirement row and no waiver.
fn duplicate_specification(cx: &mut Cx<'_, SimulateFeature>, measurement: &str) {
    let Some(original) = plan_definition(cx.model, measurement) else {
        record_action(
            &mut cx.state.verification,
            Err(format!("{measurement} is no longer in the test.")),
        );
        return;
    };
    let plan = verification_plan_id(cx.model);
    let definitions = plan
        .and_then(|plan| cx.model.workspace.content.plan_data(plan))
        .map(|data| data.specification_definitions.clone())
        .unwrap_or_default();
    let measurements = definitions
        .iter()
        .map(|definition| definition.measurement.to_lowercase())
        .collect::<Vec<_>>();
    let names = definitions
        .iter()
        .map(|definition| definition.requirement_name.clone())
        .collect::<Vec<_>>();
    let Some(copy_measurement) = measurement_name_for(&original.measurement, &measurements) else {
        record_action(
            &mut cx.state.verification,
            Err(format!(
                "{measurement} was not duplicated: no name is free for it."
            )),
        );
        return;
    };
    let fresh = new_definition(&copy_measurement, &original.unit);
    let requirement_name = if original
        .requirement_name
        .eq_ignore_ascii_case(&original.measurement)
    {
        copy_measurement.clone()
    } else {
        numbered_name(&original.requirement_name, &names)
    };
    add_definition(
        cx,
        SpecificationDefinition {
            id: fresh.id,
            requirement_key: fresh.requirement_key,
            requirement_name,
            measurement: copy_measurement,
            source: None,
            waiver: None,
            ..original
        },
    );
}

/// Open the analysis that gave `measurement`'s worst value in Results, on the
/// trial, corner or sweep point it is of.
fn open_worst_point(cx: &mut Cx<'_, SimulateFeature>, measurement: &str) {
    open_value(cx, measurement, worst_evidence);
}

/// What gave `row` its worst value. A run that holds no value opens on the
/// analysis that was to give one.
fn worst_evidence(sheet: &Sheet, row: &Row) -> Option<Evidence> {
    let worst = row.worst.as_ref();
    worst.and_then(|worst| worst.evidence).or_else(|| {
        let point = worst
            .and_then(|worst| worst.point)
            .or_else(|| sheet.points.iter().position(|point| point.nominal))?;
        row.cells.get(point)?.evidence
    })
}

/// That the view states no run, and why: the test has none, or none of its
/// runs is the one shown. `None` while it states one.
fn no_run(model: &Model) -> Option<&'static str> {
    if verification_run(model).is_some() {
        None
    } else if verification_run_held(model) {
        Some("No run is selected.")
    } else {
        Some("This test has no run yet.")
    }
}

/// Why the menu cannot open `measurement`'s worst value in Results; `None`
/// where it can.
fn worst_point_refusal(model: &Model, measurement: &str) -> Option<&'static str> {
    const NO_VALUE: &str = "This run holds no value of this specification.";
    if let Some(no_run) = no_run(model) {
        return Some(no_run);
    }
    let found = (|| {
        let run = model.simulation.active_run()?;
        let sheet = model.simulation.verification_sheet()?;
        let row = sheet
            .rows
            .iter()
            .find(|row| row.measurement.eq_ignore_ascii_case(measurement))?;
        row.worst.as_ref()?.value?;
        Some((run, worst_evidence(sheet, row)?, &row.measurement))
    })();
    let Some((run, evidence, measurement)) = found else {
        return Some(NO_VALUE);
    };
    hop::target(run, evidence, measurement).err()
}

/// Open the analysis that gave one of `measurement`'s values in Results:
/// the one `evidence` picks from its row.
fn open_value(
    cx: &mut Cx<'_, SimulateFeature>,
    measurement: &str,
    evidence: impl FnOnce(&Sheet, &Row) -> Option<Evidence>,
) {
    let found = (|| {
        let sheet = cx
            .model
            .simulation
            .verification_sheet()
            .ok_or_else(|| "Nothing has been judged yet.".to_owned())?;
        let row = sheet
            .rows
            .iter()
            .find(|row| row.measurement.eq_ignore_ascii_case(measurement))
            .ok_or_else(|| format!("{measurement} is no longer in the test."))?;
        evidence(sheet, row)
            .map(|evidence| (evidence, row.measurement.clone()))
            .ok_or_else(|| format!("This run holds no result of {} to open.", row.name))
    })();
    match found {
        Ok((evidence, measurement)) => {
            super::corners::open_in_results(cx, evidence, &measurement);
        }
        Err(problem) => record_action(&mut cx.state.verification, Err(problem)),
    }
}

/// Show `measurement` in Corners: its column selected at the point its worst
/// value fell at, or the nominal point, in whichever arrangement Corners
/// was left in, with Failing only cleared where it would hide that cell.
fn show_in_corners(cx: &mut Cx<'_, SimulateFeature>, measurement: &str) {
    let Some(sheet) = cx
        .model
        .simulation
        .verification_sheet()
        .filter(|sheet| sheet.points.len() > 1)
    else {
        record_action(&mut cx.state.verification, Err(ONE_POINT.to_owned()));
        return;
    };
    let Some(spec) = sheet
        .rows
        .iter()
        .position(|row| row.measurement.eq_ignore_ascii_case(measurement))
    else {
        record_action(
            &mut cx.state.verification,
            Err(format!("{measurement} is no longer in the test.")),
        );
        return;
    };
    let point = sheet.rows[spec]
        .worst
        .as_ref()
        .and_then(|worst| worst.point)
        .or_else(|| sheet.points.iter().position(|point| point.nominal))
        .unwrap_or(0);
    let session = &mut cx.state.verification;
    let hidden = if !session.corners_by_point {
        !shown_specifications(sheet, true).contains(&spec)
    } else {
        !shown_points(sheet, true).contains(&point)
    };
    if session.corners_failing_only && hidden {
        session.corners_failing_only = false;
    }
    session.corners_table.selection = turned_selection(
        sheet,
        SelectedPoint {
            point,
            row: Some(spec),
        },
        !session.corners_by_point,
    );
    record_action(session, Ok(()));
    cx.state.verification_page = VerificationPage::Corners;
}

/// Add a specification of `measurement`, tracked until a limit is set, and
/// select it so its limit and the inspector are the next thing to edit.
fn add_specification(cx: &mut Cx<'_, SimulateFeature>, measurement: &str, unit: &str) {
    add_definition(cx, new_definition(measurement, unit));
}

/// A specification limiting the plan's output `output`, under the
/// measurement name `measurement`, in the unit its value reads in.
fn add_output_specification(
    cx: &mut Cx<'_, SimulateFeature>,
    output: crate::product::SavedOutputId,
    measurement: &str,
    unit: &str,
) {
    let mut definition = new_definition(measurement, unit);
    definition.output = Some(output);
    add_definition(cx, definition);
}

fn add_definition(cx: &mut Cx<'_, SimulateFeature>, definition: SpecificationDefinition) {
    let measurement = definition.measurement.clone();
    let added = edit_specifications(cx, |definitions| {
        if definition_index(definitions, None, &definition.measurement).is_some() {
            return Err(format!("the test already names {}", definition.measurement));
        }
        let detail = format!("Added specification {}.", definition.requirement_name);
        definitions.push(definition);
        Ok(detail)
    });
    match added {
        Ok(_) => {
            cx.state.selected_specification = Some(measurement.clone());
            cx.state.verification.specification_draft = None;
            record_action(&mut cx.state.verification, Ok(()));
        }
        Err(problem) => record_action(
            &mut cx.state.verification,
            Err(format!("{measurement} was not added: {problem}.")),
        ),
    }
}

pub(crate) fn new_definition(measurement: &str, unit: &str) -> SpecificationDefinition {
    SpecificationDefinition::new_from_projection(&SpecEntry {
        measurement: measurement.to_owned(),
        expression: String::new(),
        min: None,
        max: None,
        unit: unit.to_owned(),
        scope: SpecPointScope::AllPoints,
    })
}

/// Whether `run` holds any measurement a specification can limit.
fn measures_something(run: &crate::state::SimulationRun) -> bool {
    let limitable = |name: &str| new_definition(name, "").validate().is_ok();
    run.analyses
        .iter()
        .filter(|analysis| analysis.success)
        .any(|analysis| {
            let names = analysis.scalar_evidence_names();
            names.iter().any(|name| limitable(name))
                || analysis.family_metadata.as_ref().is_some_and(|family| {
                    let mut members = family.member_measurements().iter();
                    members.any(|member| {
                        let mut measured = member.measurements.iter();
                        measured.any(|measurement| limitable(&measurement.name))
                    })
                })
        })
}

/// The measurements the run holds that no specification names, with the unit
/// the run measured each in, in name order. Only names a specification can
/// take are offered.
fn unnamed_measurements(model: &Model) -> Vec<(String, String)> {
    let Some(run) = model.simulation.active_run() else {
        return Vec::new();
    };
    let named = verification_plan_id(model).map_or_else(
        || model.workspace.content.specs.clone(),
        |plan_id| model.workspace.content.active_specs(plan_id).to_vec(),
    );
    let mut found: Vec<(String, String)> = Vec::new();
    let mut offer = |name: &str, unit: Option<&str>| {
        if named
            .iter()
            .any(|spec| spec.measurement.eq_ignore_ascii_case(name))
            || found
                .iter()
                .any(|(known, _)| known.eq_ignore_ascii_case(name))
        {
            return;
        }
        let unit = unit.unwrap_or_default().to_owned();
        if new_definition(name, &unit).validate().is_ok() {
            found.push((name.to_owned(), unit));
        }
    };
    for analysis in run.analyses.iter().filter(|analysis| analysis.success) {
        for name in analysis.scalar_evidence_names() {
            let unit = analysis
                .scalar_evidence(&name)
                .into_iter()
                .find_map(|candidate| {
                    candidate
                        .unit
                        .and_then(|unit| unit.symbol().map(str::to_owned))
                });
            offer(&name, unit.as_deref());
        }
        if let Some(family) = &analysis.family_metadata {
            for member in family.member_measurements() {
                for measurement in &member.measurements {
                    let unit = measurement.unit.as_ref().and_then(|unit| unit.symbol());
                    offer(&measurement.name, unit);
                }
            }
        }
    }
    found.sort_by_cached_key(|(name, _)| name.to_lowercase());
    found
}

/// One of the plan's outputs Add specification offers: its identity and
/// name, the measurement name its specification takes, and the unit its
/// value reads in.
struct OfferedOutput {
    id: crate::product::SavedOutputId,
    name: String,
    measurement: String,
    unit: String,
}

/// The plan's outputs a specification can limit that none limits yet, in
/// the plan's order. Only an expression reads one number.
fn unlimited_outputs(model: &Model) -> Vec<OfferedOutput> {
    let Some(data) =
        verification_plan_id(model).and_then(|plan| model.workspace.content.plan_data(plan))
    else {
        return Vec::new();
    };
    let mut taken = data
        .specification_definitions
        .iter()
        .map(|definition| definition.measurement.to_lowercase())
        .collect::<Vec<_>>();
    let mut offered = Vec::new();
    for output in &data.saved_outputs {
        if output.kind() != crate::state::SavedOutputKind::DerivedExpression
            || data
                .specification_definitions
                .iter()
                .any(|definition| definition.output == Some(output.id))
        {
            continue;
        }
        if let Some(measurement) = measurement_name_for(&output.name, &taken) {
            taken.push(measurement.to_lowercase());
            offered.push(OfferedOutput {
                id: output.id,
                name: output.name.clone(),
                measurement,
                unit: output.value_unit(),
            });
        }
    }
    offered
}

/// The measurement name a specification limiting the output `name` takes:
/// the output's own name where a specification can take it (`gain db` reads
/// `gain_db`), numbered past the names already `taken`.
pub(crate) fn measurement_name_for(name: &str, taken: &[String]) -> Option<String> {
    let mut base = name
        .trim()
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() {
                character
            } else {
                '_'
            }
        })
        .collect::<String>();
    if !base.starts_with(|character: char| character.is_ascii_alphabetic() || character == '_') {
        base.insert_str(0, "out_");
    }
    let mut candidate = base.clone();
    let mut number = 1;
    while taken.contains(&candidate.to_lowercase()) {
        number += 1;
        candidate = format!("{base}_{number}");
    }
    new_definition(&candidate, "")
        .validate()
        .is_ok()
        .then_some(candidate)
}

/// What a menu row does, or why it does nothing.
type MenuAction = Result<MenuChoice, &'static str>;

/// What a menu row does.
#[derive(Debug, Clone, PartialEq)]
enum MenuChoice {
    Add {
        measurement: String,
        unit: String,
    },
    AddOutput {
        output: crate::product::SavedOutputId,
        measurement: String,
        unit: String,
    },
    ShowInCorners(String),
    OpenWorstPoint(String),
    Duplicate(String),
    Delete(String),
}

/// The row action that opens Results where the specification did worst.
const OPEN_WORST_POINT: &str = "Open worst point in Results";

/// The menu the view has open: the measurements to add, or one row's actions.
fn menus(ui: &mut Ui, cx: &mut Cx<'_, SimulateFeature>, view: &SheetView) {
    let Some(menu) = cx.state.verification.specifications_menu.clone() else {
        return;
    };
    let mut items: Vec<(String, MenuAction)> = Vec::new();
    // What the menu says in place of its rows.
    let mut note = None;
    match &menu.kind {
        SpecificationsMenuKind::Add => {
            // A specification is a limit on one of the plan's outputs, or on a
            // measurement the run wrote that is not one of them.
            let outputs = unlimited_outputs(cx.model);
            let unnamed = unnamed_measurements(cx.model)
                .into_iter()
                .filter(|(measurement, _)| {
                    !outputs
                        .iter()
                        .any(|offered| offered.measurement.eq_ignore_ascii_case(measurement))
                })
                .collect::<Vec<_>>();
            items.extend(outputs.into_iter().map(|offered| {
                (
                    offered.name,
                    Ok(MenuChoice::AddOutput {
                        output: offered.id,
                        measurement: offered.measurement,
                        unit: offered.unit,
                    }),
                )
            }));
            if items.is_empty() && unnamed.is_empty() {
                note = Some(match cx.model.simulation.active_run() {
                    None => "This test has no run yet to read measurements from.",
                    Some(run) if measures_something(run) => {
                        "Every measurement of this run has a specification."
                    }
                    Some(_) => "This run has no measurement to limit.",
                });
            }
            items.extend(unnamed.into_iter().map(|(measurement, unit)| {
                (
                    measurement.clone(),
                    Ok(MenuChoice::Add { measurement, unit }),
                )
            }));
        }
        SpecificationsMenuKind::Row(measurement) => {
            if view.row(measurement).is_none() {
                cx.state.verification.specifications_menu = None;
                return;
            }
            let sheet = cx.model.simulation.verification_sheet();
            let corners = sheet.is_some_and(|sheet| sheet.points.len() > 1);
            items.push((
                "Show in Corners".to_owned(),
                if corners {
                    Ok(MenuChoice::ShowInCorners(measurement.clone()))
                } else {
                    Err(no_run(cx.model).unwrap_or(ONE_POINT))
                },
            ));
            items.push((
                OPEN_WORST_POINT.to_owned(),
                match worst_point_refusal(cx.model, measurement) {
                    None => Ok(MenuChoice::OpenWorstPoint(measurement.clone())),
                    Some(why) => Err(why),
                },
            ));
            items.push((
                "Duplicate".to_owned(),
                if !view.editable {
                    Err(NO_TEST)
                } else if duplicable(cx.model, measurement) {
                    Ok(MenuChoice::Duplicate(measurement.clone()))
                } else {
                    Err("Only a limit on one of the test's outputs can be copied.")
                },
            ));
            items.push((
                "Delete".to_owned(),
                if view.editable {
                    Ok(MenuChoice::Delete(measurement.clone()))
                } else {
                    Err(NO_TEST)
                },
            ));
        }
    }
    let mut open = true;
    let mut chosen = None;
    let id = menu_id();
    let shown = crate::ui::widgets::menu_popup_at(
        id,
        ui.ctx().clone(),
        egui::PopupAnchor::Position(menu.position),
        // The layer it opens from, so a greyed row's reason shows on hover.
        ui.layer_id(),
    )
    .open_bool(&mut open)
    .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
    .align(egui::RectAlign::BOTTOM_START)
    .align_alternatives(&[
        egui::RectAlign::TOP_START,
        egui::RectAlign::BOTTOM_END,
        egui::RectAlign::TOP_END,
    ])
    .width(MENU_W)
    .show(|ui| {
        ui.spacing_mut().item_spacing = egui::Vec2::ZERO;
        if let Some(note) = note {
            menu_note(ui, note);
        }
        for (label, action) in &items {
            let row = menu_row(ui, label, action.is_ok());
            match action {
                Ok(choice) if row.clicked() => {
                    chosen = Some(choice.clone());
                    ui.close();
                }
                Ok(_) => {}
                Err(why) => {
                    row.menu_row_reason(*why);
                }
            }
        }
    });
    #[cfg(any(test, feature = "test-support"))]
    if let Some(shown) = &shown {
        super::raster::probe(ui, "menu", shown.response.rect);
    }
    let _ = shown;
    if !open || chosen.is_some() {
        cx.state.verification.specifications_menu = None;
    }
    match chosen {
        Some(MenuChoice::Add { measurement, unit }) => add_specification(cx, &measurement, &unit),
        Some(MenuChoice::AddOutput {
            output,
            measurement,
            unit,
        }) => add_output_specification(cx, output, &measurement, &unit),
        Some(MenuChoice::ShowInCorners(measurement)) => show_in_corners(cx, &measurement),
        Some(MenuChoice::OpenWorstPoint(measurement)) => open_worst_point(cx, &measurement),
        Some(MenuChoice::Duplicate(measurement)) => duplicate_specification(cx, &measurement),
        Some(MenuChoice::Delete(measurement)) => delete_specification(cx, &measurement),
        None => {}
    }
}

/// What the menu says in place of its rows, on as many lines as it takes.
fn menu_note(ui: &mut Ui, text: &str) {
    let color = Tokens::get(ui.ctx()).color.text_dim;
    let font = theme::sans(tokens::FS_1, FontWeight::Regular);
    egui::Frame::new()
        .inner_margin(egui::vec2(TABLE_EDGE_INSET, 6.0))
        .show(ui, |ui| {
            ui.add(egui::Label::new(egui::RichText::new(text).font(font).color(color)).wrap());
        });
}

/// One menu row: its label, faint when it does nothing.
fn menu_row(ui: &mut Ui, label: &str, enabled: bool) -> egui::Response {
    let t = Tokens::get(ui.ctx());
    let height = tokens::MENU_ROW_HEIGHT;
    let (rect, response) = ui.allocate_exact_size(
        egui::vec2(ui.available_width(), height),
        if enabled {
            egui::Sense::click()
        } else {
            egui::Sense::hover()
        },
    );
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, enabled, label));
    if enabled && (response.hovered() || response.is_pointer_button_down_on()) {
        ui.painter().rect_filled(rect, t.radius, t.color.bg_hover);
    }
    let font = theme::sans(tokens::FS_1, FontWeight::Regular);
    let words = elide_text(
        ui,
        label,
        &font,
        (rect.width() - 2.0 * TABLE_EDGE_INSET).max(0.0),
    );
    ui.painter().text(
        egui::pos2(rect.left() + TABLE_EDGE_INSET, rect.center().y),
        egui::Align2::LEFT_CENTER,
        words,
        font,
        if enabled {
            t.color.text
        } else {
            t.color.text_faint
        },
    );
    theme::paint_focus_ring(ui, &response, rect);
    response
}

/// The sheet as shown, as comma-separated values: the columns on screen and
/// the rows `filter` keeps. A value is a number at full precision, in the
/// unit its row names in a column of its own.
fn sheet_csv(sheet: &Sheet, view: &SheetView, filter: &str) -> String {
    let needle = filter.trim().to_lowercase();
    let guarded = sheet.rows.iter().any(|row| row.guard_band > 0.0);
    let line = |fields: Vec<String>| {
        fields
            .iter()
            .map(|text| rspice_formats::table::escape_csv_field(text))
            .collect::<Vec<_>>()
            .join(",")
    };
    let number = |value: Option<f64>| value.map_or_else(String::new, |value| value.to_string());
    let heads = |col: &Col| match col {
        // The mark's column is a status in a file, spelled out.
        Col::Mark => vec!["Status"],
        Col::Specification => vec![col.head(), "Unit"],
        Col::Limit if guarded => vec!["Minimum", "Maximum", "Guard band"],
        Col::Limit => vec!["Minimum", "Maximum"],
        Col::Yield => vec!["Yield (%)"],
        Col::Nominal | Col::Worst | Col::Margin | Col::At => vec![col.head()],
    };
    let fields = |row: &Row, col: &Col| {
        let worst = row.worst.as_ref();
        match col {
            Col::Mark => vec![row.status.map_or("", status_word).to_owned()],
            Col::Specification => vec![row.name.clone(), row.unit.clone()],
            Col::Limit => {
                let (minimum, maximum) = row.comparison.bounds();
                let mut fields = vec![number(minimum), number(maximum)];
                if guarded {
                    fields.push(number(Some(row.guard_band).filter(|band| *band > 0.0)));
                }
                fields
            }
            Col::Nominal => vec![number(row.nominal.as_ref().and_then(|cell| cell.value))],
            Col::Worst => vec![number(worst.and_then(|worst| worst.value))],
            Col::Margin => {
                vec![number(worst.and_then(|worst| {
                    worst.signed_margin.filter(|_| worst.value.is_some())
                }))]
            }
            Col::Yield => vec![number(
                row.statistics
                    .as_ref()
                    .and_then(|statistics| statistics.yield_count)
                    .map(|count| count.percent()),
            )],
            Col::At => vec![
                worst
                    .and_then(|worst| sheet.worst_at(worst))
                    .unwrap_or_default(),
            ],
        }
    };
    let mut lines = vec![line(
        view.columns
            .iter()
            .flat_map(heads)
            .map(str::to_owned)
            .collect(),
    )];
    for row in &view.rows {
        if needle.is_empty()
            || row
                .cells
                .iter()
                .any(|cell| cell.text.to_lowercase().contains(&needle))
        {
            let row = &sheet.rows[row.at];
            lines.push(line(
                view.columns
                    .iter()
                    .flat_map(|col| fields(row, col))
                    .collect(),
            ));
        }
    }
    let mut text = lines.join("\r\n");
    text.push_str("\r\n");
    text
}

/// The sheet's roll-up in words: how many specifications, and how many of
/// them fail, err, went unmeasured or undecided, pass near a limit or are
/// waived. The
/// navigator, the toolbar and the table all count from the same sheet, so
/// they cannot disagree.
pub fn counts_line(sheet: &Sheet) -> String {
    let total = sheet.rows.len();
    if total == 0 {
        return "no specifications".to_owned();
    }
    let mut parts = vec![format!(
        "{total} specification{}",
        if total == 1 { "" } else { "s" }
    )];
    if sheet.is_judged() {
        let counts = sheet.summary.counts;
        if counts.fail > 0 {
            parts.push(format!(
                "{} {}",
                counts.fail,
                if counts.fail == 1 { "fails" } else { "fail" }
            ));
        }
        if counts.error > 0 {
            parts.push(format!(
                "{} error{}",
                counts.error,
                if counts.error == 1 { "" } else { "s" }
            ));
        }
        parts.extend(sheet.unmeasured_words());
        if counts.near > 0 {
            parts.push(format!("{} near", counts.near));
        }
        if counts.waived > 0 {
            parts.push(format!("{} waived", counts.waived));
        }
    }
    parts.join(" \u{b7} ")
}

/// The problem the sheet's roll-up leads with, if it has one.
pub fn counts_problem(sheet: &Sheet) -> Option<Problem> {
    let counts = sheet.summary.counts;
    if !sheet.is_judged() {
        None
    } else if counts.fail + counts.error > 0 {
        Some(Problem::Failure)
    } else if counts.not_measured + counts.not_decided > 0 {
        Some(Problem::Warning)
    } else {
        None
    }
}

/// The toolbar's summary: the roll-up, whether acceptance is blocked, and
/// whether the limits changed since the run, or why nothing is judged.
fn summary_line(sheet: &Sheet, run: Option<u64>, runs_held: bool) -> String {
    let mut parts = vec![counts_line(sheet)];
    match sheet.refusal() {
        // With no run selected, what is missing is a run, and the way to one
        // is the plan's own Run: Verify has none of its own.
        Some(_) if run.is_none() => parts.push(
            if runs_held {
                "not judged: no run is selected"
            } else {
                "not judged until the test runs"
            }
            .to_owned(),
        ),
        Some(refusal) => parts.push(format!("not judged: {refusal}")),
        None => {
            if sheet
                .summary
                .acceptance
                .as_ref()
                .is_some_and(|acceptance| acceptance.blocked)
            {
                parts.push("acceptance blocked".to_owned());
            }
            if let Some(points) = sheet.summary.points_ran {
                parts.push(points.words());
            }
            if sheet.summary.limits == LimitsSinceRun::Edited {
                parts.push(run.map_or_else(
                    || "limits edited since the run".to_owned(),
                    |run| format!("limits edited since Run {run}"),
                ));
            }
        }
    }
    parts.join(" \u{b7} ")
}

/// A row's status in words.
pub fn status_word(status: RowStatus) -> &'static str {
    match status {
        RowStatus::Pass => "Pass",
        RowStatus::Near => "Near",
        RowStatus::Fail => "Fail",
        RowStatus::Error => "Error",
        RowStatus::NotMeasured => "Not measured",
        RowStatus::NotDecided => "Not decided",
        RowStatus::Waived => "Waived",
        RowStatus::Tracked => "Tracked",
    }
}

const fn status_severity(status: RowStatus) -> u8 {
    match status {
        RowStatus::Error => 5,
        RowStatus::Fail => 4,
        RowStatus::NotMeasured | RowStatus::NotDecided => 3,
        RowStatus::Near => 2,
        RowStatus::Waived => 1,
        RowStatus::Pass | RowStatus::Tracked => 0,
    }
}

/// Lay the sheet out for this frame, with the row `selected` names open to
/// editing and a failing worst value washed in `wash`.
fn sheet_view(model: &Model, selected: Option<&str>, wash: egui::Color32) -> SheetView {
    let editable = verification_plan_id(model).is_some();
    let Some(sheet) = model.simulation.verification_sheet() else {
        return SheetView {
            editable,
            columns: Vec::new(),
            rows: Vec::new(),
            keys: Vec::new(),
            groups: Vec::new(),
            summary: None,
        };
    };
    let trials = sheet.rows.iter().any(|row| {
        row.worst.as_ref().is_some_and(|worst| {
            matches!(
                worst.member,
                Some(
                    FamilyMemberId::MonteCarloTrial { .. }
                        | FamilyMemberId::MonteCarloSequenceTrial { .. }
                )
            )
        })
    });
    let statistics = sheet.rows.iter().any(|row| row.statistics.is_some());
    // A run that marks no point nominal has no nominal value to state, and a
    // column of dashes on every row would say only that. Where the worst
    // value fell is read last, after the value and the room it leaves.
    let mut columns = vec![Col::Mark, Col::Specification, Col::Limit];
    if sheet.points.iter().any(|point| point.nominal) {
        columns.push(Col::Nominal);
    }
    columns.push(Col::Worst);
    columns.push(Col::Margin);
    if statistics {
        columns.push(Col::Yield);
    }
    if sheet.points.len() > 1 || trials {
        columns.push(Col::At);
    }

    let (order, groups) = grouped_order(model, sheet);
    let rows = order
        .iter()
        .map(|index| {
            let row = &sheet.rows[*index];
            let open = editable
                && selected.is_some_and(|selected| selected.eq_ignore_ascii_case(&row.measurement));
            RowView {
                at: *index,
                measurement: row.measurement.clone(),
                name: row.name.clone(),
                unit: row.unit.clone(),
                comparison: row.comparison.clone(),
                cells: columns
                    .iter()
                    .map(|col| cell(sheet, row, *col, (open, wash)))
                    .collect(),
            }
        })
        .collect::<Vec<_>>();
    let keys = rows
        .iter()
        .map(|row| RowKey::Text(row.measurement.clone()))
        .collect();
    let run = verification_run(model).map(|run| run.id);
    let runs_held = verification_run_held(model);
    SheetView {
        editable,
        columns,
        rows,
        keys,
        groups,
        summary: (!sheet.rows.is_empty()).then(|| {
            let summary = Summary::plain(summary_line(sheet, run, runs_held));
            if run.is_none() && !runs_held {
                summary.with_action("Run")
            } else {
                summary.of_run(model.changed_since_shown_run())
            }
        }),
    }
}

/// The rows in the order shown, and the heads over them: rows that name no
/// producing analysis first, then each named analysis's rows under its name,
/// in the order the plan first names it. With fewer than two analyses named,
/// plan order and no heads.
pub(crate) fn grouped_order(model: &Model, sheet: &Sheet) -> (Vec<usize>, Vec<Group>) {
    let analyses = sheet
        .rows
        .iter()
        .map(|row| row.producing_analysis)
        .collect::<Vec<_>>();
    grouped_by_analysis(model, &analyses)
}

/// [`grouped_order`] over rows whose analyses are `analyses`, a row's by its
/// place in the sheet; `None` for a row that names none.
pub(crate) fn grouped_by_analysis(
    model: &Model,
    analyses: &[Option<AnalysisInstanceId>],
) -> (Vec<usize>, Vec<Group>) {
    let mut producers = Vec::new();
    for id in analyses.iter().flatten() {
        if !producers.contains(id) {
            producers.push(*id);
        }
    }
    let plain = (0..analyses.len()).collect::<Vec<_>>();
    if producers.len() < 2 {
        return (plain, Vec::new());
    }
    let plan = model.sim_setup.stable_analysis_plan().ok();
    let label = |id| {
        plan.and_then(|plan| {
            plan.instances()
                .iter()
                .position(|instance| instance.id() == id)
                .and_then(|index| plan.instance_list_label(index))
        })
        .unwrap_or_else(|| "An analysis no longer in the test".to_owned())
    };
    let mut order = plain
        .iter()
        .copied()
        .filter(|index| analyses[*index].is_none())
        .collect::<Vec<_>>();
    let mut groups = Vec::new();
    for id in producers {
        groups.push(Group::new(label(id), order.len()));
        order.extend(
            plain
                .iter()
                .copied()
                .filter(|index| analyses[*index] == Some(id)),
        );
    }
    (order, groups)
}

/// A row's mark, alone in its leading column, as Corners marks a point: the
/// warning of a near miss or of a limit the run was cut short of deciding,
/// the cross of a failure, the mark of a failed
/// measurement, and the dash of a specification nothing measured; nothing
/// for a pass, which would repeat one tick down the table, for a value only
/// tracked, or for a waived failure, which says under whose waiver on hover.
/// Sorted by severity, a pass under the marks.
fn mark(row: &Row) -> Cell {
    let Some(status) = row.status else {
        return Cell::empty();
    };
    let severity = SortKey::Status(status_severity(status));
    let cell = match status {
        RowStatus::Pass | RowStatus::Tracked => Cell::empty(),
        RowStatus::Waived => Cell::empty().hint(waiver_words(row).unwrap_or_default()),
        RowStatus::Near => Cell::problem("", Problem::Warning).hint("Passes, near a limit"),
        RowStatus::NotDecided => Cell::problem("", Problem::Warning).hint(
            row.undecided
                .as_deref()
                .map_or_else(String::new, rspice_results::cut_short::note),
        ),
        RowStatus::NotMeasured => {
            Cell::empty()
                .outcome(Outcome::NotRun)
                .hint(match (&row.failure, row.points_ran) {
                    (Some(why), _) => why.clone(),
                    (None, Some(points)) => format!("Not measured: {}", points.words()),
                    (None, None) => "Not measured: nothing in the run answered it".to_owned(),
                })
        }
        RowStatus::Fail => Cell::empty().outcome(Outcome::Failed).hint("Fails"),
        RowStatus::Error => Cell::problem("", Problem::Failure).hint(
            row.failure
                .clone()
                .unwrap_or_else(|| "A simulation or a measurement failed".to_owned()),
        ),
    };
    cell.sort_by(severity)
}

/// A row's worst value as Corners holds a point's: the value, its margin and
/// the status of the point it fell at, or the row's own where no point
/// holds it; `None` for a row nothing measured.
fn worst_reading(row: &Row) -> Option<SheetCell> {
    let worst = row.worst.as_ref()?;
    let at = worst.point.and_then(|point| row.cells.get(point));
    let status = at.map_or(
        match row.status {
            Some(RowStatus::Near) => CellStatus::Near,
            Some(RowStatus::Fail | RowStatus::Waived) => CellStatus::Fail,
            Some(RowStatus::Error) => CellStatus::Error,
            Some(RowStatus::NotMeasured | RowStatus::NotDecided) | None
                if worst.value.is_none() =>
            {
                CellStatus::Absent
            }
            _ => CellStatus::Pass,
        },
        |cell| cell.status,
    );
    Some(SheetCell {
        status,
        value: worst.value,
        signed_margin: worst.signed_margin,
        evidence_count: at.map_or(1, |cell| cell.evidence_count),
        failure: row.failure.clone(),
        evidence: worst.evidence,
    })
}

/// A number and its muted unit, from words that end in the unit.
fn number_runs(words: String) -> Vec<TextRun> {
    match words.rsplit_once(' ') {
        Some((number, unit)) => vec![
            TextRun::Value(number.to_owned()),
            TextRun::Muted(format!(" {unit}")),
        ],
        None => vec![TextRun::Value(words)],
    }
}

/// One cell of `row` in `col`; the name and the limit open for entry when the
/// row is selected and the plan can take an edit, and a failing worst value
/// washed in `wash`.
fn cell(sheet: &Sheet, row: &Row, col: Col, (open, wash): (bool, egui::Color32)) -> Cell {
    let unit = row.unit.as_str();
    let editable = |cell: Cell| if open { cell.editable() } else { cell };
    match col {
        Col::Mark => mark(row),
        Col::Specification => {
            let cell = Cell::text(&row.name);
            let cell = if row.name.eq_ignore_ascii_case(&row.measurement) {
                cell
            } else {
                cell.hint(format!("Measurement {}", row.measurement))
            };
            editable(cell)
        }
        Col::Limit => {
            let cell = limit_runs_cell(row);
            let key = match row.comparison.bounds() {
                (Some(bound), _) | (None, Some(bound)) => SortKey::Number(bound),
                (None, None) => SortKey::Missing,
            };
            editable(cell.sort_by(key))
        }
        Col::Nominal => {
            let value = row.nominal.as_ref().and_then(|nominal| nominal.value);
            value.map_or_else(Cell::absent, |value| {
                Cell::runs(reading(value, unit)).sort_by(SortKey::Number(value))
            })
        }
        Col::Worst => match worst_reading(row) {
            Some(worst) => reading_cell(row, &worst, wash),
            None => Cell::absent(),
        },
        Col::At => row
            .worst
            .as_ref()
            .and_then(|worst| sheet.worst_at(worst))
            .map_or_else(Cell::absent, Cell::text),
        Col::Margin => row
            .worst
            .as_ref()
            .and_then(|worst| worst.value.zip(worst.signed_margin))
            .map_or_else(Cell::absent, |(value, margin)| {
                Cell::runs(number_runs(difference_text(margin, value, unit)))
                    .sort_by(SortKey::Number(margin))
            }),
        Col::Yield => row
            .statistics
            .as_ref()
            .and_then(|statistics| Some((statistics.yield_count?, statistics.identical)))
            .map_or_else(Cell::absent, |(count, identical)| {
                let percent = count.percent();
                let shown = rspice_results::number_format::yield_to_digits(percent, 3);
                let cell = Cell::runs(number_runs(format!("{shown:.1} %")))
                    .sort_by(SortKey::Number(percent));
                match count.interval {
                    Some((low, high)) => cell.hint(format!(
                        "{} of {} trials hold \u{b7} 95 % interval {low:.1} % \u{2026} {high:.1} %",
                        grouped_count(count.passing),
                        grouped_count(count.total)
                    )),
                    None if identical => cell.hint(format!(
                        "{} of {} trials hold \u{b7} every trial gave the same value",
                        grouped_count(count.passing),
                        grouped_count(count.total)
                    )),
                    None => cell,
                }
            }),
    }
}

#[cfg(test)]
mod tests;
