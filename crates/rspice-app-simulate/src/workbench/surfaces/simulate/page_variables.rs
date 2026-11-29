//! Design variables.
//!
//! One table of the plan's variables, each cell edited where it stands. Every
//! edit is one step of Undo. A cell the plan refuses keeps what was typed
//! behind the failure mark, with the reason, until it is corrected or let go.

use egui::Ui;
use rspice_project::SimulationConfigurationError;
use rspice_simulation_contract::design_variable_quantity::{
    number_written_with_unit, quantity_written, read_number,
};
use rspice_simulation_contract::design_variable_resolution::resolve_design_variables;

use crate::product::{DesignVariableId, SimulationPlanId};
use crate::state::{DesignVariable, DesignVariableQuantity, DesignVariableRange, ProjectWorkspace};
use crate::ui::widgets::table::{
    Cell, CellEditor, Column, DataTable, EditOutcome, RowKey, SortKey, TableState, TextRun,
    fitted_standard_width,
};
use crate::ui::widgets::{Button, PageBar, Problem};
use crate::workbench::app_state::Model;
use crate::workbench::framework::feature::Cx;
use crate::workbench::simulate::{SimulateFeature, record_plan_refusal};

use super::workflows::{commit_plan_change, unique_copy_name};

const TABLE_ID: &str = "workbench.simulate.variables";

/// The table's columns, in the page's order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Col {
    Name,
    Value,
    Resolved,
    Min,
    Max,
    Tunable,
    Description,
}

impl Col {
    const ALL: [Self; 7] = [
        Self::Name,
        Self::Value,
        Self::Resolved,
        Self::Min,
        Self::Max,
        Self::Tunable,
        Self::Description,
    ];

    const fn index(self) -> usize {
        self as usize
    }

    fn at(index: usize) -> Option<Self> {
        Self::ALL.get(index).copied()
    }

    const fn head(self) -> &'static str {
        match self {
            Self::Name => "Name",
            Self::Value => "Value",
            Self::Resolved => "Resolved",
            Self::Min => "Min",
            Self::Max => "Max",
            Self::Tunable => "Tunable",
            Self::Description => "Description",
        }
    }

    /// The column's words as a sentence names them.
    const fn noun(self) -> &'static str {
        match self {
            Self::Name => "name",
            Self::Value | Self::Resolved => "value",
            Self::Min => "minimum",
            Self::Max => "maximum",
            Self::Tunable => "tunable mark",
            Self::Description => "description",
        }
    }
}

/// What the page keeps between frames.
#[derive(Debug, Clone, Default)]
pub struct VariablesPage {
    table: TableState,
    /// The cell open for entry.
    open: Option<OpenCell>,
    /// The cell the plan last refused, closed, with what was typed and why.
    refused: Option<RefusedCell>,
    /// One end of a range typed on a variable that has none, held until the
    /// other end is typed: the plan keeps a range only with both ends.
    half_range: Option<HalfRange>,
    /// The row whose menu is up, and where.
    menu: Option<(DesignVariableId, egui::Pos2)>,
    view: View,
}

#[derive(Debug, Clone)]
struct OpenCell {
    id: DesignVariableId,
    col: Col,
    text: String,
    focus: bool,
}

#[derive(Debug, Clone)]
struct RefusedCell {
    id: DesignVariableId,
    col: Col,
    text: String,
    reason: String,
}

#[derive(Debug, Clone)]
struct HalfRange {
    id: DesignVariableId,
    /// The end that was typed: `Min` or `Max`.
    col: Col,
    text: String,
}

/// The rows as drawn, made when the variables change rather than on every
/// frame: resolving the plan and setting a cell for every value is the cost of
/// the whole registry, and a frame needs only the rows it shows.
#[derive(Debug, Clone, Default)]
struct View {
    /// What the rows were made from: the plan, its variables and the digits
    /// a reading is printed to.
    source: Option<(SimulationPlanId, Vec<DesignVariable>, usize)>,
    rows: Vec<Vec<Cell>>,
    keys: Vec<RowKey>,
    /// Each column's least width, measured once per change of the rows.
    widths: Option<[f32; 7]>,
    /// Moves whenever a row's words change, the overlay of a refused cell
    /// included, so a sorted table reads its rows again.
    revision: u64,
}

