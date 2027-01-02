//! The Optimization page: how the run searches, the test's tunable
//! variables with their bounds, and the goals set on its outputs, each with
//! the best value the last optimization found.
//!
//! The variables are the ones ticked Tunable on the Variables page, with
//! their value as the start and their Min and Max as the bounds; nothing
//! about them is kept here. A goal reads one of the test's outputs. Every
//! edit is one run-set transaction, so it is one step of Undo.

use egui::{Key, Ui};
use rspice_simulation_contract::run_set::{
    GoalKind, OptimizationEdit, OptimizationGoal, OptimizationMethod, OptimizationSetup,
    RunSetAction,
};
use rspice_vocabulary::quantity::StatedUnit;

use rspice_ui_kit::panels::{
    panel_body, property_row_control, property_row_number_input, section_header,
    section_header_words,
};

use crate::product::{DesignVariableId, SavedOutputId, SimulationPlanId};
use crate::state::{
    AnalysisResultFamilyMetadata, AnalysisType, DesignVariable, DesignVariableQuantity,
    PreparedRunReceipt, SimulationPage,
};
use crate::ui::widgets::table::{
    CELL_PAD, Cell, CellEditor, Column, DataTable, EditOutcome, RowKey, SortKey, TABLE_EDGE_INSET,
    TableState, TextRun, fitted_standard_width,
};
use crate::ui::widgets::{Problem, SegmentedWidth, menu_radio_rows, segmented};
use crate::workbench::app_state::Model;
use crate::workbench::framework::feature::Cx;
use crate::workbench::simulate::{SimulateFeature, record_plan_refusal};

use super::super::{page_kit, page_variables};
use super::commit_one;

#[cfg(test)]
mod tests;

const VARIABLES_ID: &str = "workbench.simulate.run_set.tunable";
const GOALS_ID: &str = "workbench.simulate.run_set.goals";

/// What a number's field holds while it is typed in, and why it was refused.
type TypedText = (String, Option<String>);

/// What the page keeps between frames: the tables' selection and scroll,
/// the cell open for entry, and the picker that is up.
#[derive(Debug, Clone, Default)]
pub(crate) struct OptimizationPage {
    variables: TableState,
    goals: TableState,
    open: Option<OpenCell>,
    picker: Option<Picker>,
    /// What Steps holds while it is typed in, and why it was refused.
    steps: Option<TypedText>,
    /// The same for Seed.
    seed: Option<TypedText>,
    /// Add goal takes the keyboard when the bar is next drawn: where a
    /// press on "no goals set" lands.
    pub(super) focus_add_goal: bool,
}

/// Why the page's refused text was refused, while its field still holds it.
pub(super) fn refused_field(page: &OptimizationPage) -> Option<String> {
    [&page.steps, &page.seed]
        .into_iter()
        .flatten()
        .find_map(|(_, refused)| refused.clone())
        .or_else(|| page.open.as_ref().and_then(OpenCell::refusal))
}

/// A goal's number cell open for entry.
#[derive(Debug, Clone)]
struct OpenCell {
    goal: String,
    field: NumberField,
    text: String,
    focus: bool,
    /// The text the run set last refused here, and why: said at the field
    /// while the field still holds it.
    refused: Option<(String, String)>,
}

