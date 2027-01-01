//! Design variables.
//!
//! One table of the plan's variables, each cell edited where it stands, a
//! leading cross on each that does not resolve and a meter under a bounded
//! reading saying where it sits between its bounds. Every edit is one step of Undo.
//! A cell the plan refuses keeps what was typed behind the failure mark,
//! with the reason, until it is corrected or let go. Several rows may be
//! selected: Space, a box's click, the row menu's Tunable and Delete act on
//! every selected row as one step.
//! Uses counts the places in the design and the tests that read each name, and lists them
//! on hover, and the row menu's Find in design selects them on the drawing.
//! Add variable appends a row with its name open; the row is a variable once
//! its value is typed. A name the design uses that no variable defines waits
//! as a row of its own, with the cross, until a value is typed into it. Sweep puts a variable on an axis of Corners & sweeps.
//! Ctrl+C copies the selected rows as tab-separated text under their heads,
//! and Ctrl+V pastes such rows, from this test or another, as one step: a name
//! the test has takes the pasted value. Both are in the row menu too.
//! Import… adds the variables a CSV sheet lists; Export… writes every variable
//! to one.

use std::sync::Arc;

use egui::Ui;
use rspice_app_workbench::workbench::app::reveal;
use rspice_project::SimulationConfigurationError;
use rspice_simulation_contract::design_variable_quantity::{
    number_written_with_unit, quantity_written, read_number, typed_text,
};
use rspice_simulation_contract::design_variable_resolution::Unresolved;
use rspice_simulation_contract::effective_variables::EffectiveDesignVariables;
use rspice_simulation_contract::run_set::{
    AxisTarget, RunSetAction, RunSetDimensionKind, RunSetState, dispatch_for_plan,
};
use rspice_simulation_contract::variable_uses::VariableUses;
use rspice_vocabulary::text_validation::validate_parameter_name;

use crate::product::{DesignVariableId, SimulationPlanId};
use crate::simulation::design_parameter_uses::{
    DesignParameterUses, ParameterUse, design_parameter_uses,
};
use crate::state::InstancePath;
use crate::state::{
    DesignVariable, DesignVariableQuantity, DesignVariableRange, ProjectWorkspace, SimulationPage,
};
use crate::ui::widgets::table::{
    Cell, CellEditor, Column, DataTable, EditOutcome, Group, RowKey, SortKey, TableState, TextRun,
    Tone, fitted_standard_width, reading_runs,
};
use crate::ui::widgets::{
    ActionPlace, MenuRowReason, PageBarFilter, Problem, bar_actions, bar_button,
};
use crate::workbench::app_state::Model;
use crate::workbench::app_state::design_history::SetupParts;
use crate::workbench::framework::feature::Cx;
use crate::workbench::simulate::{SimulateFeature, invalidate_preflight, record_plan_refusal};
use rspice_ui_kit::input::paste;

use super::page_kit;
use super::workflows::{commit_plan_change, unique_copy_name};

const TABLE_ID: &str = "workbench.simulate.variables";
/// What a name the design uses, and the test does not define, says it wants.
const AWAITING: &str = "Used by the design; give it a value";
/// The leading mark column's width: the mark and the air around it.
const MARK_COLUMN_W: f32 = 28.0;
/// How near a bound, as a share of the range, a value reads as close to it.
const NEAR_BOUND: f64 = 0.05;

/// The table's columns, in the page's order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Col {
    Mark,
    Name,
    Value,
    Resolved,
    Uses,
    Min,
    Max,
    Tunable,
    Description,
}

/// How many columns the table has.
const COLUMNS: usize = Col::ALL.len();

impl Col {
    const ALL: [Self; 9] = [
        Self::Mark,
        Self::Name,
        Self::Value,
        Self::Resolved,
        Self::Uses,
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
            Self::Mark => "",
            Self::Name => "Name",
            Self::Value => "Value",
            Self::Resolved => "Resolved",
            Self::Uses => "Uses",
            Self::Min => "Min",
            Self::Max => "Max",
            Self::Tunable => "Tunable",
            Self::Description => "Description",
        }
    }

    /// The column's words as a sentence names them.
    const fn noun(self) -> &'static str {
        match self {
            Self::Mark => "mark",
            Self::Name => "name",
            Self::Value | Self::Resolved => "value",
            Self::Uses => "uses",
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
    menu: Option<(Row, egui::Pos2)>,
    /// The frame the row menu's Paste asked for the clipboard on: the text
    /// arrives as a paste a frame or two later, which the table takes then
    /// The row menu's Copy, answered by the table the next frame: it copies
    /// its selected rows under their heads, as Ctrl+C does.
    copy_asked: bool,
    /// The row Add variable appended, while it is no variable yet.
    adding: Option<NewRow>,
    /// Scroll the selected row into view on the next frame.
    reveal: bool,
    /// What was pressed on the page's buttons in Simulate's bar this frame,
    /// applied once the table has been drawn.
    pressed: BarPresses,
    view: View,
}

/// What was done in Simulate's bar for this page: the filter typed, and the
/// buttons pressed.
#[derive(Debug, Clone, Default)]
pub(super) struct BarPresses {
    filter: Option<String>,
    add: bool,
    add_shared: bool,
    sweep: bool,
    find: bool,
    import: bool,
    export: bool,
}

/// Which row a cell is on: a stored variable's, a name the design uses that
/// no variable defines (by its place among those names), or the new row. The
/// last two are no variable until a value is typed into them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Row {
    Stored(DesignVariableId),
    Awaiting(usize),
    New,
}

/// What has been typed into the new row so far, and whether it is to be a
/// variable every test reads, drawn last under the shared head.
#[derive(Debug, Clone, Default)]
struct NewRow {
    name: String,
    value: String,
    /// The quantity whose unit the value was typed with.
    quantity: Option<DesignVariableQuantity>,
    shared: bool,
}

/// What was typed for a value or a bound: the text the variable holds, and
/// the quantity whose unit it was typed with, which then labels it.
struct TypedValue {
    text: String,
    quantity: Option<DesignVariableQuantity>,
}

impl TypedValue {
    /// `typed` as a variable labelled `label` holds it, in the reader's units
    /// and with their decimal mark, or how to write a number that can be
    /// read in two ways.
    fn read(
        cx: &Cx<'_, SimulateFeature>,
        label: DesignVariableQuantity,
        typed: &str,
    ) -> Result<Self, String> {
        let policy = cx.model.preferences.quantity_presentation_policy();
        Ok(Self {
            text: typed_text(typed, label, policy, cx.wb.number_locale)?,
            quantity: quantity_written(typed),
        })
    }

    /// A name or a description, kept as it was typed.
    fn words(typed: &str) -> Self {
        Self {
            text: typed.to_owned(),
            quantity: None,
        }
    }
}

#[derive(Debug, Clone)]
struct OpenCell {
    row: Row,
    col: Col,
    text: String,
    focus: bool,
}

#[derive(Debug, Clone)]
struct RefusedCell {
    row: Row,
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
    /// What the rows were made from: the plan, its variables, the shared
    /// variables they are read with and the digits a reading is printed to.
    source: Option<(
        SimulationPlanId,
        Vec<DesignVariable>,
        Vec<DesignVariable>,
        usize,
    )>,
    /// What the design and the tests read: the rows' other source.
    uses: Uses,
    /// The variables listed, a row each: the shared ones first (one the test
    /// sets itself as the test's own record), then the test's own others.
    listed: Vec<DesignVariable>,
    /// How many of the listed rows stand under the shared head.
    shared_rows: usize,
    /// The names the design uses that no variable defines, in name order,
    /// each drawn as a row after the variables.
    awaiting: Vec<String>,
    /// Where the new row is drawn, while there is one: last under the
    /// shared head for a shared variable, else after every row.
    new_row: Option<usize>,
    rows: Vec<Vec<Cell>>,
    /// One key per row, and one more for the new row after them.
    keys: Vec<RowKey>,
    /// Each column's least width, measured once per change of the rows.
    widths: Option<[f32; COLUMNS]>,
    /// Moves whenever a row's words change, the overlay of a refused cell
    /// included, so a sorted table reads its rows again.
    revision: u64,
}

/// What reads the variables: the parts and notes of the design, where it
/// resolves, and the tests.
#[derive(Debug, Clone, Default)]
struct Uses {
    design: Option<Arc<DesignParameterUses>>,
    test: Arc<VariableUses>,
}

impl Uses {
    /// Whether `other` says what this reading says.
    fn is(&self, other: &Self) -> bool {
        let same_design = match (&self.design, &other.design) {
            (Some(held), Some(design)) => Arc::ptr_eq(held, design),
            (None, None) => true,
            _ => false,
        };
        same_design && (Arc::ptr_eq(&self.test, &other.test) || self.test == other.test)
    }
}

