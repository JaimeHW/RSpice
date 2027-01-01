//! The axes table: one row per axis of the run set, with the box that
//! switches it, its mark, its name, its kind and its values as written, then
//! one column per named corner. A corner's head is its name; its box stands
//! in the first row, "Enabled", and its value on each axis under it. A
//! corner that gives an axis no value sweeps that axis's values. A corner
//! that holds a Monte Carlo trial has the trial's facts under it, in rows
//! after the axes, and its box is marked where the circuit has changed since
//! the trial's run. With no axis the table holds the corners alone, without
//! the columns only an axis fills. A press on an axis's values opens the run
//! set's values editor under the cell, the same one the canvas's Sweep value
//! card holds; the cell itself shows the values as written.

use std::collections::HashMap;

use egui::Ui;
use rspice_simulation_contract::run_set::{
    MonteCarloSample, RangeSpacing, RunSetAction, RunSetDimension, RunSetDimensionKind,
    RunSetError, RunSetState, RunSetTargets, RunSetValidation, WrittenValues,
};
use rspice_vocabulary::quantity::UiNumberLocale;

use crate::product::ContentDigest;
use crate::ui::tokens::Tokens;
use crate::ui::widgets::table::{
    CELL_PAD, Cell, CellEditor, Column, DataTable, EditOutcome, HeadEditor, RowKey, Selection,
    TABLE_EDGE_INSET, TableState, TextRun, fitted_standard_width,
};
use crate::ui::widgets::{CanvasEntry, CanvasEntryChoice, MenuRowReason, Problem, problem_line};
use crate::workbench::app_state::Model;
use crate::workbench::framework::feature::Cx;
use crate::workbench::simulate::SimulateFeature;
use crate::workbench::surfaces::axis_values::{self, Reading, Supply, ValuesDraft};
use rspice_ui_kit::input::paste;

use super::super::participation::PlanParticipation;
use super::super::workflows::unique_copy_name;
use super::{
    RunSetEdit, SupplyLevels, commit_edit, commit_one, leaves_an_analysis_nowhere,
    leaves_an_analysis_nowhere_against, run_set_targets,
};

const TABLE_ID: &str = "workbench.simulate.run_set.axes";
/// The mark column's width: the mark and the air around it.
const MARK_COLUMN_W: f32 = 28.0;

/// The columns before the corners', in the table's order: the box, the
/// mark (column 1, which takes no entry), the name, the kind and the values.
const TICK: usize = 0;
const NAME: usize = 2;
const KIND: usize = 3;
const VALUES: usize = 4;
/// The first corner's column beside axes, and where there is none and only
/// the rows' names stand before it.
const CORNERS: usize = 5;
const CORNERS_ALONE: usize = 1;

/// The first corner's column.
fn first_corner(state: &RunSetState) -> usize {
    if state.dimensions.is_empty() {
        CORNERS_ALONE
    } else {
        CORNERS
    }
}

/// What the axes table keeps between frames.
#[derive(Debug, Clone, Default)]
pub(super) struct AxesTable {
    pub(super) table: TableState,
    /// The cell, or the corner's head, open for entry.
    pub(super) open: Option<OpenCell>,
    /// An axis's values open in the values editor.
    pub(super) values: Option<ValuesPopover>,
    /// A corner's sections on a model file's row, open as a menu of the
    /// file's sections.
    sections: Option<SectionsMenu>,
    /// The cell the run set last refused, closed, with what was typed and
    /// why.
    pub(super) refused: Option<RefusedCell>,
    /// The menu that is up, and where.
    menu: Option<Menu>,
    /// Scroll the selected row into view on the next frame.
    reveal: bool,
}

/// What the run set last refused in the table and why, while the cell still
/// shows it.
pub(super) fn refused_field(page: &AxesTable) -> Option<String> {
    page.refused
        .as_ref()
        .map(|refused| super::super::drafts::not_taken(&refused.text, &refused.reason))
}

/// A cell of the table, by what it holds rather than where it stands, so it
/// stays the same cell when rows move.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Place {
    /// One of an axis's own cells.
    Axis { axis: String, field: Field },
    /// A corner's value on an axis.
    Corner { corner: String, axis: String },
    /// A corner's name, in its column's head.
    Head { corner: String },
}

/// An axis's own cells that take entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Field {
    /// Its name.
    Name,
    /// What it sets: the variable, the source or the supply sources.
    Sets,
    /// Its values.
    Values,
}

#[derive(Debug, Clone)]
pub(super) struct OpenCell {
    pub(super) place: Place,
    pub(super) text: String,
    pub(super) focus: bool,
}

/// An axis's values open in the values editor, hung from the cell that
/// opened it: the editor as it opened, to tell an edit from none; the
/// targets its values are read against; and the run set's refusal of the
/// last OK, until the values change.
#[derive(Debug, Clone)]
pub(super) struct ValuesPopover {
    pub(super) axis: String,
    pub(super) draft: ValuesDraft,
    opened: ValuesDraft,
    caret: Option<usize>,
    cell: egui::Rect,
    targets: RunSetTargets,
    refused: Option<String>,
}

/// A corner's cell on a model file's row, open as a menu of ticks: the
/// corner, the row, and where the menu hangs.
#[derive(Debug, Clone)]
struct SectionsMenu {
    corner: String,
    axis: String,
    at: egui::Pos2,
}

impl SectionsMenu {
    /// The id egui keeps the menu's open state under.
    fn id(&self) -> egui::Id {
        egui::Id::new(("run-set-sections", &self.corner, &self.axis))
    }
}

#[derive(Debug, Clone)]
pub(super) struct RefusedCell {
    pub(super) place: Place,
    pub(super) text: String,
    pub(super) reason: String,
}

/// A menu the table asked for.
#[derive(Debug, Clone)]
enum Menu {
    Axis { axis: String, at: egui::Pos2 },
    Corner { corner: String, at: egui::Pos2 },
}

/// A row of the table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Row {
    /// The corners' boxes, first where the run set names corners.
    Enabled,
    /// The axis at this place in the run set.
    Axis(usize),
    /// A fact of the trials the corners hold, last.
    Trial(TrialFact),
}

/// What a corner holding a Monte Carlo trial says of it, a row each.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TrialFact {
    Run,
    Trial,
    Seed,
    Variation,
}

impl TrialFact {
    const ALL: [Self; 4] = [Self::Run, Self::Trial, Self::Seed, Self::Variation];

    const fn label(self) -> &'static str {
        match self {
            Self::Run => "Monte Carlo run",
            Self::Trial => "Trial",
            Self::Seed => "Seed",
            Self::Variation => "Variation",
        }
    }

    fn of(self, sample: &MonteCarloSample) -> String {
        match self {
            Self::Run => sample.run_name.clone(),
            Self::Trial => format!("{} of {}", sample.trial, sample.last_trial()),
            Self::Seed => sample.seed.to_string(),
            Self::Variation => sample.variation.label().to_owned(),
        }
    }
}

/// The table's rows: the corners' row where there are corners, then each
/// axis in the run set's order, then the facts of the trials corners hold.
fn rows(state: &RunSetState) -> Vec<Row> {
    let corners = (!state.corners.is_empty()).then_some(Row::Enabled);
    let trials = state.corners.iter().any(|corner| corner.sample.is_some());
    let facts = TrialFact::ALL.into_iter().filter(|_| trials);
    corners
        .into_iter()
        .chain((0..state.dimensions.len()).map(Row::Axis))
        .chain(facts.map(Row::Trial))
        .collect()
}

/// Where the axis `id` stands among the table's rows.
fn row_of_axis(state: &RunSetState, id: &str) -> Option<usize> {
    let index = state.index_of(id)?;
    Some(index + usize::from(!state.corners.is_empty()))
}

/// The axis on the table's row `row`, if it is an axis's.
fn axis_at(state: &RunSetState, row: usize) -> Option<&RunSetDimension> {
    match rows(state).get(row) {
        Some(Row::Axis(index)) => state.dimensions.get(*index),
        _ => None,
    }
}

/// The run set's refusals, by what they are about: an axis's first, a
/// corner's first, and a paired row's that does not match the rows it is
/// paired with, which reads in its row after its values; and the design's
/// digest as it stands, which a corner holding a trial is judged against.
#[derive(Default)]
struct Problems<'v> {
    axes: HashMap<&'v str, &'v RunSetError>,
    corners: HashMap<&'v str, &'v str>,
    unpaired: Vec<(&'v str, &'v str)>,
    design: Option<ContentDigest>,
    /// Why flipping an axis's box, or a corner's, would leave an analysis
    /// running nowhere, by its id.
    axis_flips: HashMap<String, String>,
    corner_flips: HashMap<String, String>,
    /// The sections the test reads on each row left to it, by row.
    test_sections: Vec<(String, String)>,
}

