//! Design's Setup page: the active test beside the drawing, as three tables
//! one under the other. Analyses: the enable tick, the name and the settings
//! the Analyses page writes. Variables: the name and the value, typed in
//! place. Outputs: the Plot tick, the name and the newest run's value.
//!
//! The page edits the store the Simulate pages edit, through their own
//! paths, so each edit is one step of Undo and a page open in Simulate shows
//! it at once. A click on an analysis opens its own fields under its row,
//! the rows its page form draws: a stop time changed here runs without
//! leaving the drawing. A row with a problem carries the mark, its reason
//! under the pointer. The three tables share their first column's width, so
//! their columns stand in one line.

use egui::{Pos2, Sense, Ui};
use rspice_app_workbench::workbench::state::DesignDockPage;
use rspice_results::verification::{RowStatus, limit_text};

use crate::product::{AnalysisInstanceId, DesignVariableId, SavedOutputId};
use rspice_simulation_contract::saved_output::SavedOutputDisplayIntent;

use crate::state::{DesignVariableQuantity, SimulationPage};
use crate::ui::tokens::Tokens;
use crate::ui::widgets::Problem;
use crate::ui::widgets::table::{
    Align, CELL_PAD, Cell, CellEditor, Column, DataTable, EditOutcome, LineHeights, RowKey,
    SORT_MARK_ROOM, TABLE_EDGE_INSET, TableResponse, TableState, fitted_standard_width,
    reading_runs,
};
use crate::workbench::app_state::Model;
use crate::workbench::design_system::{WorkbenchIcon, icon_button, panel_bleed};
use crate::workbench::framework::command_registry::ids;
use crate::workbench::framework::feature::Cx;
use crate::workbench::simulate::SimulateFeature;
use crate::workbench::simulate::commands::SimulateCommand;
use crate::workbench::surfaces::simulate::page_kit::{Tone, note_line};
use crate::workbench::surfaces::simulate::{
    ListRow, delete_analyses, duplicate_analyses, inline_form, kept_plan_rows, page_outputs,
    page_variables, set_analyses_enabled, workflows::commit_plan_change,
};

const ANALYSES: &str = "workbench.design.setup.analyses";
/// The analyses under the one open in place: the same table, continued
/// under its fields.
const ANALYSES_AFTER: &str = "workbench.design.setup.analyses-after";
const VARIABLES: &str = "workbench.design.setup.variables";
const OUTPUTS: &str = "workbench.design.setup.outputs";
const MENU: &str = "workbench.design.setup.menu";
const SECTION_MENU: &str = "workbench.design.setup.section-menu";
/// The least the last column narrows to before a table scrolls sideways.
const LAST_MIN_W: f32 = 96.0;

/// What the Setup page keeps between frames. Runtime-only: a half-typed
/// value is never test data.
#[derive(Debug, Clone, Default)]
pub struct SetupPanelState {
    /// The analysis whose fields are open under its row.
    pub(crate) open_analysis: Option<AnalysisInstanceId>,
    /// The one row selected on the page, which Delete and Space act on.
    selected: Option<SetupRow>,
    analyses: TableState,
    analyses_after: TableState,
    variables: TableState,
    outputs: TableState,
    /// The variable whose value is open for entry.
    value: Option<OpenValue>,
    /// The value the test last refused, with what was typed and why.
    refused: Option<RefusedValue>,
    /// The row whose menu is up, and where.
    menu: Option<(SetupRow, Pos2)>,
    /// The section whose head band's menu is up, and where.
    section_menu: Option<(Section, Pos2)>,
}

/// One of the page's three tables.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Section {
    Analyses,
    Variables,
    Outputs,
}

impl Section {
    const ALL: [Self; 3] = [Self::Analyses, Self::Variables, Self::Outputs];

    const fn title(self) -> &'static str {
        match self {
            Self::Analyses => "Analyses",
            Self::Variables => "Variables",
            Self::Outputs => "Outputs",
        }
    }

    /// What its command that adds a row is called.
    fn add_label(self) -> &'static str {
        use crate::workbench::framework::feature::CommandSet;
        match self {
            Self::Analyses => SimulateCommand::AddAnalysis.spec().label,
            Self::Variables => "Add variable\u{2026}",
            Self::Outputs => "Add output\u{2026}",
        }
    }
}

/// A row of the page, by what it names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SetupRow {
    Analysis(AnalysisInstanceId),
    Variable(DesignVariableId),
    Output(SavedOutputId),
}

#[derive(Debug, Clone)]
struct OpenValue {
    id: DesignVariableId,
    text: String,
    /// Take the keyboard this frame, as a cell does the frame it opens.
    focus: bool,
}

#[derive(Debug, Clone)]
struct RefusedValue {
    id: DesignVariableId,
    text: String,
    reason: String,
}

/// One variable of the test, as its row shows it.
struct VariableRow {
    id: DesignVariableId,
    name: String,
    expression: String,
    quantity: DesignVariableQuantity,
    /// Read by every test: the project's shared variable, not the test's.
    shared: bool,
}