impl View {
    /// Make the rows again when anything they are made from changed. True
    /// when they were made again.
    fn refresh(
        &mut self,
        plan_id: SimulationPlanId,
        variables: &[DesignVariable],
        shared: &[DesignVariable],
        digits: usize,
        uses: Uses,
    ) -> bool {
        if let Some((held_plan, held, held_shared, held_digits)) = &self.source
            && *held_plan == plan_id
            && *held_digits == digits
            && held.as_slice() == variables
            && held_shared.as_slice() == shared
            && self.uses.is(&uses)
        {
            return false;
        }
        // Each value resolved as the run reads it, the shared variables
        // under the test's own.
        let effective = EffectiveDesignVariables::of(shared, variables);
        let resolution = effective.resolve();
        let at = effective
            .variables()
            .iter()
            .enumerate()
            .map(|(index, variable)| (variable.id, index))
            .collect::<std::collections::HashMap<_, _>>();
        self.awaiting = uses.design.as_deref().map_or_else(Vec::new, |uses| {
            uses.names()
                .filter(|name| effective.named(name).is_none())
                .map(str::to_owned)
                .collect()
        });
        let listed = listed(shared, variables);
        self.rows = listed
            .iter()
            .map(|(variable, set_aside)| {
                let resolved = at.get(&variable.id).and_then(|at| resolution.value(*at));
                let mut cells = row_cells(variable, resolved, digits, &uses);
                if let Some(set_aside) = set_aside {
                    cells[Col::Value.index()] = overridden_cell(set_aside, variable);
                }
                cells
            })
            .chain(self.awaiting.iter().map(|name| awaiting_cells(name, &uses)))
            .collect();
        self.keys = listed
            .iter()
            .map(|(variable, _)| RowKey::Text(variable.id.to_string()))
            .chain(
                self.awaiting
                    .iter()
                    .map(|name| RowKey::Text(format!("design {name}"))),
            )
            .chain(std::iter::once(RowKey::Text(String::new())))
            .collect();
        self.shared_rows = shared.len();
        self.listed = listed
            .into_iter()
            .map(|(variable, _)| variable.clone())
            .collect();
        self.source = Some((plan_id, variables.to_vec(), shared.to_vec(), digits));
        self.uses = uses;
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

    /// The variables listed, in the page's order.
    fn variables(&self) -> &[DesignVariable] {
        &self.listed
    }

    /// Where the row made at `made` among the rows is drawn: one further on
    /// past the new row.
    fn drawn(&self, made: usize) -> usize {
        made + usize::from(self.new_row.is_some_and(|new| made >= new))
    }

    /// Which of the rows made is drawn at `index`, the new row's excepted.
    fn made(&self, index: usize) -> usize {
        index - usize::from(self.new_row.is_some_and(|new| index > new))
    }

    fn row_of(&self, id: DesignVariableId) -> Option<usize> {
        self.listed
            .iter()
            .position(|variable| variable.id == id)
            .map(|made| self.drawn(made))
    }

    /// The row of the variable, or of the name the design uses, called `name`.
    fn row_named(&self, name: &str) -> Option<usize> {
        self.listed
            .iter()
            .position(|variable| variable.name == name)
            .or_else(|| {
                self.awaiting
                    .iter()
                    .position(|awaiting| awaiting == name)
                    .map(|at| self.listed.len() + at)
            })
            .map(|made| self.drawn(made))
    }

    /// The name on the row drawn at `index`, the new row's excepted.
    fn name_at(&self, index: usize) -> Option<&str> {
        match self.row_at(index) {
            Row::Stored(id) => self
                .listed
                .iter()
                .find(|variable| variable.id == id)
                .map(|variable| variable.name.as_str()),
            Row::Awaiting(at) => self.awaiting.get(at).map(String::as_str),
            Row::New => None,
        }
    }

    /// Where `row` is drawn: the design's names after the variables, and the
    /// new row where [`Self::new_row`] puts it.
    fn index(&self, row: Row, adding: bool) -> Option<usize> {
        match row {
            Row::Stored(id) => self.row_of(id),
            Row::Awaiting(at) => {
                (at < self.awaiting.len()).then(|| self.drawn(self.listed.len() + at))
            }
            Row::New => adding.then(|| self.new_row.unwrap_or(self.rows.len())),
        }
    }

    /// The row drawn at `index`.
    fn row_at(&self, index: usize) -> Row {
        if self.new_row == Some(index) {
            return Row::New;
        }
        let made = self.made(index);
        let stored = self.listed.len();
        match self.listed.get(made) {
            Some(variable) => Row::Stored(variable.id),
            None if made - stored < self.awaiting.len() => Row::Awaiting(made - stored),
            None => Row::New,
        }
    }

    /// The key of the row drawn at `index`.
    fn key_at(&self, index: usize) -> Option<RowKey> {
        match self.row_at(index) {
            Row::New => Some(RowKey::Text(String::new())),
            _ => self.keys.get(self.made(index)).cloned(),
        }
    }

    /// The group heads: the shared rows under one, the test's own under
    /// the other, while the project shares any variable.
    fn groups(&self, adding: Option<&NewRow>) -> Vec<Group> {
        let new_shared = adding.is_some_and(|adding| adding.shared);
        if self.shared_rows == 0 && !new_shared {
            return Vec::new();
        }
        vec![
            Group::new("Shared by every test", 0),
            Group::new("This test", self.shared_rows + usize::from(new_shared)),
        ]
    }
}

impl VariablesPage {
    /// Put the new row where it is drawn: last under the shared head for a
    /// shared variable, else after every row.
    fn place_new_row(&mut self) {
        let view = &mut self.view;
        view.new_row = self.adding.as_ref().map(|adding| {
            if adding.shared {
                view.shared_rows
            } else {
                view.rows.len()
            }
        });
    }
}

/// The rows the page lists, in its order: each shared variable, as the
/// test's own record with the shared one it sets aside where the test sets
/// the name itself, then the test's own others.
fn listed<'v>(
    shared: &'v [DesignVariable],
    own: &'v [DesignVariable],
) -> Vec<(&'v DesignVariable, Option<&'v DesignVariable>)> {
    let names = shared
        .iter()
        .map(|variable| variable.name.to_ascii_lowercase())
        .collect::<std::collections::HashSet<_>>();
    let mut rows = Vec::with_capacity(shared.len() + own.len());
    for held in shared {
        match own
            .iter()
            .find(|mine| mine.name.eq_ignore_ascii_case(&held.name))
        {
            Some(mine) => rows.push((mine, Some(held))),
            None => rows.push((held, None)),
        }
    }
    rows.extend(
        own.iter()
            .filter(|mine| !names.contains(&mine.name.to_ascii_lowercase()))
            .map(|mine| (mine, None)),
    );
    rows
}

/// The variables the page lists for the test `plan_id`, in its order.
pub(crate) fn listed_variables(model: &Model, plan_id: SimulationPlanId) -> Vec<DesignVariable> {
    listed(&model.sim_setup.shared_variables, variables(model, plan_id))
        .into_iter()
        .map(|(variable, _)| variable.clone())
        .collect()
}

/// The Value of a shared variable the test sets itself: the shared value
/// struck through and muted, then the test's own, which a copied row carries
/// alone.
fn overridden_cell(shared: &DesignVariable, own: &DesignVariable) -> Cell {
    Cell::runs(vec![
        TextRun::Struck(shared.expression.clone()),
        TextRun::Muted("  ".to_owned()),
        TextRun::Value(own.expression.clone()),
    ])
    .hint(format!(
        "This test sets {} to {} in place of the shared {}.",
        own.name, own.expression, shared.expression
    ))
    .copied_as(own.expression.clone())
    .editable()
}

/// The new row's cells: only its name and value open, and nothing it holds
/// resolves until it is a variable.
fn new_row_cells(adding: &NewRow) -> Vec<Cell> {
    vec![
        Cell::empty(),
        Cell::text(adding.name.clone()).editable(),
        Cell::code(adding.value.clone()).editable(),
        Cell::absent(),
        Cell::empty(),
        Cell::absent(),
        Cell::absent(),
        Cell::empty(),
        Cell::empty(),
    ]
}

/// The cells of a name the design uses and no variable defines: the cross,
/// its name, an empty value to type, and what it wants in Resolved.
fn awaiting_cells(name: &str, uses: &Uses) -> Vec<Cell> {
    vec![
        Cell::problem("", Problem::Failure)
            .hint("Not defined by this test")
            .sort_by(SortKey::Status(4)),
        Cell::text(name),
        Cell::code(String::new()).editable(),
        Cell::text(AWAITING).toned(Tone::Error),
        uses_cell(uses, name),
        Cell::absent(),
        Cell::absent(),
        Cell::empty(),
        Cell::empty(),
    ]
}

/// One variable's cells, as stored.
fn row_cells(
    variable: &DesignVariable,
    resolved: Option<&Result<f64, Unresolved>>,
    digits: usize,
    uses: &Uses,
) -> Vec<Cell> {
    let mark = mark_cell(resolved);
    let resolved = match resolved {
        Some(Ok(value)) => {
            let reading = reading_cell(*value, variable.quantity, digits);
            match variable
                .allowed_range
                .as_ref()
                .and_then(|range| place_in_range(*value, range, variable.quantity))
            {
                Some((at, tone)) => reading.meter(at, tone),
                None => reading,
            }
        }
        Some(Err(why)) => {
            Cell::text(unresolved_text(why, variable.quantity, digits)).toned(Tone::Error)
        }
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
        mark,
        Cell::text(variable.name.clone()).editable(),
        value_cell(&variable.expression, variable.quantity),
        resolved,
        uses_cell(uses, &variable.name),
        minimum,
        maximum,
        Cell::empty()
            .check(variable.tunable)
            .sort_by(SortKey::Number(f64::from(u8::from(variable.tunable)))),
        Cell::runs(vec![TextRun::Muted(variable.description.clone())]).editable(),
    ]
}

/// How many places read `name`, on the drawings and in the tests, with the
/// places on hover. None is muted, which is how an unused variable shows. With
/// no resolved design only the tests' places are known: a name none of them
/// reads has an empty cell rather than a count nobody took.
fn uses_cell(uses: &Uses, name: &str) -> Cell {
    let tests = uses.test.places(name);
    let drawn = match &uses.design {
        Some(design) => design.places(name),
        None if tests.is_empty() => return Cell::absent(),
        None => &[],
    };
    let count = u32::try_from(drawn.len() + tests.len()).unwrap_or(u32::MAX);
    let cell = if count == 0 {
        Cell::faint("0")
    } else {
        Cell::number(count.to_string())
    };
    let mut hint = uses_hint(drawn, tests);
    if uses.design.is_none() {
        hint.push_str(". The design does not resolve, so its parts are not counted.");
    }
    cell.sort_by(SortKey::Number(f64::from(count))).hint(hint)
}

/// The places a name is read, as the hover over its count lists them:
/// `R3 value, M1 W, /XA/M2 W, Transient Stop time`.
fn uses_hint(drawn: &[ParameterUse], tests: &[String]) -> String {
    if drawn.is_empty() && tests.is_empty() {
        return "Nothing uses it".to_owned();
    }
    drawn
        .iter()
        .map(|place| place.place.as_str())
        .chain(tests.iter().map(String::as_str))
        .collect::<Vec<_>>()
        .join(", ")
}

/// The row's mark, standing alone in its leading column: the failure's cross
/// of a value that does not resolve, whose reason Resolved states. A row
/// that resolves shows nothing, as does the new row; a sort on the column
/// still puts the crosses together.
fn mark_cell(resolved: Option<&Result<f64, Unresolved>>) -> Cell {
    match resolved {
        Some(Ok(_)) => Cell::empty().sort_by(SortKey::Status(0)),
        Some(Err(_)) => Cell::problem("", Problem::Failure)
            .hint("Does not resolve")
            .sort_by(SortKey::Status(4)),
        None => Cell::empty(),
    }
}

/// Why a variable has no value, in the page's words: a value its bounds
/// exclude printed as Resolved prints a value, then the bounds as typed.
fn unresolved_text(why: &Unresolved, quantity: DesignVariableQuantity, digits: usize) -> String {
    match why {
        Unresolved::OutsideRange {
            value,
            minimum,
            maximum,
        } => format!(
            "{} is outside {minimum} \u{2026} {maximum}",
            resolved_text(*value, quantity, digits)
        ),
        Unresolved::Reason(reason) => reason.clone(),
    }
}

/// A value as typed: a number as a bound is, its unit muted; an expression
/// in mono, so its names and operators line up from row to row.
pub(crate) fn value_cell(expression: &str, quantity: DesignVariableQuantity) -> Cell {
    if read_number(expression, quantity).is_ok() {
        bound_cell(expression, quantity)
    } else {
        Cell::code(expression.to_owned()).editable()
    }
}