impl View {
    /// Make the rows again when anything they are made from changed. True
    /// when they were made again.
    fn refresh(
        &mut self,
        plan_id: SimulationPlanId,
        variables: &[DesignVariable],
        digits: usize,
    ) -> bool {
        if let Some((held_plan, held, held_digits)) = &self.source
            && *held_plan == plan_id
            && *held_digits == digits
            && held.as_slice() == variables
        {
            return false;
        }
        let resolution = resolve_design_variables(variables);
        self.rows = variables
            .iter()
            .enumerate()
            .map(|(index, variable)| row_cells(variable, resolution.value(index), digits))
            .collect();
        self.keys = variables
            .iter()
            .map(|variable| RowKey::Text(variable.id.to_string()))
            .collect();
        self.source = Some((plan_id, variables.to_vec(), digits));
        self.widths = None;
        self.revision += 1;
        true
    }

    fn clear(&mut self) {
        if self.source.is_some() {
            *self = Self {
                revision: self.revision + 1,
                ..Self::default()
            };
        }
    }

    fn variables(&self) -> &[DesignVariable] {
        self.source
            .as_ref()
            .map_or(&[], |(_, variables, _)| variables.as_slice())
    }

    fn row_of(&self, id: DesignVariableId) -> Option<usize> {
        self.variables()
            .iter()
            .position(|variable| variable.id == id)
    }

    fn row_named(&self, name: &str) -> Option<usize> {
        self.variables()
            .iter()
            .position(|variable| variable.name == name)
    }
}

/// One variable's cells, as stored.
fn row_cells(
    variable: &DesignVariable,
    resolved: Option<&Result<f64, String>>,
    digits: usize,
) -> Vec<Cell> {
    let resolved = match resolved {
        Some(Ok(value)) => reading_cell(*value, variable.quantity, digits),
        Some(Err(reason)) => Cell::problem(reason.clone(), Problem::Failure),
        None => Cell::absent(),
    };
    let (minimum, maximum) = variable.allowed_range.as_ref().map_or_else(
        || (Cell::absent().editable(), Cell::absent().editable()),
        |range| {
            (
                bound_cell(&range.minimum, variable.quantity),
                bound_cell(&range.maximum, variable.quantity),
            )
        },
    );
    vec![
        Cell::text(variable.name.clone()).editable(),
        Cell::code(variable.expression.clone()).editable(),
        resolved,
        minimum,
        maximum,
        Cell::empty()
            .check(variable.tunable)
            .sort_by(SortKey::Number(f64::from(u8::from(variable.tunable)))),
        Cell::text(variable.description.clone()).editable(),
    ]
}

/// The unit a variable's label prints its readings in.
const fn unit_of(quantity: DesignVariableQuantity) -> &'static str {
    match quantity {
        DesignVariableQuantity::Resistance => "\u{3a9}",
        DesignVariableQuantity::Capacitance => "F",
        DesignVariableQuantity::Voltage => "V",
        DesignVariableQuantity::Current => "A",
        DesignVariableQuantity::Temperature => "\u{b0}C",
        DesignVariableQuantity::Dimensionless => "",
    }
}

/// A resolved value as the Resolved column reads it: the reader's significant
/// digits, an SI prefix, and the unit the variable's label names, if any.
pub(super) fn resolved_text(value: f64, quantity: DesignVariableQuantity, digits: usize) -> String {
    use rspice_results::number_format::{fmt_column_reading, fmt_register_reading};
    let unit = unit_of(quantity);
    if unit.is_empty() {
        fmt_register_reading(value, unit, digits)
    } else {
        fmt_column_reading(value, unit, digits)
    }
}

/// A reading in the primary text, its unit muted.
fn reading_cell(value: f64, quantity: DesignVariableQuantity, digits: usize) -> Cell {
    let text = resolved_text(value, quantity, digits);
    let unit = unit_of(quantity);
    let runs = match text.strip_suffix(unit) {
        Some(stem) if !unit.is_empty() => {
            let number = stem.trim_end();
            vec![
                TextRun::Value(number.to_owned()),
                TextRun::Muted(text[number.len()..].to_owned()),
            ]
        }
        _ => vec![TextRun::Value(text)],
    };
    Cell::runs(runs).sort_by(SortKey::Number(value))
}

