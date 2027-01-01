//! Every change the Outputs page makes to the test, each one step of Undo.

use rspice_results::specification::SpecificationComparison;
use rspice_simulation_contract::output_policy::{
    HdlSignals, KeptPoints, SavedCurrents, SavedPrecision, SimulationSavePolicy,
};
use rspice_simulation_contract::save_blocks::{SaveBlockKeep, SaveBlockTarget, with_rule};
use rspice_simulation_contract::saved_output::SavedOutputDisplayIntent;

use crate::product::{AnalysisInstanceId, SavedOutputId, SimulationPlanId};
use crate::state::{
    OutputSelectionMode, SavedOutput, SavedOutputCompatibility, SimulationPage,
    SpecificationDefinition,
};
use crate::workbench::app_state::Model;
use crate::workbench::app_state::design_history::SetupParts;
use crate::workbench::framework::command_registry::ids;
use crate::workbench::framework::feature::Cx;
use crate::workbench::simulate::{SimulateFeature, record_plan_refusal};
use crate::workbench::surfaces::verify::specification_edit::{
    edit_specifications, parse_limit, set_limit,
};
use crate::workbench::surfaces::verify::specifications::{measurement_name_for, new_definition};

use super::super::workflows::{commit_plan_change, unique_copy_name};
use super::{Col, NewRow, OpenCell, OutputsPage, RefusedCell, Row};