/// Where `value` sits between the bounds of `range`, from 0 at the least to
/// 1 at the greatest, and its tone: red outside them, amber within a
/// twentieth of the range of either, neutral between. `None` when either
/// bound does not read as a number.
fn place_in_range(
    value: f64,
    range: &DesignVariableRange,
    quantity: DesignVariableQuantity,
) -> Option<(f32, Tone)> {
    let one = read_number(&range.minimum, quantity).ok()?;
    let other = read_number(&range.maximum, quantity).ok()?;
    let (least, greatest) = (one.min(other), one.max(other));
    let span = greatest - least;
    if !value.is_finite() || !span.is_finite() {
        return None;
    }
    let at = if span > 0.0 {
        (value - least) / span
    } else if value < least {
        0.0
    } else if value > greatest {
        1.0
    } else {
        0.5
    };
    let tone = if value < least || value > greatest {
        Tone::Error
    } else if value - least <= NEAR_BOUND * span || greatest - value <= NEAR_BOUND * span {
        Tone::Caution
    } else {
        Tone::Neutral
    };
    Some((at.clamp(0.0, 1.0) as f32, tone))
}

/// The unit a variable's label prints its readings in.
pub(super) const fn unit_of(quantity: DesignVariableQuantity) -> &'static str {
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
pub(super) fn reading_cell(value: f64, quantity: DesignVariableQuantity, digits: usize) -> Cell {
    let text = resolved_text(value, quantity, digits);
    let unit = unit_of(quantity);
    let runs = reading_runs(&text, unit);
    Cell::runs(runs).sort_by(SortKey::Number(value))
}

/// A number as it was typed, a bound or a value, the unit it was written in
/// muted.
pub(super) fn bound_cell(text: &str, quantity: DesignVariableQuantity) -> Cell {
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
pub(super) fn sentence(message: &str) -> String {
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
pub(crate) fn plan_id(model: &Model) -> Option<SimulationPlanId> {
    model
        .sim_setup
        .stable_analysis_plan()
        .ok()
        .map(|plan| plan.id())
}

pub(super) fn variables(model: &Model, plan_id: SimulationPlanId) -> &[DesignVariable] {
    model
        .workspace
        .content
        .plan_data(plan_id)
        .map_or(&[], |payload| payload.design_variables.as_slice())
}

/// The variable `id`, the open test's own or a shared one.
fn variable(model: &Model, id: DesignVariableId) -> Option<&DesignVariable> {
    let plan_id = plan_id(model)?;
    variables(model, plan_id)
        .iter()
        .chain(&model.sim_setup.shared_variables)
        .find(|variable| variable.id == id)
}

/// Whether the variable `id` is one every test reads.
fn is_shared(model: &Model, id: DesignVariableId) -> bool {
    model
        .sim_setup
        .shared_variables
        .iter()
        .any(|variable| variable.id == id)
}

/// Apply `change` to the project's shared variables and the test's own
/// together, as one step of the tests list named `description` ("editing
/// the shared variable VDD"), or say why it was refused.
fn commit_shared(
    cx: &mut Cx<'_, SimulateFeature>,
    plan_id: SimulationPlanId,
    description: &str,
    change: impl FnOnce(&mut Vec<DesignVariable>, &mut Vec<DesignVariable>) -> Result<(), String>,
) -> Result<(), String> {
    cx.model.edit_variables(plan_id, description, change)?;
    invalidate_preflight(cx);
    Ok(())
}

pub(super) fn significant_digits(model: &Model) -> usize {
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
        // A sheet the picker has finished reading opens the import.
        super::variable_import::poll_pending_import(ui.ctx(), cx, plan_id);
        let digits = significant_digits(cx.model);
        let uses = Uses {
            design: design_parameter_uses(
                &cx.model.library_manager,
                &cx.model.workspace,
                cx.model.sim_setup.design(),
                &cx.model.schematic,
                &cx.model.test_stimuli(),
            ),
            test: cx.model.variable_uses(),
        };
        cx.state.variables.view.refresh(
            plan_id,
            variables(cx.model, plan_id),
            &cx.model.sim_setup.shared_variables,
            digits,
            uses,
        );
    } else {
        cx.state.variables.view.clear();
    }
    cx.state.variables.place_new_row();
    super::variable_import::poll_export(ui.ctx(), cx);
    forget_what_is_gone(cx);

    let pressed = std::mem::take(&mut cx.state.variables.pressed);
    if let Some(plan_id) = plan {
        table(ui, cx, plan_id);
        row_menu(ui, cx, plan_id);
        // After the table, so a cell the press took the keyboard from has
        // been committed first.
        if pressed.add {
            begin_add(cx, plan_id, false);
        }
        if pressed.add_shared {
            begin_add(cx, plan_id, true);
        }
        if pressed.sweep
            && let Some(Row::Stored(id)) = selected_row(cx)
        {
            sweep_variable(cx, plan_id, id);
        }
        if pressed.find
            && let Some(name) = cx.state.selected_design_variable.clone()
        {
            find_in_design(cx, &name);
        }
    }
    if pressed.import {
        super::variable_import::import_from_file(ui.ctx(), cx);
    }
    if pressed.export
        && let Some(plan_id) = plan
    {
        let shared = cx.model.sim_setup.shared_variables.clone();
        let own = variables(cx.model, plan_id).to_vec();
        super::variable_import::export_to_file(ui.ctx(), cx, &shared, &own);
    }
}

/// The row of the variable every surface has selected, if the table shows it.
fn selected_row(cx: &Cx<'_, SimulateFeature>) -> Option<Row> {
    let view = &cx.state.variables.view;
    cx.state
        .selected_design_variable
        .as_deref()
        .and_then(|name| view.row_named(name))
        .map(|row| view.row_at(row))
}

/// The actions on the page's bar, in their order: the last folds first into
/// the bar's More menu.
#[derive(Debug, Clone, Copy)]
enum BarAction {
    Add,
    AddShared,
    Sweep,
    Find,
    Import,
    Export,
}

const BAR_ACTIONS: [BarAction; 6] = [
    BarAction::Add,
    BarAction::AddShared,
    BarAction::Sweep,
    BarAction::Find,
    BarAction::Import,
    BarAction::Export,
];

/// The page's buttons in Simulate's bar: Add variable, Sweep… and Find in
/// design for the selected row, Import… and Export…. Returns what was
/// pressed, which [`hold_presses`] keeps for the page to apply after its
/// table.
pub(super) fn bar(ui: &mut Ui, cx: &Cx<'_, SimulateFeature>) -> BarPresses {
    let mut presses = BarPresses::default();
    let mut query = cx.state.variables.table.filter.clone();
    presses.filter = PageBarFilter::new(TABLE_ID, "Filter variables")
        .hint("Filter variables\u{2026}")
        .show(ui, &mut query)
        .changed()
        .then_some(query);
    bar_actions(
        ui,
        "variables actions",
        &BAR_ACTIONS,
        |ui, action, place| {
            bar_action(ui, place, action, cx, &mut presses);
        },
    );
    presses
}

/// One of the bar's actions, where `place` puts it. A row of the More menu
/// says its label alone, so no hover covers the row under it.
fn bar_action(
    ui: &mut Ui,
    place: ActionPlace,
    action: BarAction,
    cx: &Cx<'_, SimulateFeature>,
    presses: &mut BarPresses,
) {
    /// Why Add variable and Import… wait, while the test has no plan.
    const NO_PLAN: &str = "Add an analysis first: variables belong to its test.";
    let plan = plan_id(cx.model);
    let no_plan = || plan.is_none().then(|| NO_PLAN.to_owned());
    let (label, refusal, hover, pressed) = match action {
        BarAction::Add => (
            "Add variable",
            no_plan(),
            "Add a variable this test alone reads.",
            &mut presses.add,
        ),
        BarAction::AddShared => (
            "Add shared variable",
            no_plan(),
            "Add a variable every test reads.",
            &mut presses.add_shared,
        ),
        BarAction::Sweep => (
            "Sweep\u{2026}",
            match (selected_row(cx), plan) {
                (Some(Row::Stored(id)), Some(plan)) => sweep_refusal(cx.model, plan, id),
                _ => Some("Select a variable of this test first.".to_owned()),
            },
            "Put the selected variable on an axis of Corners & sweeps.",
            &mut presses.sweep,
        ),
        BarAction::Find => (
            "Find in design",
            // The parts that read the selected name, which the row's Uses
            // counts.
            match cx.state.selected_design_variable.as_deref() {
                None => Some("Select a variable first.".to_owned()),
                Some(name) => find_refusal(cx, name),
            },
            "Select the parts whose values read the selected variable.",
            &mut presses.find,
        ),
        BarAction::Import => (
            "Import\u{2026}",
            no_plan(),
            "Add the variables a CSV file lists, after a look at what each row becomes.",
            &mut presses.import,
        ),
        BarAction::Export => (
            "Export\u{2026}",
            (cx.state.variables.view.variables().is_empty())
                .then(|| "This test has no variable to export.".to_owned()),
            "Write every variable to a CSV file that Import\u{2026} reads back.",
            &mut presses.export,
        ),
    };
    let button = bar_button(ui, place, label, refusal.as_deref());
    let button = match place {
        ActionPlace::Bar => button.on_hover_text(hover),
        ActionPlace::Menu => button,
    };
    *pressed |= button.clicked();
}

/// Apply the filter typed in the bar, and keep what was pressed there for the
/// page to apply after its table this frame.
pub(super) fn hold_presses(cx: &mut Cx<'_, SimulateFeature>, mut presses: BarPresses) {
    if let Some(query) = presses.filter.take() {
        cx.state.variables.table.filter = query;
    }
    // An Add asked for while the page was not drawn, the Setup tab's,
    // stands until it is.
    presses.add |= cx.state.variables.pressed.add;
    cx.state.variables.pressed = presses;
}

/// Append the new row with its name open, or go back to it when it is there:
/// last under the shared head when it is to be `shared`, else after every
/// row.
fn begin_add(cx: &mut Cx<'_, SimulateFeature>, plan_id: SimulationPlanId, shared: bool) {
    if let Some(cell) = cx.state.variables.open.take() {
        let _ = close_cell(cx, plan_id, cell);
    }
    if cx
        .state
        .variables
        .adding
        .as_ref()
        .is_some_and(|adding| adding.shared != shared)
    {
        let_new_row_go(cx);
    }
    let page = &mut cx.state.variables;
    let adding = page.adding.get_or_insert_with(|| NewRow {
        shared,
        ..NewRow::default()
    });
    let col = if adding.name.is_empty()
        || page
            .refused
            .as_ref()
            .is_some_and(|refused| refused.row == Row::New && refused.col == Col::Name)
    {
        Col::Name
    } else {
        Col::Value
    };
    let text = match page
        .refused
        .as_ref()
        .filter(|refused| refused.row == Row::New && refused.col == col)
    {
        Some(refused) => refused.text.clone(),
        None if col == Col::Name => adding.name.clone(),
        None => adding.value.clone(),
    };
    page.open = Some(OpenCell {
        row: Row::New,
        col,
        text,
        focus: true,
    });
    page.reveal = true;
    page.view.revision += 1;
    page.place_new_row();
    cx.state.selected_design_variable = None;
}

/// Let go of an open, refused or half-typed cell whose variable has gone,
/// by an undo, an import or another page.
fn forget_what_is_gone(cx: &mut Cx<'_, SimulateFeature>) {
    let page = &mut cx.state.variables;
    let view = &page.view;
    let adding = page.adding.is_some();
    if page
        .open
        .as_ref()
        .is_some_and(|open| view.index(open.row, adding).is_none())
    {
        page.open = None;
    }
    if page
        .refused
        .as_ref()
        .is_some_and(|refused| view.index(refused.row, adding).is_none())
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
    let adding = page.adding.is_some();
    if page
        .menu
        .as_ref()
        .is_some_and(|(row, _)| page.view.index(*row, adding).is_none())
    {
        page.menu = None;
    }
}

/// What the reader did in the table, applied once it has been drawn.
enum Act {
    Select(Option<String>),
    Commit(OpenCell),
    Cancel(OpenCell),
    Open(Row, Col),
    Tunable(Vec<DesignVariableId>, bool),
    Delete(Vec<Row>),
    Menu(Row, egui::Pos2),
    Paste(String),
}

fn table(ui: &mut Ui, cx: &mut Cx<'_, SimulateFeature>, plan_id: SimulationPlanId) {
    let selected_name = cx.state.selected_design_variable.clone();
    let VariablesPage {
        table,
        open,
        refused,
        half_range,
        adding,
        reveal,
        view,
        copy_asked,
        ..
    } = &mut cx.state.variables;
    let count = view.rows.len() + usize::from(adding.is_some());

    // The table selects the variable every surface has selected, and the new
    // row while nothing else is.
    let wanted = match selected_name.as_deref() {
        Some(name) => view.row_named(name),
        None => view.index(Row::New, adding.is_some()),
    };
    match wanted {
        Some(row) if table.selected_row() != Some(row) => {
            table.select(row, view.key_at(row));
        }
        None => table.selection = None,
        Some(_) => {}
    }

    let held = (refused.as_ref(), half_range.as_ref());
    let new_row = adding.as_ref();
    let measured = *view.widths.get_or_insert_with(|| measure(ui, &view.rows));
    let held_rows = [
        held.0.map(|refused| refused.row),
        held.1.map(|half| Row::Stored(half.id)),
        new_row.map(|_| Row::New),
    ]
    .into_iter()
    .flatten()
    .filter_map(|row| view.index(row, new_row.is_some()))
    .map(|index| shown_cells(view, index, new_row, held))
    .collect::<Vec<_>>();
    let widths = widened(ui, measured, &held_rows, open.as_ref());
    let columns = columns(&widths);
    let open_at = open
        .as_ref()
        .and_then(|cell| Some((view.index(cell.row, adding.is_some())?, cell.col)));
    let editor = match (open.as_mut(), open_at) {
        (Some(cell), Some((row, col))) => Some(CellEditor {
            row,
            column: col.index(),
            text: &mut cell.text,
            focus: std::mem::take(&mut cell.focus),
        }),
        _ => None,
    };
    // The new row of a shared variable stands among the rows, so the keys
    // are put in the order drawn.
    let moved_keys;
    let keys = if view.new_row.is_some_and(|new| new < view.rows.len()) {
        moved_keys = (0..count)
            .filter_map(|index| view.key_at(index))
            .collect::<Vec<_>>();
        moved_keys.as_slice()
    } else {
        &view.keys[..count]
    };
    let groups = view.groups(adding.as_ref());
    let response = DataTable::new(TABLE_ID, &columns, count)
        .state(table)
        .keys(keys)
        .groups(&groups)
        .standard_rows()
        .cell_selection()
        .multi_select()
        .max_height(ui.available_height())
        .revision(view.revision)
        .reveal_selection(std::mem::take(reveal))
        .copy_selection(std::mem::take(copy_asked))
        .editing(editor)
        .show(ui, |index| shown_cells(view, index, new_row, held));

    let rows = |index: usize| (index < count).then(|| view.row_at(index));
    let mut acts = Vec::new();
    if response.selection_changed {
        acts.push(Act::Select(
            table
                .selected_row()
                .and_then(|row| view.name_at(row))
                .map(str::to_owned),
        ));
    }
    match response.edited {
        Some(EditOutcome::Commit | EditOutcome::Left) => acts.extend(open.take().map(Act::Commit)),
        Some(EditOutcome::Cancel) => acts.extend(open.take().map(Act::Cancel)),
        None => {}
    }
    if let Some((index, column)) = response.edit
        && let (Some(row), Some(col)) = (rows(index), Col::at(column))
    {
        acts.push(Act::Open(row, col));
    }
    if let Some((row, on)) = response.checked {
        acts.push(Act::Tunable(together(table, view, row), on));
    }
    let selected = table
        .selected_rows()
        .into_iter()
        .filter_map(rows)
        .collect::<Vec<_>>();
    if response.delete && open.is_none() && !selected.is_empty() {
        acts.push(Act::Delete(selected));
    }
    if let Some(request) = response.context_menu
        && let Some(row) = rows(request.cell.row).filter(|row| *row != Row::New)
    {
        acts.push(Act::Menu(row, request.position));
    }
    // A paste goes to an open cell's own field; else to the table.
    let owner = table.paste_owner(TABLE_ID);
    if open.is_none()
        && let Some(text) = paste::take(ui.ctx(), owner, page_kit::paste_is_the_pages(ui))
    {
        acts.push(Act::Paste(text));
    }
    if page_kit::paste_menu_below(ui, TABLE_ID, None) {
        paste::request(ui.ctx(), owner);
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
            Act::Open(row, col) if cx.state.variables.open.is_none() => open_cell(cx, row, col),
            Act::Open(..) => {}
            Act::Tunable(ids, on) => set_tunable(cx, plan_id, &ids, on),
            Act::Delete(rows) => {
                if rows.contains(&Row::New) {
                    let_new_row_go(cx);
                }
                let ids = rows
                    .into_iter()
                    .filter_map(|row| match row {
                        Row::Stored(id) => Some(id),
                        Row::Awaiting(_) | Row::New => None,
                    })
                    .collect::<Vec<_>>();
                delete(cx, plan_id, &ids);
            }
            Act::Paste(text) => paste_rows(cx, plan_id, &text),
            Act::Menu(row, position) => {
                cx.state.variables.menu = Some((row, position));
                ui.ctx().request_repaint();
            }
        }
    }
}