/// A bound as it was typed, the unit it was written in muted.
fn bound_cell(text: &str, quantity: DesignVariableQuantity) -> Cell {
    let unit = number_written_with_unit(text, quantity)
        .and_then(|_| written_unit(text, quantity))
        .filter(|unit| unit.len() < text.len());
    let runs = match unit {
        Some(unit) => {
            let stem = &text[..text.len() - unit.len()];
            let number = stem.trim_end();
            vec![
                TextRun::Value(number.to_owned()),
                TextRun::Muted(text[number.len()..].to_owned()),
            ]
        }
        None => vec![TextRun::Value(text.to_owned())],
    };
    let cell = Cell::runs(runs).editable();
    match read_number(text, quantity) {
        Ok(value) => cell.sort_by(SortKey::Number(value)),
        Err(_) => cell,
    }
}

/// The unit `text` ends in, of those `quantity` is written in.
fn written_unit(text: &str, quantity: DesignVariableQuantity) -> Option<&str> {
    let units: &[&str] = match quantity {
        DesignVariableQuantity::Resistance => &["ohm", "\u{3a9}"],
        DesignVariableQuantity::Capacitance => &["F"],
        DesignVariableQuantity::Voltage => &["V"],
        DesignVariableQuantity::Current => &["A"],
        DesignVariableQuantity::Temperature => &["\u{b0}C"],
        DesignVariableQuantity::Dimensionless => &[],
    };
    units.iter().find_map(|unit| {
        let split = text.len().checked_sub(unit.len())?;
        let tail = text.get(split..)?;
        let matches = if unit.len() > 1 && unit.is_ascii() {
            tail.eq_ignore_ascii_case(unit)
        } else {
            tail == *unit
        };
        matches.then_some(tail)
    })
}

/// `message` as a sentence: a capital first letter and a full stop.
fn sentence(message: &str) -> String {
    let message = message.trim().trim_end_matches('.');
    let mut characters = message.chars();
    let Some(first) = characters.next() else {
        return String::new();
    };
    format!("{}{}.", first.to_uppercase(), characters.as_str())
}

/// The plan's refusal in the words of the page: never the plan's internal
/// names for its records.
fn plain(error: &SimulationConfigurationError) -> String {
    use SimulationConfigurationError as Refused;
    match error {
        Refused::InvalidDesignVariable { message, .. } => sentence(message),
        Refused::DesignVariableNameConflict { name, .. } => {
            format!("{name} is taken by another variable.")
        }
        Refused::DuplicateDesignVariableName { .. } => {
            "Two variables would share a name.".to_owned()
        }
        Refused::DesignVariableNotFound { .. } => {
            "The variable is no longer in this test.".to_owned()
        }
        _ => "The test's setup would not be valid with this change.".to_owned(),
    }
}

/// The active plan, when it resolves.
fn plan_id(model: &Model) -> Option<SimulationPlanId> {
    model
        .sim_setup
        .stable_analysis_plan()
        .ok()
        .map(|plan| plan.id())
}

fn variables(model: &Model, plan_id: SimulationPlanId) -> &[DesignVariable] {
    model
        .workspace
        .content
        .plan_data(plan_id)
        .map_or(&[], |payload| payload.design_variables.as_slice())
}