/// One choice in the Save panel.
#[derive(Debug, Clone, PartialEq)]
pub enum SaveChoice {
    /// What a run keeps beside the outputs.
    Mode(OutputSelectionMode),
    /// How many levels below the top "Save all" keeps signals of: `Some(0)`
    /// the top level alone, `None` every level.
    Levels(Option<u32>),
    /// Words typed for the levels below the top that are not a count.
    UnreadableLevels,
    /// Which currents "Save all" keeps.
    Currents(SavedCurrents),
    /// Whether "Save all" keeps each device's power.
    Power(bool),
    /// Whether "Save all" keeps each device's operating-point quantities.
    DeviceQuantities(bool),
    /// The precision a run keeps its waveforms in.
    Precision(SavedPrecision),
    /// Whether a run plots as it goes.
    PlotWhileRunning(bool),
    /// Whether a failed or stopped run keeps the waveforms it had.
    KeepFailedWaveforms(bool),
    /// Whether a run keeps every change on an event-driven net.
    DigitalEvents(bool),
    /// Which signals inside an HDL design a run keeps.
    HdlSignals(HdlSignals),
    /// Which of the points a transient solves its waveforms keep.
    KeptPoints(KeptPoints),
    /// The tolerances "Within a tolerance" keeps points to: a fraction and
    /// an amount in each signal's unit.
    Tolerance { relative: f64, absolute: f64 },
    /// The interval "At a fixed interval" keeps points at, in seconds.
    Interval(f64),
    /// Words typed for a number that are not one, and what to type.
    UnreadableNumber(&'static str),
    /// Each of these blocks kept at every level, skipped, or left to Keep
    /// and Depth (`None`).
    Blocks(Vec<SaveBlockTarget>, Option<SaveBlockKeep>),
    /// The runs a plan of this project keeps; `None` follows Preferences.
    RunsKept(Option<usize>),
    /// This project's cap on one run's disk; `None` follows Preferences.
    DiskPerRun(Option<u64>),
    /// Every choice back to its default, and the project's storage back to
    /// following Preferences; the block rules stay.
    RestoreDefaults,
}

/// The active plan, when it resolves.
pub(super) fn plan_id(model: &Model) -> Option<SimulationPlanId> {
    model
        .sim_setup
        .stable_analysis_plan()
        .ok()
        .map(|plan| plan.id())
}

fn outputs(model: &Model, plan_id: SimulationPlanId) -> &[SavedOutput] {
    model
        .workspace
        .content
        .plan_data(plan_id)
        .map_or(&[], |payload| payload.saved_outputs.as_slice())
}

fn output(model: &Model, id: SavedOutputId) -> Option<&SavedOutput> {
    outputs(model, plan_id(model)?)
        .iter()
        .find(|output| output.id == id)
}

/// The specification limiting `id`, when one does.
fn limit_of(model: &Model, id: SavedOutputId) -> Option<&SpecificationDefinition> {
    model
        .workspace
        .content
        .plan_data(plan_id(model)?)?
        .specification_definitions
        .iter()
        .find(|definition| definition.output == Some(id))
}

/// Set the block rules `targets` hold to `keep`, as one step of Undo.
fn apply_block_rules(
    cx: &mut Cx<'_, SimulateFeature>,
    targets: &[SaveBlockTarget],
    keep: Option<SaveBlockKeep>,
) {
    let Some(plan_id) = plan_id(cx.model) else {
        return;
    };
    let named = match targets {
        [SaveBlockTarget::Instance(path)] => path.to_string(),
        [SaveBlockTarget::Cell(cell)] => format!("every {cell}"),
        many => format!("{} blocks", many.len()),
    };
    let detail = match keep {
        Some(SaveBlockKeep::EveryLevel) => format!("A run saves every level inside {named}."),
        Some(SaveBlockKeep::Skip) => format!("A run skips {named} when saving."),
        None => format!("Keep and Depth decide what a run saves of {named}."),
    };
    commit_plan_change(
        cx,
        plan_id,
        SimulationPage::Outputs,
        &detail,
        |workspace, plan_id| {
            let payload = workspace
                .content
                .plan_data_mut(plan_id)
                .ok_or_else(|| "The open test has no outputs record.".to_owned())?;
            for target in targets {
                payload.save_blocks = with_rule(&payload.save_blocks, target, keep);
            }
            Ok(())
        },
    );
}

/// Apply one choice of the Save panel as one step of Undo.
pub fn apply_save_choice(cx: &mut Cx<'_, SimulateFeature>, choice: SaveChoice) {
    let mut policy = cx.model.sim_setup.save_policy;
    let detail = match choice {
        SaveChoice::RunsKept(runs) => {
            let bytes = cx.model.simulation.retained.disk_per_run_bytes;
            set_storage(cx, runs, bytes);
            return;
        }
        SaveChoice::DiskPerRun(bytes) => {
            let runs = cx.model.simulation.retained.retained_dataset_limit;
            set_storage(cx, runs, bytes);
            return;
        }
        SaveChoice::Blocks(targets, keep) => {
            apply_block_rules(cx, &targets, keep);
            return;
        }
        SaveChoice::UnreadableNumber(what) => {
            record_plan_refusal(cx, what);
            return;
        }
        SaveChoice::DigitalEvents(on) => {
            policy.digital_events = on;
            if on {
                "A run saves every change on an event-driven net.".to_owned()
            } else {
                "A run saves the event-driven nets its outputs read alone.".to_owned()
            }
        }
        SaveChoice::HdlSignals(signals) => {
            policy.hdl_signals = signals;
            match signals {
                HdlSignals::Ports => "A run records the ports of each digital module.".to_owned(),
                HdlSignals::Every { depth: None } => {
                    "A run records every signal of each digital module.".to_owned()
                }
                // The depth counts the module's own level; the panel counts
                // the levels below it.
                HdlSignals::Every { depth: Some(depth) } => match depth.get() - 1 {
                    0 => "A run records the top-level signals of each digital module.".to_owned(),
                    1 => {
                        "A run records the signals of each digital module to 1 level below its top."
                            .to_owned()
                    }
                    below => format!(
                        "A run records the signals of each digital module to {below} levels below its top."
                    ),
                },
            }
        }
        SaveChoice::KeptPoints(kept) => {
            policy.kept_points = kept;
            match kept {
                KeptPoints::EverySolved => "A transient keeps every point it solves.",
                KeptPoints::WithinTolerance => "A transient keeps its points within a tolerance.",
                KeptPoints::FixedInterval => "A transient keeps its points at a fixed interval.",
            }
            .to_owned()
        }
        SaveChoice::Tolerance { relative, absolute } => {
            if !(relative.is_finite() && relative > 0.0 && absolute.is_finite() && absolute > 0.0) {
                record_plan_refusal(cx, "Each tolerance must be greater than zero.");
                return;
            }
            policy.relative_tolerance = relative;
            policy.absolute_tolerance = absolute;
            "A transient keeps its points within new tolerances.".to_owned()
        }
        SaveChoice::Interval(interval) => {
            if !(interval.is_finite() && interval > 0.0) {
                record_plan_refusal(cx, "The interval must be greater than zero.");
                return;
            }
            policy.interval = Some(interval);
            "A transient keeps its points at a new interval.".to_owned()
        }
        SaveChoice::RestoreDefaults => {
            set_storage(cx, None, None);
            policy = SimulationSavePolicy::default();
            "A run saves what it saves by default.".to_owned()
        }
        SaveChoice::Mode(mode) => {
            policy.output_selection_mode = mode;
            match mode {
                OutputSelectionMode::SaveAll => {
                    "A run saves every node voltage and source current.".to_owned()
                }
                OutputSelectionMode::ExplicitOnly => "A run saves the outputs alone.".to_owned(),
            }
        }
        SaveChoice::Levels(levels) => {
            policy.levels = levels;
            match levels {
                None => "A run saves signals at every level.".to_owned(),
                Some(0) => "A run saves the top level's signals alone.".to_owned(),
                Some(1) => "A run saves signals down to one level below the top.".to_owned(),
                Some(below) => {
                    format!("A run saves signals down to {below} levels below the top.")
                }
            }
        }
        SaveChoice::UnreadableLevels => {
            record_plan_refusal(cx, super::save_panel::LEVELS_UNREAD);
            return;
        }
        SaveChoice::Currents(currents) => {
            policy.currents = currents;
            match currents {
                SavedCurrents::Selected => {
                    "A run saves source and two-terminal currents.".to_owned()
                }
                SavedCurrents::Sources => "A run saves source currents alone.".to_owned(),
                SavedCurrents::AllTerminals => {
                    "A run saves the current of every device terminal.".to_owned()
                }
            }
        }
        SaveChoice::Power(on) => {
            policy.power = on;
            if on {
                "A run saves each device's power.".to_owned()
            } else {
                "A run saves no device's power.".to_owned()
            }
        }
        SaveChoice::DeviceQuantities(on) => {
            policy.device_quantities = on;
            if on {
                "A run saves each device's operating-point quantities.".to_owned()
            } else {
                "A run saves no device's operating-point quantities.".to_owned()
            }
        }
        SaveChoice::Precision(precision) => {
            policy.precision = precision;
            match precision {
                SavedPrecision::Double => "A run keeps its waveforms in double precision.",
                SavedPrecision::Single => "A run keeps its waveforms in single precision.",
            }
            .to_owned()
        }
        SaveChoice::PlotWhileRunning(on) => {
            policy.live_streaming_enabled = on;
            if on {
                "A run plots while it runs.".to_owned()
            } else {
                "A run plots once it ends.".to_owned()
            }
        }
        SaveChoice::KeepFailedWaveforms(on) => {
            policy.retain_failure_diagnostics = on;
            if on {
                "A failed or stopped run keeps its waveforms.".to_owned()
            } else {
                "A failed or stopped run keeps no waveforms.".to_owned()
            }
        }
    };
    if policy == cx.model.sim_setup.save_policy {
        return;
    }
    let before = cx.model.setup_snapshot(SetupParts::SAVE_POLICY);
    let previous = cx.model.sim_setup.save_policy;
    cx.model.sim_setup.save_policy = policy;
    match cx
        .model
        .sim_setup
        .commit_active_plan_configuration_change(detail)
    {
        Ok(receipt) => {
            cx.model
                .record_setup_change(SimulationPage::Outputs.label(), before);
            cx.model.record_plan_receipt(receipt.status_line());
            cx.runs.preflight.invalidate();
        }
        Err(error) => {
            cx.model.sim_setup.save_policy = previous;
            record_plan_refusal(cx, error.to_string());
        }
    }
}

/// The project's own storage figures: the runs a plan keeps and the cap on
/// one run's disk, each `None` to follow Preferences. They are kept with the
/// project's results rather than in the plan, so they take no step of Undo;
/// the check is stale once they change, as the disk warning reads the cap.
fn set_storage(cx: &mut Cx<'_, SimulateFeature>, runs: Option<usize>, bytes: Option<u64>) {
    let retained = &mut cx.model.simulation.retained;
    if (retained.retained_dataset_limit, retained.disk_per_run_bytes) == (runs, bytes) {
        return;
    }
    retained.retained_dataset_limit = runs;
    retained.disk_per_run_bytes = bytes;
    cx.runs.preflight.invalidate();
}

/// Open `col` of `row` for entry, seeded with what it holds: the refused
/// text when the test refused the last entry there.
pub(super) fn open_cell(cx: &mut Cx<'_, SimulateFeature>, row: Row, col: Col) {
    if !matches!(col, Col::Name | Col::Expression | Col::Limit) {
        return;
    }
    let page = &cx.state.outputs;
    let refused = page
        .refused
        .as_ref()
        .filter(|refused| refused.row == row && refused.col == col)
        .map(|refused| refused.text.clone());
    let text = match (refused, row) {
        (Some(text), _) => text,
        (None, Row::New) => {
            let adding = page.adding.clone().unwrap_or_default();
            match col {
                Col::Name => adding.name,
                Col::Expression => adding.expression,
                _ => return,
            }
        }
        (None, Row::Stored(id)) => {
            let Some(output) = output(cx.model, id) else {
                return;
            };
            match col {
                Col::Name => output.name.clone(),
                Col::Expression => output.source_expression.clone(),
                _ => limit_of(cx.model, id).map_or_else(String::new, |limit| {
                    crate::workbench::surfaces::verify::specification_edit::limit_spelling(
                        &limit.comparison,
                        &limit.unit,
                        cx.model.preferences.quantity_presentation_policy(),
                        cx.wb.number_locale,
                    )
                }),
            }
        }
    };
    cx.state.outputs.open = Some(OpenCell {
        row,
        col,
        text,
        focus: true,
    });
}

/// Escape: the cell's words go back to what the test holds; a refused cell's
/// words go with them.
pub(super) fn cancel_cell(cx: &mut Cx<'_, SimulateFeature>, cell: &OpenCell) {
    let page = &mut cx.state.outputs;
    if page
        .refused
        .as_ref()
        .is_some_and(|refused| refused.row == cell.row && refused.col == cell.col)
    {
        page.refused = None;
    }
    if cell.row == Row::New
        && page
            .adding
            .as_ref()
            .is_some_and(|adding| adding.name.is_empty() && adding.expression.is_empty())
    {
        page.adding = None;
    }
    page.view.revision += 1;
}

/// Take the new row away, and whatever was typed into it.
pub(super) fn let_new_row_go(cx: &mut Cx<'_, SimulateFeature>) {
    let page = &mut cx.state.outputs;
    page.adding = None;
    if page.open.as_ref().is_some_and(|cell| cell.row == Row::New) {
        page.open = None;
    }
    if page
        .refused
        .as_ref()
        .is_some_and(|cell| cell.row == Row::New)
    {
        page.refused = None;
    }
    page.view.revision += 1;
}

/// Apply what was typed into `cell`, closed by Enter or Tab: the new row's
/// name carries on to its expression. A refusal keeps the words behind the
/// failure mark, with the reason, and is returned.
pub(super) fn close_cell(cx: &mut Cx<'_, SimulateFeature>, cell: OpenCell) -> Result<(), String> {
    close(cx, cell, true)
}

/// Apply what was typed into `cell`, which let go of the keyboard to a click
/// elsewhere, and open nothing after it. The new row with nothing typed in
/// either cell goes, unless the click opened its other cell (`onto_new_row`).
pub(super) fn leave_cell(
    cx: &mut Cx<'_, SimulateFeature>,
    cell: OpenCell,
    onto_new_row: bool,
) -> Result<(), String> {
    if cell.row == Row::New && !onto_new_row && new_row_is_blank(&cx.state.outputs, &cell) {
        let_new_row_go(cx);
        return Ok(());
    }
    close(cx, cell, false)
}

/// Whether nothing is typed in the new row, whose cell `cell` is open: not
/// in that cell, not in the other, and not in an entry the test refused.
fn new_row_is_blank(page: &OutputsPage, cell: &OpenCell) -> bool {
    let adding = page.adding.clone().unwrap_or_default();
    let other = match cell.col {
        Col::Name => adding.expression,
        _ => adding.name,
    };
    let refused = page
        .refused
        .as_ref()
        .is_some_and(|refused| refused.row == Row::New && refused.col != cell.col);
    cell.text.trim().is_empty() && other.trim().is_empty() && !refused
}

/// Apply what was typed into `cell`; the new row's name opens its expression
/// after it when `onward`.
fn close(cx: &mut Cx<'_, SimulateFeature>, cell: OpenCell, onward: bool) -> Result<(), String> {
    let outcome = match cell.row {
        Row::New => apply_new(cx, &cell, onward),
        Row::Stored(id) => apply_cell(cx, id, &cell),
    };
    let page = &mut cx.state.outputs;
    match &outcome {
        Ok(()) => {
            if page
                .refused
                .as_ref()
                .is_some_and(|refused| refused.row == cell.row && refused.col == cell.col)
            {
                page.refused = None;
            }
        }
        Err(reason) => {
            page.refused = Some(RefusedCell {
                row: cell.row,
                col: cell.col,
                text: cell.text.clone(),
                reason: reason.clone(),
            });
        }
    }
    page.view.revision += 1;
    outcome
}

/// What was typed into `cell`: an expression as the simulator spells its
/// numbers, unless it is a card, which already is.
fn typed_text(cx: &Cx<'_, SimulateFeature>, cell: &OpenCell) -> String {
    let typed = cell.text.trim();
    if cell.col == Col::Expression && !typed.starts_with('.') {
        cx.model
            .preferences
            .quantity_presentation_policy()
            .deck_spelling(typed)
    } else {
        typed.to_owned()
    }
}

/// The new row's name, then its expression: the row is an output once its
/// expression is typed, named by its expression where no name was given.
/// The name opens the expression after it when `onward`.
fn apply_new(
    cx: &mut Cx<'_, SimulateFeature>,
    cell: &OpenCell,
    onward: bool,
) -> Result<(), String> {
    let text = typed_text(cx, cell);
    let Some(plan_id) = plan_id(cx.model) else {
        return Err("Add an analysis first: outputs belong to its test.".to_owned());
    };
    let adding = cx.state.outputs.adding.get_or_insert_with(NewRow::default);
    match cell.col {
        Col::Name => {
            if !text.is_empty()
                && outputs(cx.model, plan_id)
                    .iter()
                    .any(|output| output.name.eq_ignore_ascii_case(&text))
            {
                return Err(format!("{text} is taken by another output."));
            }
            adding.name = text;
            if adding.expression.is_empty() {
                if onward {
                    cx.state.outputs.open = Some(OpenCell {
                        row: Row::New,
                        col: Col::Expression,
                        text: String::new(),
                        focus: true,
                    });
                }
                return Ok(());
            }
        }
        Col::Expression => adding.expression = text,
        _ => return Ok(()),
    }
    let adding = cx.state.outputs.adding.clone().unwrap_or_default();
    if adding.expression.is_empty() {
        return Ok(());
    }
    let name = if adding.name.is_empty() {
        adding.expression.clone()
    } else {
        adding.name.clone()
    };
    let output = SavedOutput::new(
        name.clone(),
        adding.expression.clone(),
        SavedOutputCompatibility::AllCompatibleAnalyses,
    )
    .map_err(|reason| sentence(&reason))?;
    let detail = format!("Added output {name}.");
    commit(cx, plan_id, &detail, move |workspace, plan_id| {
        workspace
            .content
            .add_saved_output(plan_id, output)
            .map_err(|error| plain(&error))
    })?;
    cx.state.outputs.adding = None;
    cx.state.selected_saved_output = Some(name);
    cx.state.outputs.reveal = true;
    Ok(())
}

/// A stored output's name, expression or limit.
fn apply_cell(
    cx: &mut Cx<'_, SimulateFeature>,
    id: SavedOutputId,
    cell: &OpenCell,
) -> Result<(), String> {
    let Some(plan_id) = plan_id(cx.model) else {
        return Err("The test's setup is not ready.".to_owned());
    };
    let Some(current) = output(cx.model, id).cloned() else {
        return Err("The output is no longer in this test.".to_owned());
    };
    let text = typed_text(cx, cell);
    match cell.col {
        Col::Name => {
            if text == current.name {
                return Ok(());
            }
            if text.is_empty() {
                return Err(format!(
                    "{} keeps its name: a name cannot be empty.",
                    current.name
                ));
            }
            let mut replacement = current.clone();
            replacement.name = text.clone();
            replacement.validate().map_err(|reason| sentence(&reason))?;
            let old = current.name.clone();
            let detail = format!("Renamed output {old} to {text}.");
            commit(cx, plan_id, &detail, move |workspace, plan_id| {
                workspace
                    .content
                    .replace_saved_output(plan_id, id, replacement)
                    .map_err(|error| plain(&error))?;
                // The limit named after the output follows its name.
                let mut definitions = workspace
                    .content
                    .ensure_active_plan_data(plan_id)
                    .specification_definitions
                    .clone();
                let mut renamed = false;
                for definition in &mut definitions {
                    if definition.output == Some(id) && definition.requirement_name == old {
                        definition.requirement_name = text.clone();
                        renamed = true;
                    }
                }
                if renamed {
                    workspace
                        .content
                        .replace_active_specification_definitions(plan_id, definitions);
                }
                Ok(())
            })?;
            cx.state.selected_saved_output = Some(cell.text.trim().to_owned());
            Ok(())
        }
        Col::Expression => {
            if text == current.source_expression {
                return Ok(());
            }
            let mut replacement = current.clone();
            replacement.source_expression = text.clone();
            replacement.validate().map_err(|reason| sentence(&reason))?;
            let detail = format!("Set the expression of output {} to {text}.", current.name);
            commit(cx, plan_id, &detail, move |workspace, plan_id| {
                workspace
                    .content
                    .replace_saved_output(plan_id, id, replacement)
                    .map(|_| ())
                    .map_err(|error| plain(&error))
            })
        }
        Col::Limit => set_output_limit(cx, &current, &text),
        _ => Ok(()),
    }
}

/// Type a limit for `output`: change its specification, add one limiting it
/// where none does, or, cleared, remove it.
fn set_output_limit(
    cx: &mut Cx<'_, SimulateFeature>,
    output: &SavedOutput,
    text: &str,
) -> Result<(), String> {
    let current = limit_of(cx.model, output.id).cloned();
    let unit = current
        .as_ref()
        .map_or_else(|| output.value_unit(), |limit| limit.unit.clone());
    let comparison = parse_limit(
        text,
        &unit,
        current
            .as_ref()
            .map_or(&SpecificationComparison::Tracked, |limit| &limit.comparison),
        cx.model.preferences.quantity_presentation_policy(),
        cx.wb.number_locale,
    )
    .map_err(|problem| sentence(&problem))?;
    let id = output.id;
    let edited = match (current, comparison) {
        (None, SpecificationComparison::Tracked) => return Ok(()),
        (Some(limit), SpecificationComparison::Tracked) => {
            edit_specifications(cx, move |definitions| {
                definitions.retain(|definition| definition.id != limit.id);
                Ok(format!("Removed the limit of {}.", limit.requirement_name))
            })
        }
        (Some(limit), comparison) => edit_specifications(cx, move |definitions| {
            let definition = definitions
                .iter_mut()
                .find(|definition| definition.id == limit.id)
                .ok_or_else(|| "its limit is no longer in the test".to_owned())?;
            Ok(set_limit(definition, comparison))
        }),
        (None, comparison) => {
            let name = output.name.clone();
            edit_specifications(cx, move |definitions| {
                let (definition, detail) = limit_on(definitions, id, &name, &unit, comparison)?;
                definitions.push(definition);
                Ok(detail)
            })
        }
    };
    edited.map(|_| ()).map_err(|problem| sentence(&problem))
}

/// The limit `comparison`, in `unit`, on the output `id` named `name`, beside
/// the test's `others`, and what setting it says.
fn limit_on(
    others: &[SpecificationDefinition],
    id: SavedOutputId,
    name: &str,
    unit: &str,
    comparison: SpecificationComparison,
) -> Result<(SpecificationDefinition, String), String> {
    let taken = others
        .iter()
        .map(|definition| definition.measurement.to_lowercase())
        .collect::<Vec<_>>();
    let measurement =
        measurement_name_for(name, &taken).ok_or_else(|| format!("{name} cannot name a limit"))?;
    let mut definition = new_definition(&measurement, unit);
    definition.output = Some(id);
    definition.requirement_name = name.to_owned();
    let detail = set_limit(&mut definition, comparison);
    Ok((definition, detail))
}

/// Tick or clear Plot or Save on `ids`, as one step of Undo.
pub(super) fn set_ticks(
    cx: &mut Cx<'_, SimulateFeature>,
    plan_id: SimulationPlanId,
    col: Col,
    ids: &[SavedOutputId],
    on: bool,
) {
    let changed = outputs(cx.model, plan_id)
        .iter()
        .filter(|output| ids.contains(&output.id))
        .filter_map(|output| {
            let mut output = output.clone();
            match col {
                Col::Plot => {
                    let intent = if on {
                        SavedOutputDisplayIntent::Plot
                    } else {
                        SavedOutputDisplayIntent::DataBrowserOnly
                    };
                    (output.display_intent != intent).then(|| {
                        output.display_intent = intent;
                        output
                    })
                }
                Col::Save => (output.save != on).then(|| {
                    output.save = on;
                    output
                }),
                _ => None,
            }
        })
        .collect::<Vec<_>>();
    let what = if col == Col::Plot { "plotted" } else { "saved" };
    let detail = match (changed.as_slice(), on) {
        ([], _) => return,
        ([one], true) => format!("Output {} is {what}.", one.name),
        ([one], false) => format!("Output {} is not {what}.", one.name),
        (several, true) => format!("{} outputs are {what}.", several.len()),
        (several, false) => format!("{} outputs are not {what}.", several.len()),
    };
    replace_all(cx, plan_id, &detail, changed);
}

/// Set the analyses of `ids`: every analysis (`None`), or `analysis` added to
/// or taken out of each one's chosen set. Taking out the last leaves every
/// analysis rather than none.
pub(super) fn set_analyses(
    cx: &mut Cx<'_, SimulateFeature>,
    plan_id: SimulationPlanId,
    ids: &[SavedOutputId],
    pick: Option<(AnalysisInstanceId, bool)>,
) {
    let changed = outputs(cx.model, plan_id)
        .iter()
        .filter(|output| ids.contains(&output.id))
        .filter_map(|output| {
            let scope = match pick {
                None => SavedOutputCompatibility::AllCompatibleAnalyses,
                Some((analysis, add)) => {
                    let mut chosen = match &output.compatible_analyses {
                        SavedOutputCompatibility::AllCompatibleAnalyses => Vec::new(),
                        SavedOutputCompatibility::Chosen { analyses } => analyses.clone(),
                    };
                    chosen.retain(|held| *held != analysis);
                    if add {
                        chosen.push(analysis);
                    }
                    if chosen.is_empty() {
                        SavedOutputCompatibility::AllCompatibleAnalyses
                    } else {
                        SavedOutputCompatibility::Chosen { analyses: chosen }
                    }
                }
            };
            (output.compatible_analyses != scope).then(|| {
                let mut output = output.clone();
                output.compatible_analyses = scope;
                output
            })
        })
        .collect::<Vec<_>>();
    let detail = match changed.as_slice() {
        [] => return,
        [one] => format!("Set the analyses of output {}.", one.name),
        several => format!("Set the analyses of {} outputs.", several.len()),
    };
    replace_all(cx, plan_id, &detail, changed);
}

fn replace_all(
    cx: &mut Cx<'_, SimulateFeature>,
    plan_id: SimulationPlanId,
    detail: &str,
    changed: Vec<SavedOutput>,
) {
    if let Err(reason) = commit(cx, plan_id, detail, move |workspace, plan_id| {
        changed.into_iter().try_for_each(|output| {
            workspace
                .content
                .replace_saved_output(plan_id, output.id, output)
                .map(|_| ())
                .map_err(|error| plain(&error))
        })
    }) {
        record_plan_refusal(cx, reason);
    }
}

/// Delete the outputs `ids` and the limits on them, as one step of Undo;
/// the row after the last of them, or before the first at the end, takes the
/// selection.
pub(super) fn delete(
    cx: &mut Cx<'_, SimulateFeature>,
    plan_id: SimulationPlanId,
    ids: &[SavedOutputId],
) {
    let list = outputs(cx.model, plan_id);
    let gone = |output: &&SavedOutput| ids.contains(&output.id);
    let names = list
        .iter()
        .filter(gone)
        .map(|output| output.name.clone())
        .collect::<Vec<_>>();
    let (Some(first), Some(last)) = (
        list.iter().position(|output| gone(&output)),
        list.iter().rposition(|output| gone(&output)),
    ) else {
        return;
    };
    let next = list[last + 1..]
        .iter()
        .find(|output| !gone(output))
        .or_else(|| list[..first].iter().rev().find(|output| !gone(output)))
        .map(|output| output.name.clone());
    let listed = names.join(", ");
    let detail = match names.len() {
        1 => format!("Removed output {listed}."),
        _ => format!("Removed outputs {listed}."),
    };
    let ids = ids.to_vec();
    match commit(cx, plan_id, &detail, move |workspace, plan_id| {
        for id in &ids {
            workspace
                .content
                .remove_saved_output(plan_id, *id)
                .map_err(|error| plain(&error))?;
        }
        let definitions = workspace
            .content
            .ensure_active_plan_data(plan_id)
            .specification_definitions
            .clone();
        let kept = definitions
            .iter()
            .filter(|definition| {
                !definition
                    .output
                    .is_some_and(|output| ids.contains(&output))
            })
            .cloned()
            .collect::<Vec<_>>();
        if kept.len() != definitions.len() {
            workspace
                .content
                .replace_active_specification_definitions(plan_id, kept);
        }
        Ok(())
    }) {
        Ok(()) => {
            if cx
                .state
                .selected_saved_output
                .as_ref()
                .is_some_and(|selected| names.contains(selected))
            {
                cx.state.selected_saved_output = next;
            }
        }
        Err(reason) => {
            let verb = if names.len() == 1 { "was" } else { "were" };
            record_plan_refusal(cx, format!("{listed} {verb} not deleted: {reason}"));
        }
    }
}

/// A signal picked on the schematic, `V(out)` or `I(V1)`, as a new output
/// named by its expression, one step of Undo, and select it. A signal the
/// test already has as an output is selected instead of added twice.
pub(super) fn add_picked(
    cx: &mut Cx<'_, SimulateFeature>,
    plan_id: SimulationPlanId,
    expression: &str,
) {
    let list = outputs(cx.model, plan_id);
    if let Some(present) = list
        .iter()
        .find(|output| output.source_expression.eq_ignore_ascii_case(expression))
    {
        cx.state.selected_saved_output = Some(present.name.clone());
        cx.state.outputs.reveal = true;
        return;
    }
    let taken = |candidate: &str| {
        list.iter()
            .any(|output| output.name.eq_ignore_ascii_case(candidate))
    };
    let name = if taken(expression) {
        unique_copy_name(expression, taken)
    } else {
        expression.to_owned()
    };
    let output = match SavedOutput::new(
        name.clone(),
        expression.to_owned(),
        SavedOutputCompatibility::AllCompatibleAnalyses,
    ) {
        Ok(output) => output,
        Err(reason) => {
            record_plan_refusal(cx, sentence(&reason));
            return;
        }
    };
    let detail = format!("Added output {name}.");
    match commit(cx, plan_id, &detail, move |workspace, plan_id| {
        workspace
            .content
            .add_saved_output(plan_id, output)
            .map_err(|error| plain(&error))
    }) {
        Ok(()) => {
            cx.state.selected_saved_output = Some(name);
            cx.state.outputs.reveal = true;
        }
        Err(reason) => record_plan_refusal(cx, reason),
    }
}

/// Copy the output `id` under the first free name, as one step of Undo, and
/// select the copy.
pub(super) fn duplicate(
    cx: &mut Cx<'_, SimulateFeature>,
    plan_id: SimulationPlanId,
    id: SavedOutputId,
) {
    let list = outputs(cx.model, plan_id);
    let Some(source) = list.iter().find(|output| output.id == id) else {
        return;
    };
    let name = unique_copy_name(&source.name, |candidate| {
        list.iter()
            .any(|output| output.name.eq_ignore_ascii_case(candidate))
    });
    let detail = format!("Duplicated output {} as {name}.", source.name);
    let copy = name.clone();
    match commit(cx, plan_id, &detail, move |workspace, plan_id| {
        workspace
            .content
            .duplicate_saved_output(plan_id, id, copy)
            .map(|_| ())
            .map_err(|error| plain(&error))
    }) {
        Ok(()) => {
            cx.state.selected_saved_output = Some(name);
            cx.state.outputs.reveal = true;
        }
        Err(reason) => record_plan_refusal(cx, reason),
    }
}

/// One output a pasted line names: its name and expression, and whatever else
/// the line gives; a field the text has no column for, or leaves empty, is
/// not given.
struct PastedRow {
    name: String,
    expression: String,
    analyses: Option<String>,
    plot: Option<bool>,
    save: Option<bool>,
    limit: Option<String>,
}

/// The rows of tab-separated text under the heads Copy writes; a line
/// without heads is a name and an expression.
fn read_pasted(text: &str) -> Vec<PastedRow> {
    let mut lines = text.lines().filter(|line| !line.trim().is_empty());
    let Some(first) = lines.next() else {
        return Vec::new();
    };
    let heads = first.split('\t').map(str::trim).collect::<Vec<_>>();
    let column = |head: &str| {
        heads
            .iter()
            .position(|held| held.eq_ignore_ascii_case(head))
    };
    let (name, expression, others, rows): (_, _, _, Vec<&str>) =
        match (column("Name"), column("Expression")) {
            (Some(name), Some(expression)) => (
                name,
                expression,
                ["Analyses", "Plot", "Save", "Limit"].map(column),
                lines.collect(),
            ),
            _ => (
                0,
                1,
                [None; 4],
                std::iter::once(first).chain(lines).collect(),
            ),
        };
    let tick = |field: String| {
        matches!(
            field.to_lowercase().as_str(),
            "yes" | "true" | "1" | "\u{2713}" | "x" | "on"
        )
    };
    rows.into_iter()
        .filter_map(|line| {
            let fields = line.split('\t').collect::<Vec<_>>();
            let expression = fields.get(expression)?.trim().to_owned();
            if expression.is_empty() {
                return None;
            }
            let name = fields
                .get(name)
                .map(|name| name.trim().to_owned())
                .filter(|name| !name.is_empty())
                .unwrap_or_else(|| expression.clone());
            let [analyses, plot, save, limit] = others.map(|at| {
                let field = fields.get(at?)?.trim();
                (!field.is_empty()).then(|| field.to_owned())
            });
            Some(PastedRow {
                name,
                expression,
                analyses,
                plot: plot.map(tick),
                save: save.map(tick),
                limit,
            })
        })
        .collect()
}

/// The analyses a pasted Analyses field names, of `held`, the test's by the
/// names they are listed by: those it has, and the words of the ones it has
/// not. A name may hold the comma that parts two of them, so the longest one
/// that fits is read.
pub(super) fn analyses_named(
    words: &str,
    held: &[(String, AnalysisInstanceId)],
) -> (Vec<AnalysisInstanceId>, Vec<String>) {
    const BETWEEN: &str = ", ";
    let (mut found, mut missing) = (Vec::new(), Vec::new());
    let mut rest = words;
    while !rest.is_empty() {
        let named = held
            .iter()
            .filter(|(name, _)| {
                rest.strip_prefix(name.as_str())
                    .is_some_and(|after| after.is_empty() || after.starts_with(BETWEEN))
            })
            .max_by_key(|(name, _)| name.len());
        let length = if let Some((name, id)) = named {
            if !found.contains(id) {
                found.push(*id);
            }
            name.len()
        } else {
            let length = rest.find(BETWEEN).unwrap_or(rest.len());
            missing.push(rest[..length].to_owned());
            length
        };
        rest = rest[length..].strip_prefix(BETWEEN).unwrap_or_default();
    }
    (found, missing)
}

/// Add the outputs pasted `text` names, as one step of Undo, each with the
/// ticks, analyses and limit its row gives: a name the test has takes the
/// first free copy of it. What a row gives and this test cannot take is said
/// beside what was pasted.
pub(super) fn paste_rows(cx: &mut Cx<'_, SimulateFeature>, plan_id: SimulationPlanId, text: &str) {
    let pasted = read_pasted(text);
    if pasted.is_empty() {
        return;
    }
    let mut taken = outputs(cx.model, plan_id)
        .iter()
        .map(|output| output.name.to_lowercase())
        .collect::<Vec<_>>();
    let analyses = cx
        .model
        .sim_setup
        .stable_analysis_plan()
        .map(|plan| {
            plan.instances()
                .iter()
                .enumerate()
                .map(|(index, instance)| {
                    let name = plan
                        .instance_list_label(index)
                        .unwrap_or_else(|| instance.display_name().to_owned());
                    (name, instance.id())
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let held = super::check::plan_payload(cx.model)
        .map(|payload| payload.specification_definitions.clone())
        .unwrap_or_default();
    let limits_held = held.len();
    let mut limits = held;
    let mut left_out = Vec::new();
    let mut added = Vec::new();
    for row in pasted {
        let name = if taken.contains(&row.name.to_lowercase()) {
            unique_copy_name(&row.name, |candidate| {
                taken.contains(&candidate.to_lowercase())
            })
        } else {
            row.name
        };
        let output = match SavedOutput::new(
            name.clone(),
            row.expression,
            SavedOutputCompatibility::AllCompatibleAnalyses,
        ) {
            Ok(output) => output,
            Err(reason) => {
                cx.model.report_failure(
                    OUTPUTS_NOT_PASTED,
                    format!("{name} was not pasted: {}", sentence(&reason)),
                );
                return;
            }
        };
        let mut output = output;
        if let Some(plot) = row.plot {
            output.display_intent = if plot {
                SavedOutputDisplayIntent::Plot
            } else {
                SavedOutputDisplayIntent::DataBrowserOnly
            };
        }
        if let Some(save) = row.save {
            output.save = save;
        }
        if let Some(words) = row
            .analyses
            .filter(|words| !words.eq_ignore_ascii_case(super::cells::EVERY_ANALYSIS))
        {
            let none = words.eq_ignore_ascii_case(super::cells::NO_ANALYSIS);
            let (found, missing) = if none {
                Default::default()
            } else {
                analyses_named(&words, &analyses)
            };
            if found.is_empty() && !none {
                left_out.push(format!(
                    "{name} is read from every analysis: this test has none of those it \
                     was copied with."
                ));
            } else {
                output.compatible_analyses = SavedOutputCompatibility::Chosen { analyses: found };
                if !missing.is_empty() {
                    left_out.push(format!(
                        "{name} is not read from {}, which this test does not have.",
                        missing.join(", ")
                    ));
                }
            }
        }
        if let Some(words) = row.limit {
            let unit = output.value_unit();
            match parse_limit(
                &words,
                &unit,
                &SpecificationComparison::Tracked,
                cx.model.preferences.quantity_presentation_policy(),
                cx.wb.number_locale,
            )
            .and_then(|comparison| match comparison {
                SpecificationComparison::Tracked => Ok(None),
                comparison => limit_on(&limits, output.id, &name, &unit, comparison).map(Some),
            }) {
                Ok(Some((definition, _))) => limits.push(definition),
                Ok(None) => {}
                Err(problem) => {
                    left_out.push(format!("{name} has no limit: {}", sentence(&problem)));
                }
            }
        }
        taken.push(name.to_lowercase());
        added.push(output);
    }
    let last = added.last().map(|output| output.name.clone());
    let detail = match added.as_slice() {
        [one] => format!("Pasted output {}.", one.name),
        several => format!("Pasted {} outputs.", several.len()),
    };
    match commit(cx, plan_id, &detail, move |workspace, plan_id| {
        added.into_iter().try_for_each(|output| {
            workspace
                .content
                .add_saved_output(plan_id, output)
                .map_err(|error| plain(&error))
        })?;
        if limits.len() > limits_held {
            workspace
                .content
                .replace_active_specification_definitions(plan_id, limits);
        }
        Ok(())
    }) {
        Ok(()) => {
            cx.state.selected_saved_output = last;
            cx.state.outputs.reveal = true;
            if !left_out.is_empty() {
                cx.model
                    .report_warning("Outputs pasted in part", left_out.join(" "));
            }
        }
        Err(reason) => cx.model.report_failure(OUTPUTS_NOT_PASTED, reason),
    }
}

/// The title of the notice a paste that adds no output raises: the
/// clipboard's text is read only when it is pasted.
const OUTPUTS_NOT_PASTED: &str = "Outputs not pasted";

/// Plot the output's traces from the last run in the dock under the page.
pub(super) fn plot_in_dock(
    cx: &mut Cx<'_, SimulateFeature>,
    analysis_index: usize,
    waveform_indices: &[usize],
) {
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
    let visibility = waveform_indices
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

/// Apply `change` to the test as one step of Undo, or say why the test
/// refused it.
fn commit(
    cx: &mut Cx<'_, SimulateFeature>,
    plan_id: SimulationPlanId,
    detail: &str,
    change: impl FnOnce(&mut crate::state::ProjectWorkspace, SimulationPlanId) -> Result<(), String>,
) -> Result<(), String> {
    // Judged on a copy first, so the reason is the test's own.
    let mut prepared = cx.model.workspace.clone();
    change(&mut prepared, plan_id)?;
    prepared
        .content
        .validate_simulation_configuration()
        .map_err(|error| plain(&error))?;
    if commit_plan_change(
        cx,
        plan_id,
        SimulationPage::Outputs,
        detail,
        move |workspace, _| {
            *workspace = prepared;
            Ok(())
        },
    ) {
        let model = &mut *cx.model;
        model
            .simulation
            .refresh_verification(&model.sim_setup, &model.workspace.content);
        Ok(())
    } else {
        Err("The test's setup did not take the change.".to_owned())
    }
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

/// The test's refusal in the page's words.
fn plain(error: &rspice_project::SimulationConfigurationError) -> String {
    use rspice_project::SimulationConfigurationError as Refused;
    match error {
        Refused::InvalidSavedOutput { message, .. } => sentence(message),
        Refused::SavedOutputNameConflict { name, .. } => {
            format!("{name} is taken by another output.")
        }
        Refused::SavedOutputNotFound { .. } => "The output is no longer in this test.".to_owned(),
        _ => "The test's setup would not be valid with this change.".to_owned(),
    }
}