impl OpenCell {
    /// Why the field's text was refused, while it still holds that text.
    fn refusal(&self) -> Option<String> {
        self.refused
            .as_ref()
            .filter(|(text, _)| *text == self.text)
            .map(|(_, reason)| reason.clone())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NumberField {
    Target,
    Weight,
}

/// A picker up over a goal's cell, or the row menu.
#[derive(Debug, Clone)]
struct Picker {
    goal: String,
    kind: PickerKind,
    at: egui::Pos2,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PickerKind {
    Output,
    Goal,
    Row,
}

/// The goals table's columns, in order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GoalCol {
    Output,
    Goal,
    Target,
    Weight,
    Best,
    Status,
}

const GOAL_COLS: [GoalCol; 6] = [
    GoalCol::Output,
    GoalCol::Goal,
    GoalCol::Target,
    GoalCol::Weight,
    GoalCol::Best,
    GoalCol::Status,
];

impl GoalCol {
    const fn head(self) -> &'static str {
        match self {
            Self::Output => "Output",
            Self::Goal => "Goal",
            Self::Target => "Target",
            Self::Weight => "Weight",
            Self::Best => "Best",
            Self::Status => "Status",
        }
    }

    const fn numeric(self) -> bool {
        matches!(self, Self::Target | Self::Weight | Self::Best)
    }
}

/// The tunable variables table's heads, and which hold numbers.
const VARIABLE_COLS: [(&str, bool); 6] = [
    ("Variable", false),
    ("Start", true),
    ("Min", true),
    ("Max", true),
    ("Best", true),
    ("Status", false),
];

/// One output a goal can read: its name, the unit its value is in, and the
/// goal its Verify limit offers.
#[derive(Debug, Clone)]
pub(super) struct OutputChoice {
    pub(super) id: SavedOutputId,
    pub(super) name: String,
    unit: String,
    pub(super) limit: Option<(GoalKind, f64)>,
}

struct VariableRow {
    name: String,
    quantity: DesignVariableQuantity,
    start: String,
    min: String,
    max: String,
    best: Option<f64>,
    /// The bound the best value stands on.
    pinned: Option<&'static str>,
}

struct GoalRow {
    id: String,
    output: Option<OutputChoice>,
    goal: OptimizationGoal,
    best: Option<Reading>,
}

/// What a goal's output read in the last optimization.
#[derive(Debug, Clone, Copy)]
struct Reading {
    /// At the best candidate.
    best: f64,
    /// At the first, which is the start.
    start: f64,
}

/// What the last optimization of this test found.
#[derive(Debug, Clone, Default)]
pub(super) struct Best {
    pub(super) variables: Vec<(String, f64)>,
    /// What each goal's output read, by output name.
    readings: Vec<(String, Reading)>,
}

impl Best {
    /// What the newest run of the test `plan` holding an optimization found.
    pub(super) fn of(model: &Model, plan: SimulationPlanId) -> Self {
        // Retained runs stand newest first.
        for run in &model.simulation.retained.runs {
            if run
                .prepared_receipt()
                .and_then(PreparedRunReceipt::simulation_plan_id)
                != Some(plan)
            {
                continue;
            }
            let found = run.analyses.iter().find_map(|analysis| {
                match (&analysis.analysis_type, analysis.family_metadata.as_ref()) {
                    (
                        AnalysisType::Optimization,
                        Some(AnalysisResultFamilyMetadata::Optimization {
                            best_cost,
                            best_variables,
                            ..
                        }),
                    ) => Some((analysis, *best_cost, best_variables)),
                    _ => None,
                }
            });
            let Some((analysis, best_cost, variables)) = found else {
                continue;
            };
            let traces = || {
                analysis
                    .waveforms
                    .iter()
                    .map(AsRef::<rspice_results::waveform::RetainedWaveform>::as_ref)
            };
            let best_index = traces()
                .find(|waveform| waveform.name == "OPT_COST")
                .and_then(|cost| {
                    (0..cost.y.len()).find(|&index| {
                        cost.y.sample(index).map(f64::to_bits) == Some(best_cost.to_bits())
                    })
                });
            let prefix = rspice_results::optimization::history::GOAL_PREFIX;
            let readings = best_index.map_or_else(Vec::new, |index| {
                traces()
                    .filter_map(|waveform| {
                        let name = waveform.name.strip_prefix(prefix)?;
                        let at = |index| waveform.y.sample(index).filter(|read| read.is_finite());
                        let (best, start) = (at(index)?, at(0)?);
                        Some((name.to_owned(), Reading { best, start }))
                    })
                    .collect()
            });
            return Self {
                variables: variables
                    .iter()
                    .map(|(name, value)| (name.clone(), *value))
                    .collect(),
                readings,
            };
        }
        Self::default()
    }

    fn variable(&self, name: &str) -> Option<f64> {
        self.variables
            .iter()
            .find(|(held, _)| held.eq_ignore_ascii_case(name))
            .map(|(_, value)| *value)
    }

