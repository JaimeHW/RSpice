//! The Analyses list: one dense table of the test's analyses in plan order,
//! an analysis that uses another's result hung under it on a thin line, with
//! what each runs at and how it last ran; its row menu, its keys, renaming in
//! place, moving a row, and copying analyses to paste into this test or
//! another.

use super::*;
use crate::ui::widgets::Outcome;
use crate::ui::widgets::table::{
    Align as ColumnAlign, CELL_PAD, Cell, CellEditor, Column, DataTable, EditOutcome, RowKey,
    TABLE_EDGE_INSET, TableState, TextRun, fitted_standard_width,
};
use crate::workbench::app_state::design_history::SetupParts;
use crate::workbench::app_state::model::SettingsInForce;
use rspice_simulation_contract::analysis_run_at::AnalysisRunAt;
use rspice_ui_kit::input::paste;
use std::collections::HashMap;

mod clipboard;
mod order;
mod settings;
#[cfg(test)]
mod tests;

use order::Step;

pub(super) use clipboard::CopiedAnalysis;
pub(super) use settings::{settings_runs as analysis_settings_runs, source_unit};

/// The list's table id, which its column widths and scroll are kept under.
const LIST_TABLE: &str = "workbench.simulate.analysis_list";

/// The least the Settings column narrows to before the table scrolls
/// sideways.
const SETTINGS_MIN_WIDTH: f32 = 160.0;

/// What the list keeps between frames.
#[derive(Debug, Clone, Default)]
pub struct AnalysisListState {
    pub(super) table: TableState,
    /// The analysis being renamed in its row, and what has been typed.
    pub(super) rename: Option<RenameField>,
    /// Analyses copied from a list, to paste into this test or another.
    pub(super) clipboard: Vec<CopiedAnalysis>,
    /// Where the row menu was asked for, while it is open.
    menu: Option<egui::Pos2>,
    /// The table held the keyboard the frame before, so the list's own keys
    /// (copy, paste, duplicate, move) are its to read this frame.
    focused: bool,
    /// An analysis was moved, and its row is to be brought into view.
    moved: bool,
    /// The analyses the table's selection named when it last drew, in the
    /// order it shows them.
    chosen: Vec<AnalysisInstanceId>,
}

/// A name being typed into its row.
#[derive(Debug, Clone)]
pub(super) struct RenameField {
    pub(super) id: AnalysisInstanceId,
    pub(super) text: String,
    focus: bool,
    /// The name last refused here, and why: said beside the field while it
    /// still holds that name.
    refused: Option<(String, String)>,
}

impl RenameField {
    /// Why the field's name was refused, while it still holds that name.
    fn refusal(&self) -> Option<String> {
        self.refused
            .as_ref()
            .filter(|(text, _)| *text == self.text)
            .map(|(_, reason)| reason.clone())
    }
}

/// One row of the list.
#[derive(Clone, Debug)]
pub(crate) struct ListRow {
    pub(crate) id: AnalysisInstanceId,
    pub(crate) kind: AnalysisKind,
    pub(crate) name: String,
    pub(crate) enabled: bool,
    /// How many levels it hangs under the analyses it uses, and whether the
    /// next row hangs from the same analysis; `None` for a row that uses none.
    pub(super) hang: Option<(u8, bool)>,
    pub(crate) settings: Vec<TextRun>,
    pub(super) runs_at: String,
    /// Why the points it runs at do not resolve against the run set.
    pub(super) runs_at_refusal: Option<String>,
    pub(super) last_run: LastRun,
    /// Why it cannot run, in a few plain words.
    pub(crate) problem: Option<String>,
    /// Why it cannot be disabled while it is enabled: analyses that are
    /// enabled use it.
    pub(super) disable_refusal: Option<String>,
}

/// How an analysis last ran: in the test's newest run.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum LastRun {
    /// The newest run holds nothing for it.
    NotRun,
    /// It waits in the run going now.
    Queued,
    /// It is running now.
    Running,
    /// Its run ended before a task of it finished, by Stop or as the run
    /// ended without it, after this long where its tasks say.
    Stopped(Option<f64>),
    /// Every one of its tasks passed, taking this long between them.
    Passed(f64),
    /// A task of it failed, saying this.
    Failed(String),
}

impl LastRun {
    /// The cell's words.
    pub(super) fn text(&self) -> String {
        match self {
            Self::NotRun => "not run".to_owned(),
            Self::Queued => "queued".to_owned(),
            Self::Running => "running".to_owned(),
            Self::Stopped(None) => "stopped".to_owned(),
            Self::Stopped(Some(seconds)) => {
                format!(
                    "stopped \u{b7} {}",
                    crate::quantity::format_elapsed(*seconds)
                )
            }
            Self::Passed(seconds) => crate::quantity::format_elapsed(*seconds),
            Self::Failed(_) => "failed".to_owned(),
        }
    }
}

/// The row key the table knows an analysis by.
fn row_key(id: AnalysisInstanceId) -> RowKey {
    RowKey::Text(id.to_string())
}

/// The glyph of the family an analysis belongs to: at rest, small-signal,
/// in time, periodic.
pub(super) fn family_glyph(kind: AnalysisKind) -> WorkbenchIcon {
    match kind {
        AnalysisKind::OperatingPoint
        | AnalysisKind::DcSweep
        | AnalysisKind::DcMismatch
        | AnalysisKind::TransferFunction
        | AnalysisKind::Sensitivity => WorkbenchIcon::AnalysisDc,
        AnalysisKind::Ac
        | AnalysisKind::AcData
        | AnalysisKind::Noise
        | AnalysisKind::Stb
        | AnalysisKind::PoleZero
        | AnalysisKind::SParameter
        | AnalysisKind::Disto
        | AnalysisKind::AcMismatch => WorkbenchIcon::AnalysisSmallSignal,
        AnalysisKind::Transient | AnalysisKind::Fourier | AnalysisKind::Fft => {
            WorkbenchIcon::AnalysisTime
        }
        AnalysisKind::Pss
        | AnalysisKind::HarmonicBalance
        | AnalysisKind::Pac
        | AnalysisKind::Hbac
        | AnalysisKind::Hbstb
        | AnalysisKind::Pnoise
        | AnalysisKind::Pxf
        | AnalysisKind::Psp
        | AnalysisKind::Pstb
        | AnalysisKind::Hbsp
        | AnalysisKind::Hbnoise
        | AnalysisKind::Envelope
        | AnalysisKind::Qpss
        | AnalysisKind::Qpac
        | AnalysisKind::Qpnoise
        | AnalysisKind::Qpxf
        | AnalysisKind::Qpsp => WorkbenchIcon::AnalysisPeriodic,
    }
}