/// One output of the test, as its row shows it.
struct OutputRow {
    id: SavedOutputId,
    name: String,
    plot: bool,
    /// The newest run's value at its nominal point, when it gave one.
    value: Option<f64>,
    /// Why that value is not decided, where the run was cut short of it.
    open: Option<String>,
    unit: String,
    /// Why the row is marked: it fails its limit.
    problem: Option<String>,
}

/// What the reader asked of the page this frame, done once every table has
/// drawn, so no table moves under the one being drawn.
enum Act {
    Select(Option<SetupRow>),
    ToggleOpen(AnalysisInstanceId),
    Enable(Vec<AnalysisInstanceId>, bool),
    Plot(SavedOutputId, bool),
    OpenValue(DesignVariableId),
    CommitValue(OpenValue),
    CancelValue,
    Delete(SetupRow),
    Menu(SetupRow, Pos2),
    SectionMenu(Section, Pos2),
    Add(Section),
}

/// Open Design's Setup page beside the drawing.
pub(crate) fn open(cx: &mut Cx<'_, SimulateFeature>) {
    cx.wb.design_dock_page = DesignDockPage::Setup;
    cx.wb.inspector_visible = true;
}

/// Draw the Setup page in the dock's body.
pub fn show(cx: &mut Cx<'_, SimulateFeature>, ui: &mut Ui) {
    ui.spacing_mut().item_spacing.y = 0.0;
    let analyses = match kept_plan_rows(ui, cx.model) {
        Ok(rows) => rows,
        Err(reason) => {
            note_line(ui, &reason, Tone::Dim);
            return;
        }
    };
    let variables = variable_rows(cx.model);
    let outputs = output_rows(cx.model);
    forget_what_is_gone(cx, &analyses, &variables, &outputs);
    let digits = significant_digits(cx.model);

    let analysis_cells = analyses.iter().map(analysis_cells).collect::<Vec<_>>();
    let refused = cx.state.setup_panel.refused.clone();
    let variable_cells = variables
        .iter()
        .map(|row| variable_cells(row, refused.as_ref()))
        .collect::<Vec<_>>();
    let output_cells = outputs
        .iter()
        .map(|row| output_cells(row, digits))
        .collect::<Vec<_>>();
    // The first column fits the widest name of the three tables, so their
    // second columns start on one line.
    let edge = TABLE_EDGE_INSET - CELL_PAD;
    let first = [&analysis_cells, &variable_cells, &output_cells]
        .into_iter()
        .map(|rows| fitted_standard_width(ui, "", rows.iter().map(|cells| &cells[0])))
        .fold(0.0_f32, f32::max)
        .max(heads_width(ui) + LineHeights::standard(&Tokens::get(ui.ctx())).head)
        + edge;

    let mut acts = Vec::new();
    analyses_table(ui, cx, &analyses, &analysis_cells, first, &mut acts);
    variables_table(ui, cx, &variables, &variable_cells, first, &mut acts);
    outputs_table(ui, cx, &outputs, &output_cells, first, &mut acts);
    row_menu(ui, cx, &analyses, &variables, &outputs, &mut acts);
    section_menu(ui, cx, &mut acts);
    if !acts.is_empty() {
        ui.ctx().request_repaint();
    }
    for act in acts {
        apply(cx, act, &variables);
    }
}

/// The width the widest of the three titles takes in a head, after which
/// each head's Add button stands, so the three are in one line.
fn heads_width(ui: &Ui) -> f32 {
    Section::ALL
        .into_iter()
        .map(|section| fitted_standard_width(ui, section.title(), std::iter::empty()))
        .fold(0.0_f32, f32::max)
        - SORT_MARK_ROOM
}

/// The Add button in the head of `section`, behind its title.
fn add_button(ui: &mut Ui, head: egui::Rect, section: Section, acts: &mut Vec<Act>) {
    let left = head.left() + TABLE_EDGE_INSET - CELL_PAD + heads_width(ui);
    let side = head.height();
    let place = egui::Rect::from_min_size(Pos2::new(left, head.top()), egui::Vec2::splat(side));
    let label = section.add_label();
    // Beside the flow of the page, which stands under the table by now.
    let mut over = ui.new_child(
        egui::UiBuilder::new()
            .id_salt((SECTION_MENU, section.title()))
            .max_rect(place),
    );
    let response = icon_button(
        &mut over,
        WorkbenchIcon::Add,
        label,
        false,
        egui::Vec2::splat(side),
    );
    if response.on_hover_text(label).clicked() {
        acts.push(Act::Add(section));
    }
}

/// The page's columns: the names at the width the three tables share, then
/// what each row holds, which takes the rest to the dock's edge, so the
/// three tables end on one line whatever their values.
fn columns(first_head: &str, first: f32, last_head: &str, last_align: Align) -> [Column; 2] {
    // A press on either head opens the section's menu, which adds to it.
    [
        Column::words(first_head, first).unsortable().menu(),
        Column::reading(last_head, LAST_MIN_W)
            .align(last_align)
            .unsortable()
            .menu(),
    ]
}