impl Problems<'_> {
    /// Each axis's and each corner's box tried flipped on a copy of the run
    /// set, when an analysis is scoped to points.
    fn with_flips(mut self, model: &Model) -> Self {
        if !super::super::participation::any_scoped_to_points(model) {
            return self;
        }
        let state = &model.sim_setup.run_set;
        let targets = run_set_targets(model);
        for axis in &state.dimensions {
            let flip = RunSetAction::SetEnabled {
                id: axis.id.clone(),
                enabled: !axis.enabled,
            };
            if let Some(why) = leaves_an_analysis_nowhere_against(model, &targets, [flip]) {
                self.axis_flips.insert(axis.id.clone(), why);
            }
        }
        for corner in &state.corners {
            let flip = RunSetAction::SetCornerEnabled {
                id: corner.id.clone(),
                enabled: !corner.enabled,
            };
            if let Some(why) = leaves_an_analysis_nowhere_against(model, &targets, [flip]) {
                self.corner_flips.insert(corner.id.clone(), why);
            }
        }
        self
    }
}

impl<'v> Problems<'v> {
    fn of(validation: &'v RunSetValidation) -> Self {
        let mut problems = Self::default();
        for error in &validation.errors {
            match (&error.corner_id, &error.dimension_id) {
                (Some(corner), _) => {
                    problems
                        .corners
                        .entry(corner.as_str())
                        .or_insert(error.message.as_str());
                }
                (None, Some(axis)) if error.id == UNEQUAL_PAIRS => {
                    problems
                        .unpaired
                        .push((axis.as_str(), error.message.as_str()));
                }
                (None, Some(axis)) => {
                    problems.axes.entry(axis.as_str()).or_insert(error);
                }
                (None, None) => {}
            }
        }
        problems
    }
}

/// The code the run set refuses a paired row by when it has fewer values
/// than the rows it is paired with.
pub(super) const UNEQUAL_PAIRS: &str = "RUNSET-ZIP-LENGTH";

/// Why a row's mark is up, with what to change where the run set's own
/// words stop at what is wrong: a target the test or the design no longer
/// has.
pub(super) fn reason(dimension: &RunSetDimension, error: &RunSetError) -> String {
    let change = match dimension.kind() {
        _ if error.id != TARGET_GONE => None,
        RunSetDimensionKind::Parameter => Some(
            "Add it on the Variables page, or set the row to another variable in its Kind cell.",
        ),
        RunSetDimensionKind::Source | RunSetDimensionKind::Supply => {
            Some("Place it in the design, or set the row to another source in its Kind cell.")
        }
        RunSetDimensionKind::InstanceParameter => {
            Some("Sweep another part from the drawing, or delete the row.")
        }
        RunSetDimensionKind::Temperature | RunSetDimensionKind::ModelSection => None,
    };
    match change {
        Some(change) => format!("{} {change}", error.message),
        None => error.message.clone(),
    }
}

/// The code the run set refuses a row by when what it sets is gone.
const TARGET_GONE: &str = "RUNSET-TARGET";

/// An axis kind as the Kind column names it.
pub(super) const fn kind_word(kind: RunSetDimensionKind) -> &'static str {
    match kind {
        RunSetDimensionKind::Temperature => "Temperature",
        RunSetDimensionKind::Supply => "Supply",
        RunSetDimensionKind::Parameter => "Variable",
        RunSetDimensionKind::Source => "Source",
        RunSetDimensionKind::InstanceParameter => "Part",
        RunSetDimensionKind::ModelSection => "Model sections",
    }
}

/// An axis's values as the table shows them: a list as `-40, 27, 125`; a
/// range as `0.9 to 1.1 step 0.1`, `1 to 10, 5 points` or
/// `1k to 1meg, 10 per decade`.
pub(super) fn values_words(written: &WrittenValues) -> String {
    match written {
        WrittenValues::List { values } => values.join(", "),
        WrittenValues::Range {
            start,
            stop,
            spacing,
        } => match spacing {
            RangeSpacing::Step { step } => format!("{start} to {stop} step {step}"),
            RangeSpacing::Count { count } => format!("{start} to {stop}, {count} points"),
            RangeSpacing::PerDecade { points } => {
                format!("{start} to {stop}, {points} per decade")
            }
        },
    }
}

/// What the reader typed, in the form the run set reads: a range in the
/// table's words becomes `start:stop:spacing`; anything else stands as
/// typed, so the run set's own forms read too.
pub(super) fn values_from_words(text: &str) -> String {
    let trimmed = text.trim();
    let Some((start, rest)) = trimmed.split_once(" to ") else {
        return text.to_owned();
    };
    let rest = rest.trim();
    let range = |stop: &str, spacing: String| format!("{}:{}:{spacing}", start.trim(), stop.trim());
    if let Some((stop, step)) = rest.split_once(" step ") {
        return range(stop, step.trim().to_owned());
    }
    let Some((stop, spacing)) = rest.split_once(',') else {
        return text.to_owned();
    };
    let spacing = spacing.trim();
    if let Some(count) = spacing
        .strip_suffix("points")
        .or_else(|| spacing.strip_suffix("point"))
    {
        return range(stop, format!("n={}", count.trim()));
    }
    if let Some(points) = spacing.strip_suffix("per decade") {
        return range(stop, format!("{}/dec", points.trim()));
    }
    text.to_owned()
}

/// An axis's Kind cell: the kind, and what it sets, muted, where that is not
/// the axis's own name. One that sets a variable or a source is opened to
/// name another.
fn kind_cell(dimension: &RunSetDimension) -> Cell {
    let word = kind_word(dimension.kind());
    let names = dimension.target.names_text();
    let cell = if names.is_empty() || names.eq_ignore_ascii_case(&dimension.name) {
        Cell::text(word)
    } else {
        Cell::runs(vec![
            TextRun::Value(word.to_owned()),
            TextRun::Muted(format!(" {names}")),
        ])
    };
    if dimension.target.takes_names() {
        cell.editable()
    } else {
        cell
    }
}

/// The places among the axes of the rows the run set pairs, in its order.
fn paired(state: &RunSetState) -> Vec<usize> {
    state
        .paired_rows()
        .iter()
        .filter_map(|row| state.index_of(&row.id))
        .collect()
}

/// The names of the rows the run set pairs, joined as a sentence reads them.
pub(super) fn paired_names(state: &RunSetState) -> String {
    let rows = state.paired_rows();
    let names = rows.iter().map(|row| row.name.as_str()).collect::<Vec<_>>();
    match names.split_last() {
        Some((last, rest)) if !rest.is_empty() => format!("{} and {last}", rest.join(", ")),
        Some((last, _)) => (*last).to_owned(),
        None => String::new(),
    }
}

/// Where a row stands on the pairing bracket.
#[derive(Clone, Copy, PartialEq, Eq)]
enum PairPlace {
    /// The first paired row: the bracket starts at its middle.
    First,
    /// A paired row between the first and the last.
    Between,
    /// The last paired row: the bracket ends at its middle.
    Last,
    /// A row the bracket passes by: it pairs with nothing.
    Passed,
}

/// Where the axis `index` stands on the pairing bracket, if it does.
fn pair_place(paired: &[usize], index: usize) -> Option<PairPlace> {
    let (first, last) = (*paired.first()?, *paired.last()?);
    if !(first..=last).contains(&index) {
        return None;
    }
    Some(if index == first {
        PairPlace::First
    } else if index == last {
        PairPlace::Last
    } else if paired.contains(&index) {
        PairPlace::Between
    } else {
        PairPlace::Passed
    })
}

/// The pairing bracket in a row's mark column: one line down the column
/// from the first paired row's middle to the last's, with an arm out to
/// each paired row's name. Drawn over the rows' rules, so it reads as one
/// connector across the rows it joins.
fn pair_cell(place: PairPlace, names: &str) -> Cell {
    let cell = Cell::empty().painted_across(move |painter, room| {
        let t = Tokens::get(painter.ctx());
        let stroke = egui::Stroke::new(1.5, t.color.text_dim);
        let x = room.center().x - 2.0;
        let middle = room.center().y;
        // The row's whole height clips the line, past its edges, so the
        // rows' pieces meet without a seam.
        let whole = painter.clip_rect();
        let top = if place == PairPlace::First {
            middle
        } else {
            whole.top() - 8.0
        };
        let bottom = if place == PairPlace::Last {
            middle
        } else {
            whole.bottom() + 8.0
        };
        painter.line_segment([egui::pos2(x, top), egui::pos2(x, bottom)], stroke);
        if place != PairPlace::Passed {
            painter.line_segment(
                [egui::pos2(x, middle), egui::pos2(room.right(), middle)],
                stroke,
            );
        }
    });
    if place == PairPlace::Passed {
        cell
    } else {
        cell.hint(format!(
            "Paired with the rows the bracket joins: {names} step together, the \
             first value of each at the first point, the second at the second."
        ))
    }
}