    fn reading(&self, output: &str) -> Option<Reading> {
        self.readings
            .iter()
            .find(|(held, _)| held == output)
            .map(|(_, value)| *value)
    }
}

/// The test's outputs, each with its unit and the goal its limit offers.
pub(super) fn output_choices(model: &Model) -> Vec<OutputChoice> {
    use rspice_results::specification::SpecificationComparison as Limit;
    let Some(data) =
        page_variables::plan_id(model).and_then(|plan| model.workspace.content.plan_data(plan))
    else {
        return Vec::new();
    };
    data.saved_outputs
        .iter()
        .map(|output| {
            let limit = data
                .specification_definitions
                .iter()
                .find(|definition| definition.output == Some(output.id))
                .and_then(|definition| match definition.comparison {
                    Limit::Minimum { limit } | Limit::Range { minimum: limit, .. } => {
                        Some((GoalKind::AtLeast, limit))
                    }
                    Limit::Maximum { limit } => Some((GoalKind::AtMost, limit)),
                    Limit::EqualWithin { target, .. } => Some((GoalKind::Target, target)),
                    Limit::Tracked => None,
                });
            OutputChoice {
                id: output.id,
                name: output.name.clone(),
                unit: output.value_unit(),
                limit,
            }
        })
        .collect()
}

pub(super) fn show(ui: &mut Ui, cx: &mut Cx<'_, SimulateFeature>) {
    let Some(plan) = page_variables::plan_id(cx.model) else {
        return;
    };
    let digits = page_variables::significant_digits(cx.model);
    let best = Best::of(cx.model, plan);
    let outputs = output_choices(cx.model);
    panel_body(ui, |ui| {
        section_header(ui, "Search", None);
        search(ui, cx);
        section_header_words(ui, "Tunable variables", Some("Ticked Tunable on Variables"));
        variables(ui, cx, plan, &best, digits);
        section_header(ui, "Goals", None);
        goals(ui, cx, &outputs, &best, digits);
    });
    pickers(ui, cx, &outputs);
}

/// A typed whole number of the search: `held` until it is typed over, its
/// text kept in `slot` meanwhile, committed as the edit `read` makes of it
/// when the field lets go, or refused there with its reason.
fn whole_number_row<N: std::str::FromStr + PartialEq + Copy + std::fmt::Display>(
    ui: &mut Ui,
    cx: &mut Cx<'_, SimulateFeature>,
    label: &str,
    hint: &str,
    slot: fn(&mut OptimizationPage) -> &mut Option<TypedText>,
    held: N,
    read: impl FnOnce(Option<N>) -> Result<OptimizationEdit, &'static str>,
) {
    let typed = slot(&mut cx.state.run_set.optimization).take();
    let was_typed = typed.is_some();
    let (mut text, refused) = typed.unwrap_or_else(|| (held.to_string(), None));
    let response = property_row_number_input(ui, label, &mut text, refused.is_some());
    let response = response.on_hover_text(refused.as_deref().unwrap_or(hint));
    let escaped = ui.input(|input| input.key_pressed(Key::Escape));
    // A field that lost the keyboard while the page was not drawn commits
    // the first time it is drawn again.
    let released = response.lost_focus()
        || (was_typed && refused.is_none() && !response.has_focus())
        || (response.has_focus() && ui.input(|input| input.key_pressed(Key::Enter)));
    if released && !escaped {
        let number = text.trim().parse::<N>().ok();
        if number == Some(held) {
            return;
        }
        match read(number) {
            Ok(change) => edit(cx, change),
            Err(reason) => {
                record_plan_refusal(cx, reason.to_owned());
                *slot(&mut cx.state.run_set.optimization) = Some((text, Some(reason.to_owned())));
            }
        }
    } else if !escaped && (response.has_focus() || refused.is_some()) {
        *slot(&mut cx.state.run_set.optimization) = Some((text, refused));
    }
}

/// How the run searches: its method, how many candidates it may simulate,
/// the seed of a Global search, and whether it ends at the first candidate
/// that meets every goal.
fn search(ui: &mut Ui, cx: &mut Cx<'_, SimulateFeature>) {
    let setup = cx.model.sim_setup.run_set.optimization.clone();
    let mut chosen = OptimizationMethod::ALL
        .iter()
        .position(|method| *method == setup.method)
        .unwrap_or(0);
    let names = OptimizationMethod::ALL.map(OptimizationMethod::label);
    let picked = property_row_control(ui, "Method", |ui| {
        segmented(
            ui,
            "simulate.optimization.method",
            &names,
            &mut chosen,
            SegmentedWidth::Fitted,
        )
    });
    if picked {
        edit(
            cx,
            OptimizationEdit::SetMethod(OptimizationMethod::ALL[chosen]),
        );
    }

    whole_number_row(
        ui,
        cx,
        "Steps",
        "The most candidates the run simulates.",
        |page| &mut page.steps,
        setup.steps,
        |steps| match steps {
            Some(steps) if steps > 0 => Ok(OptimizationEdit::SetSteps(steps)),
            _ => Err("Steps must be a whole number of 1 or more."),
        },
    );
    if setup.method == OptimizationMethod::Global {
        whole_number_row(
            ui,
            cx,
            "Seed",
            "The seed the search draws its candidates from: the same seed tries the same ones.",
            |page| &mut page.seed,
            setup.seed,
            |seed| {
                seed.map(OptimizationEdit::SetSeed)
                    .ok_or("The seed must be a whole number of 0 or more.")
            },
        );
    } else {
        cx.state.run_set.optimization.seed = None;
    }

    let mut stop = setup.stop_when_met;
    let changed = property_row_control(ui, "Stop when every goal is met", |ui| {
        // The switch is a control tall, which may be taller than the field:
        // it is centred on the field, so on the label, as the fields above.
        let field = ui.max_rect();
        let tall = crate::ui::tokens::Tokens::get(ui.ctx()).metrics.ctl_h;
        let rect = egui::Rect::from_center_size(
            field.center(),
            egui::vec2(field.width(), tall.max(field.height())),
        );
        ui.scope_builder(
            egui::UiBuilder::new()
                .max_rect(rect)
                .layout(egui::Layout::left_to_right(egui::Align::Center)),
            |ui| page_kit::switch_cell(ui, "Stop when every goal is met", &mut stop).changed(),
        )
        .inner
    });
    if changed {
        edit(cx, OptimizationEdit::SetStopWhenMet(stop));
    }
    if setup.stop_when_met
        && let Some(goal) = setup.endless_goal()
    {
        let sentence = format!(
            "This run has a {} goal, which is never met, so the run goes on until the search \
             settles or its steps are used.",
            goal.kind.label()
        );
        let _ = page_kit::note_line(ui, &sentence, page_kit::Tone::Dim);
    }
}

/// The variables the run tunes, as the Variables page holds them.
fn variables(
    ui: &mut Ui,
    cx: &mut Cx<'_, SimulateFeature>,
    plan: SimulationPlanId,
    best: &Best,
    digits: usize,
) {
    let rows: Vec<VariableRow> = page_variables::listed_variables(cx.model, plan)
        .iter()
        .filter(|variable| variable.tunable)
        .map(|variable| {
            let (min, max) = variable
                .allowed_range
                .as_ref()
                .map(|range| (range.minimum.clone(), range.maximum.clone()))
                .unwrap_or_default();
            let best = best.variable(&variable.name);
            let bound = |text: &str| {
                rspice_simulation_contract::design_variable_quantity::read_number(
                    text,
                    variable.quantity,
                )
                .ok()
            };
            let pinned = best.and_then(|value| {
                let on = |edge: Option<f64>| {
                    edge.is_some_and(|edge| (value - edge).abs() <= edge.abs() * 1e-6)
                };
                if on(bound(&min)) {
                    Some("At its Min")
                } else if on(bound(&max)) {
                    Some("At its Max")
                } else {
                    None
                }
            });
            VariableRow {
                name: variable.name.clone(),
                quantity: variable.quantity,
                start: variable.expression.clone(),
                min,
                max,
                best,
                pinned,
            }
        })
        .collect();
    if rows.is_empty() {
        let _ = page_kit::card_empty(
            ui,
            "No variable is ticked Tunable. Tick one on the Variables page.",
        );
        return;
    }
    let cells: Vec<Vec<Cell>> = rows
        .iter()
        .map(|row| {
            let bound = |text: &str| {
                if text.trim().is_empty() {
                    Cell::empty()
                } else {
                    page_variables::bound_cell(text, row.quantity)
                }
            };
            let unbounded = row.min.trim().is_empty() || row.max.trim().is_empty();
            vec![
                Cell::text(row.name.clone()),
                page_variables::bound_cell(&row.start, row.quantity),
                bound(&row.min),
                bound(&row.max),
                row.best.map_or_else(Cell::empty, |value| {
                    page_variables::reading_cell(value, row.quantity, digits)
                }),
                match (unbounded, row.pinned) {
                    (true, _) => Cell::problem(
                        "Give it a Min and a Max on the Variables page",
                        Problem::Failure,
                    ),
                    (false, Some(pinned)) => Cell::text(pinned),
                    (false, None) => Cell::empty(),
                },
            ]
        })
        .collect();
    let heads = VARIABLE_COLS.map(|(head, _)| head);
    let numeric = VARIABLE_COLS.map(|(_, numeric)| numeric);
    let columns = fitted_columns(ui, &heads, &numeric, &cells);
    let keys: Vec<RowKey> = rows
        .iter()
        .map(|row| RowKey::from(row.name.as_str()))
        .collect();
    let height = table_height(ui, rows.len());
    let page = &mut cx.state.run_set.optimization;
    let _ = DataTable::new(VARIABLES_ID, &columns, rows.len())
        .state(&mut page.variables)
        .keys(&keys)
        .standard_rows()
        .max_height(height)
        .show(ui, |index| cells[index].clone());
}

/// The goals, one row per goal, each on one of the test's outputs.
fn goals(
    ui: &mut Ui,
    cx: &mut Cx<'_, SimulateFeature>,
    outputs: &[OutputChoice],
    best: &Best,
    digits: usize,
) {
    let rows: Vec<GoalRow> = cx
        .model
        .sim_setup
        .run_set
        .optimization
        .goals
        .iter()
        .map(|goal| {
            let output = outputs
                .iter()
                .find(|output| output.id == goal.output)
                .cloned();
            let best = output
                .as_ref()
                .and_then(|output| best.reading(&output.name));
            GoalRow {
                id: goal.id.clone(),
                output,
                goal: goal.clone(),
                best,
            }
        })
        .collect();
    if rows.is_empty() {
        let _ = page_kit::card_empty(
            ui,
            if outputs.is_empty() {
                "No goals. Add an output on the Outputs page, then a goal on it."
            } else {
                "No goals. Add one on an output with Add goal."
            },
        );
        return;
    }
    let cells: Vec<Vec<Cell>> = rows.iter().map(|row| goal_cells(row, digits)).collect();
    let heads = GOAL_COLS.map(GoalCol::head);
    let numeric = GOAL_COLS.map(GoalCol::numeric);
    let columns = fitted_columns(ui, &heads, &numeric, &cells);
    let keys: Vec<RowKey> = rows
        .iter()
        .map(|row| RowKey::from(row.id.as_str()))
        .collect();

    let page = &mut cx.state.run_set.optimization;
    let mut open = page
        .open
        .take()
        .filter(|open| rows.iter().any(|row| row.id == open.goal));
    let refusal = open.as_ref().and_then(OpenCell::refusal);
    let editor = open.as_mut().and_then(|open| {
        let row = rows.iter().position(|row| row.id == open.goal)?;
        let field = match open.field {
            NumberField::Target => GoalCol::Target,
            NumberField::Weight => GoalCol::Weight,
        };
        let column = GOAL_COLS.iter().position(|col| *col == field)?;
        Some(CellEditor {
            row,
            column,
            text: &mut open.text,
            focus: std::mem::take(&mut open.focus),
        })
    });
    let height = ui.available_height();
    let response = DataTable::new(GOALS_ID, &columns, rows.len())
        .state(&mut page.goals)
        .keys(&keys)
        .cell_selection()
        .standard_rows()
        .max_height(height)
        .editing(editor)
        .editor_refusal(refusal.as_deref())
        .show(ui, |index| cells[index].clone());

    match response.edited {
        Some(EditOutcome::Cancel) => open = None,
        Some(EditOutcome::Commit | EditOutcome::Left) => {
            if let Some(typed) = open.take()
                && let Err(reason) = commit_number(cx, &rows, &typed)
            {
                open = Some(OpenCell {
                    focus: true,
                    refused: Some((typed.text.clone(), reason)),
                    ..typed
                });
            }
        }
        None => {}
    }
    if let Some((index, column)) = response.edit {
        let row = &rows[index];
        let at = ui
            .ctx()
            .input(|input| input.pointer.interact_pos())
            .unwrap_or_else(|| ui.min_rect().left_top());
        let picker = |kind| {
            Some(Picker {
                goal: row.id.clone(),
                kind,
                at,
            })
        };
        match GOAL_COLS.get(column) {
            Some(GoalCol::Output) => {
                cx.state.run_set.optimization.picker = picker(PickerKind::Output);
            }
            Some(GoalCol::Goal) => {
                cx.state.run_set.optimization.picker = picker(PickerKind::Goal);
            }
            Some(GoalCol::Target) if row.goal.kind.takes_target() => {
                open = Some(OpenCell {
                    goal: row.id.clone(),
                    field: NumberField::Target,
                    text: row
                        .goal
                        .target
                        .map(|target| written(target, unit(row)))
                        .unwrap_or_default(),
                    focus: true,
                    refused: None,
                });
            }
            Some(GoalCol::Weight) => {
                open = Some(OpenCell {
                    goal: row.id.clone(),
                    field: NumberField::Weight,
                    text: written(row.goal.weight, ""),
                    focus: true,
                    refused: None,
                });
            }
            _ => {}
        }
    }
    if let Some(request) = response.context_menu {
        cx.state.run_set.optimization.picker = Some(Picker {
            goal: rows[request.cell.row].id.clone(),
            kind: PickerKind::Row,
            at: request.position,
        });
    }
    let delete = response.delete && open.is_none();
    cx.state.run_set.optimization.open = open;
    if delete && let Some(row) = cx.state.run_set.optimization.goals.selected_row() {
        let id = rows[row].id.clone();
        edit(cx, OptimizationEdit::RemoveGoal { id });
    }
}

/// One goal's cells, in the table's order.
fn goal_cells(row: &GoalRow, digits: usize) -> Vec<Cell> {
    let unit = unit(row);
    let goal = &row.goal;
    let met = row.best.and_then(|read| {
        let scale = goal.scale(read.start);
        goal.met_by(read.best, OptimizationSetup::TARGET_TOLERANCE, scale)
    });
    let untargeted = goal.kind.takes_target() && goal.target.is_none();
    // Only a row that fails carries a mark, before the words that say what
    // to change; a goal met says nothing.
    let status = if row.output.is_none() {
        Cell::problem("Pick an output", Problem::Failure)
    } else if untargeted {
        Cell::problem("Give it a target", Problem::Failure)
    } else {
        match (met, row.best.and_then(|read| goal.shortfall(read.best))) {
            (Some(false), Some(miss)) => {
                let words = match goal.kind {
                    GoalKind::AtMost => "Over by",
                    GoalKind::Target => "Off by",
                    _ => "Short by",
                };
                let miss = reading_words(miss.abs(), unit, digits);
                Cell::problem(format!("{words} {miss}"), Problem::Warning)
            }
            _ => Cell::empty(),
        }
    };
    vec![
        match &row.output {
            Some(output) => Cell::text(output.name.clone()),
            None => Cell::faint("No output"),
        }
        .editable(),
        Cell::text(goal.kind.label()).editable(),
        match goal.target.filter(|_| goal.kind.takes_target()) {
            Some(target) => target_cell(goal.kind, target, unit).editable(),
            None if goal.kind.takes_target() => Cell::empty().editable(),
            None => Cell::absent(),
        },
        Cell::runs(vec![TextRun::Value(written(goal.weight, ""))])
            .sort_by(SortKey::Number(goal.weight))
            .editable(),
        row.best
            .map_or_else(Cell::empty, |read| reading_cell(read.best, unit, digits)),
        status,
    ]
}

fn unit(row: &GoalRow) -> &str {
    row.output
        .as_ref()
        .map_or("", |output| output.unit.as_str())
}

/// A reading in its unit at the readout digits: `48.73 MHz`.
fn reading_words(value: f64, unit: &str, digits: usize) -> String {
    rspice_results::number_format::fmt_column_reading(value, unit, digits)
}

/// A reading in the primary text, its unit (and prefix) muted.
fn reading_cell(value: f64, unit: &str, digits: usize) -> Cell {
    Cell::runs(muted_runs(&reading_words(value, unit, digits))).sort_by(SortKey::Number(value))
}

/// A goal's target as a limit is written: `≥ 60 dB`, `≤ 1.2 mA`, `50 MHz`,
/// its sign and unit muted.
fn target_cell(kind: GoalKind, target: f64, unit: &str) -> Cell {
    let bound = rspice_results::verification::format_bound(target, unit);
    let text = match kind {
        GoalKind::AtLeast => format!("\u{2265} {bound}"),
        GoalKind::AtMost => format!("\u{2264} {bound}"),
        _ => bound,
    };
    Cell::runs(muted_runs(&text)).sort_by(SortKey::Number(target))
}

/// `text` as runs: its numbers bright and what stands around them (a sign,
/// a prefix and a unit) muted.
pub(super) fn muted_runs(text: &str) -> Vec<TextRun> {
    let numeric = |ch: char| ch.is_ascii_digit() || matches!(ch, '.' | '-' | '\u{2212}');
    let mut runs = Vec::new();
    let mut rest = text;
    while !rest.is_empty() {
        let start = rest
            .find(|ch: char| ch.is_ascii_digit() || matches!(ch, '-' | '\u{2212}'))
            .unwrap_or(rest.len());
        if start > 0 {
            runs.push(TextRun::Muted(rest[..start].to_owned()));
        }
        rest = &rest[start..];
        let end = rest.find(|ch: char| !numeric(ch)).unwrap_or(rest.len());
        if end > 0 {
            runs.push(TextRun::Value(rest[..end].to_owned()));
        }
        rest = &rest[end..];
    }
    runs
}

/// A number as a cell opens for entry: every digit, with its unit.
fn written(value: f64, unit: &str) -> String {
    let plain = format!("{value}");
    let number = if plain.len() > 12 {
        format!("{value:e}")
    } else {
        plain
    };
    if unit.is_empty() {
        number
    } else {
        format!("{number} {unit}")
    }
}

/// Commit what was typed into a goal's Target or Weight, or say why not.
fn commit_number(
    cx: &mut Cx<'_, SimulateFeature>,
    rows: &[GoalRow],
    typed: &OpenCell,
) -> Result<(), String> {
    let Some(row) = rows.iter().find(|row| row.id == typed.goal) else {
        return Ok(());
    };
    let text = typed.text.trim();
    let unit = match typed.field {
        NumberField::Target => unit(row),
        NumberField::Weight => "",
    };
    let policy = cx.model.preferences.quantity_presentation_policy();
    let number = StatedUnit::of(unit).read_understood(text, policy, cx.wb.number_locale);
    let change = match (typed.field, number) {
        (NumberField::Target, _) if text.is_empty() => OptimizationEdit::SetGoalTarget {
            id: row.id.clone(),
            target: None,
        },
        (NumberField::Target, Ok(target)) => OptimizationEdit::SetGoalTarget {
            id: row.id.clone(),
            target: Some(target),
        },
        (NumberField::Weight, Ok(weight)) => OptimizationEdit::SetGoalWeight {
            id: row.id.clone(),
            weight,
        },
        (_, Err(error)) => {
            let reason = error.to_string();
            record_plan_refusal(cx, reason.clone());
            return Err(reason);
        }
    };
    commit_one(cx, RunSetAction::Optimization(change))
}

/// The output and goal pickers, and the row menu.
fn pickers(ui: &Ui, cx: &mut Cx<'_, SimulateFeature>, outputs: &[OutputChoice]) {
    let Some(picker) = cx.state.run_set.optimization.picker.clone() else {
        return;
    };
    let Some(goal) = cx
        .model
        .sim_setup
        .run_set
        .optimization
        .goal(&picker.goal)
        .cloned()
    else {
        cx.state.run_set.optimization.picker = None;
        return;
    };
    let menu_id = egui::Id::new((GOALS_ID, "picker"));
    let mut open = true;
    let mut chosen = None;
    crate::ui::widgets::menu_popup_at(
        menu_id,
        ui.ctx().clone(),
        egui::PopupAnchor::Position(picker.at),
        egui::LayerId::new(egui::Order::Foreground, menu_id),
    )
    .open_bool(&mut open)
    .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
    .show(|ui| match picker.kind {
        PickerKind::Output => {
            let names: Vec<&str> = outputs.iter().map(|output| output.name.as_str()).collect();
            let held = outputs
                .iter()
                .position(|output| output.id == goal.output)
                .unwrap_or(usize::MAX);
            if let Some(index) = menu_radio_rows(ui, &names, held, false) {
                chosen = Some(OptimizationEdit::SetGoalOutput {
                    id: goal.id.clone(),
                    output: outputs[index].id,
                })
                .filter(|_| index != held);
                ui.close();
            }
        }
        PickerKind::Goal => {
            let names = GoalKind::ALL.map(GoalKind::label);
            let held = GoalKind::ALL
                .iter()
                .position(|kind| *kind == goal.kind)
                .unwrap_or(usize::MAX);
            if let Some(index) = menu_radio_rows(ui, &names, held, false) {
                chosen = Some(OptimizationEdit::SetGoalKind {
                    id: goal.id.clone(),
                    kind: GoalKind::ALL[index],
                })
                .filter(|_| index != held);
                ui.close();
            }
        }
        PickerKind::Row => {
            if ui
                .add(egui::Button::new("Delete").shortcut_text("Del"))
                .clicked()
            {
                chosen = Some(OptimizationEdit::RemoveGoal {
                    id: goal.id.clone(),
                });
                ui.close();
            }
        }
    });
    if !open || chosen.is_some() {
        cx.state.run_set.optimization.picker = None;
    }
    if let Some(change) = chosen {
        edit(cx, change);
    }
}

/// Why Add goal cannot add one: the test has no output for a goal to read.
pub(super) fn add_goal_refusal(model: &Model) -> Option<&'static str> {
    let outputs = page_variables::plan_id(model)
        .and_then(|plan| model.workspace.content.plan_data(plan))
        .map_or(0, |data| data.saved_outputs.len());
    (outputs == 0).then_some(NO_OUTPUT_TO_READ)
}