/// The plan's analyses in the order the list shows them, by plan position:
/// plan order, each analysis followed by the analyses that use it, hung one
/// level further in. Each entry is the position, how far it hangs, and
/// whether the next row hangs from the same analysis.
pub(super) fn display_order(
    plan: &crate::simulation::plan::SimulationPlan,
) -> Vec<(usize, u8, bool)> {
    let instances = plan.instances();
    let position = |id: AnalysisInstanceId| instances.iter().position(|other| other.id() == id);
    // The analysis each one hangs under: the first it uses that is in the
    // plan and is not itself.
    let parent: Vec<Option<usize>> = instances
        .iter()
        .enumerate()
        .map(|(index, instance)| {
            instance
                .dependencies()
                .iter()
                .filter_map(|dependency| position(dependency.target()))
                .find(|target| *target != index)
        })
        .collect();
    let mut order = Vec::with_capacity(instances.len());
    let mut placed = vec![false; instances.len()];
    fn place(
        index: usize,
        depth: u8,
        more: bool,
        parent: &[Option<usize>],
        placed: &mut [bool],
        order: &mut Vec<(usize, u8, bool)>,
    ) {
        if placed[index] {
            return;
        }
        placed[index] = true;
        order.push((index, depth, more));
        let children = (0..parent.len())
            .filter(|child| parent[*child] == Some(index) && !placed[*child])
            .collect::<Vec<_>>();
        for (at, child) in children.iter().enumerate() {
            let more = at + 1 < children.len();
            place(*child, depth.saturating_add(1), more, parent, placed, order);
        }
    }
    for index in 0..instances.len() {
        // A row is placed under its parent; one whose parent is missing, or
        // that a cycle leaves unplaced, stands at the top level.
        let top = parent[index].is_none_or(|up| up == index);
        if top {
            place(index, 0, false, &parent, &mut placed, &mut order);
        }
    }
    for index in 0..instances.len() {
        place(index, 0, false, &parent, &mut placed, &mut order);
    }
    order
}

/// The open test's newest run: where it sits in history, and whether an
/// execution is still writing it. A run that has only just started counts,
/// so a row says it waits rather than how the run before ended.
fn newest_run(model: &Model) -> Option<(usize, bool)> {
    newest_run_of(model, model.sim_setup.stable_analysis_plan().ok()?.id())
}

/// [`newest_run`] of the test `plan_id`, open or not: the tests list says
/// from it which test is running.
pub(super) fn newest_run_of(
    model: &Model,
    plan_id: crate::product::SimulationPlanId,
) -> Option<(usize, bool)> {
    let simulation = &model.simulation;
    let index = simulation.retained.runs.iter().position(|run| {
        run.prepared_receipt()
            .and_then(crate::state::PreparedRunReceipt::simulation_plan_id)
            == Some(plan_id)
    })?;
    let run = &simulation.retained.runs[index];
    let executing = simulation.execution.has_active_execution()
        && match simulation.execution.active_execution {
            Some(identity) => run.execution_identity() == Some(identity),
            None => simulation.active_run_index() == Some(index),
        };
    Some((index, executing))
}

/// The analysis of the plan a run's task was made from: a task expanded per
/// point, or derived for a role, carries its own id.
fn authored(task: &rspice_results::run_receipt::PreparedRunTaskReceipt) -> AnalysisInstanceId {
    task.derived_from()
        .map_or(task.instance_id(), |derived| derived.authored())
}

/// How each analysis last ran, and what that was read from: the kept runs,
/// the test, its newest run and whether that one goes, and how many of its
/// tasks have started.
#[derive(Clone)]
struct KeptLastRuns {
    runs: crate::state::RunHistoryRevision,
    plan: SimulationPlanId,
    plan_revision: crate::product::ObjectRevision,
    newest: Option<(usize, bool)>,
    started: usize,
    last: std::sync::Arc<Vec<(AnalysisInstanceId, LastRun)>>,
}

/// [`last_runs`], kept until a run or the plan changes: a kept run can hold
/// thousands of results, and the list is drawn on every frame.
fn kept_last_runs(
    ctx: &egui::Context,
    model: &Model,
    plan: &crate::simulation::plan::SimulationPlan,
) -> std::sync::Arc<Vec<(AnalysisInstanceId, LastRun)>> {
    let slot = egui::Id::new(LIST_TABLE).with("last-runs");
    let runs = model.simulation.retained.runs.revision();
    let newest = newest_run(model);
    let started = model.simulation.execution.started_tasks.len();
    let kept = ctx
        .data(|data| data.get_temp::<KeptLastRuns>(slot))
        .filter(|kept| {
            kept.runs == runs
                && kept.plan == plan.id()
                && kept.plan_revision == plan.revision()
                && kept.newest == newest
                && kept.started == started
        });
    if let Some(kept) = kept {
        return kept.last;
    }
    let last = std::sync::Arc::new(last_runs(model, plan));
    let kept = KeptLastRuns {
        runs,
        plan: plan.id(),
        plan_revision: plan.revision(),
        newest,
        started,
        last: std::sync::Arc::clone(&last),
    };
    ctx.data_mut(|data| data.insert_temp(slot, kept));
    last
}

/// How each analysis last ran: in the test's newest run that holds a task
/// of it. A run of some of the test's tasks again holds only those, so the
/// analyses it leaves out read the run before it that ran them. The runs are
/// read from the newest back, until every analysis of `plan` has answered.
fn last_runs(
    model: &Model,
    plan: &crate::simulation::plan::SimulationPlan,
) -> Vec<(AnalysisInstanceId, LastRun)> {
    let Some((newest, executing)) = newest_run(model) else {
        return Vec::new();
    };
    let mut last = run_states(model, newest, executing);
    let older = model.simulation.retained.runs.iter().enumerate();
    for (index, run) in older.skip(newest + 1) {
        let answered = plan
            .instances()
            .iter()
            .all(|instance| last.iter().any(|(id, _)| *id == instance.id()));
        if answered {
            break;
        }
        let of_test = run
            .prepared_receipt()
            .and_then(crate::state::PreparedRunReceipt::simulation_plan_id)
            == Some(plan.id());
        if !of_test {
            continue;
        }
        for (id, state) in run_states(model, index, false) {
            if !last.iter().any(|(other, _)| *other == id) {
                last.push((id, state));
            }
        }
    }
    last
}