/// The cells before the corners' in a row that is no axis's: its name alone.
fn heading_cells(state: &RunSetState, name: &str) -> Vec<Cell> {
    let mut cells = vec![Cell::empty(); first_corner(state)];
    let at = if state.dimensions.is_empty() { 0 } else { NAME };
    cells[at] = Cell::text(name);
    cells
}

/// The cells of the table's row `row`.
fn row_cells(state: &RunSetState, row: Row, problems: &Problems<'_>) -> Vec<Cell> {
    match row {
        Row::Trial(fact) => {
            let mut cells = heading_cells(state, fact.label());
            cells.extend(state.corners.iter().map(|corner| {
                let Some(sample) = corner.sample.as_ref() else {
                    return Cell::empty();
                };
                let cell = Cell::text(fact.of(sample));
                if corner.enabled { cell } else { cell.dimmed() }
            }));
            cells
        }
        Row::Enabled => {
            let mut cells = heading_cells(state, "Enabled");
            cells.extend(state.corners.iter().map(|corner| {
                let unread = state.dimensions.iter().any(|dimension| {
                    corner
                        .value_for(&dimension.id)
                        .is_some_and(|value| !value.reads())
                });
                // A refusal no value of the corner's carries is the box's,
                // and so is a trial the circuit may no longer reproduce.
                let changed = corner
                    .sample
                    .as_ref()
                    .filter(|sample| sample.circuit_changed(problems.design));
                let flip = problems.corner_flips.get(&corner.id).cloned();
                match (problems.corners.get(corner.id.as_str()), changed) {
                    (Some(why), _) if !unread => Cell::problem("", Problem::Failure)
                        .check(corner.enabled)
                        .check_refused(flip)
                        .hint(*why),
                    (_, Some(sample)) => Cell::problem("", Problem::Warning)
                        .check(corner.enabled)
                        .check_refused(flip)
                        .hint(circuit_changed(sample)),
                    _ => Cell::empty().check(corner.enabled).check_refused(flip),
                }
            }));
            cells
        }
        Row::Axis(index) => {
            let Some(dimension) = state.dimensions.get(index) else {
                return Vec::new();
            };
            let problem = problems
                .axes
                .get(dimension.id.as_str())
                .map(|error| reason(dimension, error));
            let problem = problem.as_deref();
            let dim = |cell: Cell| {
                if dimension.enabled {
                    cell
                } else {
                    cell.dimmed()
                }
            };
            let mark = match (problem, pair_place(&paired(state), index)) {
                (Some(why), _) => Cell::problem("", Problem::Failure).hint(why),
                (None, Some(place)) => pair_cell(place, &paired_names(state)),
                (None, None) => Cell::empty(),
            };
            let own = problems
                .test_sections
                .iter()
                .find(|(row, _)| *row == dimension.name);
            let values = match own {
                Some((_, sections)) => Cell::text(sections.clone()).secondary().hint(format!(
                    "The sections the test reads of {}, as its Models page chooses them.",
                    dimension.target.names_text()
                )),
                None => Cell::code(values_words(dimension.written())),
            }
            .editable();
            let mut cells = vec![
                Cell::empty()
                    .check(dimension.enabled)
                    .check_refused(problems.axis_flips.get(&dimension.id).cloned()),
                mark,
                dim(Cell::text(dimension.name.clone()).editable()),
                dim(kind_cell(dimension)),
                dim(match problem {
                    Some(why) => values.hint(why),
                    None => values,
                }),
            ];
            cells.extend(state.corners.iter().map(|corner| {
                let cell = match corner.value_for(&dimension.id) {
                    Some(value) if !value.reads() => {
                        let why = problems
                            .corners
                            .get(corner.id.as_str())
                            .map_or_else(String::new, |why| (*why).to_owned());
                        Cell::problem(value.lexical.clone(), Problem::Failure).hint(why)
                    }
                    Some(value) => Cell::number(value.lexical.clone()),
                    None => Cell::empty(),
                };
                let cell = cell.editable();
                if corner.enabled && dimension.enabled {
                    cell
                } else {
                    cell.dimmed()
                }
            }));
            cells
        }
    }
}

/// What a corner holding `sample` says where the circuit has changed since
/// the run that drew it.
fn circuit_changed(sample: &MonteCarloSample) -> String {
    format!(
        "The circuit has changed since {}, so this corner may not reproduce trial {}.",
        sample.run_name, sample.trial
    )
}

/// The cell `place` stands at, as (row, column), where the table shows it.
fn cell_of(state: &RunSetState, place: &Place) -> Option<(usize, usize)> {
    let corner_column = |id: &str| {
        state
            .corners
            .iter()
            .position(|corner| corner.id == id)
            .map(|index| first_corner(state) + index)
    };
    match place {
        Place::Axis { axis, field } => Some((
            row_of_axis(state, axis)?,
            match field {
                Field::Name => NAME,
                Field::Sets => KIND,
                Field::Values => VALUES,
            },
        )),
        Place::Corner { corner, axis } => Some((row_of_axis(state, axis)?, corner_column(corner)?)),
        Place::Head { corner } => Some((usize::MAX, corner_column(corner)?)),
    }
}

/// The cell at (row, column), by what it holds.
fn place_at(state: &RunSetState, row: usize, column: usize) -> Option<Place> {
    let axis = axis_at(state, row)?.id.clone();
    let field = match column {
        NAME => Field::Name,
        KIND => Field::Sets,
        VALUES => Field::Values,
        _ => {
            let corner = state.corners.get(column.checked_sub(CORNERS)?)?;
            return Some(Place::Corner {
                corner: corner.id.clone(),
                axis,
            });
        }
    };
    Some(Place::Axis { axis, field })
}

/// What `place` holds now, as its field opens on it.
fn text_at(state: &RunSetState, place: &Place) -> Option<String> {
    match place {
        Place::Axis { axis, field } => {
            let dimension = state.dimension(axis)?;
            Some(match field {
                Field::Name => dimension.name.clone(),
                Field::Sets => dimension.target.names_text(),
                Field::Values => values_words(dimension.written()),
            })
        }
        Place::Corner { corner, axis } => Some(
            state
                .corner(corner)?
                .value_for(axis)
                .map_or_else(String::new, |value| value.lexical.clone()),
        ),
        Place::Head { corner } => Some(state.corner(corner)?.name.clone()),
    }
}

/// What the reader did in the table, applied once it has been drawn.
enum Act {
    Select(Option<String>),
    Commit(OpenCell),
    Cancel(OpenCell),
    Open(Place),
    Switch(Vec<String>, bool),
    SwitchCorner(String, bool),
    Delete(Vec<String>),
    Menu(Menu),
    Paste(String),
}