fn variable(model: &Model, id: DesignVariableId) -> Option<&DesignVariable> {
    let plan_id = plan_id(model)?;
    variables(model, plan_id)
        .iter()
        .find(|variable| variable.id == id)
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

pub(super) fn show(ui: &mut Ui, cx: &mut Cx<'_, SimulateFeature>) {
    let plan = plan_id(cx.model);
    if let Some(plan_id) = plan {
        // A sheet the picker has finished reading is adopted before the
        // table is drawn, so the rows it adds are in this frame's table.
        super::variable_import::poll_pending_import(ui.ctx(), cx, plan_id);
        let digits = significant_digits(cx.model);
        cx.state
            .variables
            .view
            .refresh(plan_id, variables(cx.model, plan_id), digits);
    } else {
        cx.state.variables.view.clear();
    }
    forget_what_is_gone(cx);

    let bar = PageBar::new();
    let bar = if plan.is_none() {
        bar.report(
            "Add an analysis first: variables belong to its plan.",
            Some(Problem::Failure),
        )
    } else {
        bar
    };
    let import = bar.show(ui, |ui| {
        Button::new("Import\u{2026}")
            .enabled(plan.is_some())
            .show(ui)
            .on_hover_text(
                "Add the variables a CSV file lists. A row that does not read is named by its \
                 line, and nothing is added.",
            )
            .clicked()
    });

    if let Some(plan_id) = plan {
        table(ui, cx, plan_id);
        row_menu(ui, cx, plan_id);
    }
    if import {
        super::variable_import::import_from_file(ui.ctx(), cx);
    }
}

/// Let go of an open, refused or half-typed cell whose variable has gone,
/// by an undo, an import or another page.
fn forget_what_is_gone(cx: &mut Cx<'_, SimulateFeature>) {
    let page = &mut cx.state.variables;
    let view = &page.view;
    if page
        .open
        .as_ref()
        .is_some_and(|open| view.row_of(open.id).is_none())
    {
        page.open = None;
    }
    if page
        .refused
        .as_ref()
        .is_some_and(|refused| view.row_of(refused.id).is_none())
    {
        page.refused = None;
        page.view.revision += 1;
    }
    if page
        .half_range
        .as_ref()
        .is_some_and(|half| page.view.row_of(half.id).is_none())
    {
        page.half_range = None;
        page.view.revision += 1;
    }
    if page
        .menu
        .as_ref()
        .is_some_and(|(id, _)| page.view.row_of(*id).is_none())
    {
        page.menu = None;
    }
}

/// What the reader did in the table, applied once it has been drawn.
enum Act {
    Select(Option<String>),
    Commit(OpenCell),
    Cancel(OpenCell),
    Open(DesignVariableId, Col),
    Tunable(DesignVariableId, bool),
    Delete(DesignVariableId),
    Menu(DesignVariableId, egui::Pos2),
}

fn table(ui: &mut Ui, cx: &mut Cx<'_, SimulateFeature>, plan_id: SimulationPlanId) {
    let selected_name = cx.state.selected_design_variable.clone();
    let VariablesPage {
        table,
        open,
        refused,
        half_range,
        view,
        ..
    } = &mut cx.state.variables;

    // The table selects the variable every surface has selected.
    match selected_name
        .as_deref()
        .and_then(|name| view.row_named(name))
    {
        Some(row) if table.selected_row() != Some(row) => {
            table.select(row, view.keys.get(row).cloned());
        }
        None => table.selection = None,
        Some(_) => {}
    }

    let widths = *view.widths.get_or_insert_with(|| measure(ui, &view.rows));
    let columns = columns(&widths);
    let open_at = open
        .as_ref()
        .and_then(|cell| Some((view.row_of(cell.id)?, cell.col)));
    let editor = match (open.as_mut(), open_at) {
        (Some(cell), Some((row, col))) => Some(CellEditor {
            row,
            column: col.index(),
            text: &mut cell.text,
            focus: std::mem::take(&mut cell.focus),
        }),
        _ => None,
    };
    let held = (refused.as_ref(), half_range.as_ref());
    let response = DataTable::new(TABLE_ID, &columns, view.rows.len())
        .state(table)
        .keys(&view.keys)
        .standard_rows()
        .cell_selection()
        .max_height(ui.available_height())
        .revision(view.revision)
        .editing(editor)
        .show(ui, |row| {
            let mut cells = view.rows[row].clone();
            if let Some(variable) = view.variables().get(row) {
                overlay(&mut cells, variable, held.0, held.1);
            }
            cells
        });

    let ids = |row: usize| view.variables().get(row).map(|variable| variable.id);
    let mut acts = Vec::new();
    if response.selection_changed {
        acts.push(Act::Select(
            table
                .selected_row()
                .and_then(|row| view.variables().get(row))
                .map(|variable| variable.name.clone()),
        ));
    }
    match response.edited {
        Some(EditOutcome::Commit) => acts.extend(open.take().map(Act::Commit)),
        Some(EditOutcome::Cancel) => acts.extend(open.take().map(Act::Cancel)),
        None => {}
    }
    if let Some((row, column)) = response.edit
        && let (Some(id), Some(col)) = (ids(row), Col::at(column))
    {
        acts.push(Act::Open(id, col));
    }
    if let Some((row, on)) = response.checked
        && let Some(id) = ids(row)
    {
        acts.push(Act::Tunable(id, on));
    }
    if response.delete
        && open.is_none()
        && let Some(id) = table.selected_row().and_then(ids)
    {
        acts.push(Act::Delete(id));
    }
    if let Some(request) = response.context_menu
        && let Some(id) = ids(request.cell.row)
    {
        acts.push(Act::Menu(id, request.position));
    }

    for act in acts {
        match act {
            Act::Select(name) => cx.state.selected_design_variable = name,
            Act::Commit(cell) => {
                // A refused cell stays shut: Tab does not carry the reader on
                // past it.
                if close_cell(cx, plan_id, cell).is_err() {
                    break;
                }
            }
            Act::Cancel(cell) => cancel_cell(cx, &cell),
            // A cell the commit opened, the other end of a range, comes first.
            Act::Open(id, col) if cx.state.variables.open.is_none() => open_cell(cx, id, col),
            Act::Open(..) => {}
            Act::Tunable(id, on) => {
                let detail = format!("Set the tunable mark of {}.", name_of(cx.model, id));
                if let Err(reason) = replace(cx, plan_id, id, &detail, |variable| {
                    variable.tunable = on;
                }) {
                    record_plan_refusal(cx, reason);
                }
            }
            Act::Delete(id) => delete(cx, plan_id, id),
            Act::Menu(id, position) => {
                cx.state.variables.menu = Some((id, position));
                ui.ctx().request_repaint();
            }
        }
    }
}

/// The table's columns at `widths`: the name and the description share what
/// the fixed columns leave.
fn columns(widths: &[f32; 7]) -> Vec<Column> {
    Col::ALL
        .into_iter()
        .map(|col| {
            let width = widths[col.index()];
            match col {
                Col::Name | Col::Description => Column::name(col.head(), width),
                Col::Value | Col::Tunable => Column::words(col.head(), width),
                Col::Resolved | Col::Min | Col::Max => Column::number(col.head(), width),
            }
        })
        .collect()
}

/// Each column's least width: what shows every row's words whole, the reason
/// a row does not resolve included, and the description its head.
fn measure(ui: &Ui, rows: &[Vec<Cell>]) -> [f32; 7] {
    let mut widths = [0.0; 7];
    for col in Col::ALL {
        let cells = rows.iter().filter_map(|cells| cells.get(col.index()));
        widths[col.index()] = match col {
            Col::Description => fitted_standard_width(ui, col.head(), std::iter::empty()),
            _ => fitted_standard_width(ui, col.head(), cells),
        };
    }
    widths
}

/// What the page holds over the stored words: a refused cell's text behind
/// the failure mark, and an end of a range waiting for the other.
fn overlay(
    cells: &mut [Cell],
    variable: &DesignVariable,
    refused: Option<&RefusedCell>,
    half_range: Option<&HalfRange>,
) {
    if let Some(half) = half_range.filter(|half| half.id == variable.id)
        && let Some(cell) = cells.get_mut(half.col.index())
    {
        *cell = Cell::runs(vec![TextRun::Value(half.text.clone())]).editable();
    }
    if let Some(refused) = refused.filter(|refused| refused.id == variable.id)
        && let Some(cell) = cells.get_mut(refused.col.index())
    {
        let words = if refused.col == Col::Value {
            Cell::code(refused.text.clone())
        } else {
            Cell::text(refused.text.clone())
        };
        *cell = words
            .marked(Problem::Failure)
            .hint(refused.reason.clone())
            .editable();
    }
}

fn name_of(model: &Model, id: DesignVariableId) -> String {
    variable(model, id).map_or_else(String::new, |variable| variable.name.clone())
}

/// Open `col` of `id` for entry, seeded with what it holds: the refused text
/// when the plan refused the last entry there.
fn open_cell(cx: &mut Cx<'_, SimulateFeature>, id: DesignVariableId, col: Col) {
    let Some(stored) = variable(cx.model, id) else {
        return;
    };
    let page = &cx.state.variables;
    let text = if let Some(refused) = page
        .refused
        .as_ref()
        .filter(|refused| refused.id == id && refused.col == col)
    {
        refused.text.clone()
    } else if let Some(half) = page
        .half_range
        .as_ref()
        .filter(|half| half.id == id && half.col == col)
    {
        half.text.clone()
    } else {
        match col {
            Col::Name => stored.name.clone(),
            Col::Value => stored.expression.clone(),
            Col::Min => stored
                .allowed_range
                .as_ref()
                .map_or_else(String::new, |range| range.minimum.clone()),
            Col::Max => stored
                .allowed_range
                .as_ref()
                .map_or_else(String::new, |range| range.maximum.clone()),
            Col::Description => stored.description.clone(),
            Col::Resolved | Col::Tunable => return,
        }
    };
    cx.state.variables.open = Some(OpenCell {
        id,
        col,
        text,
        focus: true,
    });
}

/// Escape: the cell keeps what it held, and a refusal or a half-typed range
/// there is let go with it.
fn cancel_cell(cx: &mut Cx<'_, SimulateFeature>, cell: &OpenCell) {
    let page = &mut cx.state.variables;
    if page
        .refused
        .as_ref()
        .is_some_and(|refused| refused.id == cell.id && refused.col == cell.col)
    {
        page.refused = None;
        page.view.revision += 1;
    }
    if page
        .half_range
        .as_ref()
        .is_some_and(|half| half.id == cell.id)
    {
        page.half_range = None;
        page.view.revision += 1;
    }
}

/// Apply what was typed into `cell`. A refusal keeps the text on the cell,
/// behind the failure mark, and says why there.
fn close_cell(
    cx: &mut Cx<'_, SimulateFeature>,
    plan_id: SimulationPlanId,
    cell: OpenCell,
) -> Result<(), String> {
    match apply_cell(cx, plan_id, cell.id, cell.col, &cell.text) {
        Ok(()) => {
            let page = &mut cx.state.variables;
            if page
                .refused
                .as_ref()
                .is_some_and(|refused| refused.id == cell.id && refused.col == cell.col)
            {
                page.refused = None;
                page.view.revision += 1;
            }
            Ok(())
        }
        Err(reason) => {
            let page = &mut cx.state.variables;
            page.refused = Some(RefusedCell {
                id: cell.id,
                col: cell.col,
                text: cell.text,
                reason: reason.clone(),
            });
            page.view.revision += 1;
            Err(reason)
        }
    }
}

/// Apply `text` to `col` of the variable `id`, as one step of Undo.
fn apply_cell(
    cx: &mut Cx<'_, SimulateFeature>,
    plan_id: SimulationPlanId,
    id: DesignVariableId,
    col: Col,
    text: &str,
) -> Result<(), String> {
    let Some(stored) = variable(cx.model, id).cloned() else {
        return Err("The variable is no longer in this test.".to_owned());
    };
    let text = text.trim().to_owned();
    match col {
        Col::Name => {
            if text == stored.name {
                return Ok(());
            }
            let detail = format!("Renamed design variable {} to {text}.", stored.name);
            let name = text.clone();
            replace(cx, plan_id, id, &detail, move |variable| {
                variable.name = name;
            })?;
            if cx.state.selected_design_variable.as_deref() == Some(stored.name.as_str()) {
                cx.state.selected_design_variable = Some(text);
            }
            Ok(())
        }
        Col::Value => {
            if text == stored.expression {
                return Ok(());
            }
            if text.is_empty() {
                return Err(format!("{} needs a value.", stored.name));
            }
            let detail = format!("Set design variable {} to {text}.", stored.name);
            replace(cx, plan_id, id, &detail, move |variable| {
                // A value written with a unit labels the variable with that
                // unit's quantity; one written without keeps its label.
                if let Some(quantity) = quantity_written(&text) {
                    variable.quantity = quantity;
                }
                variable.expression = text;
            })
        }
        Col::Min | Col::Max => apply_bound(cx, plan_id, &stored, col, text),
        Col::Description => {
            if text == stored.description {
                return Ok(());
            }
            let detail = format!("Described design variable {}.", stored.name);
            replace(cx, plan_id, id, &detail, move |variable| {
                variable.description = text;
            })
        }
        Col::Resolved | Col::Tunable => Ok(()),
    }
}

/// One end of a range. The plan keeps a range only with both ends, so an end
/// typed on a variable with none is held and the other end opened; emptying
/// an end takes the range away.
fn apply_bound(
    cx: &mut Cx<'_, SimulateFeature>,
    plan_id: SimulationPlanId,
    stored: &DesignVariable,
    col: Col,
    text: String,
) -> Result<(), String> {
    let id = stored.id;
    let other_end = if col == Col::Min { Col::Max } else { Col::Min };
    let pending = cx.state.variables.half_range.take();
    if pending.is_some() {
        cx.state.variables.view.revision += 1;
    }
    let held = pending.filter(|half| half.id == id && half.col == other_end);
    let range = match (&stored.allowed_range, held) {
        _ if text.is_empty() => None,
        (_, Some(half)) => Some(if col == Col::Min {
            (text, half.text)
        } else {
            (half.text, text)
        }),
        (Some(range), None) => Some(if col == Col::Min {
            (text, range.maximum.clone())
        } else {
            (range.minimum.clone(), text)
        }),
        (None, None) => {
            cx.state.variables.half_range = Some(HalfRange { id, col, text });
            cx.state.variables.open = Some(OpenCell {
                id,
                col: other_end,
                text: String::new(),
                focus: true,
            });
            cx.state.variables.view.revision += 1;
            return Ok(());
        }
    };
    let range = range.map(|(minimum, maximum)| DesignVariableRange { minimum, maximum });
    if range == stored.allowed_range {
        return Ok(());
    }
    let detail = range.as_ref().map_or_else(
        || format!("Removed the range of design variable {}.", stored.name),
        |range| {
            format!(
                "Bounded design variable {} to {} \u{2026} {}.",
                stored.name, range.minimum, range.maximum
            )
        },
    );
    replace(cx, plan_id, id, &detail, move |variable| {
        variable.allowed_range = range;
    })
}

/// Replace one variable as one step of Undo.
fn replace(
    cx: &mut Cx<'_, SimulateFeature>,
    plan_id: SimulationPlanId,
    id: DesignVariableId,
    detail: &str,
    apply: impl FnOnce(&mut DesignVariable),
) -> Result<(), String> {
    let Some(mut replacement) = variable(cx.model, id).cloned() else {
        return Err("The variable is no longer in this test.".to_owned());
    };
    apply(&mut replacement);
    commit(cx, plan_id, detail, move |workspace, plan_id| {
        workspace
            .content
            .replace_design_variable(plan_id, id, replacement)
            .map(|_| ())
    })
}

/// Apply `change` to the plan as one step of Undo, or say in the page's words
/// why the plan refused it.
fn commit(
    cx: &mut Cx<'_, SimulateFeature>,
    plan_id: SimulationPlanId,
    detail: &str,
    change: impl FnOnce(
        &mut ProjectWorkspace,
        SimulationPlanId,
    ) -> Result<(), SimulationConfigurationError>,
) -> Result<(), String> {
    // Judged on a copy first, so the reason is the plan's own and not the
    // configuration's record path.
    let mut prepared = cx.model.workspace.clone();
    change(&mut prepared, plan_id)
        .and_then(|()| prepared.content.validate_simulation_configuration())
        .map_err(|error| plain(&error))?;
    if commit_plan_change(cx, plan_id, detail, move |workspace, _| {
        *workspace = prepared;
        Ok(())
    }) {
        Ok(())
    } else {
        Err("The test's setup did not take the change.".to_owned())
    }
}

/// Delete the variable `id`, as one step of Undo; the row after it, or
/// before it at the end, takes the selection.
fn delete(cx: &mut Cx<'_, SimulateFeature>, plan_id: SimulationPlanId, id: DesignVariableId) {
    let list = variables(cx.model, plan_id);
    let Some(index) = list.iter().position(|variable| variable.id == id) else {
        return;
    };
    let name = list[index].name.clone();
    let next = list
        .get(index + 1)
        .or_else(|| index.checked_sub(1).and_then(|before| list.get(before)))
        .map(|variable| variable.name.clone());
    let detail = format!("Removed design variable {name}.");
    match commit(cx, plan_id, &detail, move |workspace, plan_id| {
        workspace
            .content
            .remove_design_variable(plan_id, id)
            .map(|_| ())
    }) {
        Ok(()) => {
            if cx.state.selected_design_variable.as_deref() == Some(name.as_str()) {
                cx.state.selected_design_variable = next;
            }
        }
        Err(reason) => record_plan_refusal(cx, format!("{name} was not deleted: {reason}")),
    }
}

/// Copy the variable `id` under the first free name, as one step of Undo,
/// and select the copy.
fn duplicate(cx: &mut Cx<'_, SimulateFeature>, plan_id: SimulationPlanId, id: DesignVariableId) {
    let list = variables(cx.model, plan_id);
    let Some(name) = list
        .iter()
        .find(|variable| variable.id == id)
        .map(|variable| variable.name.clone())
    else {
        return;
    };
    let copy = unique_copy_name(&name, |candidate| {
        list.iter()
            .any(|variable| variable.name.eq_ignore_ascii_case(candidate))
    });
    let detail = format!("Duplicated design variable {name} as {copy}.");
    let named = copy.clone();
    match commit(cx, plan_id, &detail, move |workspace, plan_id| {
        workspace
            .content
            .duplicate_design_variable(plan_id, id, named)
            .map(|_| ())
    }) {
        Ok(()) => cx.state.selected_design_variable = Some(copy),
        Err(reason) => record_plan_refusal(cx, format!("{name} was not duplicated: {reason}")),
    }
}

/// The row's menu, while it is up.
fn row_menu(ui: &Ui, cx: &mut Cx<'_, SimulateFeature>, plan_id: SimulationPlanId) {
    let Some((id, position)) = cx.state.variables.menu else {
        return;
    };
    #[derive(Clone, Copy)]
    enum Choice {
        Duplicate,
        Delete,
    }
    let menu_id = egui::Id::new((TABLE_ID, "menu"));
    let mut open = true;
    let mut chosen = None;
    egui::Popup::new(
        menu_id,
        ui.ctx().clone(),
        egui::PopupAnchor::Position(position),
        egui::LayerId::new(egui::Order::Foreground, menu_id),
    )
    .kind(egui::PopupKind::Menu)
    .open_bool(&mut open)
    .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
    .show(|ui| {
        if ui.button("Duplicate").clicked() {
            chosen = Some(Choice::Duplicate);
        }
        ui.separator();
        if ui
            .add(egui::Button::new("Delete").shortcut_text("Del"))
            .clicked()
        {
            chosen = Some(Choice::Delete);
        }
    });
    if !open || chosen.is_some() {
        cx.state.variables.menu = None;
    }
    match chosen {
        Some(Choice::Duplicate) => duplicate(cx, plan_id, id),
        Some(Choice::Delete) => delete(cx, plan_id, id),
        None => {}
    }
}

/// Commit the open cell before a command that reads the variables, such as
/// Run or another page. A cell the plan refuses, now or before, keeps its
/// text and is named in the error.
pub(super) fn commit_open_cell(cx: &mut Cx<'_, SimulateFeature>) -> Result<(), String> {
    let page = &mut cx.state.variables;
    // The other end of a half-typed range, still empty, is waiting to be
    // typed: it keeps the keyboard rather than letting the range go.
    let waiting = match (&mut page.open, &page.half_range) {
        (Some(open), Some(half)) if open.id == half.id && open.text.trim().is_empty() => {
            open.focus = true;
            true
        }
        _ => false,
    };
    if !waiting
        && let Some(cell) = page.open.take()
        && let Some(plan_id) = plan_id(cx.model)
    {
        let _ = close_cell(cx, plan_id, cell);
    }
    let page = &cx.state.variables;
    if let Some(half) = page.half_range.as_ref()
        && let Some(stored) = variable(cx.model, half.id)
    {
        let other = if half.col == Col::Min {
            Col::Max
        } else {
            Col::Min
        };
        return Err(format!(
            "The range of {} needs its {} as well as its {}.",
            stored.name,
            other.noun(),
            half.col.noun()
        ));
    }
    let Some(refused) = page.refused.as_ref() else {
        return Ok(());
    };
    let Some(stored) = variable(cx.model, refused.id) else {
        cx.state.variables.refused = None;
        return Ok(());
    };
    Err(format!(
        "The {} of {} was not set: {}",
        refused.col.noun(),
        stored.name,
        refused.reason
    ))
}

#[cfg(test)]
mod tests;