/// How each analysis ran in the run at `index` of the history; `executing`
/// when an execution is still writing that run.
///
/// A result is attributed by the analysis it was authored from, never by its
/// position. Its time is the time between the result before it and itself,
/// summed over its results: results enter the run one after another, in the
/// order it declares them, so that is the time the run spent reaching it.
///
/// An analysis is running only while its run executes. A task its run ended
/// before it finished is stopped, as the Runs tab says it: one whose partial
/// result the run kept, and in a run stopped by Stop, one that failed or that
/// started and kept nothing. Its time is the time the run kept for it.
fn run_states(model: &Model, index: usize, executing: bool) -> Vec<(AnalysisInstanceId, LastRun)> {
    let Some(run) = model.simulation.retained.runs.get(index) else {
        return Vec::new();
    };
    let Some(receipt) = run.prepared_receipt() else {
        return Vec::new();
    };
    let mut ids: Vec<AnalysisInstanceId> = Vec::new();
    for task in receipt.tasks() {
        if !ids.contains(&authored(task)) {
            ids.push(authored(task));
        }
    }
    let mut elapsed = vec![0.0_f64; ids.len()];
    let mut seen = vec![0_usize; ids.len()];
    let mut running = vec![false; ids.len()];
    let mut failure: Vec<Option<String>> = vec![None; ids.len()];
    // Whether a task of it stopped, and how long the stopped tasks ran where
    // the run timed them.
    let mut stopped = vec![false; ids.len()];
    let mut stopped_for: Vec<Option<f64>> = vec![None; ids.len()];
    let stopped_by_reader = run.lifecycle == crate::state::SimulationRunLifecycle::Aborted;
    let times = run
        .task_times
        .iter()
        .map(|time| (time.task, time))
        .collect::<HashMap<_, _>>();
    let mut stop = |at: usize, task: Option<AnalysisInstanceId>| {
        stopped[at] = true;
        if let Some(time) = task.and_then(|task| times.get(&task)) {
            let ran = (time.ended - time.started).max(0.0);
            stopped_for[at] = Some(stopped_for[at].unwrap_or(0.0) + ran);
        }
    };
    let mut previous = run.timestamp;
    // A result kept as some of the run's tasks ran again in it took its time
    // from when they began, not from the result kept before it, so the
    // results are read in the order they were kept.
    let mut kept: Vec<_> = run.analyses.iter().collect();
    if !run.reruns.is_empty() {
        kept.sort_by(|a, b| a.timestamp.total_cmp(&b.timestamp));
    }
    for result in kept {
        let source = result
            .provenance
            .as_ref()
            .map(|provenance| provenance.authored_source_instance_id());
        let Some(at) = source.and_then(|id| ids.iter().position(|other| *other == id)) else {
            continue;
        };
        let task = result
            .provenance
            .as_ref()
            .map(|provenance| provenance.source_instance_id());
        if result.is_live_partial() {
            if executing {
                running[at] = true;
            } else {
                stop(at, task);
            }
            continue;
        }
        if !result.success && stopped_by_reader {
            stop(at, task);
            continue;
        }
        seen[at] += 1;
        if let Some(rerun) = run
            .reruns
            .iter()
            .rev()
            .find(|rerun| (rerun.started..=rerun.ended).contains(&result.timestamp))
        {
            previous = previous.max(rerun.started);
        }
        elapsed[at] += (result.timestamp - previous).max(0.0);
        previous = result.timestamp.max(previous);
        if !result.success && failure[at].is_none() {
            failure[at] = Some(
                result
                    .error_message
                    .clone()
                    .unwrap_or_else(|| "The analysis did not finish.".to_owned()),
            );
        }
    }
    // The tasks that kept a result, and those of them whose result is whole.
    let of_tasks = |whole: bool| {
        run.analyses
            .iter()
            .filter(|result| !(whole && result.is_live_partial()))
            .filter_map(|result| Some(result.provenance.as_ref()?.source_instance_id()))
            .collect::<HashSet<_>>()
    };
    // A task Stop ended after it started that kept no result at all.
    if stopped_by_reader && !executing {
        let kept_any = of_tasks(false);
        for task in receipt.tasks() {
            let instance = task.instance_id();
            if kept_any.contains(&instance) || !times.contains_key(&instance) {
                continue;
            }
            if let Some(at) = ids.iter().position(|id| *id == authored(task)) {
                stop(at, Some(instance));
            }
        }
    }
    // Several tasks solve at once, so while the run goes an analysis is
    // running while a task of it has started and its result is not kept yet,
    // as the run's record of the tasks it started says, and waits while it
    // has tasks to solve and none of them has started.
    let mut waiting = vec![false; ids.len()];
    if executing {
        let started = model
            .simulation
            .execution
            .started_tasks
            .iter()
            .map(|started| started.instance)
            .collect::<HashSet<_>>();
        let finished = of_tasks(true);
        for task in receipt.tasks() {
            if finished.contains(&task.instance_id()) {
                continue;
            }
            let Some(at) = ids.iter().position(|id| *id == authored(task)) else {
                continue;
            };
            if started.contains(&task.instance_id()) {
                running[at] = true;
            } else {
                waiting[at] = true;
            }
        }
    }
    ids.iter()
        .enumerate()
        .map(|(at, id)| {
            let state = if running[at] {
                LastRun::Running
            } else if let Some(message) = failure[at].clone() {
                LastRun::Failed(message)
            } else if waiting[at] {
                LastRun::Queued
            } else if stopped[at] {
                // What the tasks that finished took, and what the stopped
                // ones ran for.
                let finished = (seen[at] > 0).then_some(elapsed[at]);
                LastRun::Stopped(match (finished, stopped_for[at]) {
                    (Some(finished), Some(ran)) => Some(finished + ran),
                    (finished, ran) => finished.or(ran),
                })
            } else if seen[at] > 0 {
                LastRun::Passed(elapsed[at])
            } else {
                LastRun::NotRun
            };
            (*id, state)
        })
        .collect()
}

/// Why each analysis of `plan` cannot run on its own account: the plan's
/// first finding about it, or else what its own settings lack.
fn own_problems(
    settings: &SettingsInForce<'_>,
    plan: &crate::simulation::plan::SimulationPlan,
) -> Vec<(AnalysisInstanceId, String)> {
    let issues = plan.validation_issues();
    plan.instances()
        .iter()
        .filter_map(|instance| {
            let id = instance.id();
            let problem = match issues.iter().find(|issue| issue_applies_to(issue, id)) {
                Some(issue) => issue_reason(plan, issue),
                None => settings_reason(
                    instance.draft(),
                    settings.refusals(id).into_iter().next()?.reason,
                ),
            };
            Some((id, problem))
        })
        .collect()
}