pub(super) fn show(
    ui: &mut Ui,
    cx: &mut Cx<'_, SimulateFeature>,
    validation: &RunSetValidation,
    design: Option<ContentDigest>,
) {
    forget_what_is_gone(cx);
    let state = &cx.model.sim_setup.run_set;
    let problems = Problems {
        design,
        test_sections: super::test_sections(cx.model),
        ..Problems::of(validation)
    }
    .with_flips(cx.model);
    let rows = rows(state);
    let page = &mut cx.state.run_set.axes;

    // The table selects the axis every surface has selected.
    let wanted = cx
        .state
        .selected_run_set_dimension
        .as_deref()
        .and_then(|id| row_of_axis(state, id));
    match wanted {
        Some(row) if page.table.selected_row() != Some(row) => {
            let key = axis_at(state, row).map(|axis| RowKey::Text(axis.id.clone()));
            page.table.select(row, key);
        }
        None if page
            .table
            .selected_row()
            .is_some_and(|row| axis_at(state, row).is_some()) =>
        {
            page.table.selection = None;
        }
        _ => {}
    }

    let mut cells = rows
        .iter()
        .map(|row| row_cells(state, *row, &problems))
        .collect::<Vec<_>>();
    // A refused cell shows what was typed behind the failure mark.
    if let Some(refused) = &page.refused
        && let Some((row, column)) = cell_of(state, &refused.place)
        && let Some(cell) = cells.get_mut(row).and_then(|cells| cells.get_mut(column))
    {
        *cell = Cell::text(refused.text.clone())
            .marked(Problem::Failure)
            .hint(refused.reason.clone())
            .editable();
    }
    let keys = rows
        .iter()
        .map(|row| match row {
            Row::Enabled => RowKey::Text("enabled".to_owned()),
            Row::Axis(index) => RowKey::Text(state.dimensions[*index].id.clone()),
            Row::Trial(fact) => RowKey::Text(format!("trial.{}", fact.label())),
        })
        .collect::<Vec<_>>();
    let columns = columns(ui, state, &cells, page.open.as_ref());

    let open_at = page
        .open
        .as_ref()
        .and_then(|open| cell_of(state, &open.place));
    let (editor, head_editor) = match (page.open.as_mut(), open_at) {
        (Some(open), Some((row, column))) if row == usize::MAX => (
            None,
            Some(HeadEditor {
                column,
                text: &mut open.text,
                focus: std::mem::take(&mut open.focus),
            }),
        ),
        (Some(open), Some((row, column))) => (
            Some(CellEditor {
                row,
                column,
                text: &mut open.text,
                focus: std::mem::take(&mut open.focus),
            }),
            None,
        ),
        _ => (None, None),
    };
    // In a paired row that does not match, after its values, the run set's
    // refusal of it.
    let notes = problems
        .unpaired
        .iter()
        .filter_map(|(axis, why)| Some((row_of_axis(state, axis)?, VALUES, (*why).to_owned())))
        .collect::<Vec<_>>();
    let response = DataTable::new(TABLE_ID, &columns, rows.len())
        .state(&mut page.table)
        .keys(&keys)
        .row_notes(&notes)
        .standard_rows()
        .cell_selection()
        .multi_select()
        .reveal_selection(std::mem::take(&mut page.reveal))
        .editing(editor)
        .editing_head(head_editor)
        .show(ui, |row| cells.get(row).cloned().unwrap_or_default());

    let mut acts = Vec::new();
    if response.selection_changed {
        acts.push(Act::Select(
            page.table
                .selected_row()
                .and_then(|row| axis_at(state, row))
                .map(|axis| axis.id.clone()),
        ));
    }
    match response.edited.or(response.head_edited) {
        Some(EditOutcome::Commit | EditOutcome::Left) => {
            acts.extend(page.open.take().map(Act::Commit))
        }
        Some(EditOutcome::Cancel) => acts.extend(page.open.take().map(Act::Cancel)),
        None => {}
    }
    if let Some((row, column)) = response.edit
        && let Some(place) = place_at(state, row, column)
    {
        acts.push(Act::Open(place));
    }
    if let Some((row, on)) = response.checked {
        match (rows.get(row), response.checked_column) {
            (Some(Row::Enabled), Some(column)) => {
                if let Some(corner) = corner_of_column(state, column) {
                    acts.push(Act::SwitchCorner(corner.to_owned(), on));
                }
            }
            (Some(Row::Axis(_)), _) => {
                acts.push(Act::Switch(together(&page.table, state, row), on));
            }
            _ => {}
        }
    }
    if response.delete && page.open.is_none() && page.values.is_none() {
        let selected = page
            .table
            .selected_rows()
            .into_iter()
            .filter_map(|row| axis_at(state, row))
            .map(|axis| axis.id.clone())
            .collect::<Vec<_>>();
        if !selected.is_empty() {
            acts.push(Act::Delete(selected));
        }
    }
    // A row's menu holds its axis's commands; the corners' rows have none of
    // their own, so a cell of one under a corner holds that corner's.
    if let Some(request) = response.context_menu {
        match rows.get(request.cell.row) {
            Some(Row::Axis(index)) => acts.push(Act::Menu(Menu::Axis {
                axis: state.dimensions[*index].id.clone(),
                at: request.position,
            })),
            Some(Row::Enabled | Row::Trial(_)) => {
                if let Some(corner) = request
                    .cell
                    .column
                    .and_then(|column| corner_of_column(state, column))
                {
                    acts.push(Act::Menu(Menu::Corner {
                        corner: corner.to_owned(),
                        at: request.position,
                    }));
                }
            }
            None => {}
        }
    }
    // The corners' own rows hold nothing a selection could act on: they
    // cannot move, copy or go, and a corner's commands need a cell under
    // the corner.
    if page.table.selection.as_ref().is_some_and(|lead| {
        matches!(rows.get(lead.row), Some(Row::Enabled | Row::Trial(_)))
            && lead
                .column
                .is_none_or(|column| corner_of_column(state, column).is_none())
    }) {
        page.table.selection = None;
        page.table.others.clear();
        page.table.anchor = None;
    }
    if let Some((column, at)) = response.head_menu
        && let Some(corner) = corner_of_column(state, column)
    {
        acts.push(Act::Menu(Menu::Corner {
            corner: corner.to_owned(),
            at,
        }));
    }
    // A paste goes to an open cell's own field; else to the selected cell
    // when the table has the keyboard or the menu's Paste asked for it.
    if page.open.is_none()
        && page.values.is_none()
        && let Some(text) =
            paste::take(ui.ctx(), page.table.paste_owner(TABLE_ID), response.focused)
    {
        acts.push(Act::Paste(text));
    }
    // The values editor hangs from the cell that opened it; a row the table
    // did not draw this frame (a key opened it out of view) hangs it from
    // the table's top left.
    let opened_at = response
        .edit_rect
        .unwrap_or_else(|| egui::Rect::from_min_size(ui.min_rect().left_top(), egui::Vec2::ZERO));

    for act in acts {
        match act {
            Act::Select(axis) => cx.state.selected_run_set_dimension = axis,
            Act::Commit(cell) => {
                // A refused cell stays shut: Tab does not carry the reader
                // on past it.
                if close_cell(cx, cell).is_err() {
                    break;
                }
            }
            Act::Cancel(cell) => {
                if cx
                    .state
                    .run_set
                    .axes
                    .refused
                    .as_ref()
                    .is_some_and(|refused| refused.place == cell.place)
                {
                    cx.state.run_set.axes.refused = None;
                }
            }
            Act::Open(place)
                if cx.state.run_set.axes.open.is_none()
                    && cx.state.run_set.axes.values.is_none()
                    && cx.state.run_set.axes.sections.is_none() =>
            {
                open_cell(cx, place);
                if let Some(menu) = cx.state.run_set.axes.sections.as_mut() {
                    menu.at = opened_at.left_bottom();
                    // Kept open by egui, so Escape and a press outside
                    // close it and no shortcut takes a key while it is open.
                    egui::Popup::open_id(ui.ctx(), menu.id());
                    ui.ctx().request_repaint();
                }
                if let Some(popover) = cx.state.run_set.axes.values.as_mut() {
                    popover.cell = opened_at;
                    // The keyboard leaves the table for the editor.
                    ui.ctx().memory_mut(|memory| {
                        if let Some(focused) = memory.focused() {
                            memory.surrender_focus(focused);
                        }
                    });
                }
            }
            Act::Open(_) => {}
            Act::Switch(axes, on) => switch_axes(cx, &axes, on),
            Act::SwitchCorner(corner, on) => {
                let _ = commit_one(
                    cx,
                    RunSetAction::SetCornerEnabled {
                        id: corner,
                        enabled: on,
                    },
                );
            }
            Act::Delete(axes) => delete_axes(cx, &axes),
            Act::Menu(menu) => {
                cx.state.run_set.axes.menu = Some(menu);
                // Kept open by egui, so Escape and a press outside close
                // it and no shortcut takes a key while it is open.
                egui::Popup::open_id(ui.ctx(), row_menu_id());
                ui.ctx().request_repaint();
            }
            Act::Paste(text) => paste(cx, &text),
        }
    }
    values_editor(ui, cx);
    sections_menu(ui, cx);
    menu(ui, cx);
}