/// What Add goal says where the test has no output for a goal to read.
const NO_OUTPUT_TO_READ: &str = "Add an output on the Outputs page first.";

/// Add a goal on the first output no goal reads yet (the first output when
/// every one is read), starting from its Verify limit, and open its Output
/// cell's picker at `at`.
pub(super) fn add_goal(cx: &mut Cx<'_, SimulateFeature>, at: egui::Pos2) {
    let outputs = output_choices(cx.model);
    let goals = &cx.model.sim_setup.run_set.optimization.goals;
    let Some(output) = outputs
        .iter()
        .find(|output| !goals.iter().any(|goal| goal.output == output.id))
        .or_else(|| outputs.first())
        .cloned()
    else {
        record_plan_refusal(cx, NO_OUTPUT_TO_READ);
        return;
    };
    let (kind, target) = output
        .limit
        .map_or((GoalKind::Minimize, None), |(kind, limit)| {
            (kind, Some(limit))
        });
    let added = commit_one(
        cx,
        RunSetAction::Optimization(OptimizationEdit::AddGoal {
            output: output.id,
            kind,
            target,
        }),
    );
    let goals = &cx.model.sim_setup.run_set.optimization.goals;
    if added.is_ok()
        && let Some(goal) = goals.last()
    {
        let (row, goal) = (goals.len() - 1, goal.id.clone());
        let page = &mut cx.state.run_set.optimization;
        page.goals.select(row, Some(RowKey::from(goal.as_str())));
        page.picker = Some(Picker {
            goal,
            kind: PickerKind::Output,
            at,
        });
    }
}