/// A refusal of an analysis's own settings as its row says it: "needs a
/// probe" where a field it cannot run without is empty, and otherwise
/// the form's own sentence.
fn settings_reason(draft: &AnalysisDraft, refusal: String) -> String {
    match draft.missing_required_field() {
        Some(field) => format!("needs {}", field.named()),
        None => refusal,
    }
}

/// Why the analysis `id` cannot run, as its row says it: its own problem, or
/// else that an analysis it uses cannot run.
fn row_problem(
    plan: &crate::simulation::plan::SimulationPlan,
    own: &[(AnalysisInstanceId, String)],
    id: AnalysisInstanceId,
) -> Option<String> {
    let cannot_run = |id: AnalysisInstanceId| own.iter().find(|(other, _)| *other == id);
    if let Some((_, problem)) = cannot_run(id) {
        return Some(problem.clone());
    }
    let closure_ids = dependency_closure_ids(plan, id);
    plan.instances()
        .iter()
        .filter(|used| used.id() != id && closure_ids.contains(&used.id()))
        .find(|used| cannot_run(used.id()).is_some())
        .map(|used| format!("uses {}, which cannot run", used.display_name()))
}

/// What the Runs at cell says of `run_at`, and why it does not resolve.
fn runs_at(
    id: AnalysisInstanceId,
    run_at: &AnalysisRunAt,
    participation: &participation::PlanParticipation,
) -> (String, Option<String>) {
    let total = participation.space_keys.len().max(1);
    let resolved = participation.for_instance(id);
    let refusal = resolved.and_then(|entry| entry.refusal.clone());
    let text = match run_at {
        AnalysisRunAt::AllPoints => format!("All {total}"),
        AnalysisRunAt::NominalPoint => "Nominal".to_owned(),
        AnalysisRunAt::SelectedPoints(keys) => format!("Chosen {}", keys.len()),
    };
    (text, refusal)
}

/// The list's rows, in the order it shows them.
#[cfg(test)]
pub(super) fn list_rows(
    model: &Model,
    participation: &participation::PlanParticipation,
) -> Result<Vec<ListRow>, String> {
    let setup = &model.sim_setup;
    let plan = setup.stable_analysis_plan()?;
    let settings = model.settings_in_force();
    let rows = plan_rows(&settings, plan, &swept_names(model, plan));
    let last = last_runs(model, plan);
    Ok(with_runs(plan, participation, &rows, &last))
}

/// The names of the test's design variables, which a DC sweep's row tells
/// from a source's; none where the plan holds no DC sweep.
fn swept_names(model: &Model, plan: &crate::simulation::plan::SimulationPlan) -> Vec<String> {
    let sweeps = plan
        .instances()
        .iter()
        .any(|instance| instance.kind() == AnalysisKind::DcSweep);
    if !sweeps {
        return Vec::new();
    }
    model
        .test_variables()
        .iter()
        .map(|variable| variable.name.clone())
        .collect()
}

/// The rows the plan alone decides, in the order the list shows them: what
/// each analysis is, what it uses and why it cannot run. Where each runs and
/// how it last ran are [`with_runs`]'s. `variables` are [`swept_names`].
fn plan_rows(
    settings: &SettingsInForce<'_>,
    plan: &crate::simulation::plan::SimulationPlan,
    variables: &[String],
) -> Vec<ListRow> {
    // What an analysis lacks is read at the numbers its fields give, and the
    // Settings column says what the fields hold.
    let own = own_problems(settings, settings.stable_analysis_plan().unwrap_or(plan));
    let instances = plan.instances();
    display_order(plan)
        .into_iter()
        .map(|(position, depth, more)| {
            let instance = &instances[position];
            let id = instance.id();
            ListRow {
                id,
                kind: instance.kind(),
                name: instance.display_name().to_owned(),
                enabled: instance.enabled(),
                hang: (depth > 0).then_some((depth, more)),
                settings: settings::settings_runs(instance.draft(), &|name| {
                    variables
                        .iter()
                        .any(|variable| variable.eq_ignore_ascii_case(name))
                }),
                runs_at: String::new(),
                runs_at_refusal: None,
                last_run: LastRun::NotRun,
                problem: row_problem(plan, &own, id),
                disable_refusal: disable_refusal(plan, id),
            }
        })
        .collect()
}

/// Why the analysis `id` cannot be disabled, as the plan refuses it: the
/// enabled analyses that use it.
fn disable_refusal(
    plan: &crate::simulation::plan::SimulationPlan,
    id: AnalysisInstanceId,
) -> Option<String> {
    use rspice_simulation_contract::plan_model::AnalysisPlanError;
    let dependents = plan
        .instances()
        .iter()
        .filter(|instance| {
            instance.enabled()
                && instance
                    .dependencies()
                    .iter()
                    .any(|dependency| dependency.target() == id)
        })
        .map(|instance| instance.id())
        .collect::<Vec<_>>();
    if dependents.is_empty() {
        return None;
    }
    let error = AnalysisPlanError::ReferencedBy {
        target: id,
        dependents,
    };
    Some(super::lifecycle::failure_line(&error_sentence(
        plan, &error,
    )))
}

/// Why the row menu's Duplicate, Enable or Disable, Move up, Move down and
/// Paste would be refused on the selected rows: each tried on a copy of the
/// plan as the menu opens.
#[derive(Clone, Debug, Default)]
struct MenuRefusals {
    duplicate: Option<String>,
    toggle: Option<String>,
    up: Option<String>,
    down: Option<String>,
    paste: Option<String>,
}

impl MenuRefusals {
    /// Try each of the menu's refusable rows on a copy of `plan`, for the
    /// selected `chosen`, enabling them unless `all_enabled`.
    fn of(
        plan: &crate::simulation::plan::SimulationPlan,
        chosen: &[AnalysisInstanceId],
        all_enabled: bool,
        clipboard: &[CopiedAnalysis],
    ) -> Self {
        let sentence = |error: String| super::lifecycle::failure_line(&error);
        let duplicate = {
            let mut copy = plan.clone();
            chosen.iter().find_map(|id| {
                let refused = copy.clone_instance(*id).err()?;
                Some(sentence(error_sentence(&copy, &refused)))
            })
        };
        let toggle = {
            let mut copy = plan.clone();
            let mut ordered = chosen.to_vec();
            if all_enabled {
                ordered.reverse();
            }
            ordered.into_iter().find_map(|id| {
                let refused = copy.set_enabled(id, !all_enabled).err()?;
                Some(sentence(error_sentence(&copy, &refused)))
            })
        };
        let stays = |step| {
            let [one] = chosen else { return None };
            Some(order::moved(plan, *one, step).err()?.reason())
        };
        let paste = clipboard::paste_refusal(plan, clipboard).map(sentence);
        Self {
            duplicate,
            toggle,
            up: stays(Step::Up),
            down: stays(Step::Down),
            paste,
        }
    }
}