/// The open corner cell's menu of the file's sections, each ticked that the
/// corner reads. Each tick is one step of Undo; the menu stays open while
/// sections are ticked.
fn sections_menu(ui: &Ui, cx: &mut Cx<'_, SimulateFeature>) {
    let Some(open) = cx.state.run_set.axes.sections.clone() else {
        return;
    };
    let state = &cx.model.sim_setup.run_set;
    let (Some(dimension), Some(corner)) = (state.dimension(&open.axis), state.corner(&open.corner))
    else {
        cx.state.run_set.axes.sections = None;
        return;
    };
    let Some(file) = dimension.target.model_file().map(str::to_owned) else {
        cx.state.run_set.axes.sections = None;
        return;
    };
    let read = corner
        .value_for(&open.axis)
        .map(|value| value.sections.clone())
        .unwrap_or_default();
    let offered = super::run_set_targets(cx.model)
        .model_file_named(&file)
        .map(|file| file.sections)
        .unwrap_or_default();
    let menu_id = open.id();
    let mut chosen: Option<Vec<String>> = None;
    crate::ui::widgets::menu_popup_at(
        menu_id,
        ui.ctx().clone(),
        egui::PopupAnchor::Position(open.at),
        ui.layer_id(),
    )
    .open_memory(None::<egui::SetOpenCommand>)
    .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
    .show(|ui| {
        // As tall as the room under its top, scrolling when the file
        // has more sections than that.
        let room = ui.ctx().content_rect().bottom()
            - ui.next_widget_position().y
            - 2.0 * ui.spacing().interact_size.y;
        crate::ui::widgets::menu_scroll_area(room, room)
            .id_salt(("run-set-sections", &open.corner, &open.axis))
            .show(ui, |ui| {
                for section in &offered {
                    let held = |picked: &String| picked.eq_ignore_ascii_case(section);
                    let mut on = read.iter().any(held);
                    if ui.checkbox(&mut on, section).changed() {
                        let mut next = read.clone();
                        if on {
                            next.push(section.clone());
                        } else {
                            next.retain(|picked| !held(picked));
                        }
                        chosen = Some(next);
                    }
                }
            });
    });
    if !egui::Popup::is_id_open(ui.ctx(), menu_id) {
        cx.state.run_set.axes.sections = None;
    }
    if let Some(sections) = chosen {
        let _ = commit_one(
            cx,
            RunSetAction::SetCornerValue {
                id: open.corner,
                dimension_id: open.axis,
                text: sections.join(" + "),
            },
        );
    }
}

/// The table's columns: the box, headed "On" as the sheet heads it, the
/// mark, the name and the kind as wide as their words, the values taking
/// what the rest leave, then each corner as wide as its name and its values.
/// With no axis the rows' names stand alone before the corners. A cell open
/// for entry widens its column to what is typed.
fn columns(
    ui: &Ui,
    state: &RunSetState,
    cells: &[Vec<Cell>],
    open: Option<&OpenCell>,
) -> Vec<Column> {
    let open_column = open.and_then(|open| cell_of(state, &open.place).map(|(_, column)| column));
    let typed = open.map(|open| Cell::text(open.text.clone()));
    let width = |column: usize, head: &str| {
        let words = cells.iter().filter_map(|row| row.get(column));
        let typed = typed.iter().filter(|_| open_column == Some(column));
        fitted_standard_width(ui, head, words.chain(typed))
    };
    // The words at either end of a row keep the table's edge inset, which is
    // wider than a cell's padding.
    let edge = TABLE_EDGE_INSET - CELL_PAD;
    let mut columns = if state.dimensions.is_empty() {
        vec![Column::words("Corner", width(0, "Corner") + edge).unsortable()]
    } else {
        vec![
            Column::words("On", width(TICK, "On")).unsortable(),
            Column::words("", MARK_COLUMN_W).unsortable(),
            Column::words("Row", width(NAME, "Row")).unsortable(),
            Column::words("Kind", width(KIND, "Kind")).unsortable(),
            Column::name("Values", width(VALUES, "Values")).unsortable(),
        ]
    };
    let last = state.corners.len().checked_sub(1);
    for (index, corner) in state.corners.iter().enumerate() {
        let column = first_corner(state) + index;
        let edge = if Some(index) == last { edge } else { 0.0 };
        let head = match open {
            Some(OpenCell {
                place: Place::Head { corner: open },
                text,
                ..
            }) if *open == corner.id => text.as_str(),
            _ => corner.name.as_str(),
        };
        columns.push(
            Column::number(corner.name.clone(), width(column, head) + edge)
                .unsortable()
                .menu(),
        );
    }
    columns
}

/// The axes a box pressed on `row` reaches: every selected row's when `row`
/// is one of them, else that row's alone.
fn together(table: &TableState, state: &RunSetState, row: usize) -> Vec<String> {
    let rows = if table.is_selected(row) {
        table.selected_rows()
    } else {
        vec![row]
    };
    rows.into_iter()
        .filter_map(|row| axis_at(state, row))
        .map(|axis| axis.id.clone())
        .collect()
}

/// Let go of an open or refused cell, or a menu, whose axis or corner has
/// gone, by an undo, an import or another page.
fn forget_what_is_gone(cx: &mut Cx<'_, SimulateFeature>) {
    let state = &cx.model.sim_setup.run_set;
    let page = &mut cx.state.run_set.axes;
    if page
        .open
        .as_ref()
        .is_some_and(|open| cell_of(state, &open.place).is_none())
    {
        page.open = None;
    }
    if page
        .refused
        .as_ref()
        .is_some_and(|refused| cell_of(state, &refused.place).is_none())
    {
        page.refused = None;
    }
    let gone = match &page.menu {
        Some(Menu::Axis { axis, .. }) => state.dimension(axis).is_none(),
        Some(Menu::Corner { corner, .. }) => state.corner(corner).is_none(),
        None => false,
    };
    if gone {
        page.menu = None;
    }
}

/// Open `place` for entry, seeded with what it holds: the refused text when
/// the run set refused the last entry there. An axis's values open in the
/// values editor, which [`values_editor`] hangs from the cell.
pub(super) fn open_cell(cx: &mut Cx<'_, SimulateFeature>, place: Place) {
    if let Place::Axis {
        axis,
        field: Field::Values,
    } = &place
    {
        open_values(cx, axis);
        return;
    }
    let state = &cx.model.sim_setup.run_set;
    let page = &mut cx.state.run_set.axes;
    // A corner reads sections of a model file's row by ticking them among
    // the file's own, so no corner names a section the file lacks.
    if let Place::Corner { corner, axis } = &place
        && state
            .dimension(axis)
            .is_some_and(|dimension| dimension.target.model_file().is_some())
    {
        page.sections = Some(SectionsMenu {
            corner: corner.clone(),
            axis: axis.clone(),
            at: egui::Pos2::ZERO,
        });
        return;
    }
    if let Place::Axis {
        axis,
        field: Field::Sets,
    } = &place
        && !state
            .dimension(axis)
            .is_some_and(|dimension| dimension.target.takes_names())
    {
        return;
    }
    let text = match page
        .refused
        .as_ref()
        .filter(|refused| refused.place == place)
    {
        Some(refused) => refused.text.clone(),
        None => match text_at(state, &place) {
            Some(text) => text,
            None => return,
        },
    };
    page.open = Some(OpenCell {
        place,
        text,
        focus: true,
    });
}

/// How what is typed on the axis `id` is read: with the reader's units and
/// decimal mark, and for a Supply row with percentages of its first source's
/// voltage.
fn reading(model: &Model, locale: UiNumberLocale, id: &str) -> Reading {
    let axis = model.sim_setup.run_set.dimension(id);
    let first = axis.and_then(|axis| axis.target.supply_sources().first());
    Reading {
        policy: model.preferences.quantity_presentation_policy(),
        locale,
        supply: first.map(|name| Supply {
            volts: SupplyLevels::of(model).volts(name).map(f64::abs),
            name: name.clone(),
        }),
    }
}

/// Open `axis`'s values in the values editor: the values it is written with,
/// or, where the run set refused the last paste into the cell, a row for
/// each value pasted.
fn open_values(cx: &mut Cx<'_, SimulateFeature>, axis: &str) {
    let targets = run_set_targets(cx.model);
    let state = &cx.model.sim_setup.run_set;
    let page = &mut cx.state.run_set.axes;
    let Some(dimension) = state.dimension(axis) else {
        return;
    };
    let place = Place::Axis {
        axis: axis.to_owned(),
        field: Field::Values,
    };
    let draft = match page
        .refused
        .as_ref()
        .filter(|refused| refused.place == place)
    {
        Some(refused) => ValuesDraft::listing(&refused.text, dimension.kind()),
        None => ValuesDraft::of(Some(dimension.written()), "", dimension.kind()),
    }
    .read_as(reading(cx.model, cx.wb.number_locale, axis));
    page.values = Some(ValuesPopover {
        axis: axis.to_owned(),
        opened: draft.clone(),
        draft,
        caret: Some(0),
        cell: egui::Rect::NOTHING,
        targets,
        refused: None,
    });
}