/// Write the last optimization's best values into the tunable variables'
/// values, as one step of Undo.
pub(super) fn use_best_values(cx: &mut Cx<'_, SimulateFeature>) {
    let Some(plan) = page_variables::plan_id(cx.model) else {
        return;
    };
    let best = Best::of(cx.model, plan);
    let digits = page_variables::significant_digits(cx.model);
    let mut updates: Vec<(DesignVariableId, String)> = Vec::new();
    let mut overrides = Vec::new();
    let mut said = Vec::new();
    for variable in page_variables::listed_variables(cx.model, plan) {
        if let Some(value) = best.variable(&variable.name) {
            said.push(format!(
                "{} = {}",
                variable.name,
                page_variables::resolved_text(value, variable.quantity, digits)
            ));
            let shared = cx
                .model
                .sim_setup
                .shared_variables
                .iter()
                .any(|held| held.id == variable.id);
            if shared {
                // A shared variable's best value becomes this test's own:
                // the shared value and every other test stay as they are.
                match own_value(&variable, written(value, "")) {
                    Ok(own) => overrides.push(own),
                    Err(reason) => {
                        record_plan_refusal(cx, reason);
                        return;
                    }
                }
            } else {
                updates.push((variable.id, written(value, "")));
            }
        }
    }
    if updates.is_empty() && overrides.is_empty() {
        record_plan_refusal(
            cx,
            "No optimization of this test has a best point yet.".to_owned(),
        );
        return;
    }
    let detail = format!("Used the best values: {}.", said.join(", "));
    if let Err(reason) = page_variables::commit(cx, plan, &detail, move |workspace, plan| {
        if !updates.is_empty() {
            workspace
                .content
                .update_design_variable_expressions(plan, &updates)?;
        }
        if !overrides.is_empty() {
            workspace.content.add_design_variables(plan, overrides)?;
        }
        Ok(())
    }) {
        record_plan_refusal(cx, reason);
    }
}