/// `rows` with where each analysis runs and how it last ran, which change
/// while the plan does not: with the run set, and with the runs, `last`
/// being [`last_runs`].
fn with_runs(
    plan: &crate::simulation::plan::SimulationPlan,
    participation: &participation::PlanParticipation,
    rows: &[ListRow],
    last: &[(AnalysisInstanceId, LastRun)],
) -> Vec<ListRow> {
    rows.iter()
        .map(|row| {
            let mut row = row.clone();
            if let Some(instance) = plan.instance(row.id) {
                (row.runs_at, row.runs_at_refusal) =
                    runs_at(row.id, instance.run_at(), participation);
            }
            row.last_run = last
                .iter()
                .find(|(other, _)| *other == row.id)
                .map_or(LastRun::NotRun, |(_, state)| state.clone());
            row
        })
        .collect()
}

/// The plan's rows, kept between frames with what they were made from: the
/// plan's findings and what every row uses are worked out when the plan, the
/// reference temperature its settings are checked at or the names of its
/// variables change, not on every frame.
#[derive(Clone)]
struct KeptRows {
    plan: crate::product::SimulationPlanId,
    revision: crate::product::ObjectRevision,
    reference: u64,
    variables: Vec<String>,
    /// The numbers the fields' expressions gave, where one holds any.
    worked_out: Option<u64>,
    rows: std::sync::Arc<Vec<ListRow>>,
}

/// The list's rows, from the plan's rows kept since it last changed.
fn kept_rows(
    ui: &Ui,
    model: &Model,
    participation: &participation::PlanParticipation,
) -> Result<Vec<ListRow>, String> {
    let plan = model.sim_setup.stable_analysis_plan()?;
    let rows = kept_plan_rows(ui, model)?;
    let last = kept_last_runs(ui.ctx(), model, plan);
    Ok(with_runs(plan, participation, &rows, &last))
}

/// The rows the plan alone decides, in the list's order, kept since the plan,
/// the reference temperature, the variables' names or a number one of them
/// gives a field last changed: what
/// Design's Setup page lists as the Analyses page does.
pub(crate) fn kept_plan_rows(
    ui: &Ui,
    model: &Model,
) -> Result<std::sync::Arc<Vec<ListRow>>, String> {
    let setup = &model.sim_setup;
    let plan = setup.stable_analysis_plan()?;
    let reference = setup.reference_pvt.temperature_celsius;
    let variables = swept_names(model, plan);
    let settings = model.settings_in_force();
    let worked_out = settings.worked_out_stamp();
    let slot = egui::Id::new(LIST_TABLE).with("plan-rows");
    let kept = ui
        .ctx()
        .data(|data| data.get_temp::<KeptRows>(slot))
        .filter(|kept| {
            kept.plan == plan.id()
                && kept.revision == plan.revision()
                && kept.reference == reference.to_bits()
                && kept.variables == variables
                && kept.worked_out == worked_out
        });
    let rows = if let Some(kept) = kept {
        kept.rows
    } else {
        let rows = std::sync::Arc::new(plan_rows(&settings, plan, &variables));
        let kept = KeptRows {
            plan: plan.id(),
            revision: plan.revision(),
            reference: reference.to_bits(),
            variables,
            worked_out,
            rows: std::sync::Arc::clone(&rows),
        };
        ui.ctx().data_mut(|data| data.insert_temp(slot, kept));
        rows
    };
    Ok(rows)
}

/// The cells of `row`; its name cell open for entry while `renaming`. The
/// family glyph shows the kind, and the name's hover says it.
fn row_cells(row: &ListRow, renaming: bool) -> Vec<Cell> {
    let mut name = Cell::text(&row.name)
        .check(row.enabled)
        .check_refused(row.disable_refusal.clone().filter(|_| row.enabled))
        .glyph(family_glyph(row.kind))
        .hint(row.kind.label());
    if let Some((depth, more)) = row.hang {
        name = name.indent(depth.saturating_sub(1)).hung(more);
    }
    if renaming {
        name = name.editable();
    }
    // A row that cannot run reads why in place of its settings; a long
    // reason is cut at the cell's end and said whole on hover. No field
    // stands above it, so the sentence keeps the field's name, and opens
    // with a capital as the line under a field does.
    let settings = match &row.problem {
        Some(problem) => {
            let mark = if row.enabled {
                Problem::Failure
            } else {
                Problem::Warning
            };
            let problem = super::drafts::capitalised(problem);
            Cell::problem(problem.clone(), mark).hint(problem)
        }
        None => Cell::runs(row.settings.clone()),
    };
    let runs_at = match &row.runs_at_refusal {
        Some(refusal) => Cell::text(&row.runs_at)
            .marked(Problem::Failure)
            .hint(refusal),
        None => Cell::text(&row.runs_at),
    };
    let last_run = match &row.last_run {
        LastRun::Passed(_) => Cell::text(row.last_run.text()).outcome(Outcome::Passed),
        LastRun::Failed(message) => Cell::text(row.last_run.text())
            .outcome(Outcome::Failed)
            .hint(message),
        // No outcome: it ended before it had one.
        LastRun::NotRun | LastRun::Stopped(_) => {
            Cell::text(row.last_run.text()).outcome(Outcome::NotRun)
        }
        LastRun::Queued => Cell::faint(row.last_run.text()),
        LastRun::Running => Cell::text(row.last_run.text()).busy(),
    };
    let mut cells = vec![name, settings, runs_at, last_run];
    if !row.enabled {
        cells = cells.into_iter().map(Cell::dimmed).collect();
    }
    cells
}