/// Select in `table` the row of `keys` the page has selected, or none.
fn select_in(table: &mut TableState, keys: &[RowKey], selected: Option<SetupRow>) {
    let wanted = selected
        .map(row_key)
        .and_then(|key| keys.iter().position(|candidate| *candidate == key));
    match wanted {
        Some(row) if table.selected_row() != Some(row) => {
            table.select(row, keys.get(row).cloned());
        }
        None => table.selection = None,
        Some(_) => {}
    }
}

fn row_key(row: SetupRow) -> RowKey {
    RowKey::Text(match row {
        SetupRow::Analysis(id) => format!("analysis/{id}"),
        SetupRow::Variable(id) => format!("variable/{id:?}"),
        SetupRow::Output(id) => format!("output/{id:?}"),
    })
}

/// What a table reported, as the page's acts on the rows `rows` names: a
/// click selects, a menu asks for its row, Delete deletes the selected row,
/// and a press on the head asks for the menu of `section`, its Add button
/// for a new row.
fn common_acts(
    ui: &mut Ui,
    response: &TableResponse,
    section: Section,
    rows: &[SetupRow],
    acts: &mut Vec<Act>,
) {
    if let Some(head) = response.head_rect {
        add_button(ui, head, section, acts);
    }
    if let Some((_, at)) = response.head_menu {
        acts.push(Act::SectionMenu(section, at));
    }
    if let Some(row) = response.clicked.and_then(|index| rows.get(index)) {
        acts.push(Act::Select(Some(*row)));
    }
    if let Some(request) = response.context_menu
        && let Some(row) = rows.get(request.cell.row)
    {
        acts.push(Act::Select(Some(*row)));
        acts.push(Act::Menu(*row, request.position));
    }
}

fn analysis_cells(row: &ListRow) -> Vec<Cell> {
    let mut name = Cell::text(&row.name)
        .check(row.enabled)
        .hint(row.kind.label());
    if let Some(problem) = &row.problem {
        // A switched-off analysis does not stop Run: its problem waits.
        let mark = if row.enabled {
            Problem::Failure
        } else {
            Problem::Warning
        };
        name = name.marked(mark).hint(problem);
    }
    let cells = vec![name, Cell::runs(row.settings.clone())];
    if row.enabled {
        cells
    } else {
        cells.into_iter().map(Cell::dimmed).collect()
    }
}

/// The analyses, with the open one's fields under its row and the rows
/// after it continuing the table under them.
fn analyses_table(
    ui: &mut Ui,
    cx: &mut Cx<'_, SimulateFeature>,
    rows: &[ListRow],
    cells: &[Vec<Cell>],
    first: f32,
    acts: &mut Vec<Act>,
) {
    // The settings read from the left, under a head on the same edge.
    let columns = columns(Section::Analyses.title(), first, "Settings", Align::Left);
    let named = rows
        .iter()
        .map(|row| SetupRow::Analysis(row.id))
        .collect::<Vec<_>>();
    let keys = named.iter().copied().map(row_key).collect::<Vec<_>>();
    let open = cx.state.setup_panel.open_analysis;
    let split = open
        .and_then(|id| rows.iter().position(|row| row.id == id))
        .map_or(rows.len(), |index| index + 1);
    let selected = cx.state.setup_panel.selected;

    let mut part = |ui: &mut Ui, cx: &mut Cx<'_, SimulateFeature>, after: bool| {
        let range = if after { split..rows.len() } else { 0..split };
        let (id, table) = if after {
            (ANALYSES_AFTER, &mut cx.state.setup_panel.analyses_after)
        } else {
            (ANALYSES, &mut cx.state.setup_panel.analyses)
        };
        let part_keys = &keys[range.clone()];
        select_in(table, part_keys, selected);
        let mut grid = DataTable::new(id, &columns, range.len())
            .state(table)
            .keys(part_keys)
            .standard_rows()
            .without_head_rules();
        if after {
            grid = grid.continues(ANALYSES);
        }
        let response = grid.show(ui, |index| cells[range.start + index].clone());
        let part_rows = &named[range.clone()];
        if let Some((index, on)) = response.checked {
            acts.push(Act::Enable(vec![rows[range.start + index].id], on));
        } else if let Some(index) = response.clicked.or(response.activate) {
            // A click, or Enter on the selected row, opens its fields or
            // closes them.
            acts.push(Act::ToggleOpen(rows[range.start + index].id));
        }
        common_acts(ui, &response, Section::Analyses, part_rows, acts);
        if response.delete
            && let Some(row) = table_row(&cx.state.setup_panel, part_rows, after)
        {
            acts.push(Act::Delete(row));
        }
    };
    part(ui, cx, false);
    if let Some(id) = open.filter(|_| split > 0) {
        // The table reaches the panel's edge and the form's rows stand on
        // its inset, so the column rule is the first column's width in from
        // the edge, less the inset.
        let space = ui.available_rect_before_wrap();
        let rule = panel_bleed(ui, space).left() + first;
        inline_form(ui, cx, id, rule - space.left());
        closing_rule(ui);
        if split < rows.len() {
            part(ui, cx, true);
        }
    }
}