/// The shared variable `shared` as one of this test's own at `value`: the
/// value the test then runs with in place of the shared one.
fn own_value(shared: &DesignVariable, value: String) -> Result<DesignVariable, String> {
    DesignVariable::new(
        shared.name.clone(),
        value,
        shared.quantity,
        shared.description.clone(),
        shared.allowed_range.clone(),
        shared.tunable,
    )
}

/// Why Run will not optimize the active test, where that is known before a
/// run is prepared: the run's own check, so the run chip, Run's greyed
/// reason and the run say the same thing.
pub(crate) use rspice_app_runs::simulation::controller::OptimizationNotReady as NotReady;

/// Where a press on why Run will not optimize opens: `Open Variables at
/// rload`.
pub(crate) fn fix_words(why: &NotReady) -> String {
    match why {
        NotReady::Unbounded(name) | NotReady::Variable { name, .. } => {
            format!("Open Variables at {name}")
        }
        NotReady::NoGoals | NotReady::Goal(_) => "Open Optimization at its goals".to_owned(),
        NotReady::NoTunable => "Open Variables to tick one Tunable".to_owned(),
        NotReady::Search(_) => "Open Optimization".to_owned(),
    }
}

/// Why Run will not optimize the active test, asked in the order the run
/// asks. Nothing where the test is ready, or none is open.
pub(crate) fn not_ready(model: &Model) -> Option<NotReady> {
    rspice_app_runs::simulation::controller::optimization_not_ready(model)
}