/// The list's columns, each but Settings as wide as what it holds.
fn list_columns(ui: &Ui, rows: &[ListRow]) -> Vec<Column> {
    let cells = rows
        .iter()
        .map(|row| row_cells(row, false))
        .collect::<Vec<_>>();
    let fitted = |head: &str, column: usize| {
        fitted_standard_width(ui, head, cells.iter().map(|row| &row[column]))
    };
    // The outer columns' words keep the table's edge inset from its sides,
    // which is wider than the cell padding a fitted width allows for.
    let edge = TABLE_EDGE_INSET - CELL_PAD;
    vec![
        Column::words("Analysis", fitted("Analysis", 0) + edge).unsortable(),
        Column::name("Settings", SETTINGS_MIN_WIDTH).unsortable(),
        Column::words("Runs at", fitted("Runs at", 2))
            .align(ColumnAlign::Right)
            .unsortable(),
        Column::words("Last run", fitted("Last run", 3) + edge).unsortable(),
    ]
}

/// What the reader asked of the list this frame.
#[derive(Debug, Clone)]
enum ListAction {
    SetEnabled(Vec<AnalysisInstanceId>, bool),
    StartRename(AnalysisInstanceId),
    CommitName(AnalysisInstanceId, String),
    Duplicate(Vec<AnalysisInstanceId>),
    Delete(Vec<AnalysisInstanceId>),
    Copy(Vec<AnalysisInstanceId>),
    Paste,
    Move(AnalysisInstanceId, Step),
}

/// The analyses selected in the list, in the order it shows them; the one
/// the editor is open on when the list holds no selection of several.
pub(super) fn selected_analyses(state: &SimulateState) -> Vec<AnalysisInstanceId> {
    let Some(active) = state.active_analysis_instance else {
        return Vec::new();
    };
    let chosen = &state.analysis_list.chosen;
    if chosen.contains(&active) {
        chosen.clone()
    } else {
        vec![active]
    }
}

/// Draw the list and carry out what the reader asked of it. `alone` says
/// that nothing is drawn below it.
pub(super) fn analysis_list(
    ui: &mut Ui,
    cx: &mut Cx<'_, SimulateFeature>,
    participation: &participation::PlanParticipation,
    alone: bool,
) {
    let rows = match kept_rows(ui, cx.model, participation) {
        Ok(rows) => rows,
        Err(error) => {
            flat_notice(ui, |ui| {
                page_kit::note_line(
                    ui,
                    &super::page_variables::sentence(&error),
                    page_kit::Tone::Error,
                );
            });
            return;
        }
    };
    let mut list = std::mem::take(&mut cx.state.analysis_list);
    let keys = rows.iter().map(|row| row_key(row.id)).collect::<Vec<_>>();
    let position_of = |id: AnalysisInstanceId| rows.iter().position(|row| row.id == id);

    // The editor's analysis leads the selection. One chosen elsewhere (the
    // catalogue, a check finding) becomes the selection, and is brought
    // into view.
    let active = cx.state.active_analysis_instance;
    let lead = list.table.selected_key().cloned();
    let mut reveal = std::mem::take(&mut list.moved);
    if let Some(active) = active
        && lead.as_ref() != Some(&row_key(active))
        && let Some(row) = position_of(active)
    {
        let among = list
            .table
            .selected_keys()
            .into_iter()
            .any(|key| *key == row_key(active));
        if !among {
            list.table.select(row, Some(row_key(active)));
            reveal = true;
        }
    }

    let mut actions = Vec::new();
    // A paste goes to an open name's own field; else to the list.
    let owner = list.table.paste_owner(LIST_TABLE);
    let pages = page_kit::paste_is_the_pages(ui);
    let mut paste = list.rename.is_none() && paste::take(ui.ctx(), owner, pages).is_some();
    // The list's own keys, while it holds the keyboard, or nothing does, and
    // no name is open.
    let keyboard_free = ui.memory(|memory| memory.focused().is_none());
    if (list.focused || keyboard_free) && list.rename.is_none() {
        let (copy, duplicate, up, down) = ui.input_mut(|input| {
            let copy_event = input
                .events
                .iter()
                .any(|event| matches!(event, egui::Event::Copy));
            input
                .events
                .retain(|event| !matches!(event, egui::Event::Copy));
            let copy_key = input.consume_key(egui::Modifiers::COMMAND, egui::Key::C);
            paste |= input.consume_key(egui::Modifiers::COMMAND, egui::Key::V);
            let duplicate = input.consume_key(egui::Modifiers::COMMAND, egui::Key::D);
            (
                copy_event || copy_key,
                duplicate,
                input.consume_key(egui::Modifiers::ALT, egui::Key::ArrowUp),
                input.consume_key(egui::Modifiers::ALT, egui::Key::ArrowDown),
            )
        });
        let chosen = selected_in(&list.table, &rows);
        if copy && !chosen.is_empty() {
            actions.push(ListAction::Copy(chosen.clone()));
        }
        if let [one] = chosen[..]
            && up != down
        {
            let step = if up { Step::Up } else { Step::Down };
            actions.push(ListAction::Move(one, step));
        }
        if duplicate && !chosen.is_empty() {
            actions.push(ListAction::Duplicate(chosen));
        }
    }

    if paste {
        actions.push(ListAction::Paste);
    }

    let renaming_row = list.rename.as_ref().and_then(|field| position_of(field.id));
    if renaming_row.is_none() {
        list.rename = None;
    }
    let columns = list_columns(ui, &rows);
    let refusal = list.rename.as_ref().and_then(RenameField::refusal);
    let editor = list.rename.as_mut().and_then(|field| {
        renaming_row.map(|row| CellEditor {
            row,
            column: 0,
            text: &mut field.text,
            focus: std::mem::take(&mut field.focus),
        })
    });
    let height = ui.available_height();
    let response = DataTable::new(LIST_TABLE, &columns, rows.len())
        .state(&mut list.table)
        .keys(&keys)
        .multi_select()
        .standard_rows()
        .drag_rows()
        .drops()
        .max_height(height)
        .reveal_selection(reveal)
        .editing(editor)
        .editor_refusal(refusal.as_deref())
        .show(ui, |index| {
            row_cells(&rows[index], Some(index) == renaming_row)
        });
    list.focused = response.focused;
    if rows.is_empty() {
        empty_line(ui);
    }

    let chosen = selected_in(&list.table, &rows);
    list.chosen.clone_from(&chosen);
    if response.selection_changed {
        cx.state.active_analysis_instance = list
            .table
            .selected_row()
            .and_then(|row| rows.get(row))
            .map(|row| row.id);
    }
    if let Some((onto, drag)) = response.dropped
        && drag.is_from(LIST_TABLE)
        && let (Some(dragged), Some(onto)) = (rows.get(drag.row), rows.get(onto))
    {
        actions.push(ListAction::Move(dragged.id, Step::Onto(onto.id)));
    }
    if let Some((row, on)) = response.checked
        && let Some(pressed) = rows.get(row)
    {
        // A box pressed on a row of the selection sets every selected row.
        let ids = if chosen.contains(&pressed.id) {
            chosen.clone()
        } else {
            vec![pressed.id]
        };
        actions.push(ListAction::SetEnabled(ids, on));
    }
    if let Some(row) = response.rename
        && let Some(named) = rows.get(row)
    {
        actions.push(ListAction::StartRename(named.id));
    }
    match response.edited {
        Some(EditOutcome::Commit | EditOutcome::Left) => {
            if let Some(field) = list.rename.take() {
                actions.push(ListAction::CommitName(field.id, field.text));
            }
        }
        Some(EditOutcome::Cancel) => list.rename = None,
        None => {}
    }
    if response.delete && !chosen.is_empty() {
        actions.push(ListAction::Delete(chosen.clone()));
    }
    if let Some(request) = response.context_menu {
        list.menu = Some(request.position);
        if let Some(row) = list.table.selected_row().and_then(|row| rows.get(row)) {
            cx.state.active_analysis_instance = Some(row.id);
        }
    }
    let can_paste = !list.clipboard.is_empty();
    let nothing_copied = (!can_paste).then_some("No analysis has been copied.");
    if (alone || rows.is_empty()) && page_kit::paste_menu_below(ui, LIST_TABLE, nothing_copied) {
        actions.push(ListAction::Paste);
    }
    let asked = list.menu.take();
    // What the menu would refuse is tried once, as it opens.
    if asked.is_some()
        && let Ok(plan) = cx.model.sim_setup.stable_analysis_plan()
    {
        let all_enabled = rows
            .iter()
            .filter(|row| chosen.contains(&row.id))
            .all(|row| row.enabled);
        let refusals = MenuRefusals::of(plan, &chosen, all_enabled, &list.clipboard);
        ui.data_mut(|data| data.insert_temp(menu_refusals_slot(), refusals));
    }
    cx.state.analysis_list = list;
    if let Some(action) = row_menu(ui, &rows, &chosen, asked, can_paste) {
        actions.push(action);
    }
    for action in actions {
        if let ListAction::Copy(ids) = &action {
            // The names go on the system clipboard as well, so a paste
            // reaches the list from the keyboard on every platform.
            let names = clipboard::copy_analyses(cx, ids);
            if !names.is_empty() {
                ui.ctx().copy_text(names);
            }
            continue;
        }
        apply_list_action(cx, &rows, action);
    }
}