/// The rule under an analysis's open fields, from panel edge to panel edge,
/// where a row's own rule would close it: the rows or the head that follow
/// stand under a line, as every row and head does.
fn closing_rule(ui: &mut Ui) {
    let t = Tokens::get(ui.ctx());
    let (rule, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 1.0), Sense::hover());
    let rule = panel_bleed(ui, rule);
    ui.painter().hline(
        rule.x_range(),
        rule.center().y,
        egui::Stroke::new(1.0, t.color.border),
    );
}

/// The row `rows` holds that the page has selected, in the part of a split
/// table `after` names.
fn table_row(panel: &SetupPanelState, rows: &[SetupRow], after: bool) -> Option<SetupRow> {
    let table = if after {
        &panel.analyses_after
    } else {
        &panel.analyses
    };
    table
        .selected_row()
        .and_then(|index| rows.get(index))
        .copied()
}

/// The test's variables as the Variables page lists them: the shared ones
/// first, then the test's own.
fn variable_rows(model: &Model) -> Vec<VariableRow> {
    let Some(plan) = page_variables::plan_id(model) else {
        return Vec::new();
    };
    let shared = &model.sim_setup.shared_variables;
    page_variables::listed_variables(model, plan)
        .into_iter()
        .map(|variable| VariableRow {
            id: variable.id,
            shared: shared.iter().any(|held| held.id == variable.id),
            name: variable.name,
            expression: variable.expression,
            quantity: variable.quantity,
        })
        .collect()
}

fn variable_cells(row: &VariableRow, refused: Option<&RefusedValue>) -> Vec<Cell> {
    // A value the test refused stays as typed, marked, with the reason.
    let value = match refused.filter(|refused| refused.id == row.id) {
        Some(refused) => Cell::code(refused.text.clone())
            .marked(Problem::Failure)
            .hint(refused.reason.clone()),
        None => page_variables::value_cell(&row.expression, row.quantity),
    };
    let name = if row.shared {
        Cell::text(&row.name).hint("Shared by every test")
    } else {
        Cell::text(&row.name)
    };
    vec![name, value.editable()]
}

fn variables_table(
    ui: &mut Ui,
    cx: &mut Cx<'_, SimulateFeature>,
    rows: &[VariableRow],
    cells: &[Vec<Cell>],
    first: f32,
    acts: &mut Vec<Act>,
) {
    let columns = columns(Section::Variables.title(), first, "Value", Align::Right);
    let named = rows
        .iter()
        .map(|row| SetupRow::Variable(row.id))
        .collect::<Vec<_>>();
    let keys = named.iter().copied().map(row_key).collect::<Vec<_>>();
    let selected = cx.state.setup_panel.selected;
    let panel = &mut cx.state.setup_panel;
    select_in(&mut panel.variables, &keys, selected);
    if (panel.value.is_some() || panel.refused.is_some())
        && rspice_ui_kit::panels::escape_pressed(ui)
    {
        // Escape puts the value back, though Cancel took the key first: the
        // one still being typed, or the one the test refused at Enter.
        panel.value = None;
        panel.refused = None;
    }
    let editor = panel.value.as_mut().and_then(|open| {
        let row = rows.iter().position(|row| row.id == open.id)?;
        Some(CellEditor {
            row,
            column: 1,
            text: &mut open.text,
            focus: std::mem::take(&mut open.focus),
        })
    });
    let response = DataTable::new(VARIABLES, &columns, rows.len())
        .state(&mut panel.variables)
        .keys(&keys)
        .standard_rows()
        .without_head_rules()
        .editing(editor)
        .show(ui, |index| cells[index].clone());
    match response.edited {
        Some(EditOutcome::Commit | EditOutcome::Left) => {
            acts.extend(panel.value.take().map(Act::CommitValue))
        }
        Some(EditOutcome::Cancel) => acts.push(Act::CancelValue),
        None => {}
    }
    if let Some((index, _)) = response.edit
        && let Some(row) = rows.get(index)
    {
        acts.push(Act::OpenValue(row.id));
    }
    common_acts(ui, &response, Section::Variables, &named, acts);
    if response.delete
        && panel.value.is_none()
        && let Some(row) = panel
            .variables
            .selected_row()
            .and_then(|index| named.get(index))
    {
        acts.push(Act::Delete(*row));
    }
}