/// Make ready the place that fixes why Run will not optimize the active
/// test, and return its page: the variable it names selected on Variables,
/// Variables where no variable is tunable, and Add goal on this page where
/// there is no goal.
pub(super) fn fix_page(cx: &mut Cx<'_, SimulateFeature>) -> SimulationPage {
    match not_ready(cx.model) {
        Some(NotReady::Unbounded(name) | NotReady::Variable { name, .. }) => {
            page_variables::reveal(cx, name);
            SimulationPage::Variables
        }
        Some(NotReady::NoTunable) => SimulationPage::Variables,
        Some(NotReady::NoGoals) => {
            cx.state.run_set.optimization.focus_add_goal = true;
            SimulationPage::Optimization
        }
        Some(NotReady::Goal(_) | NotReady::Search(_)) | None => SimulationPage::Optimization,
    }
}

/// Whether the last optimization of the active test has best values to use.
pub(super) fn has_best_values(model: &Model) -> bool {
    page_variables::plan_id(model).is_some_and(|plan| !Best::of(model, plan).variables.is_empty())
}

/// Apply one change to the optimization setup, as one step of Undo.
fn edit(cx: &mut Cx<'_, SimulateFeature>, change: OptimizationEdit) {
    let _ = commit_one(cx, RunSetAction::Optimization(change));
}