/// The analyses the table's selection names, in the order the list shows
/// them.
fn selected_in(table: &TableState, rows: &[ListRow]) -> Vec<AnalysisInstanceId> {
    rows.iter()
        .enumerate()
        .filter(|(index, _)| table.is_selected(*index))
        .map(|(_, row)| row.id)
        .collect()
}

/// The row menu's id, which its anchor is kept under while it is open.
const MENU: &str = "workbench.simulate.analysis_list.menu";

/// A command row of the menu, with its key beside it.
fn menu_item(ui: &mut Ui, label: &str, key: &str, enabled: bool) -> bool {
    refusable_item(ui, label, key, enabled, None)
}

/// [`menu_item`] greyed for `refusal`, when there is one, said beside it.
fn refusable_item(
    ui: &mut Ui,
    label: &str,
    key: &str,
    enabled: bool,
    refusal: Option<&str>,
) -> bool {
    use crate::ui::widgets::MenuRowReason;
    let response = ui.add_enabled(
        enabled && refusal.is_none(),
        egui::Button::new(label).shortcut_text(key),
    );
    ui.ctx().accesskit_node_builder(response.id, |node| {
        node.set_label(label);
        node.set_keyboard_shortcut(key);
    });
    let response = match refusal {
        Some(refusal) if enabled => response.menu_row_reason(refusal),
        _ => response,
    };
    let taken = response.clicked();
    if taken {
        ui.close();
    }
    taken
}

/// Where the row menu keeps what it would refuse, tried as it opened.
fn menu_refusals_slot() -> egui::Id {
    egui::Id::new(MENU).with("refusals")
}

/// The row menu: Rename, Duplicate, Enable or Disable, Move up, Move down,
/// Copy, Paste, Delete, on the selected rows.
fn row_menu(
    ui: &Ui,
    rows: &[ListRow],
    chosen: &[AnalysisInstanceId],
    asked: Option<egui::Pos2>,
    can_paste: bool,
) -> Option<ListAction> {
    let ctx = ui.ctx();
    let id = egui::Id::new(MENU);
    let at = id.with("at");
    if let Some(asked) = asked {
        ctx.data_mut(|data| data.insert_temp(at, asked));
    }
    let position = ctx.data(|data| data.get_temp::<egui::Pos2>(at))?;
    if asked.is_none() && !egui::Popup::is_id_open(ctx, id) {
        return None;
    }
    let all_enabled = rows
        .iter()
        .filter(|row| chosen.contains(&row.id))
        .all(|row| row.enabled);
    let refusals = ctx
        .data(|data| data.get_temp::<MenuRefusals>(menu_refusals_slot()))
        .unwrap_or_default();
    let mut action = None;
    crate::ui::widgets::menu_popup_at(
        id,
        ctx.clone(),
        egui::PopupAnchor::Position(position),
        ui.layer_id(),
    )
    .layout(egui::Layout::top_down_justified(egui::Align::Min))
    .open_memory(asked.is_some().then_some(egui::SetOpenCommand::Bool(true)))
    .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
    .show(|ui| {
        let any = !chosen.is_empty();
        if menu_item(ui, "Rename", "F2", chosen.len() == 1) {
            action = chosen.first().copied().map(ListAction::StartRename);
        }
        if refusable_item(
            ui,
            "Duplicate",
            "Ctrl+D",
            any,
            refusals.duplicate.as_deref(),
        ) {
            action = Some(ListAction::Duplicate(chosen.to_vec()));
        }
        let toggle = if all_enabled { "Disable" } else { "Enable" };
        if refusable_item(ui, toggle, "Space", any, refusals.toggle.as_deref()) {
            action = Some(ListAction::SetEnabled(chosen.to_vec(), !all_enabled));
        }
        ui.separator();
        for (label, key, refusal, step) in [
            ("Move up", "Alt+Up", refusals.up.as_deref(), Step::Up),
            (
                "Move down",
                "Alt+Down",
                refusals.down.as_deref(),
                Step::Down,
            ),
        ] {
            if refusable_item(ui, label, key, chosen.len() == 1, refusal) {
                action = chosen.first().map(|one| ListAction::Move(*one, step));
            }
        }
        ui.separator();
        if menu_item(ui, "Copy", "Ctrl+C", any) {
            action = Some(ListAction::Copy(chosen.to_vec()));
        }
        if refusable_item(ui, "Paste", "Ctrl+V", can_paste, refusals.paste.as_deref()) {
            action = Some(ListAction::Paste);
        }
        ui.separator();
        if menu_item(ui, "Delete", "Del", any) {
            action = Some(ListAction::Delete(chosen.to_vec()));
        }
    });
    action
}