/// The table's columns at `widths`: each as wide as its widest words but the
/// description, which takes what they leave. No head holds a box: the
/// selected rows' marks change together, by Space or the row menu.
fn columns(widths: &[f32; COLUMNS]) -> Vec<Column> {
    Col::ALL
        .into_iter()
        .map(|col| {
            let width = widths[col.index()];
            match col {
                Col::Description => Column::name(col.head(), width),
                Col::Mark | Col::Name | Col::Value | Col::Tunable => {
                    Column::words(col.head(), width)
                }
                Col::Resolved | Col::Uses | Col::Min | Col::Max => {
                    Column::number(col.head(), width)
                }
            }
        })
        .collect()
}

/// The variables an act on row `row` reaches: every selected row's when
/// `row` is one of them, else that row's alone.
fn together(table: &TableState, view: &View, row: usize) -> Vec<DesignVariableId> {
    let rows = if table.is_selected(row) {
        table.selected_rows()
    } else {
        vec![row]
    };
    rows.into_iter()
        .filter_map(|row| match view.row_at(row) {
            Row::Stored(id) => Some(id),
            Row::Awaiting(_) | Row::New => None,
        })
        .collect()
}

/// Each column's least width: what shows every row's words whole, the reason
/// a row does not resolve included, and the description its head.
fn measure(ui: &Ui, rows: &[Vec<Cell>]) -> [f32; COLUMNS] {
    let mut widths = [0.0; COLUMNS];
    for col in Col::ALL {
        let cells = rows.iter().filter_map(|cells| cells.get(col.index()));
        widths[col.index()] = match col {
            Col::Mark => MARK_COLUMN_W,
            Col::Description => fitted_standard_width(ui, col.head(), std::iter::empty()),
            _ => fitted_standard_width(ui, col.head(), cells),
        };
    }
    widths
}

/// `measured` widened to what the page holds over the stored rows, the
/// new row and a refused or half-typed cell among them, and to the words
/// typed in the open cell, so each shows whole as it is typed.
fn widened(
    ui: &Ui,
    mut widths: [f32; COLUMNS],
    held: &[Vec<Cell>],
    open: Option<&OpenCell>,
) -> [f32; COLUMNS] {
    let typed = open.map(|cell| {
        let mut cells = vec![Cell::empty(); Col::ALL.len()];
        cells[cell.col.index()] = if cell.col == Col::Value {
            Cell::code(cell.text.clone())
        } else {
            Cell::text(cell.text.clone())
        };
        cells
    });
    for cells in held.iter().chain(&typed) {
        for col in [Col::Name, Col::Value, Col::Min, Col::Max] {
            if let Some(cell) = cells.get(col.index()) {
                let width = fitted_standard_width(ui, col.head(), [cell]);
                widths[col.index()] = widths[col.index()].max(width);
            }
        }
    }
    widths
}

/// The cells drawn at `index`: the stored row's, or the new row's after
/// them, with what the page holds over them.
fn shown_cells(
    view: &View,
    index: usize,
    new_row: Option<&NewRow>,
    (refused, half_range): (Option<&RefusedCell>, Option<&HalfRange>),
) -> Vec<Cell> {
    let mut cells = match (view.row_at(index), new_row) {
        (Row::New, Some(adding)) => new_row_cells(adding),
        (Row::New, None) => Vec::new(),
        _ => view.rows.get(view.made(index)).cloned().unwrap_or_default(),
    };
    overlay(&mut cells, view.row_at(index), refused, half_range);
    cells
}

/// What the page holds over the stored words: a refused cell's text behind
/// the failure mark, and an end of a range waiting for the other.
fn overlay(
    cells: &mut [Cell],
    row: Row,
    refused: Option<&RefusedCell>,
    half_range: Option<&HalfRange>,
) {
    if let Some(half) = half_range.filter(|half| row == Row::Stored(half.id))
        && let Some(cell) = cells.get_mut(half.col.index())
    {
        *cell = Cell::runs(vec![TextRun::Value(half.text.clone())]).editable();
    }
    if let Some(refused) = refused.filter(|refused| refused.row == row)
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

/// Open `col` of `row` for entry, seeded with what it holds: the refused text
/// when the plan refused the last entry there.
fn open_cell(cx: &mut Cx<'_, SimulateFeature>, row: Row, col: Col) {
    let page = &cx.state.variables;
    let refused = page
        .refused
        .as_ref()
        .filter(|refused| refused.row == row && refused.col == col)
        .map(|refused| refused.text.clone());
    let id = match row {
        Row::Stored(id) => id,
        Row::Awaiting(_) => {
            if col == Col::Value {
                cx.state.variables.open = Some(OpenCell {
                    row,
                    col,
                    text: refused.unwrap_or_default(),
                    focus: true,
                });
            }
            return;
        }
        Row::New => {
            let Some(adding) = page.adding.as_ref() else {
                return;
            };
            let text = match col {
                Col::Name => refused.unwrap_or_else(|| adding.name.clone()),
                Col::Value => refused.unwrap_or_else(|| adding.value.clone()),
                _ => return,
            };
            cx.state.variables.open = Some(OpenCell {
                row,
                col,
                text,
                focus: true,
            });
            return;
        }
    };
    let Some(stored) = variable(cx.model, id) else {
        return;
    };
    let text = if let Some(refused) = refused {
        refused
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
            Col::Mark | Col::Resolved | Col::Uses | Col::Tunable => return,
        }
    };
    cx.state.variables.open = Some(OpenCell {
        row,
        col,
        text,
        focus: true,
    });
}