/// Columns as wide as the widest of their head and cells; the last takes
/// the rest. The first stands its words in from the table's edge, which is
/// further than a cell's pad, so it is that much wider.
pub(super) fn fitted_columns(
    ui: &Ui,
    heads: &[&str],
    numeric: &[bool],
    cells: &[Vec<Cell>],
) -> Vec<Column> {
    let last = heads.len() - 1;
    heads
        .iter()
        .zip(numeric)
        .enumerate()
        .map(|(index, (head, numeric))| {
            let edge = if index == 0 {
                (TABLE_EDGE_INSET - CELL_PAD).max(0.0)
            } else {
                0.0
            };
            let width =
                fitted_standard_width(ui, head, cells.iter().filter_map(|row| row.get(index)))
                    + edge;
            match (index == last, numeric) {
                (true, _) => Column::name(*head, width),
                (false, true) => Column::number(*head, width),
                (false, false) => Column::words(*head, width),
            }
        })
        .collect()
}

/// The height a table of `rows` rows takes: its head and every row, within
/// what is left of the page.
fn table_height(ui: &Ui, rows: usize) -> f32 {
    let t = crate::ui::tokens::Tokens::get(ui.ctx());
    (t.metrics.row_h * (rows as f32 + 1.0) + 2.0).min(ui.available_height())
}