/// The plan's outputs, each with the newest run's nominal value and whether
/// it fails its limit there.
fn output_rows(model: &Model) -> Vec<OutputRow> {
    let Ok(plan_id) = model.sim_setup.stable_analysis_plan().map(|plan| plan.id()) else {
        return Vec::new();
    };
    let Some(payload) = model.workspace.content.plan_data(plan_id) else {
        return Vec::new();
    };
    let run = model.simulation.active_run_for_plan(plan_id);
    let sheet = run.and(model.simulation.verification_sheet());
    payload
        .saved_outputs
        .iter()
        .map(|output| {
            let limit = payload
                .specification_definitions
                .iter()
                .find(|definition| definition.output == Some(output.id));
            let judged = limit.zip(sheet).and_then(|(limit, sheet)| {
                sheet
                    .rows
                    .iter()
                    .find(|row| row.specification_id == Some(limit.id))
            });
            let reading =
                run.and_then(|run| model.simulation.nominal_scalar_output(run, output.id));
            let receipt = reading.as_ref().map(|reading| reading.receipt);
            let requested = limit.map_or("", |limit| limit.unit.as_str());
            let decided = judged.and_then(|row| row.nominal.as_ref()?.value);
            let value =
                decided.or_else(|| receipt.and_then(|receipt| receipt.scalar_in(requested)));
            let open = reading
                .as_ref()
                .and_then(|reading| reading.open.clone())
                .filter(|_| decided.is_none());
            let problem = judged.and_then(|row| match row.status {
                Some(RowStatus::Fail) => Some(match limit_text(&row.comparison, &row.unit) {
                    Some(limit) => format!("Fails its limit, {limit}"),
                    None => "Fails its limit".to_owned(),
                }),
                Some(RowStatus::Error) => Some(
                    row.failure
                        .clone()
                        .unwrap_or_else(|| "Its measurement failed".to_owned()),
                ),
                _ => None,
            });
            OutputRow {
                id: output.id,
                name: output.name.clone(),
                plot: output.display_intent == SavedOutputDisplayIntent::Plot,
                value,
                open,
                unit: if requested.is_empty() {
                    receipt
                        .and_then(|receipt| receipt.scalar_display_unit())
                        .map_or_else(|| output.value_unit(), str::to_owned)
                } else {
                    requested.to_owned()
                },
                problem,
            }
        })
        .collect()
}

fn significant_digits(model: &Model) -> usize {
    usize::from(
        model
            .preferences
            .result_presentation_policy()
            .displayed_significant_digits()
            .get(),
    )
}

fn output_cells(row: &OutputRow, digits: usize) -> Vec<Cell> {
    let mut name = Cell::text(&row.name).check(row.plot);
    if let Some(problem) = &row.problem {
        name = name.marked(Problem::Failure).hint(problem);
    }
    let value = row
        .value
        .map_or_else(Cell::absent, |value| match &row.open {
            Some(why) => page_outputs::undecided_cell(value, &row.unit, why, digits),
            None => reading_cell(value, &row.unit, digits),
        });
    vec![name, value]
}

/// A reading in the primary text, its unit muted whole: a prefix stands
/// back with its unit, as on the Outputs, Variables and Corners pages.
fn reading_cell(value: f64, unit: &str, digits: usize) -> Cell {
    use rspice_results::number_format::{fmt_column_reading, fmt_register_reading};
    let text = if unit.is_empty() {
        fmt_register_reading(value, unit, digits)
    } else {
        fmt_column_reading(value, unit, digits)
    };
    Cell::runs(reading_runs(&text, unit))
}

fn outputs_table(
    ui: &mut Ui,
    cx: &mut Cx<'_, SimulateFeature>,
    rows: &[OutputRow],
    cells: &[Vec<Cell>],
    first: f32,
    acts: &mut Vec<Act>,
) {
    let columns = columns(Section::Outputs.title(), first, "Value", Align::Right);
    let named = rows
        .iter()
        .map(|row| SetupRow::Output(row.id))
        .collect::<Vec<_>>();
    let keys = named.iter().copied().map(row_key).collect::<Vec<_>>();
    let selected = cx.state.setup_panel.selected;
    let panel = &mut cx.state.setup_panel;
    select_in(&mut panel.outputs, &keys, selected);
    let response = DataTable::new(OUTPUTS, &columns, rows.len())
        .state(&mut panel.outputs)
        .keys(&keys)
        .standard_rows()
        .without_head_rules()
        .show(ui, |index| cells[index].clone());
    if let Some((index, on)) = response.checked
        && let Some(row) = rows.get(index)
    {
        acts.push(Act::Plot(row.id, on));
    }
    common_acts(ui, &response, Section::Outputs, &named, acts);
    if response.delete
        && let Some(row) = panel
            .outputs
            .selected_row()
            .and_then(|index| named.get(index))
    {
        acts.push(Act::Delete(*row));
    }
}

/// Forget an open row, a selection, a typed value or a menu whose row is gone.
fn forget_what_is_gone(
    cx: &mut Cx<'_, SimulateFeature>,
    analyses: &[ListRow],
    variables: &[VariableRow],
    outputs: &[OutputRow],
) {
    let exists = |row: SetupRow| match row {
        SetupRow::Analysis(id) => analyses.iter().any(|row| row.id == id),
        SetupRow::Variable(id) => variables.iter().any(|row| row.id == id),
        SetupRow::Output(id) => outputs.iter().any(|row| row.id == id),
    };
    let panel = &mut cx.state.setup_panel;
    if panel
        .open_analysis
        .is_some_and(|id| !exists(SetupRow::Analysis(id)))
    {
        panel.open_analysis = None;
    }
    if panel.selected.is_some_and(|row| !exists(row)) {
        panel.selected = None;
    }
    if panel
        .value
        .as_ref()
        .is_some_and(|open| !exists(SetupRow::Variable(open.id)))
    {
        panel.value = None;
    }
    if panel
        .refused
        .as_ref()
        .is_some_and(|refused| !exists(SetupRow::Variable(refused.id)))
    {
        panel.refused = None;
    }
    if panel.menu.is_some_and(|(row, _)| !exists(row)) {
        panel.menu = None;
    }
}