/// Escape: the cell keeps what it held, and a refusal or a half-typed range
/// there is let go with it. On the new row, the row goes.
fn cancel_cell(cx: &mut Cx<'_, SimulateFeature>, cell: &OpenCell) {
    if cell.row == Row::New {
        let_new_row_go(cx);
        return;
    }
    let page = &mut cx.state.variables;
    if page
        .refused
        .as_ref()
        .is_some_and(|refused| refused.row == cell.row && refused.col == cell.col)
    {
        page.refused = None;
        page.view.revision += 1;
    }
    if page
        .half_range
        .as_ref()
        .is_some_and(|half| cell.row == Row::Stored(half.id))
    {
        page.half_range = None;
        page.view.revision += 1;
    }
}

/// Take the new row away, with anything open or refused on it.
fn let_new_row_go(cx: &mut Cx<'_, SimulateFeature>) {
    let page = &mut cx.state.variables;
    page.adding = None;
    if page.open.as_ref().is_some_and(|open| open.row == Row::New) {
        page.open = None;
    }
    if page
        .refused
        .as_ref()
        .is_some_and(|refused| refused.row == Row::New)
    {
        page.refused = None;
    }
    page.view.revision += 1;
    page.place_new_row();
}

/// Apply what was typed into `cell`. A refusal keeps the text on the cell,
/// behind the failure mark, and says why there.
fn close_cell(
    cx: &mut Cx<'_, SimulateFeature>,
    plan_id: SimulationPlanId,
    cell: OpenCell,
) -> Result<(), String> {
    let read = match cell.col {
        Col::Value | Col::Min | Col::Max => {
            let label = match cell.row {
                Row::Stored(id) => variable(cx.model, id).map(|variable| variable.quantity),
                Row::Awaiting(_) | Row::New => None,
            };
            let label = label.unwrap_or(DesignVariableQuantity::Dimensionless);
            TypedValue::read(cx, label, &cell.text)
        }
        _ => Ok(TypedValue::words(&cell.text)),
    };
    let applied = read.and_then(|typed| match cell.row {
        Row::Stored(id) => apply_cell(cx, plan_id, id, cell.col, &typed),
        Row::Awaiting(at) => apply_awaiting(cx, plan_id, at, &typed),
        Row::New => apply_new(cx, plan_id, cell.col, &typed),
    });
    match applied {
        Ok(()) => {
            let page = &mut cx.state.variables;
            if page
                .refused
                .as_ref()
                .is_some_and(|refused| refused.row == cell.row && refused.col == cell.col)
            {
                page.refused = None;
                page.view.revision += 1;
            }
            Ok(())
        }
        Err(reason) => {
            let page = &mut cx.state.variables;
            page.refused = Some(RefusedCell {
                row: cell.row,
                col: cell.col,
                text: cell.text,
                reason: reason.clone(),
            });
            page.view.revision += 1;
            Err(reason)
        }
    }
}

/// Apply `text` to `col` of the new row. A name that reads opens the value;
/// a value that reads makes the row a variable, as one step of Undo.
fn apply_new(
    cx: &mut Cx<'_, SimulateFeature>,
    plan_id: SimulationPlanId,
    col: Col,
    typed: &TypedValue,
) -> Result<(), String> {
    let text = typed.text.trim().to_owned();
    let Some(mut adding) = cx.state.variables.adding.clone() else {
        return Ok(());
    };
    match col {
        Col::Name => {
            if text.is_empty() && adding.value.is_empty() {
                // Nothing was typed: the row was never wanted.
                let_new_row_go(cx);
                return Ok(());
            }
            validate_parameter_name(&text).map_err(|reason| sentence(&reason))?;
            // A shared variable is named once among the shared; a test's own
            // may take a shared name, and its value then wins in the test.
            let (held, taken) = if adding.shared {
                (
                    cx.model.sim_setup.shared_variables.as_slice(),
                    "another shared variable",
                )
            } else {
                (variables(cx.model, plan_id), "another variable")
            };
            if held
                .iter()
                .any(|variable| variable.name.eq_ignore_ascii_case(&text))
            {
                return Err(format!("{text} is taken by {taken}."));
            }
            adding.name = text;
        }
        Col::Value => {
            adding.value = text;
            adding.quantity = typed.quantity;
        }
        _ => return Ok(()),
    }
    let page = &mut cx.state.variables;
    page.adding = Some(adding.clone());
    page.view.revision += 1;
    let missing = if adding.name.is_empty() {
        Some(Col::Name)
    } else if adding.value.is_empty() {
        Some(Col::Value)
    } else {
        None
    };
    match missing {
        // The value is the one cell left: it opens, and an empty value
        // committed is refused there.
        Some(Col::Value) if col == Col::Value => Err(format!("{} needs a value.", adding.name)),
        Some(next) => {
            page.open = Some(OpenCell {
                row: Row::New,
                col: next,
                text: String::new(),
                focus: true,
            });
            Ok(())
        }
        None => add_new(cx, plan_id, adding),
    }
}

/// Make the new row a variable, as one step of Undo, and select it. A value
/// written with a unit labels it with that unit's quantity.
fn add_new(
    cx: &mut Cx<'_, SimulateFeature>,
    plan_id: SimulationPlanId,
    adding: NewRow,
) -> Result<(), String> {
    let NewRow {
        name,
        value,
        quantity,
        shared,
    } = adding;
    let quantity = quantity.unwrap_or(DesignVariableQuantity::Dimensionless);
    let variable = DesignVariable::new(name.clone(), value, quantity, "", None, false)
        .map_err(|reason| sentence(&reason))?;
    if shared {
        let description = format!("adding the shared variable {name}");
        commit_shared(cx, plan_id, &description, move |list, _| {
            list.push(variable);
            Ok(())
        })?;
    } else {
        let detail = format!("Created design variable {name}.");
        commit(cx, plan_id, &detail, move |workspace, plan_id| {
            workspace.content.add_design_variable(plan_id, variable)
        })?;
    }
    let_new_row_go(cx);
    cx.state.selected_design_variable = Some(name);
    cx.state.variables.reveal = true;
    Ok(())
}

/// Select the variable `name`, as every surface selects it, and scroll its
/// row into view when the page is next drawn.
pub(crate) fn reveal(cx: &mut Cx<'_, SimulateFeature>, name: String) {
    cx.state.selected_design_variable = Some(name);
    cx.state.variables.reveal = true;
}

/// Open the Variables page with a new variable begun, as its Add variable
/// begins one: the Setup tab's Add variable.
pub(crate) fn add_on_the_page(cx: &mut Cx<'_, SimulateFeature>) {
    use crate::workbench::simulate::commands::SimulateCommand;
    // Held until the page draws: opening it lets go of a row held open.
    cx.state.variables.pressed.add = true;
    cx.execute(SimulateCommand::Page(SimulationPage::Variables).key());
}

/// Give the design's name at `at` among those no variable defines the value
/// `text`, which makes it a variable as one step of Undo, and select it.
/// Nothing typed leaves it waiting.
fn apply_awaiting(
    cx: &mut Cx<'_, SimulateFeature>,
    plan_id: SimulationPlanId,
    at: usize,
    typed: &TypedValue,
) -> Result<(), String> {
    let text = typed.text.trim();
    let Some(name) = cx.state.variables.view.awaiting.get(at).cloned() else {
        return Ok(());
    };
    if text.is_empty() {
        return Ok(());
    }
    let quantity = typed
        .quantity
        .unwrap_or(DesignVariableQuantity::Dimensionless);
    let variable = DesignVariable::new(name.clone(), text, quantity, "", None, false)
        .map_err(|reason| sentence(&reason))?;
    let detail = format!("Created design variable {name}.");
    commit(cx, plan_id, &detail, move |workspace, plan_id| {
        workspace.content.add_design_variable(plan_id, variable)
    })?;
    cx.state.selected_design_variable = Some(name);
    cx.state.variables.reveal = true;
    Ok(())
}