/// What an empty list says under its head.
fn empty_line(ui: &mut Ui) {
    let t = Tokens::get(ui.ctx());
    let (rect, _) =
        ui.allocate_exact_size(vec2(ui.available_width(), t.metrics.ctl_h), Sense::hover());
    ui.painter().text(
        egui::pos2(rect.left() + TABLE_EDGE_INSET, rect.center().y),
        Align2::LEFT_CENTER,
        "No analyses",
        theme::sans(tokens::FS_1, FontWeight::Regular),
        t.color.text_dim,
    );
}

/// Carry out one of the list's actions.
fn apply_list_action(cx: &mut Cx<'_, SimulateFeature>, rows: &[ListRow], action: ListAction) {
    match action {
        ListAction::SetEnabled(ids, enabled) => {
            set_analyses_enabled(cx, &ids, enabled);
        }
        ListAction::StartRename(id) => {
            let text = rows
                .iter()
                .find(|row| row.id == id)
                .map(|row| row.name.clone())
                .unwrap_or_default();
            cx.state.analysis_list.rename = Some(RenameField {
                id,
                text,
                focus: true,
                refused: None,
            });
        }
        // A refused name stays in its field, with why beside it.
        ListAction::CommitName(id, text) => {
            if let Err(error) = commit_analysis_name(cx, id, &text) {
                record_failure(cx, &error);
                cx.state.analysis_list.rename = Some(RenameField {
                    id,
                    text: text.clone(),
                    focus: true,
                    refused: Some((text, super::lifecycle::failure_line(&error))),
                });
            }
        }
        ListAction::Duplicate(ids) => duplicate_analyses(cx, &ids),
        ListAction::Delete(ids) => delete_analyses(cx, &ids),
        ListAction::Copy(ids) => {
            let _ = clipboard::copy_analyses(cx, &ids);
        }
        ListAction::Paste => clipboard::paste_analyses(cx),
        ListAction::Move(id, step) => order::move_analysis(cx, id, step),
    }
}

/// Name an analysis, or give its name up when `text` is empty, so it is
/// shown by its kind again. One step of the setup's Undo.
pub fn commit_analysis_name(
    cx: &mut Cx<'_, SimulateFeature>,
    id: AnalysisInstanceId,
    text: &str,
) -> Result<(), String> {
    let text = text.trim();
    let unchanged = cx
        .model
        .sim_setup
        .stable_analysis_plan()
        .ok()
        .and_then(|plan| plan.instance(id))
        .is_some_and(|instance| {
            instance.display_name() == text || (text.is_empty() && instance.name().is_none())
        });
    if unchanged {
        return Ok(());
    }
    let step = cx.model.setup_snapshot(SetupParts::ANALYSES);
    let result = cx
        .model
        .sim_setup
        .stable_analysis_plan_mut()
        .and_then(|plan| {
            if text.is_empty() {
                plan.clear_instance_name(id)
            } else {
                plan.set_instance_name(id, text)
            }
            .map_err(|error| error_sentence(plan, &error))
        });
    cx.model
        .record_setup_change(SimulationPage::Analyses.label(), step);
    let receipt = result?;
    invalidate_after_analysis_edit(cx);
    cx.model.record_plan_receipt(receipt_line(&receipt));
    Ok(())
}

/// Enable or disable each of `ids`, as one step of the setup's Undo.
pub(crate) fn set_analyses_enabled(
    cx: &mut Cx<'_, SimulateFeature>,
    ids: &[AnalysisInstanceId],
    enabled: bool,
) {
    let step = cx.model.setup_snapshot(SetupParts::ANALYSES);
    let mut receipts = Vec::new();
    let mut failure = None;
    // Disabling goes from the last row up, so an analysis is disabled after
    // the ones that use it; enabling goes down, the one used first.
    let mut ordered = ids.to_vec();
    if !enabled {
        ordered.reverse();
    }
    for id in ordered {
        let result = match cx.model.sim_setup.stable_analysis_plan_mut() {
            Ok(plan) => plan
                .set_enabled(id, enabled)
                .map_err(|error| error_sentence(plan, &error)),
            Err(error) => Err(error),
        };
        match result {
            Ok(receipt) => receipts.push(receipt),
            Err(error) => {
                failure = Some(error);
                break;
            }
        }
    }
    cx.model
        .record_setup_change(SimulationPage::Analyses.label(), step);
    if !receipts.is_empty() {
        invalidate_after_analysis_edit(cx);
    }
    for receipt in &receipts {
        cx.model.record_plan_receipt(receipt_line(receipt));
    }
    if let Some(error) = failure {
        record_failure(cx, &error);
    }
}

/// Duplicate each of `ids` beside itself, as one step of the setup's Undo;
/// the editor opens on the last copy.
pub(crate) fn duplicate_analyses(cx: &mut Cx<'_, SimulateFeature>, ids: &[AnalysisInstanceId]) {
    let step = cx.model.setup_snapshot(SetupParts::ANALYSES);
    let mut copies = Vec::new();
    let mut failure = None;
    for id in ids {
        let result = match cx.model.sim_setup.stable_analysis_plan_mut() {
            Ok(plan) => plan
                .clone_instance(*id)
                .map_err(|error| error_sentence(plan, &error)),
            Err(error) => Err(error),
        };
        match result {
            Ok(copy) => copies.push(copy),
            Err(error) => {
                failure = Some(error);
                break;
            }
        }
    }
    cx.model
        .record_setup_change(SimulationPage::Analyses.label(), step);
    if let Some((last, _)) = copies.last() {
        invalidate_after_analysis_edit(cx);
        cx.state.active_analysis_instance = Some(*last);
    }
    for (_, receipt) in &copies {
        cx.model.record_plan_receipt(receipt_line(receipt));
    }
    if let Some(error) = failure {
        record_failure(cx, &error);
    }
}