/// A command row of the row menu, with its key beside it when it has one.
fn menu_item(ui: &mut Ui, label: &str, key: &str, enabled: bool) -> bool {
    // One line a row: the menu grows to its longest entry rather than
    // wrapping it.
    let response = ui.add_enabled(
        enabled,
        egui::Button::new(label)
            .shortcut_text(key)
            .wrap_mode(egui::TextWrapMode::Extend),
    );
    ui.ctx().accesskit_node_builder(response.id, |node| {
        node.set_label(label);
        if !key.is_empty() {
            node.set_keyboard_shortcut(key);
        }
    });
    let taken = response.clicked();
    if taken {
        ui.close();
    }
    taken
}

/// The entry that adds a row to `section`, first in the menu of its rows.
fn add_item(ui: &mut Ui, section: Section, choice: &mut Option<Choice>) {
    if menu_item(ui, section.add_label(), "", true) {
        *choice = Some(Choice::Add(section));
    }
    ui.separator();
}

/// What a row menu's entry asks.
enum Choice {
    Add(Section),
    EditAnalysis(AnalysisInstanceId),
    Duplicate(AnalysisInstanceId),
    Enable(AnalysisInstanceId, bool),
    EditVariable(String),
    PlotNow,
    OpenInResults,
    EditOutput(String),
    Delete(SetupRow),
}

/// The menu of the row the reader right-clicked: an analysis's, a
/// variable's or an output's.
fn row_menu(
    ui: &mut Ui,
    cx: &mut Cx<'_, SimulateFeature>,
    analyses: &[ListRow],
    variables: &[VariableRow],
    outputs: &[OutputRow],
    acts: &mut Vec<Act>,
) {
    let id = egui::Id::new(MENU);
    let asked = acts.iter().find_map(|act| match act {
        Act::Menu(row, at) => Some((*row, *at)),
        _ => None,
    });
    if let Some(asked) = asked {
        cx.state.setup_panel.menu = Some(asked);
    }
    let Some((row, position)) = cx.state.setup_panel.menu else {
        return;
    };
    if asked.is_none() && !egui::Popup::is_id_open(ui.ctx(), id) {
        cx.state.setup_panel.menu = None;
        return;
    }
    let output = match row {
        SetupRow::Output(output) => cx
            .model
            .sim_setup
            .stable_analysis_plan()
            .ok()
            .and_then(|plan| cx.model.workspace.content.plan_data(plan.id()))
            .and_then(|payload| payload.saved_outputs.iter().find(|o| o.id == output))
            .cloned(),
        _ => None,
    };
    let traces = output
        .as_ref()
        .map(|output| page_outputs::materialized_traces(cx.model, output));
    let mut choice = None;
    crate::ui::widgets::menu_popup_at(
        id,
        ui.ctx().clone(),
        egui::PopupAnchor::Position(position),
        ui.layer_id(),
    )
    .layout(egui::Layout::top_down_justified(egui::Align::Min))
    .open_memory(asked.is_some().then_some(egui::SetOpenCommand::Bool(true)))
    .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
    .show(|ui| match row {
        SetupRow::Analysis(id) => {
            let enabled = analyses
                .iter()
                .find(|row| row.id == id)
                .is_some_and(|row| row.enabled);
            add_item(ui, Section::Analyses, &mut choice);
            if menu_item(ui, "Edit on the Analyses page", "", true) {
                choice = Some(Choice::EditAnalysis(id));
            }
            if menu_item(ui, "Duplicate", "", true) {
                choice = Some(Choice::Duplicate(id));
            }
            if menu_item(
                ui,
                if enabled { "Disable" } else { "Enable" },
                "Space",
                true,
            ) {
                choice = Some(Choice::Enable(id, !enabled));
            }
            ui.separator();
            if menu_item(ui, "Delete", "Del", true) {
                choice = Some(Choice::Delete(row));
            }
        }
        SetupRow::Variable(id) => {
            let name = variables
                .iter()
                .find(|row| row.id == id)
                .map(|row| row.name.clone())
                .unwrap_or_default();
            add_item(ui, Section::Variables, &mut choice);
            if menu_item(ui, "Edit on the Variables page", "", true) {
                choice = Some(Choice::EditVariable(name));
            }
            ui.separator();
            if menu_item(ui, "Delete", "Del", true) {
                choice = Some(Choice::Delete(row));
            }
        }
        SetupRow::Output(id) => {
            add_item(ui, Section::Outputs, &mut choice);
            let reason = match &traces {
                Some(Ok(_)) => None,
                Some(Err(reason)) => Some(reason.as_str()),
                None => Some(""),
            };
            let plot = ui.add_enabled(reason.is_none(), egui::Button::new("Plot"));
            let plot = match reason {
                Some(reason) => plot.on_disabled_hover_text(reason),
                None => plot,
            };
            if plot.clicked() {
                choice = Some(Choice::PlotNow);
                ui.close();
            }
            // Offered while a run holds it.
            if reason.is_none() && menu_item(ui, "Open in Results", "", true) {
                choice = Some(Choice::OpenInResults);
            }
            let name = outputs
                .iter()
                .find(|row| row.id == id)
                .map(|row| row.name.clone())
                .unwrap_or_default();
            if menu_item(ui, "Edit on the Outputs page", "", true) {
                choice = Some(Choice::EditOutput(name));
            }
            ui.separator();
            if menu_item(ui, "Delete", "Del", true) {
                choice = Some(Choice::Delete(row));
            }
        }
    });
    if choice.is_some() || !egui::Popup::is_id_open(ui.ctx(), id) {
        cx.state.setup_panel.menu = None;
    }
    match choice {
        Some(Choice::Add(section)) => acts.push(Act::Add(section)),
        Some(Choice::EditAnalysis(id)) => {
            SimulateFeature::select_analysis_instance(cx, Some(id));
            cx.execute(ids::SIMULATION_ANALYSES);
        }
        Some(Choice::Duplicate(id)) => duplicate_analyses(cx, &[id]),
        Some(Choice::Enable(id, on)) => acts.push(Act::Enable(vec![id], on)),
        Some(Choice::EditVariable(name)) => {
            cx.state.selected_design_variable = Some(name);
            cx.execute(SimulateCommand::Page(SimulationPage::Variables).key());
        }
        Some(Choice::PlotNow) => {
            if let Some(Ok((analysis, indices))) = &traces {
                plot_in_dock(cx, *analysis, indices);
            }
        }
        Some(Choice::OpenInResults) => {
            if let Some(Ok((analysis, indices))) = &traces {
                page_outputs::open_materialized_traces(cx, *analysis, indices);
            }
        }
        Some(Choice::EditOutput(name)) => {
            cx.state.selected_saved_output = Some(name);
            cx.execute(SimulateCommand::Page(SimulationPage::Outputs).key());
        }
        Some(Choice::Delete(row)) => acts.push(Act::Delete(row)),
        None => {}
    }
}