/// Apply `text` to `col` of the variable `id`, as one step of Undo.
fn apply_cell(
    cx: &mut Cx<'_, SimulateFeature>,
    plan_id: SimulationPlanId,
    id: DesignVariableId,
    col: Col,
    typed: &TypedValue,
) -> Result<(), String> {
    let Some(stored) = variable(cx.model, id).cloned() else {
        return Err("The variable is no longer in this test.".to_owned());
    };
    let quantity = typed.quantity;
    let text = typed.text.trim().to_owned();
    match col {
        Col::Name => {
            if text == stored.name {
                return Ok(());
            }
            rename(cx, plan_id, &stored, text)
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
                if let Some(quantity) = quantity {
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
        Col::Mark | Col::Resolved | Col::Uses | Col::Tunable => Ok(()),
    }
}

/// Set variable `id`'s value to `text` as its typed Value cell does, from
/// Design's Setup page: what the page takes it takes, and what it refuses
/// it refuses with the page's reason. One step of Undo.
pub(crate) fn set_value(
    cx: &mut Cx<'_, SimulateFeature>,
    id: DesignVariableId,
    text: &str,
) -> Result<(), String> {
    let plan_id = plan_id(cx.model).ok_or_else(|| "The test has no setup.".to_owned())?;
    let label = variable(cx.model, id).map_or(DesignVariableQuantity::Dimensionless, |variable| {
        variable.quantity
    });
    let typed = TypedValue::read(cx, label, text)?;
    apply_cell(cx, plan_id, id, Col::Value, &typed)
}

/// Delete the variables `ids`, as the page's Delete does: one step of Undo.
pub(crate) fn delete_variables(cx: &mut Cx<'_, SimulateFeature>, ids: &[DesignVariableId]) {
    if let Some(plan_id) = plan_id(cx.model) {
        delete(cx, plan_id, ids);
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
                row: Row::Stored(id),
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

/// Call the variable `stored` `to`, with every place of the tests that reads
/// it, as one step of Undo.
fn rename(
    cx: &mut Cx<'_, SimulateFeature>,
    plan_id: SimulationPlanId,
    stored: &DesignVariable,
    to: String,
) -> Result<(), String> {
    let mut named = stored.clone();
    named.name.clone_from(&to);
    named.validate().map_err(|reason| sentence(&reason))?;
    if !is_shared(cx.model, stored.id) {
        judged(cx.model, plan_id, |workspace, plan_id| {
            workspace
                .content
                .replace_design_variable(plan_id, stored.id, named)
                .map(|_| ())
        })?;
    }
    let places = cx.model.rename_variable(plan_id, stored.id, &to)?;
    invalidate_preflight(cx);
    if cx.state.selected_design_variable.as_deref() == Some(stored.name.as_str()) {
        cx.state.selected_design_variable = Some(to.clone());
    }
    if places > 0 {
        cx.wb.prompt(format!(
            "Renamed {} to {to} in {}.",
            stored.name,
            rspice_ui_kit::accessibility::counted(
                places,
                "place that reads it",
                "places that read it"
            )
        ));
    }
    super::variable_on_drawings::offer(cx, &stored.name, &to);
    Ok(())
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
    let name = replacement.name.clone();
    apply(&mut replacement);
    if is_shared(cx.model, id) {
        let description = format!("editing the shared variable {name}");
        return commit_shared(cx, plan_id, &description, move |shared, _| {
            replacement.validate().map_err(|reason| sentence(&reason))?;
            if let Some(held) = shared.iter_mut().find(|held| held.id == id) {
                *held = replacement;
            }
            Ok(())
        });
    }
    commit(cx, plan_id, detail, move |workspace, plan_id| {
        workspace
            .content
            .replace_design_variable(plan_id, id, replacement)
            .map(|_| ())
    })
}

/// What the pages hold after `change`, made on a copy, or why the plan
/// refuses it in the page's words: the plan's own reason, and not the
/// configuration's record path.
fn judged(
    model: &Model,
    plan_id: SimulationPlanId,
    change: impl FnOnce(
        &mut ProjectWorkspace,
        SimulationPlanId,
    ) -> Result<(), SimulationConfigurationError>,
) -> Result<ProjectWorkspace, String> {
    let mut prepared = model.workspace.clone();
    change(&mut prepared, plan_id)
        .and_then(|()| prepared.content.validate_simulation_configuration())
        .map_err(|error| plain(&error))?;
    // A variable this test alone sets cannot be one a shared variable uses.
    let reach_in = |workspace: &ProjectWorkspace| {
        let own = workspace
            .content
            .plan_data(plan_id)
            .map_or(&[][..], |payload| payload.design_variables.as_slice());
        model.sim_setup.variables_of(own).reach()
    };
    if let (None, Some(reach)) = (reach_in(&model.workspace), reach_in(&prepared)) {
        return Err(reach.sentence(model.sim_setup.active_plan_name().as_str()));
    }
    Ok(prepared)
}

/// Apply `change` to the plan as one step of Undo, or say in the page's words
/// why the plan refused it.
pub(super) fn commit(
    cx: &mut Cx<'_, SimulateFeature>,
    plan_id: SimulationPlanId,
    detail: &str,
    change: impl FnOnce(
        &mut ProjectWorkspace,
        SimulationPlanId,
    ) -> Result<(), SimulationConfigurationError>,
) -> Result<(), String> {
    let prepared = judged(cx.model, plan_id, change)?;
    if commit_plan_change(
        cx,
        plan_id,
        SimulationPage::Variables,
        detail,
        move |workspace, _| {
            *workspace = prepared;
            Ok(())
        },
    ) {
        Ok(())
    } else {
        Err("The test's setup did not take the change.".to_owned())
    }
}

/// Set the tunable mark of the variables `ids` to `on`, as one step of Undo:
/// a box's click or Space, on one row or on every selected row, or the row
/// menu's Tunable.
fn set_tunable(
    cx: &mut Cx<'_, SimulateFeature>,
    plan_id: SimulationPlanId,
    ids: &[DesignVariableId],
    on: bool,
) {
    let changed = listed_variables(cx.model, plan_id)
        .into_iter()
        .filter(|variable| ids.contains(&variable.id) && variable.tunable != on)
        .map(|mut variable| {
            variable.tunable = on;
            variable
        })
        .collect::<Vec<_>>();
    let detail = match (changed.as_slice(), on) {
        ([], _) => return,
        ([one], true) => format!("Marked {} tunable.", one.name),
        ([one], false) => format!("Cleared the tunable mark of {}.", one.name),
        (several, true) => format!("Marked {} variables tunable.", several.len()),
        (several, false) => format!("Cleared the tunable mark of {} variables.", several.len()),
    };
    if changed
        .iter()
        .any(|variable| is_shared(cx.model, variable.id))
    {
        let description = match (changed.as_slice(), on) {
            ([one], true) => format!("marking {} tunable", one.name),
            ([one], false) => format!("clearing the tunable mark of {}", one.name),
            (several, true) => format!("marking {} variables tunable", several.len()),
            (several, false) => format!("clearing the tunable mark of {} variables", several.len()),
        };
        if let Err(reason) = commit_shared(cx, plan_id, &description, move |shared, own| {
            for variable in changed {
                if let Some(held) = shared
                    .iter_mut()
                    .chain(own.iter_mut())
                    .find(|held| held.id == variable.id)
                {
                    *held = variable;
                }
            }
            Ok(())
        }) {
            record_plan_refusal(cx, reason);
        }
        return;
    }
    if let Err(reason) = commit(cx, plan_id, &detail, move |workspace, plan_id| {
        changed.into_iter().try_for_each(|variable| {
            workspace
                .content
                .replace_design_variable(plan_id, variable.id, variable)
                .map(|_| ())
        })
    }) {
        record_plan_refusal(cx, reason);
    }
}

/// Delete the variables `ids`, as one step of Undo; the row after the last
/// of them, or before the first at the end, takes the selection.
fn delete(cx: &mut Cx<'_, SimulateFeature>, plan_id: SimulationPlanId, ids: &[DesignVariableId]) {
    let list = listed_variables(cx.model, plan_id);
    let gone = |variable: &&DesignVariable| ids.contains(&variable.id);
    let names = list
        .iter()
        .filter(gone)
        .map(|variable| variable.name.clone())
        .collect::<Vec<_>>();
    let (Some(first), Some(last)) = (
        list.iter().position(|variable| gone(&variable)),
        list.iter().rposition(|variable| gone(&variable)),
    ) else {
        return;
    };
    let next = list[last + 1..]
        .iter()
        .find(|variable| !gone(variable))
        .or_else(|| list[..first].iter().rev().find(|variable| !gone(variable)))
        .map(|variable| variable.name.clone());
    let listed = names.join(", ");
    let detail = match names.len() {
        1 => format!("Removed design variable {listed}."),
        count => named_or_counted(
            format!("Removed design variables {listed}."),
            format!("Removed {count} design variables."),
        ),
    };
    let ids = ids.to_vec();
    let outcome = if ids.iter().any(|id| is_shared(cx.model, *id)) {
        commit_shared(
            cx,
            plan_id,
            &format!("deleting {listed}"),
            move |shared, own| {
                shared.retain(|variable| !ids.contains(&variable.id));
                own.retain(|variable| !ids.contains(&variable.id));
                Ok(())
            },
        )
    } else {
        commit(cx, plan_id, &detail, move |workspace, plan_id| {
            ids.iter().try_for_each(|id| {
                workspace
                    .content
                    .remove_design_variable(plan_id, *id)
                    .map(|_| ())
            })
        })
    };
    match outcome {
        Ok(()) => {
            if cx
                .state
                .selected_design_variable
                .as_ref()
                .is_some_and(|selected| names.contains(selected))
            {
                cx.state.selected_design_variable = next;
            }
        }
        Err(reason) => {
            let verb = if names.len() == 1 { "was" } else { "were" };
            record_plan_refusal(cx, format!("{listed} {verb} not deleted: {reason}"));
        }
    }
}

/// Copy the variable `id` under the first free name, as one step of Undo,
/// and select the copy.
fn duplicate(cx: &mut Cx<'_, SimulateFeature>, plan_id: SimulationPlanId, id: DesignVariableId) {
    let list = listed_variables(cx.model, plan_id);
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
    if is_shared(cx.model, id) {
        let Some(source) = variable(cx.model, id).cloned() else {
            return;
        };
        let named = copy.clone();
        let description = format!("duplicating {name} as {copy}");
        match commit_shared(cx, plan_id, &description, move |shared, _| {
            shared.push(
                DesignVariable::new(
                    named,
                    source.expression,
                    source.quantity,
                    source.description,
                    source.allowed_range,
                    source.tunable,
                )
                .map_err(|reason| sentence(&reason))?,
            );
            Ok(())
        }) {
            Ok(()) => cx.state.selected_design_variable = Some(copy),
            Err(reason) => record_plan_refusal(cx, format!("{name} was not duplicated: {reason}")),
        }
        return;
    }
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

/// Put the variable `id` on an axis of Corners & sweeps and open that page
/// on the axis. A variable an axis already sweeps opens that axis.
/// Why the variable `id` of the test `plan_id` cannot be swept: its value
/// does not resolve to a number to sweep from. Nothing where it can, and
/// nothing where a row sweeps it already, which Sweep opens.
fn sweep_refusal(model: &Model, plan_id: SimulationPlanId, id: DesignVariableId) -> Option<String> {
    let list = listed_variables(model, plan_id);
    let variable = list.iter().find(|variable| variable.id == id)?;
    if sweeping_row(model, &variable.name).is_some()
        || read_number(&variable.expression, variable.quantity).is_ok()
    {
        return None;
    }
    let effective = model.variables_of_test(plan_id);
    let reason = match effective
        .named(&variable.name)
        .and_then(|(at, _)| effective.resolve().value(at).cloned())
    {
        Some(Ok(_)) => return None,
        Some(Err(why)) => unresolved_text(&why, variable.quantity, significant_digits(model)),
        None => "it has no value to sweep from".to_owned(),
    };
    Some(format!("{} cannot be swept: {reason}", variable.name))
}

/// The row of Corners & sweeps that sweeps the variable `name`, if one does.
fn sweeping_row(model: &Model, name: &str) -> Option<String> {
    model
        .sim_setup
        .run_set
        .dimensions
        .iter()
        .find(|dimension| {
            matches!(&dimension.target, AxisTarget::Variable { name: Some(swept) }
                if swept.eq_ignore_ascii_case(name))
        })
        .map(|dimension| dimension.id.clone())
}

fn sweep_variable(
    cx: &mut Cx<'_, SimulateFeature>,
    plan_id: SimulationPlanId,
    id: DesignVariableId,
) {
    let list = listed_variables(cx.model, plan_id);
    let Some(index) = list.iter().position(|variable| variable.id == id) else {
        return;
    };
    let variable = list[index].clone();
    let effective = cx.model.variables_of_test(plan_id);
    let resolved = effective
        .named(&variable.name)
        .and_then(|(at, _)| effective.resolve().value(at).cloned());
    let axis = match sweeping_row(cx.model, &variable.name) {
        Some(axis) => axis,
        None => match add_axis(cx, &variable, resolved) {
            Ok(axis) => axis,
            Err(reason) => {
                record_plan_refusal(cx, format!("{} was not swept: {reason}", variable.name));
                return;
            }
        },
    };
    cx.state.simulation_page = SimulationPage::RunSet;
    cx.state.selected_run_set_dimension = Some(axis);
}

/// Add an axis that sweeps `variable` from its value, as one step of Undo,
/// through the run set's own actions. The id of the new axis, or why the run
/// set refused it.
fn add_axis(
    cx: &mut Cx<'_, SimulateFeature>,
    variable: &DesignVariable,
    resolved: Option<Result<f64, Unresolved>>,
) -> Result<String, String> {
    // The value the axis starts from: as typed when it is a number, what it
    // resolves to when it names other variables.
    let values = if read_number(&variable.expression, variable.quantity).is_ok() {
        variable.expression.clone()
    } else {
        match resolved {
            Some(Ok(value)) => format!("{value}"),
            Some(Err(why)) => {
                let digits = significant_digits(cx.model);
                return Err(unresolved_text(&why, variable.quantity, digits));
            }
            None => return Err("it has no value to sweep from".to_owned()),
        }
    };
    let step = cx
        .model
        .setup_snapshot(SetupParts::RUN_SET.and(SetupParts::ANALYSES));
    let before = cx.model.sim_setup.run_set.clone();
    let targets = super::page_runset::run_set_targets(cx.model);
    let mut space = before.clone();
    let dispatch = |space: &mut RunSetState, action: RunSetAction| -> Result<(), String> {
        let transaction = dispatch_for_plan(space, action, &targets);
        if transaction.was_adopted() {
            Ok(())
        } else {
            Err(transaction.refusal.map_or_else(
                || "The corners and sweeps were not changed.".to_owned(),
                |refusal| refusal.message,
            ))
        }
    };
    dispatch(
        &mut space,
        RunSetAction::AddDimension(RunSetDimensionKind::Parameter),
    )?;
    let axis = space
        .dimensions
        .last()
        .map(|dimension| dimension.id.clone())
        .ok_or_else(|| "no row was added to Corners & sweeps".to_owned())?;
    for action in [
        RunSetAction::SetTarget {
            id: axis.clone(),
            text: variable.name.clone(),
        },
        RunSetAction::SetValues {
            id: axis.clone(),
            text: values,
        },
        RunSetAction::Rename {
            id: axis.clone(),
            name: variable.name.clone(),
        },
    ] {
        dispatch(&mut space, action)?;
    }

    // As the run set page commits its own edits: the point selections the
    // new space re-scopes move with it, or nothing does.
    cx.model.sim_setup.run_set = space;
    let prunes = match super::participation::reconcile_selections(cx.model, &before) {
        Ok(prunes) => prunes,
        Err(reason) => {
            cx.model.sim_setup.run_set = before;
            return Err(reason);
        }
    };
    for prune in prunes {
        let _ = super::participation::commit_run_at(cx, prune.id, prune.kept);
    }
    let line = format!("Swept design variable {}.", variable.name);
    match cx
        .model
        .sim_setup
        .commit_active_plan_configuration_change(line)
    {
        Ok(receipt) => {
            cx.model
                .record_setup_change(SimulationPage::RunSet.label(), step);
            invalidate_preflight(cx);
            cx.model.record_plan_receipt(receipt.status_line());
            Ok(axis)
        }
        Err(error) => {
            cx.model.sim_setup.run_set = before;
            Err(error.to_string())
        }
    }
}

/// The row's menu, while it is up: a variable's, or a waiting name's, which
/// has only what reads the design.
fn row_menu(ui: &Ui, cx: &mut Cx<'_, SimulateFeature>, plan_id: SimulationPlanId) {
    let Some((row, position)) = cx.state.variables.menu else {
        return;
    };
    #[derive(Clone, Copy)]
    enum Choice {
        Sweep,
        Tunable(bool),
        Find,
        Copy,
        Paste,
        Duplicate,
        Share,
        Keep,
        Delete,
    }
    let page = &cx.state.variables;
    let Some(name) = page
        .view
        .index(row, page.adding.is_some())
        .and_then(|index| page.view.name_at(index))
        .map(str::to_owned)
    else {
        cx.state.variables.menu = None;
        return;
    };
    let used = page
        .view
        .uses
        .design
        .as_deref()
        .is_some_and(|uses| !uses.places(&name).is_empty());
    let stored = match row {
        Row::Stored(id) => Some(id),
        Row::Awaiting(_) | Row::New => None,
    };
    let reached = stored.map_or_else(Vec::new, |id| {
        page.view
            .row_of(id)
            .map_or_else(|| vec![id], |row| together(&page.table, &page.view, row))
    });
    let tunable = reached
        .iter()
        .filter(|id| variable(cx.model, **id).is_some_and(|variable| variable.tunable))
        .count();
    let shared = stored.is_some_and(|id| is_shared(cx.model, id));
    let menu_id = egui::Id::new((TABLE_ID, "menu"));
    // Whether the row may move into or out of the shared list, tried once
    // on a copy as the menu opens.
    let moving = menu_id.with("moving").with(stored);
    let move_refusal = stored.and_then(|id| {
        ui.data(|data| data.get_temp::<Option<String>>(moving))
            .unwrap_or_else(|| {
                let refusal = if shared {
                    cx.model.keep_variable_refusal(plan_id, id)
                } else {
                    cx.model.share_variable_refusal(plan_id, id)
                };
                ui.data_mut(|data| data.insert_temp(moving, refusal.clone()));
                refusal
            })
    });
    let mut open = true;
    let mut chosen = None;
    crate::ui::widgets::menu_popup_at(
        menu_id,
        ui.ctx().clone(),
        egui::PopupAnchor::Position(position),
        egui::LayerId::new(egui::Order::Foreground, menu_id),
    )
    // A menu, not a stack of buttons: one column of full-width rows in the
    // menu style, shortcuts at the right.
    .layout(egui::Layout::top_down_justified(egui::Align::Min))
    .open_bool(&mut open)
    .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
    .show(|ui| {
        // Each item on one line: the menu is as wide as its widest item.
        ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);
        if let Some(id) = stored {
            let refusal = sweep_refusal(cx.model, plan_id, id);
            let sweep = ui.add_enabled(
                refusal.is_none(),
                egui::Button::new(format!("Sweep {name}\u{2026}")),
            );
            if let Some(refusal) = refusal {
                sweep.menu_row_reason(refusal);
            } else if sweep.clicked() {
                chosen = Some(Choice::Sweep);
            }
            ui.separator();
            let mut on = tunable == reached.len();
            let mixed = tunable > 0 && !on;
            if ui
                .add(egui::Checkbox::new(&mut on, "Tunable").indeterminate(mixed))
                .clicked()
            {
                chosen = Some(Choice::Tunable(on));
            }
            ui.separator();
        }
        if used {
            let refusal = find_refusal(cx, &name);
            let find = ui.add_enabled(refusal.is_none(), egui::Button::new("Find in design"));
            if let Some(refusal) = refusal {
                find.menu_row_reason(refusal);
            } else if find.clicked() {
                chosen = Some(Choice::Find);
            }
            ui.separator();
        }
        if ui
            .add(egui::Button::new("Copy").shortcut_text("Ctrl+C"))
            .clicked()
        {
            chosen = Some(Choice::Copy);
        }
        if ui
            .add(egui::Button::new("Paste").shortcut_text("Ctrl+V"))
            .clicked()
        {
            chosen = Some(Choice::Paste);
        }
        if stored.is_some() {
            ui.separator();
            if ui.button("Duplicate").clicked() {
                chosen = Some(Choice::Duplicate);
            }
            let (label, hover, choice) = if shared {
                (
                    "Keep in this test only",
                    "Take it out of every other test and keep it in this one.",
                    Choice::Keep,
                )
            } else {
                (
                    "Share with every test",
                    "Make this value the one every test reads.",
                    Choice::Share,
                )
            };
            let row = ui.add_enabled(move_refusal.is_none(), egui::Button::new(label));
            match &move_refusal {
                Some(refusal) => {
                    row.menu_row_reason(refusal.as_str());
                }
                None => {
                    if row.on_hover_text(hover).clicked() {
                        chosen = Some(choice);
                    }
                }
            }
            ui.separator();
            if ui
                .add(egui::Button::new("Delete").shortcut_text("Del"))
                .clicked()
            {
                chosen = Some(Choice::Delete);
            }
        }
    });
    if !open || chosen.is_some() {
        cx.state.variables.menu = None;
        ui.data_mut(|data| data.remove::<Option<String>>(moving));
    }
    match (chosen, stored) {
        (Some(Choice::Sweep), Some(id)) => sweep_variable(cx, plan_id, id),
        (Some(Choice::Tunable(on)), Some(_)) => set_tunable(cx, plan_id, &reached, on),
        (Some(Choice::Find), _) => find_in_design(cx, &name),
        (Some(Choice::Copy), _) => copy_rows(cx, row, &name),
        (Some(Choice::Paste), _) => {
            paste::request(ui.ctx(), cx.state.variables.table.paste_owner(TABLE_ID));
        }
        (Some(Choice::Duplicate), Some(id)) => duplicate(cx, plan_id, id),
        (Some(Choice::Share), Some(id)) => {
            let shared = cx.model.share_variable(plan_id, id);
            settle_move(cx, shared);
        }
        (Some(Choice::Keep), Some(id)) => {
            let kept = cx.model.keep_variable_in_test(plan_id, id);
            settle_move(cx, kept);
        }
        (Some(Choice::Delete), Some(_)) => delete(cx, plan_id, &reached),
        _ => {}
    }
}

/// After the row menu moved a variable into or out of the shared list: the
/// check is out of date, or the refusal is said.
fn settle_move(cx: &mut Cx<'_, SimulateFeature>, moved: Result<(), String>) {
    match moved {
        Ok(()) => invalidate_preflight(cx),
        Err(reason) => record_plan_refusal(cx, reason),
    }
}

/// The row menu's Copy on `row`: the selected rows when it is one of them,
/// else `row` alone, selected; the table copies them the next frame.
fn copy_rows(cx: &mut Cx<'_, SimulateFeature>, row: Row, name: &str) {
    let page = &mut cx.state.variables;
    let Some(index) = page.view.index(row, page.adding.is_some()) else {
        return;
    };
    if !page.table.is_selected(index) {
        page.table.select(index, page.view.key_at(index));
        cx.state.selected_design_variable = Some(name.to_owned());
    }
    cx.state.variables.copy_asked = true;
}

/// One row of pasted text: what each column the paste names holds.
#[derive(Debug, Default)]
struct PastedRow {
    name: String,
    value: String,
    minimum: String,
    maximum: String,
    tunable: bool,
    description: String,
}

/// The rows of `text`, tab-separated under a first line that names its
/// columns, as a copy of this table writes it (Name and Value at least; any
/// others the table has are read, and the rest ignored).
fn read_pasted(text: &str) -> Result<Vec<PastedRow>, String> {
    let mut lines = text.lines().filter(|line| !line.trim().is_empty());
    let heads = lines
        .next()
        .unwrap_or_default()
        .split('\t')
        .map(|head| head.trim().to_ascii_lowercase())
        .collect::<Vec<_>>();
    let at = |head: &str| heads.iter().position(|named| named == head);
    let (Some(name), Some(value)) = (at("name"), at("value")) else {
        return Err(
            "The text names no Name and Value columns. Copy rows from a \
             Variables table, or a sheet headed Name and Value."
                .to_owned(),
        );
    };
    let (minimum, maximum, tunable, description) =
        (at("min"), at("max"), at("tunable"), at("description"));
    Ok(lines
        .map(|line| {
            let fields = line.split('\t').map(str::trim).collect::<Vec<_>>();
            let field = |at: Option<usize>| {
                at.and_then(|at| fields.get(at))
                    .copied()
                    .unwrap_or_default()
                    .to_owned()
            };
            PastedRow {
                name: field(Some(name)),
                value: field(Some(value)),
                minimum: field(minimum),
                maximum: field(maximum),
                tunable: matches!(
                    field(tunable).to_ascii_lowercase().as_str(),
                    "yes" | "true" | "1" | "x" | "\u{2713}"
                ),
                description: field(description),
            }
        })
        .filter(|row| !row.name.is_empty())
        .collect())
}

/// Paste the rows of `text` into the test, as one step of Undo: a name the
/// test has takes the pasted value, and any other is added with what its row
/// gives. What was pasted, and what was not and why, is said on the status
/// bar.
fn paste_rows(cx: &mut Cx<'_, SimulateFeature>, plan_id: SimulationPlanId, text: &str) {
    enum Edit {
        Add(DesignVariable),
        Replace(DesignVariable),
    }
    let rows = match read_pasted(text) {
        Ok(rows) => rows,
        Err(why) => {
            cx.model.report_failure(VARIABLES_NOT_PASTED, why);
            return;
        }
    };
    let list = variables(cx.model, plan_id);
    let mut edits = Vec::new();
    let mut added = Vec::new();
    let mut changed = Vec::new();
    let mut refused = Vec::new();
    for row in rows {
        let name = row.name;
        if let Err(reason) = validate_parameter_name(&name) {
            refused.push(format!("{name} was not pasted: {}", sentence(&reason)));
            continue;
        }
        if row.value.is_empty() {
            refused.push(format!("{name} was not pasted: it has no value."));
            continue;
        }
        if added
            .iter()
            .chain(&changed)
            .any(|seen: &String| seen.eq_ignore_ascii_case(&name))
        {
            refused.push(format!("{name} was not pasted twice."));
            continue;
        }
        if let Some(stored) = list
            .iter()
            .find(|variable| variable.name.eq_ignore_ascii_case(&name))
        {
            let value = match TypedValue::read(cx, stored.quantity, &row.value) {
                Ok(value) => value,
                Err(reason) => {
                    refused.push(format!("{name} was not pasted: {reason}"));
                    continue;
                }
            };
            let mut variable = stored.clone();
            variable.quantity = value.quantity.unwrap_or(variable.quantity);
            variable.expression = value.text;
            changed.push(stored.name.clone());
            edits.push(Edit::Replace(variable));
            continue;
        }
        let read = |text: &str| {
            TypedValue::read(cx, DesignVariableQuantity::Dimensionless, text)
                .map_err(|reason| format!("{name} was not pasted: {reason}"))
        };
        let (value, minimum, maximum) =
            match (read(&row.value), read(&row.minimum), read(&row.maximum)) {
                (Ok(value), Ok(minimum), Ok(maximum)) => (value, minimum.text, maximum.text),
                (Err(reason), ..) | (_, Err(reason), _) | (.., Err(reason)) => {
                    refused.push(reason);
                    continue;
                }
            };
        let range = (!minimum.is_empty() && !maximum.is_empty())
            .then_some(DesignVariableRange { minimum, maximum });
        let quantity = value
            .quantity
            .unwrap_or(DesignVariableQuantity::Dimensionless);
        match DesignVariable::new(
            name.clone(),
            value.text,
            quantity,
            row.description,
            range,
            row.tunable,
        ) {
            Ok(variable) => {
                added.push(name);
                edits.push(Edit::Add(variable));
            }
            Err(reason) => refused.push(format!("{name} was not pasted: {}", sentence(&reason))),
        }
    }
    let mut said = Vec::new();
    if !added.is_empty() {
        said.push(format!("added {}", and_list(&added)));
    }
    if !changed.is_empty() {
        let verb = if changed.len() == 1 { "takes" } else { "take" };
        said.push(format!("{} {verb} the pasted value", and_list(&changed)));
    }
    // The clipboard's text is read only when it is pasted, so what it
    // refused is one notice: a failure where nothing landed, a warning
    // beside the rows that did.
    if said.is_empty() {
        if refused.is_empty() {
            cx.wb.prompt("Nothing was pasted.");
        } else {
            cx.model
                .report_failure(VARIABLES_NOT_PASTED, refused.join(" "));
        }
        return;
    }
    let count = added.len() + changed.len();
    let noun = if count == 1 { "variable" } else { "variables" };
    let detail = named_or_counted(
        format!("Pasted {count} {noun}: {}.", said.join("; ")),
        format!("Pasted {count} {noun}."),
    );
    if let Err(reason) = commit(cx, plan_id, &detail, move |workspace, plan_id| {
        edits.into_iter().try_for_each(|edit| match edit {
            Edit::Add(variable) => workspace.content.add_design_variable(plan_id, variable),
            Edit::Replace(variable) => workspace
                .content
                .replace_design_variable(plan_id, variable.id, variable)
                .map(|_| ()),
        })
    }) {
        cx.model.report_failure(VARIABLES_NOT_PASTED, reason);
        return;
    }
    cx.wb.prompt(detail);
    if !refused.is_empty() {
        cx.model
            .report_warning("Some variables not pasted", refused.join(" "));
    }
}

/// `named`, a change that names every variable it made, or `counted` where
/// those names make it longer than the test's log keeps.
fn named_or_counted(named: String, counted: String) -> String {
    let kept = rspice_simulation_contract::plan_model::PLAN_LINE_CHARACTERS;
    if named.chars().count() > kept {
        counted
    } else {
        named
    }
}

/// The title of the notice a paste that lands no variable raises.
const VARIABLES_NOT_PASTED: &str = "Variables not pasted";

/// `A`, `A and B`, `A, B and C`.
fn and_list(names: &[String]) -> String {
    match names {
        [] => String::new(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

/// Show the design with every part on the drawing on screen that reads
/// `name` selected and the first centred, through the one reveal every list
/// that names a part comes through. A part's id means that part only on the
/// drawing on screen, so a place inside another occurrence is named on the
/// status bar instead of selected.
/// Why Find in design has no part to select for the variable `name`: no
/// part reads it, or only a SPICE directive note does.
fn find_refusal(cx: &Cx<'_, SimulateFeature>, name: &str) -> Option<String> {
    let places = cx
        .state
        .variables
        .view
        .uses
        .design
        .as_deref()
        .map(|uses| uses.places(name))
        .unwrap_or_default();
    if places.is_empty() {
        Some(format!("No part of the design reads {name}."))
    } else if places.iter().all(|place| place.component_id.is_none()) {
        Some(format!("{name} is read only by a SPICE directive note."))
    } else {
        None
    }
}

fn find_in_design(cx: &mut Cx<'_, SimulateFeature>, name: &str) {
    let Some(uses) = cx.state.variables.view.uses.design.clone() else {
        return;
    };
    let places = uses.places(name);
    let mut here = Vec::new();
    let mut elsewhere: Vec<(&InstancePath, u64)> = Vec::new();
    for place in places {
        let Some(id) = place.component_id else {
            continue;
        };
        if reveal::reaches_in(cx.model, Some(&place.occurrence)) {
            if !here.contains(&id) {
                here.push(id);
            }
        } else if !elsewhere
            .iter()
            .any(|(occurrence, _)| **occurrence == place.occurrence)
        {
            elsewhere.push((&place.occurrence, id));
        }
    }
    let inside = elsewhere
        .iter()
        .map(|(occurrence, _)| occurrence.to_string())
        .collect::<Vec<_>>()
        .join(", ");
    if !here.is_empty() {
        reveal::placed_instances_here(cx.model, cx.wb, &here);
        if !elsewhere.is_empty() {
            cx.wb.prompt(format!(
                "Selected the parts here that read {name}; it is also read inside {inside}."
            ));
        }
    } else if let Some(&(occurrence, id)) = elsewhere.first() {
        reveal::placed_instance_in(cx.model, cx.wb, Some(occurrence), id);
        cx.wb.prompt(format!(
            "{name} is read only inside {inside}; the first part that reads it is selected there."
        ));
    } else if !places.is_empty() {
        cx.wb
            .prompt(format!("{name} is read only by a SPICE directive note."));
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
        // An empty cell of the new row is said below, not refused.
        (Some(open), _) if open.row == Row::New && open.text.trim().is_empty() => true,
        (Some(open), Some(half))
            if open.row == Row::Stored(half.id) && open.text.trim().is_empty() =>
        {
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
    // A new row with nothing typed was never wanted; one half typed waits,
    // its empty cell taking the keyboard back.
    if let Some(adding) = cx.state.variables.adding.clone() {
        if adding.name.is_empty() && adding.value.is_empty() {
            let_new_row_go(cx);
        } else if !cx
            .state
            .variables
            .refused
            .as_ref()
            .is_some_and(|refused| refused.row == Row::New)
        {
            let col = if adding.name.is_empty() {
                Col::Name
            } else {
                Col::Value
            };
            cx.state.variables.open = Some(OpenCell {
                row: Row::New,
                col,
                text: String::new(),
                focus: true,
            });
            return Err(if col == Col::Name {
                "The new variable needs a name.".to_owned()
            } else {
                format!("{} needs a value before it is added.", adding.name)
            });
        }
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
    let name = match refused.row {
        Row::Stored(id) => match variable(cx.model, id) {
            Some(stored) => stored.name.clone(),
            None => {
                cx.state.variables.refused = None;
                return Ok(());
            }
        },
        Row::Awaiting(at) => cx
            .state
            .variables
            .view
            .awaiting
            .get(at)
            .cloned()
            .unwrap_or_default(),
        Row::New => "the new variable".to_owned(),
    };
    Err(format!(
        "The {} of {name} was not set: {}",
        refused.col.noun(),
        refused.reason
    ))
}

#[cfg(test)]
mod tests;