/// Write what the values editor holds to its axis as one step of Undo, as
/// its OK does; nothing when the reader changed nothing. The run set's
/// refusal keeps the editor open, saying why.
pub(super) fn close_values(cx: &mut Cx<'_, SimulateFeature>) -> Result<(), String> {
    let Some(popover) = cx.state.run_set.axes.values.take() else {
        return Ok(());
    };
    let place = Place::Axis {
        axis: popover.axis.clone(),
        field: Field::Values,
    };
    let landed = if popover.draft == popover.opened {
        Ok(())
    } else {
        commit_one(
            cx,
            RunSetAction::SetValues {
                id: popover.axis.clone(),
                text: popover.draft.text(),
            },
        )
    };
    let page = &mut cx.state.run_set.axes;
    match landed {
        Ok(()) => {
            if page
                .refused
                .as_ref()
                .is_some_and(|refused| refused.place == place)
            {
                page.refused = None;
            }
            Ok(())
        }
        Err(reason) => {
            page.values = Some(ValuesPopover {
                refused: Some(reason.clone()),
                ..popover
            });
            Err(reason)
        }
    }
}

/// The values editor, while a Values cell has it open: under the cell,
/// counting the points its values make with the other axes', its OK
/// writing them to the axis and Cancel, Escape or a press elsewhere leaving
/// the axis as it was.
fn values_editor(ui: &Ui, cx: &mut Cx<'_, SimulateFeature>) {
    let state = &cx.model.sim_setup.run_set;
    let page = &mut cx.state.run_set.axes;
    let Some(popover) = page.values.as_mut() else {
        return;
    };
    let Some(at) = state
        .dimensions
        .iter()
        .position(|dimension| dimension.id == popover.axis)
    else {
        page.values = None;
        return;
    };
    let dimension = &state.dimensions[at];
    let name = dimension.name.clone();
    let unit = dimension.unit().unwrap_or_default();
    // A model file's row offers the file's own sections.
    let sections = dimension
        .target
        .model_file()
        .and_then(|file| popover.targets.model_file_named(file).ok())
        .map(|file| file.sections)
        .unwrap_or_default();
    let reckoning = popover.draft.reckon(state.clone(), at, &popover.targets);
    let refusal = reckoning
        .refusal
        .clone()
        .or_else(|| popover.refused.clone());
    let before = popover.draft.clone();
    let label = format!("Values of {name}");
    let choice = CanvasEntry::new("run-set-values", &label, popover.cell.left_bottom())
        .under(popover.cell, ui.ctx().content_rect())
        .commit_enabled(reckoning.writes)
        .status(refusal.as_deref().map_or(Ok(None), Err))
        .buttons("Cancel", "OK")
        .show(ui.ctx(), |rows| {
            axis_values::edit(
                rows,
                &mut popover.draft,
                &mut popover.caret,
                &name,
                &name,
                unit,
                &sections,
                &reckoning,
            )
        });
    if popover.draft != before {
        popover.refused = None;
    }
    match choice {
        CanvasEntryChoice::Commit => {
            let _ = close_values(cx);
        }
        CanvasEntryChoice::Cancelled => {
            let axis = popover.axis.clone();
            page.values = None;
            if page.refused.as_ref().is_some_and(|refused| {
                refused.place
                    == Place::Axis {
                        axis,
                        field: Field::Values,
                    }
            }) {
                page.refused = None;
            }
        }
        CanvasEntryChoice::None => {}
    }
}

/// Close `cell` as Enter does: what was typed lands as one step of Undo, or
/// the cell keeps it behind the failure mark with the reason.
pub(super) fn close_cell(cx: &mut Cx<'_, SimulateFeature>, cell: OpenCell) -> Result<(), String> {
    let state = &cx.model.sim_setup.run_set;
    if text_at(state, &cell.place).as_deref() == Some(cell.text.as_str()) {
        let page = &mut cx.state.run_set.axes;
        if page
            .refused
            .as_ref()
            .is_some_and(|refused| refused.place == cell.place)
        {
            page.refused = None;
        }
        return Ok(());
    }
    let text = cell.text.clone();
    let locale = cx.wb.number_locale;
    let kind = |axis: &str| state.dimension(axis).map(RunSetDimension::kind);
    let read = match &cell.place {
        Place::Axis {
            axis,
            field: Field::Values,
        } => match kind(axis) {
            Some(kind) => reading(cx.model, locale, axis).written(&values_from_words(&text), kind),
            None => Ok(text),
        },
        // A corner holds one value.
        Place::Corner { axis, .. } => match kind(axis) {
            Some(kind) => reading(cx.model, locale, axis).value(&text, kind),
            None => Ok(text),
        },
        _ => Ok(text),
    };
    let text = match read {
        Ok(text) => text,
        Err(reason) => {
            cx.state.run_set.axes.refused = Some(RefusedCell {
                place: cell.place,
                text: cell.text,
                reason: reason.clone(),
            });
            return Err(reason);
        }
    };
    let action = match &cell.place {
        Place::Axis { axis, field } => match field {
            Field::Name => RunSetAction::Rename {
                id: axis.clone(),
                name: text,
            },
            Field::Sets => RunSetAction::SetTarget {
                id: axis.clone(),
                text,
            },
            Field::Values => RunSetAction::SetValues {
                id: axis.clone(),
                text,
            },
        },
        Place::Corner { corner, axis } => RunSetAction::SetCornerValue {
            id: corner.clone(),
            dimension_id: axis.clone(),
            text,
        },
        Place::Head { corner } => RunSetAction::RenameCorner {
            id: corner.clone(),
            name: text,
        },
    };
    let landed = commit_one(cx, action);
    let page = &mut cx.state.run_set.axes;
    match landed {
        Ok(()) => {
            page.refused = None;
            Ok(())
        }
        Err(reason) => {
            page.refused = Some(RefusedCell {
                place: cell.place,
                text: cell.text,
                reason: reason.clone(),
            });
            Err(reason)
        }
    }
}

/// Switch `axes` on or off together, as one step of Undo.
pub(super) fn switch_axes(cx: &mut Cx<'_, SimulateFeature>, axes: &[String], on: bool) {
    let _ = commit_edit(cx, |edit| {
        for axis in axes {
            edit.apply(RunSetAction::SetEnabled {
                id: axis.clone(),
                enabled: on,
            })?;
        }
        Ok(format!(
            "{} switched {}",
            names(edit, axes),
            if on { "on" } else { "off" }
        ))
    });
}

/// Delete `axes` together, as one step of Undo.
pub(super) fn delete_axes(cx: &mut Cx<'_, SimulateFeature>, axes: &[String]) {
    let line = {
        let state = &cx.model.sim_setup.run_set;
        let named = axes
            .iter()
            .filter_map(|axis| state.dimension(axis))
            .map(|axis| axis.name.as_str())
            .collect::<Vec<_>>();
        format!("Deleted {}", named.join(", "))
    };
    let _ = commit_edit(cx, |edit| {
        for axis in axes {
            edit.apply(RunSetAction::RemoveDimension { id: axis.clone() })?;
        }
        Ok(line)
    });
}

/// The axes `ids` name, as a line of the log says them.
fn names(edit: &RunSetEdit<'_>, ids: &[String]) -> String {
    ids.iter()
        .filter_map(|id| edit.state().dimension(id))
        .map(|axis| axis.name.as_str())
        .collect::<Vec<_>>()
        .join(", ")
}

/// Put a copy of the axis `id` under it: its kind, what it sets, its values,
/// whether it is on, and each corner's value on it, under a name of its own,
/// as one step of Undo.
pub(super) fn duplicate_axis(cx: &mut Cx<'_, SimulateFeature>, id: &str) {
    let state = &cx.model.sim_setup.run_set;
    let Some(source) = state.dimension(id).cloned() else {
        return;
    };
    let name = unique_copy_name(&source.name, |name| {
        state
            .dimensions
            .iter()
            .any(|dimension| dimension.name.eq_ignore_ascii_case(name))
    });
    let corner_values = state
        .corners
        .iter()
        .filter_map(|corner| {
            let value = corner.value_for(id)?;
            Some((corner.id.clone(), value.lexical.clone()))
        })
        .collect::<Vec<_>>();
    let mut added = None;
    let landed = commit_edit(cx, |edit| {
        edit.apply(RunSetAction::AddDimension(source.kind()))?;
        let copy = edit
            .state()
            .dimensions
            .last()
            .map(|dimension| dimension.id.clone())
            .ok_or_else(|| "No row was added.".to_owned())?;
        let names = source.target.names_text();
        if source.target.takes_names() && !names.is_empty() {
            edit.apply(RunSetAction::SetTarget {
                id: copy.clone(),
                text: names,
            })?;
        }
        edit.apply(RunSetAction::SetValues {
            id: copy.clone(),
            text: source.values_text(),
        })?;
        edit.apply(RunSetAction::Rename {
            id: copy.clone(),
            name: name.clone(),
        })?;
        if !source.enabled {
            edit.apply(RunSetAction::SetEnabled {
                id: copy.clone(),
                enabled: false,
            })?;
        }
        // Under the row it copies.
        let below = edit
            .state()
            .index_of(&source.id)
            .map_or(0, |index| index + 1);
        let at = edit.state().dimensions.len() - 1;
        for _ in below..at {
            edit.apply(RunSetAction::MoveDimension {
                id: copy.clone(),
                later: false,
            })?;
        }
        for (corner, text) in &corner_values {
            edit.apply(RunSetAction::SetCornerValue {
                id: corner.clone(),
                dimension_id: copy.clone(),
                text: text.clone(),
            })?;
        }
        added = Some(copy);
        Ok(format!("Duplicated {} as {name}", source.name))
    });
    if landed.is_ok() {
        select_axis(cx, added);
    }
}