/// The menu a section's head asked for: its Add.
fn section_menu(ui: &mut Ui, cx: &mut Cx<'_, SimulateFeature>, acts: &mut Vec<Act>) {
    let id = egui::Id::new(SECTION_MENU);
    let asked = acts.iter().find_map(|act| match act {
        Act::SectionMenu(section, at) => Some((*section, *at)),
        _ => None,
    });
    if let Some(asked) = asked {
        cx.state.setup_panel.section_menu = Some(asked);
    }
    let Some((section, position)) = cx.state.setup_panel.section_menu else {
        return;
    };
    if asked.is_none() && !egui::Popup::is_id_open(ui.ctx(), id) {
        cx.state.setup_panel.section_menu = None;
        return;
    }
    let mut add = false;
    crate::ui::widgets::menu_popup_at(
        id,
        ui.ctx().clone(),
        egui::PopupAnchor::Position(position),
        ui.layer_id(),
    )
    .layout(egui::Layout::top_down_justified(egui::Align::Min))
    .open_memory(asked.is_some().then_some(egui::SetOpenCommand::Bool(true)))
    .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
    .show(|ui| add = menu_item(ui, section.add_label(), "", true));
    if add || !egui::Popup::is_id_open(ui.ctx(), id) {
        cx.state.setup_panel.section_menu = None;
    }
    if add {
        acts.push(Act::Add(section));
    }
}

/// Open the Simulate page's own way of adding a row to `section`: the
/// analysis list over the drawing, or the page with its new row open.
fn add_to(cx: &mut Cx<'_, SimulateFeature>, section: Section) {
    match section {
        Section::Analyses => cx.execute(SimulateCommand::AddAnalysis.key()),
        Section::Variables => page_variables::add_on_the_page(cx),
        Section::Outputs => page_outputs::add_on_the_page(cx),
    }
}

/// Plot the output's traces from the newest run in the dock under the
/// drawing.
fn plot_in_dock(cx: &mut Cx<'_, SimulateFeature>, analysis_index: usize, waveforms: &[usize]) {
    use crate::workbench::framework::requests::ShowWaveforms;
    use rspice_results::result_presentation::{
        AnalysisPresentationKey, SourceWaveformPresentationKey,
    };
    let Some(run) = cx.model.simulation.active_run() else {
        return;
    };
    let Some(analysis) = run.analyses.get(analysis_index) else {
        return;
    };
    let key = AnalysisPresentationKey::new(run.dataset_id, analysis);
    let visibility = waveforms
        .iter()
        .filter_map(|index| analysis.waveforms.get(*index))
        .map(|waveform| {
            (
                SourceWaveformPresentationKey::new(key, &waveform.name),
                true,
            )
        })
        .collect::<Vec<_>>();
    if visibility.is_empty() || !cx.model.simulation.select_analysis(analysis_index) {
        return;
    }
    cx.wb.outbox.push(ShowWaveforms {
        visibility,
        selected: None,
    });
    if !cx.wb.plot_shown() {
        cx.execute(ids::SHOW_PLOT);
    }
}

fn apply(cx: &mut Cx<'_, SimulateFeature>, act: Act, variables: &[VariableRow]) {
    match act {
        Act::Select(row) => cx.state.setup_panel.selected = row,
        Act::Add(section) => add_to(cx, section),
        Act::ToggleOpen(id) => {
            let panel = &mut cx.state.setup_panel;
            panel.open_analysis = (panel.open_analysis != Some(id)).then_some(id);
        }
        Act::Enable(ids, on) => set_analyses_enabled(cx, &ids, on),
        Act::Plot(id, on) => set_plot(cx, id, on),
        Act::OpenValue(id) => {
            let panel = &mut cx.state.setup_panel;
            if panel.value.is_some() {
                return;
            }
            let text = match &panel.refused {
                Some(refused) if refused.id == id => refused.text.clone(),
                _ => variables
                    .iter()
                    .find(|row| row.id == id)
                    .map(|row| row.expression.clone())
                    .unwrap_or_default(),
            };
            panel.value = Some(OpenValue {
                id,
                text,
                focus: true,
            });
        }
        Act::CommitValue(open) => {
            commit_value(cx, open);
            if let Some(refused) = &cx.state.setup_panel.refused {
                cx.wb.prompt_warning(refused.reason.clone());
            }
        }
        Act::CancelValue => {
            let panel = &mut cx.state.setup_panel;
            panel.value = None;
            panel.refused = None;
        }
        Act::Delete(row) => match row {
            SetupRow::Analysis(id) => {
                if cx.state.setup_panel.open_analysis == Some(id) {
                    cx.state.setup_panel.open_analysis = None;
                }
                delete_analyses(cx, &[id]);
            }
            SetupRow::Variable(id) => page_variables::delete_variables(cx, &[id]),
            // An output goes with its limits, as on the Outputs page.
            SetupRow::Output(id) => page_outputs::delete_outputs(cx, &[id]),
        },
        Act::Menu(..) | Act::SectionMenu(..) => {}
    }
}

/// Commit what was typed into a variable's value, as its Variables page
/// cell commits it. Refused, the text stays in the cell, marked, with the
/// reason under the pointer.
fn commit_value(cx: &mut Cx<'_, SimulateFeature>, open: OpenValue) {
    match page_variables::set_value(cx, open.id, &open.text) {
        Ok(()) => cx.state.setup_panel.refused = None,
        Err(reason) => {
            cx.state.setup_panel.refused = Some(RefusedValue {
                id: open.id,
                text: open.text,
                reason,
            });
        }
    }
}

/// Commit the variable value open on the page before a command that reads
/// it starts. A value the test refuses, now or at Enter, keeps its text,
/// the status line names it and the command does not start, as on the
/// Variables page.
pub(crate) fn commit_open_cell(cx: &mut Cx<'_, SimulateFeature>) -> Result<(), String> {
    if let Some(open) = cx.state.setup_panel.value.take() {
        commit_value(cx, open);
    }
    let Some(refused) = cx.state.setup_panel.refused.as_ref() else {
        return Ok(());
    };
    let Some(name) = variable_rows(cx.model)
        .into_iter()
        .find(|row| row.id == refused.id)
        .map(|row| row.name)
    else {
        // Its variable is gone, and the refusal with it.
        cx.state.setup_panel.refused = None;
        return Ok(());
    };
    Err(format!(
        "The value of {name} was not set: {}",
        refused.reason
    ))
}

/// Tick or clear output `id`'s Plot, as one step of Undo.
fn set_plot(cx: &mut Cx<'_, SimulateFeature>, id: SavedOutputId, on: bool) {
    let Ok(plan_id) = cx
        .model
        .sim_setup
        .stable_analysis_plan()
        .map(|plan| plan.id())
    else {
        return;
    };
    let Some(mut output) = cx
        .model
        .workspace
        .content
        .plan_data(plan_id)
        .and_then(|payload| payload.saved_outputs.iter().find(|output| output.id == id))
        .cloned()
    else {
        return;
    };
    output.display_intent = if on {
        SavedOutputDisplayIntent::Plot
    } else {
        SavedOutputDisplayIntent::DataBrowserOnly
    };
    let detail = format!(
        "{} output {}.",
        if on { "Plotted" } else { "Stopped plotting" },
        output.name
    );
    commit_plan_change(
        cx,
        plan_id,
        SimulationPage::Outputs,
        &detail,
        move |workspace, plan_id| {
            workspace
                .content
                .replace_saved_output(plan_id, id, output)
                .map(|_| ())
                .map_err(|error| error.to_string())
        },
    );
}

#[cfg(test)]
mod tests;