/// The corner whose column holds the table's selected cell.
pub(crate) fn selected_corner(cx: &Cx<'_, SimulateFeature>) -> Option<String> {
    let column = cx.state.run_set.axes.table.selected_column()?;
    corner_of_column(&cx.model.sim_setup.run_set, column).map(str::to_owned)
}

/// The id of the corner whose values stand in the table's `column`.
fn corner_of_column(state: &RunSetState, column: usize) -> Option<&str> {
    let corner = state
        .corners
        .get(column.checked_sub(first_corner(state))?)?;
    Some(corner.id.as_str())
}

/// Select the box of the corner `id`, so the table and the Corner menu stand
/// on it.
fn select_corner(cx: &mut Cx<'_, SimulateFeature>, id: &str) {
    let Some(index) = cx
        .model
        .sim_setup
        .run_set
        .corners
        .iter()
        .position(|corner| corner.id == id)
    else {
        return;
    };
    let column = first_corner(&cx.model.sim_setup.run_set) + index;
    cx.state.selected_run_set_dimension = None;
    let page = &mut cx.state.run_set.axes;
    let selection = Selection {
        row: 0,
        key: Some(RowKey::Text("enabled".to_owned())),
        column: Some(column),
    };
    page.table.select(0, selection.key.clone());
    page.table.selection = Some(selection);
    page.reveal = true;
}

/// Add a corner holding `sample`, switched on, as one step of Undo, and
/// select it, saying so on the status line: "Added the corner Trial 8 of
/// Run 3." Refused, in a notice too, where the run set refuses it.
pub(crate) fn add_trial_corner(
    cx: &mut Cx<'_, SimulateFeature>,
    sample: MonteCarloSample,
) -> Result<(), String> {
    let mut added = None;
    commit_edit(cx, |edit| {
        let before = edit.state().clone();
        let action = RunSetAction::AddTrialCorner {
            sample: Box::new(sample),
        };
        edit.apply(action.clone())?;
        let corner = edit
            .state()
            .corners
            .last()
            .ok_or_else(|| "The trial was not added as a corner.".to_owned())?;
        added = Some((corner.id.clone(), corner.name.clone()));
        Ok(action.describe(&before, edit.state()))
    })?;
    if let Some((id, name)) = added {
        select_corner(cx, &id);
        cx.wb.prompt(format!("Added the corner {name}."));
    }
    Ok(())
}

/// What each supply row that names several sources sets them to, a sentence a
/// row, where the point table has no column for each: the design does not
/// state every one's voltage as a number.
pub(super) fn supply_facts(state: &RunSetState, points: &PlanParticipation) -> Vec<String> {
    let rows = state.enabled_dimensions().filter_map(|axis| {
        let [first, others @ ..] = axis.target.supply_sources() else {
            return None;
        };
        (!others.is_empty() && points.supplies.sources(axis).is_none()).then(|| {
            format!(
                "{}: {first} takes each listed voltage, and {} {} ratio to it.",
                axis.name,
                others.join(", "),
                if others.len() == 1 {
                    "keeps its"
                } else {
                    "keep their"
                }
            )
        })
    });
    rows.collect()
}

/// Each trial a corner holds that the circuit may no longer reproduce, a
/// warning a line under the table.
pub(super) fn trial_warnings(ui: &mut Ui, state: &RunSetState, design: Option<ContentDigest>) {
    let changed = state
        .corners
        .iter()
        .filter_map(|corner| corner.sample.as_ref())
        .filter(|sample| sample.circuit_changed(design));
    for sample in changed {
        problem_line(ui, Problem::Warning, &circuit_changed(sample));
    }
}

/// Select the axis `id` on every surface and show its row.
pub(super) fn select_axis(cx: &mut Cx<'_, SimulateFeature>, id: Option<String>) {
    cx.state.selected_run_set_dimension = id;
    cx.state.run_set.axes.reveal = true;
}

/// Move the axis `id` one row up (`later` false) or down.
pub(super) fn move_axis(cx: &mut Cx<'_, SimulateFeature>, id: &str, later: bool) {
    let _ = commit_one(
        cx,
        RunSetAction::MoveDimension {
            id: id.to_owned(),
            later,
        },
    );
}

/// Put a copy of the corner `id` after the last corner: its values, the
/// trial it holds and whether it is on, under a name of its own, as one step
/// of Undo.
pub(super) fn duplicate_corner(cx: &mut Cx<'_, SimulateFeature>, id: &str) {
    let state = &cx.model.sim_setup.run_set;
    let Some(source) = state.corner(id).cloned() else {
        return;
    };
    let name = unique_copy_name(&source.name, |name| {
        state
            .corners
            .iter()
            .any(|corner| corner.name.eq_ignore_ascii_case(name))
    });
    let _ = commit_edit(cx, |edit| {
        edit.apply(match &source.sample {
            Some(sample) => RunSetAction::AddTrialCorner {
                sample: Box::new(sample.clone()),
            },
            None => RunSetAction::AddCorner { name: name.clone() },
        })?;
        let copy = edit
            .state()
            .corners
            .last()
            .map(|corner| corner.id.clone())
            .ok_or_else(|| "No corner was added.".to_owned())?;
        if source.sample.is_some() {
            edit.apply(RunSetAction::RenameCorner {
                id: copy.clone(),
                name: name.clone(),
            })?;
        }
        for (axis, value) in source.values() {
            edit.apply(RunSetAction::SetCornerValue {
                id: copy.clone(),
                dimension_id: axis.to_owned(),
                text: value.lexical.clone(),
            })?;
        }
        if !source.enabled {
            edit.apply(RunSetAction::SetCornerEnabled {
                id: copy,
                enabled: false,
            })?;
        }
        Ok(format!("Duplicated corner {} as {name}", source.name))
    });
}

/// Append a corner with its name open for entry and each value set to its
/// axis's first value, as one step of Undo.
pub(super) fn add_corner(cx: &mut Cx<'_, SimulateFeature>) {
    let state = &cx.model.sim_setup.run_set;
    let name = (1..)
        .map(|number| format!("corner_{number}"))
        .find(|name| {
            !state
                .corners
                .iter()
                .any(|corner| corner.name.eq_ignore_ascii_case(name))
        })
        .unwrap_or_else(|| "corner".to_owned());
    let firsts = state
        .dimensions
        .iter()
        .filter_map(|dimension| {
            let first = dimension.values().first()?;
            Some((dimension.id.clone(), first.lexical.clone()))
        })
        .collect::<Vec<_>>();
    let mut added = None;
    let landed = commit_edit(cx, |edit| {
        edit.apply(RunSetAction::AddCorner { name: name.clone() })?;
        let corner = edit
            .state()
            .corners
            .last()
            .map(|corner| corner.id.clone())
            .ok_or_else(|| "No corner was added.".to_owned())?;
        for (axis, text) in &firsts {
            edit.apply(RunSetAction::SetCornerValue {
                id: corner.clone(),
                dimension_id: axis.clone(),
                text: text.clone(),
            })?;
        }
        added = Some(corner);
        Ok(format!("Added corner {name}"))
    });
    if landed.is_ok()
        && let Some(corner) = added
    {
        open_cell(cx, Place::Head { corner });
    }
}

/// A corner for each of `sections` of the model file `file`, named after
/// the section and reading it on the file's row, with each other row's
/// first value, as `add_corner` gives them; as one step of Undo. Where the
/// test has no row for the file, one is added first and left empty, so the
/// swept point stays the nominal one whatever sections the test chooses.
pub(super) fn add_corners_from_sections(
    cx: &mut Cx<'_, SimulateFeature>,
    file: &str,
    sections: &[String],
) {
    if sections.is_empty() {
        return;
    }
    let state = &cx.model.sim_setup.run_set;
    let row = state
        .dimensions
        .iter()
        .find(|dimension| {
            dimension
                .target
                .model_file()
                .is_some_and(|held| held.eq_ignore_ascii_case(file))
        })
        .map(|dimension| dimension.id.clone());
    let chooses = cx
        .model
        .model_library_manager
        .get_library(file)
        .is_some_and(|library| {
            crate::state::model_library::corners_read(
                library,
                &cx.model.sim_setup.model_file_choices,
            )
            .into_iter()
            .flatten()
            .next()
            .is_some()
        });
    // A test that chooses none of the file's sections has none to follow.
    let nominal = if chooses {
        String::new()
    } else {
        sections[0].clone()
    };
    let firsts = state
        .dimensions
        .iter()
        .filter_map(|dimension| {
            let first = dimension.values().first()?;
            Some((dimension.id.clone(), first.lexical.clone()))
        })
        .collect::<Vec<_>>();
    let mut added = None;
    let landed = commit_edit(cx, |edit| {
        let row = match &row {
            Some(row) => row.clone(),
            None => {
                edit.apply(RunSetAction::AddDimension(
                    rspice_simulation_contract::run_set::RunSetDimensionKind::ModelSection,
                ))?;
                let id = edit
                    .state()
                    .dimensions
                    .last()
                    .map(|dimension| dimension.id.clone())
                    .ok_or_else(|| "No row was added.".to_owned())?;
                edit.apply(RunSetAction::SetTarget {
                    id: id.clone(),
                    text: file.to_owned(),
                })?;
                edit.apply(RunSetAction::Rename {
                    id: id.clone(),
                    name: file.to_owned(),
                })?;
                edit.apply(RunSetAction::SetValues {
                    id: id.clone(),
                    text: nominal.clone(),
                })?;
                id
            }
        };
        for section in sections {
            let taken = |name: &str| {
                edit.state()
                    .corners
                    .iter()
                    .any(|corner| corner.name.eq_ignore_ascii_case(name))
            };
            let name = if taken(section) {
                (2_u32..)
                    .map(|count| format!("{section} ({count})"))
                    .find(|name| !taken(name))
                    .unwrap_or_else(|| section.clone())
            } else {
                section.clone()
            };
            edit.apply(RunSetAction::AddCorner { name })?;
            let corner = edit
                .state()
                .corners
                .last()
                .map(|corner| corner.id.clone())
                .ok_or_else(|| "No corner was added.".to_owned())?;
            edit.apply(RunSetAction::SetCornerValue {
                id: corner.clone(),
                dimension_id: row.clone(),
                text: section.clone(),
            })?;
            for (axis, text) in firsts.iter().filter(|(axis, _)| *axis != row) {
                edit.apply(RunSetAction::SetCornerValue {
                    id: corner.clone(),
                    dimension_id: axis.clone(),
                    text: text.clone(),
                })?;
            }
            added = Some(corner);
        }
        Ok(match sections {
            [one] => format!("Added corner {one}"),
            many => format!("Added {} corners from the sections of {file}", many.len()),
        })
    });
    if landed.is_ok()
        && let Some(corner) = added
    {
        select_corner(cx, &corner);
    }
}

/// What a paste does with the selected cell: a name, what an axis sets, its
/// values (a column of them pasted from a sheet reads as a list) or a
/// corner's value.
fn paste(cx: &mut Cx<'_, SimulateFeature>, text: &str) {
    let state = &cx.model.sim_setup.run_set;
    let table = &cx.state.run_set.axes.table;
    let (Some(row), Some(column)) = (table.selected_row(), table.selected_column()) else {
        return;
    };
    let Some(place) = place_at(state, row, column) else {
        return;
    };
    let text = match place {
        Place::Axis {
            field: Field::Values,
            ..
        } => text.trim().to_owned(),
        _ => text.lines().next().unwrap_or_default().trim().to_owned(),
    };
    let _ = close_cell(
        cx,
        OpenCell {
            place,
            text,
            focus: false,
        },
    );
}

/// The id egui keeps the open row or head menu's state under.
fn row_menu_id() -> egui::Id {
    egui::Id::new((TABLE_ID, "menu"))
}

/// The menu that is up: an axis's row menu, or a corner's head menu.
fn menu(ui: &Ui, cx: &mut Cx<'_, SimulateFeature>) {
    let Some(menu) = cx.state.run_set.axes.menu.clone() else {
        return;
    };
    #[derive(Clone, Copy)]
    enum Choice {
        Duplicate,
        Up,
        Down,
        Paste,
        Delete,
        Rename,
    }
    let state = &cx.model.sim_setup.run_set;
    let at = match &menu {
        Menu::Axis { at, .. } | Menu::Corner { at, .. } => *at,
    };
    let place = match &menu {
        Menu::Axis { axis, .. } => state
            .index_of(axis)
            .map(|index| (index, state.dimensions.len())),
        Menu::Corner { .. } => None,
    };
    // Delete greyed where it would leave an analysis running nowhere: on
    // the rows the menu's row reaches, or on its corner.
    let delete_refusal = match &menu {
        Menu::Axis { axis, .. } => {
            let reached = row_of_axis(state, axis).map_or_else(
                || vec![axis.clone()],
                |row| together(&cx.state.run_set.axes.table, state, row),
            );
            leaves_an_analysis_nowhere(
                cx.model,
                reached
                    .into_iter()
                    .map(|id| RunSetAction::RemoveDimension { id }),
            )
        }
        Menu::Corner { corner, .. } => leaves_an_analysis_nowhere(
            cx.model,
            [RunSetAction::RemoveCorner { id: corner.clone() }],
        ),
    };
    let menu_id = row_menu_id();
    let mut chosen = None;
    crate::ui::widgets::menu_popup_at(
        menu_id,
        ui.ctx().clone(),
        egui::PopupAnchor::Position(at),
        ui.layer_id(),
    )
    .open_memory(None::<egui::SetOpenCommand>)
    .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
    .show(|ui| match &menu {
        Menu::Axis { .. } => {
            if ui.button("Duplicate").clicked() {
                chosen = Some(Choice::Duplicate);
            }
            let (index, count) = place.unwrap_or((0, 0));
            if ui
                .add_enabled(index > 0, egui::Button::new("Move up"))
                .clicked()
            {
                chosen = Some(Choice::Up);
            }
            if ui
                .add_enabled(index + 1 < count, egui::Button::new("Move down"))
                .clicked()
            {
                chosen = Some(Choice::Down);
            }
            ui.separator();
            if ui
                .add(egui::Button::new("Paste").shortcut_text("Ctrl+V"))
                .clicked()
            {
                chosen = Some(Choice::Paste);
            }
            ui.separator();
            let delete = ui.add_enabled(
                delete_refusal.is_none(),
                egui::Button::new("Delete").shortcut_text("Del"),
            );
            match &delete_refusal {
                Some(why) => {
                    delete.menu_row_reason(why.as_str());
                }
                None if delete.clicked() => chosen = Some(Choice::Delete),
                None => {}
            }
        }
        Menu::Corner { .. } => {
            if ui.button("Rename").clicked() {
                chosen = Some(Choice::Rename);
            }
            if ui.button("Duplicate").clicked() {
                chosen = Some(Choice::Duplicate);
            }
            ui.separator();
            let delete = ui.add_enabled(delete_refusal.is_none(), egui::Button::new("Delete"));
            match &delete_refusal {
                Some(why) => {
                    delete.menu_row_reason(why.as_str());
                }
                None if delete.clicked() => chosen = Some(Choice::Delete),
                None => {}
            }
        }
    });
    if !egui::Popup::is_id_open(ui.ctx(), menu_id) || chosen.is_some() {
        egui::Popup::close_id(ui.ctx(), menu_id);
        cx.state.run_set.axes.menu = None;
    }
    let Some(chosen) = chosen else {
        return;
    };
    match menu {
        Menu::Axis { axis, .. } => match chosen {
            Choice::Duplicate => duplicate_axis(cx, &axis),
            Choice::Up => move_axis(cx, &axis, false),
            Choice::Down => move_axis(cx, &axis, true),
            Choice::Paste => {
                paste::request(ui.ctx(), cx.state.run_set.axes.table.paste_owner(TABLE_ID));
            }
            Choice::Delete => {
                let state = &cx.model.sim_setup.run_set;
                let table = &cx.state.run_set.axes.table;
                let reached = row_of_axis(state, &axis)
                    .map_or_else(|| vec![axis.clone()], |row| together(table, state, row));
                delete_axes(cx, &reached);
            }
            Choice::Rename => {}
        },
        Menu::Corner { corner, .. } => match chosen {
            Choice::Rename => open_cell(cx, Place::Head { corner }),
            Choice::Duplicate => duplicate_corner(cx, &corner),
            Choice::Delete => {
                let _ = commit_one(cx, RunSetAction::RemoveCorner { id: corner });
            }
            Choice::Up | Choice::Down | Choice::Paste => {}
        },
    }
}
