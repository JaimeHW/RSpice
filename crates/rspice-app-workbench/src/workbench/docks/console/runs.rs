//! The Runs page: one row per task of every retained run, newest run first,
//! as Virtuoso ADE's run summary and ADS's simulation status list them: the
//! run, the test, the analysis, the corner, the task's state, how long it
//! took and, for a task that failed, what to change. A click selects a task
//! and shows its result in every view of the active result, the dock's plot
//! among them; a double-click opens it in Results. The bar's Open netlist,
//! Open log and Open in Results act on the selected task.

use std::sync::Arc;

use egui::{Align, Layout, Rect, Ui, UiBuilder, pos2};

use crate::diagnostics::LogSeverity;
use crate::state::{QueuedRun, SimulationRun, SimulationRunLifecycle, SimulationRunProvenance};
use crate::ui::widgets::table::{
    Align as ColumnAlign, Cell, Column, DataTable, RowKey, SortKey, TextRun, fitted_standard_width,
};
use crate::ui::widgets::{Button, PageBar, PageBarFilter, Problem, page_bar_kind};
use crate::workbench::app_state::Model;
use crate::workbench::framework::command_registry::ids;
use crate::workbench::framework::requests::RevealExecutedDeck;
use crate::workbench::framework::workbench_host::WorkbenchHost;
use crate::workbench::state::{ConsoleChannel, ConsolePage, RunTask, RunTaskFilter};

use super::CONSOLE_BODY_PADDING_TOP;

/// What the bar's commands say while no task is selected.
const NOTHING_SELECTED: &str = "Select a task first.";

/// What a solving task's State cell shows of how far it has gone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reach {
    /// The task its run follows, the first it has not kept a result for:
    /// the one whose live plot and engine lines are drawn. Its cell is a bar,
    /// this far through in percent while the engine says how far.
    Followed(Option<u8>),
    /// A task solving beside the followed one, whose engine reports nothing
    /// of how far it has gone: its cell is words alone.
    Beside,
}

/// What became of one task.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskState {
    /// Not started: waiting for a core, or for the tasks it needs.
    Waiting,
    /// Solving, beside others or alone.
    Running(Reach),
    /// Solving while its run is being stopped.
    Stopping(Reach),
    /// Solved: kept by its run, or waiting to be kept until the tasks
    /// declared before it are.
    Done,
    Failed,
    /// Stopped before it finished: by the reader, or as its run ended
    /// without it.
    Stopped,
    /// Its run ended before it started.
    NotRun,
}

impl TaskState {
    /// The words its row's State cell reads: what a running task's bar
    /// reads out.
    #[must_use]
    pub fn words(self) -> String {
        match self {
            Self::Waiting => "Waiting".to_owned(),
            Self::Running(Reach::Followed(Some(percent))) => format!("Running, {percent}%"),
            Self::Running(_) => "Running".to_owned(),
            Self::Stopping(Reach::Followed(Some(percent))) => format!("Stopping, {percent}%"),
            Self::Stopping(_) => "Stopping".to_owned(),
            Self::Done => "Done".to_owned(),
            Self::Failed => "Failed".to_owned(),
            Self::Stopped => "Stopped".to_owned(),
            Self::NotRun => "Not run".to_owned(),
        }
    }

    /// The mark its State cell stands behind: a failure's alone.
    #[must_use]
    pub const fn problem(self) -> Option<Problem> {
        match self {
            Self::Failed => Some(Problem::Failure),
            _ => None,
        }
    }

    /// Where a sort by State puts it: the worst first.
    const fn severity(self) -> u8 {
        match self {
            Self::Failed => 4,
            Self::Running(_) | Self::Stopping(_) => 3,
            Self::Waiting => 2,
            Self::Stopped | Self::NotRun => 1,
            Self::Done => 0,
        }
    }

    /// Where its run lists it: what is running, then what failed, then what
    /// waits, then what ended well or never started.
    const fn place(self) -> u8 {
        match self {
            Self::Running(_) | Self::Stopping(_) => 0,
            Self::Failed => 1,
            Self::Waiting => 2,
            Self::Done | Self::Stopped | Self::NotRun => 3,
        }
    }

    /// Whether the page's state filter keeps a task in this state.
    #[must_use]
    pub const fn kept_by(self, filter: RunTaskFilter) -> bool {
        match filter {
            RunTaskFilter::All => true,
            RunTaskFilter::Failed => matches!(self, Self::Failed),
            RunTaskFilter::Running => {
                matches!(self, Self::Running(_) | Self::Stopping(_) | Self::Waiting)
            }
            RunTaskFilter::Done => matches!(self, Self::Done),
        }
    }
}

/// One task's row.
#[derive(Debug, Clone, PartialEq)]
pub struct TaskRow {
    pub task: RunTask,
    /// The run's number, as its name says it.
    pub run: u64,
    /// The test the run ran; empty for a run of a deck.
    pub test: String,
    /// The analysis, by its name in the test.
    pub analysis: String,
    /// The named corner it solved at, or the point's values: for a task of
    /// the running run, the one it will solve at, as the run planned it.
    /// Empty for a task with no point, and for a task of an ended run that
    /// never finished.
    pub corner: String,
    pub state: TaskState,
    /// When it started and when it ended, in seconds since the Unix epoch,
    /// as the latest run records them; a running task has no end yet, and a
    /// waiting one neither. A task of an earlier run has no start: only its
    /// end, when its result was kept.
    pub started: Option<f64>,
    pub ended: Option<f64>,
    /// What to change, for a task that failed; empty otherwise.
    pub message: String,
    /// The task's result among its run's analyses, once it has one.
    pub result: Option<usize>,
}

impl TaskRow {
    /// How long it took, or has been running at `now`.
    #[must_use]
    pub fn seconds(&self, now: f64) -> Option<f64> {
        let started = self.started?;
        let ended = match self.state {
            TaskState::Running(_) | TaskState::Stopping(_) => self.ended.unwrap_or(now),
            _ => self.ended?,
        };
        Some((ended - started).max(0.0))
    }

    /// The message as Copy message puts it on the clipboard: the run, the
    /// analysis and the point it names, then what failed and what to change.
    #[must_use]
    pub fn copied_message(&self) -> String {
        let mut place = vec![format!("Run {}", self.run)];
        place.extend(
            [&self.test, &self.analysis, &self.corner]
                .into_iter()
                .filter(|words| !words.is_empty())
                .cloned(),
        );
        let place = place.join(" \u{b7} ");
        if self.message.is_empty() {
            format!("{place}: {}", self.state.words())
        } else {
            format!("{place}: {}", self.message)
        }
    }
}

/// The test plan `plan` is, by its name, and the analysis `instance` of it,
/// by its name in the test.
fn analysis_name(
    model: &Model,
    plan: Option<crate::product::SimulationPlanId>,
    instance: crate::product::AnalysisInstanceId,
) -> Option<String> {
    let plan = plan?;
    let analyses = match model.sim_setup.stable_analysis_plan() {
        Ok(active) if active.id() == plan => active,
        _ => model
            .sim_setup
            .inactive_plans()
            .iter()
            .find(|stored| stored.id() == plan)?
            .analysis_plan(),
    };
    analyses
        .instance(instance)
        .map(|instance| instance.display_name().to_owned())
}

/// The corner a result solved at: its named corner, else its values.
fn corner_of(result: &crate::state::AnalysisResult) -> String {
    result
        .provenance()
        .and_then(|provenance| provenance.pvt_point())
        .map_or_else(String::new, crate::state::point_corner)
}

/// The first line of what the engine said of a failure: the rest is in the
/// run's log, which Open log opens.
fn failure_message(result: &crate::state::AnalysisResult) -> String {
    result
        .error_message
        .as_deref()
        .and_then(|message| message.lines().map(str::trim).find(|line| !line.is_empty()))
        .unwrap_or("The analysis failed; Open log shows what the engine said.")
        .to_owned()
}

/// A state a run saved for a later run to continue from: a transient's
/// accepted state or a Monte Carlo's trials, at one point.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedState {
    /// The result among the run's analyses that holds it.
    pub result: usize,
    /// The analysis, and its corner when the run solved it at several, as
    /// the run's row in Results lists the state.
    pub label: String,
    /// The name its file is offered under, without the extension:
    /// `<test>-<analysis>-<time>`, then the corner when the run saved the
    /// analysis at several points.
    pub stem: String,
}

/// Every state `run` saved, in the order of its results.
#[must_use]
pub fn saved_states(model: &Model, run: &SimulationRun) -> Vec<SavedState> {
    let plan = run
        .prepared_receipt()
        .and_then(crate::state::PreparedRunReceipt::simulation_plan_id);
    let test = plan
        .and_then(|plan| model.sim_setup.plan_name(plan))
        .map_or_else(String::new, |name| name.as_str().to_owned());
    let time = file_time(run.timestamp);
    let held = run
        .analyses
        .iter()
        .enumerate()
        .filter(|(_, result)| {
            result.transient_checkpoint.is_some() || result.monte_carlo_checkpoint.is_some()
        })
        .map(|(index, result)| {
            let analysis = result
                .provenance()
                .map(|provenance| provenance.authored_source_instance_id())
                .and_then(|authored| analysis_name(model, plan, authored))
                .unwrap_or_else(|| result.label.clone());
            (index, analysis, corner_of(result))
        })
        .collect::<Vec<_>>();
    held.iter()
        .map(|(index, analysis, corner)| {
            let several = held
                .iter()
                .filter(|(_, other, _)| other == analysis)
                .count()
                > 1;
            let corner = if !several {
                String::new()
            } else if corner.is_empty() {
                format!("point {}", index + 1)
            } else {
                corner.clone()
            };
            let label = if corner.is_empty() {
                analysis.clone()
            } else {
                format!("{analysis} · {corner}")
            };
            let stem = [test.as_str(), analysis, time.as_str(), corner.as_str()]
                .into_iter()
                .map(file_word)
                .filter(|word| !word.is_empty())
                .collect::<Vec<_>>()
                .join("-");
            SavedState {
                result: *index,
                label,
                stem,
            }
        })
        .collect()
}

/// When a run started, as a file name writes it on the reader's clock:
/// `20261129T095832`. Empty for a start the clock cannot place.
fn file_time(timestamp: f64) -> String {
    if !(timestamp.is_finite() && timestamp > 0.0) {
        return String::new();
    }
    crate::time_compat::local_date_time((timestamp * 1000.0) as u64).map_or_else(
        String::new,
        |stamp| {
            format!(
                "{:04}{:02}{:02}T{:02}{:02}{:02}",
                stamp.year(),
                u8::from(stamp.month()),
                stamp.day(),
                stamp.hour(),
                stamp.minute(),
                stamp.second()
            )
        },
    )
}

/// `words` as one part of a file name: a space becomes an underscore, and
/// what a file system or a reader's shell would stumble on goes.
fn file_word(words: &str) -> String {
    let mut word = String::new();
    for character in words.chars() {
        if character.is_alphanumeric() || matches!(character, '.' | '-' | '+') {
            word.push(character);
        } else if (character.is_whitespace() || character == '_')
            && !word.is_empty()
            && !word.ends_with('_')
        {
            word.push('_');
        }
    }
    word.trim_end_matches('_').to_owned()
}

/// The run the record of started tasks is of: the latest run, the newest
/// that holds the record's tasks. The record is kept until the next run
/// starts, so no earlier run has one.
fn recorded_run(model: &Model) -> Option<crate::product::RunId> {
    let simulation = &model.simulation;
    let first = simulation.execution.started_tasks.first()?.instance;
    simulation
        .retained
        .runs
        .iter()
        .find(|run| {
            run.prepared_receipt().is_some_and(|receipt| {
                receipt
                    .tasks()
                    .iter()
                    .any(|task| task.instance_id() == first)
            })
        })
        .map(|run| run.run_id)
}

/// Every task of `run`: what is running, then what failed, then what waits,
/// then the rest, each in the order the run prepared them.
///
/// Several tasks of a run solve at once, and each result enters the run in
/// the order the run declares them, whatever order they finish in. So a
/// task's state is read from the run's record of the tasks it started: one
/// started with no end is running, one ended whose result is not kept yet is
/// done. The first task without a kept result is the one the run follows,
/// and its cell alone is a bar.
fn run_rows(model: &Model, run: &SimulationRun, rows: &mut Vec<TaskRow>) {
    let first = rows.len();
    let simulation = &model.simulation;
    let execution = &simulation.execution;
    let plan = run
        .prepared_receipt()
        .and_then(crate::state::PreparedRunReceipt::simulation_plan_id);
    let test = plan
        .and_then(|plan| model.sim_setup.plan_name(plan))
        .map_or_else(String::new, |name| name.as_str().to_owned());
    let live = !run.lifecycle.is_terminal();
    // The run the runner owns now.
    let executing = live
        && execution.active_execution.is_some()
        && execution.active_execution == run.execution_identity();
    // Stopping from the press of Stop on, before the run has answered it.
    let stopping = live
        && (run.lifecycle == SimulationRunLifecycle::Cancelling
            || execution.abort_request.is_some()
                && execution.abort_request == run.execution_identity());
    let record: &[crate::state::StartedTask] = if recorded_run(model) == Some(run.run_id) {
        &execution.started_tasks
    } else {
        &[]
    };
    let kept = |index: usize| {
        run.analyses
            .get(index)
            .is_some_and(|result| !result.is_live_partial())
    };
    let percent = execution
        .reported_progress
        .map(crate::simulation::status::simulation_progress_percent);
    // What a task of the running run will solve, as the run planned it.
    let planned_corner = |instance: Option<crate::product::AnalysisInstanceId>| {
        instance
            .filter(|_| executing)
            .and_then(|instance| {
                execution
                    .planned_tasks
                    .iter()
                    .find(|task| task.instance == instance)
            })
            .map(|task| task.corner.clone())
            .unwrap_or_default()
    };
    let mut followed_seen = false;
    let mut push = |rows: &mut Vec<TaskRow>,
                    task: usize,
                    instance: Option<crate::product::AnalysisInstanceId>,
                    authored: Option<crate::product::AnalysisInstanceId>,
                    result: Option<usize>,
                    fallback: String| {
        let analysis = authored
            .and_then(|authored| analysis_name(model, plan, authored))
            .unwrap_or(fallback);
        let clock =
            instance.and_then(|instance| record.iter().find(|task| task.instance == instance));
        let started = clock.map(|clock| clock.started);
        let (state, corner, ended, message) =
            if let Some(index) = result.filter(|&index| kept(index)) {
                let outcome = &run.analyses[index];
                let state = if outcome.success {
                    TaskState::Done
                } else if run.lifecycle == SimulationRunLifecycle::Aborted {
                    TaskState::Stopped
                } else {
                    TaskState::Failed
                };
                let message = if state == TaskState::Failed {
                    failure_message(outcome)
                } else {
                    String::new()
                };
                let ended = clock
                    .and_then(|clock| clock.finished)
                    .unwrap_or(outcome.timestamp);
                (state, corner_of(outcome), Some(ended), message)
            } else {
                let followed = !std::mem::replace(&mut followed_seen, true);
                let corner = result
                    .map(|index| corner_of(&run.analyses[index]))
                    .filter(|corner| !corner.is_empty())
                    .unwrap_or_else(|| planned_corner(instance));
                let state = match clock {
                    Some(_) if !live => TaskState::Stopped,
                    Some(clock) => {
                        let reach = if followed && clock.finished.is_none() {
                            Reach::Followed(percent)
                        } else {
                            Reach::Beside
                        };
                        if stopping {
                            TaskState::Stopping(reach)
                        } else if clock.finished.is_some() {
                            TaskState::Done
                        } else {
                            TaskState::Running(reach)
                        }
                    }
                    None if !live => TaskState::NotRun,
                    None => TaskState::Waiting,
                };
                (
                    state,
                    corner,
                    clock.and_then(|clock| clock.finished),
                    String::new(),
                )
            };
        rows.push(TaskRow {
            task: RunTask {
                run: run.run_id,
                task,
            },
            run: run.id,
            test: test.clone(),
            analysis,
            corner,
            state,
            started,
            ended,
            message,
            result,
        });
    };
    match run.provenance() {
        Some(SimulationRunProvenance::Prepared(receipt)) => {
            for (index, task) in receipt.tasks().iter().enumerate() {
                // A task's result is the one its prepared identity produced.
                let result = run.analyses.iter().position(|result| {
                    result.provenance().is_some_and(|provenance| {
                        provenance.source_instance_id() == task.instance_id()
                    })
                });
                let authored = task
                    .derived_from()
                    .map_or(task.instance_id(), |derived| derived.authored());
                let fallback = result.map_or_else(
                    || task.result_analysis_type().display_name().to_owned(),
                    |index| run.analyses[index].label.clone(),
                );
                let instance = Some(task.instance_id());
                push(rows, index, instance, Some(authored), result, fallback);
            }
        }
        _ => {
            for (index, result) in run.analyses.iter().enumerate() {
                let provenance = result.provenance();
                let instance = provenance.map(|provenance| provenance.source_instance_id());
                let authored =
                    provenance.map(|provenance| provenance.authored_source_instance_id());
                push(
                    rows,
                    index,
                    instance,
                    authored,
                    Some(index),
                    result.label.clone(),
                );
            }
        }
    }
    rows[first..].sort_by_key(|row| row.state.place());
}

/// The first failed task of `run`, as its row names it.
#[must_use]
pub fn first_failed_task(model: &Model, run: &SimulationRun) -> Option<RunTask> {
    let mut rows = Vec::new();
    run_rows(model, run, &mut rows);
    rows.into_iter()
        .find(|row| row.state == TaskState::Failed)
        .map(|row| row.task)
}

/// Every task of every retained run, newest run first. A run lists what is
/// running, then what failed, then what waits, then the rest, each in the
/// order the run prepared them.
#[must_use]
pub fn task_rows(model: &Model) -> Vec<TaskRow> {
    let mut rows = Vec::new();
    for run in &model.simulation.retained.runs {
        run_rows(model, run, &mut rows);
    }
    rows
}

/// How many tasks failed in the newest run of each test: what the Runs tab
/// counts. A test run again without failures clears its count.
#[must_use]
pub fn failed_task_count(model: &Model) -> usize {
    let mut seen = Vec::new();
    let mut failed = 0;
    for run in &model.simulation.retained.runs {
        let plan = run
            .prepared_receipt()
            .and_then(crate::state::PreparedRunReceipt::simulation_plan_id);
        if seen.contains(&plan) {
            continue;
        }
        seen.push(plan);
        failed += run
            .analyses
            .iter()
            .filter(|result| !result.success && !result.is_live_partial())
            .count()
            * usize::from(run.lifecycle != SimulationRunLifecycle::Aborted);
    }
    failed
}

/// The runs waiting for the running one to end, first to start first: each
/// a line under the bar, with its Remove.
#[must_use]
pub fn waiting_runs(model: &Model) -> &[QueuedRun] {
    &model.simulation.execution.queued_runs
}

/// What a waiting run's line reads: its name, then how many tasks it holds.
#[must_use]
pub fn waiting_words(run: &QueuedRun) -> (String, String) {
    let tasks = if run.tasks == 1 {
        "1 task".to_owned()
    } else {
        format!("{} tasks", run.tasks)
    };
    (run.name.clone(), tasks)
}

/// Take the waiting run `ticket` names out before it starts: what its line's
/// Remove does.
pub fn remove_waiting_run(model: &mut Model, ticket: u64) {
    model.simulation.execution.cancel_queued_run = Some(ticket);
}

/// What the rows read, as a number that moves whenever a row's words would.
fn rows_key(model: &Model) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    let simulation = &model.simulation;
    for run in simulation.retained.runs.iter() {
        run.run_id.hash(&mut hasher);
        run.id.hash(&mut hasher);
        (run.lifecycle as u8).hash(&mut hasher);
        run.analyses.len().hash(&mut hasher);
        run.analyses
            .last()
            .is_some_and(|result| result.is_live_partial())
            .hash(&mut hasher);
    }
    simulation.execution.active_execution.hash(&mut hasher);
    simulation.execution.abort_request.hash(&mut hasher);
    for task in &simulation.execution.started_tasks {
        task.instance.hash(&mut hasher);
        task.finished.is_some().hash(&mut hasher);
    }
    simulation
        .execution
        .reported_progress
        .map(crate::simulation::status::simulation_progress_percent)
        .hash(&mut hasher);
    simulation
        .execution
        .task_progress
        .as_ref()
        .map(|progress| (progress.task, progress.point.clone()))
        .hash(&mut hasher);
    model
        .sim_setup
        .active_plan_name()
        .as_str()
        .hash(&mut hasher);
    for plan in model.sim_setup.inactive_plans() {
        plan.name().as_str().hash(&mut hasher);
    }
    hasher.finish()
}

/// The rows, built again only when what they read has moved.
fn cached_rows(ui: &Ui, model: &Model) -> (u64, Arc<Vec<TaskRow>>) {
    let id = egui::Id::new("workbench.console.runs.rows");
    let key = rows_key(model);
    if let Some((held, rows)) = ui.data(|data| data.get_temp::<(u64, Arc<Vec<TaskRow>>)>(id))
        && held == key
    {
        return (key, rows);
    }
    let rows = Arc::new(task_rows(model));
    ui.data_mut(|data| data.insert_temp(id, (key, Arc::clone(&rows))));
    (key, rows)
}

/// The run `task` belongs to, by its place in the history.
fn run_index(model: &Model, task: RunTask) -> Option<usize> {
    model
        .simulation
        .retained
        .runs
        .iter()
        .position(|run| run.run_id == task.run)
}

/// Why `row`'s task cannot be acted on, when its run has left the history.
fn retired(row: &TaskRow) -> String {
    format!("Run {} is no longer retained.", row.run)
}

/// Why Open netlist cannot open `row`'s deck, if it cannot.
#[must_use]
pub fn netlist_refusal(model: &Model, row: &TaskRow) -> Option<String> {
    let deck = model.simulation.retained.executed_decks.get(row.run);
    match deck {
        Some(deck) if row.task.task < deck.points.len() => None,
        _ => Some(format!(
            "The netlist of Run {} is not kept: {}.",
            row.run,
            crate::state::absent_deck_reason()
        )),
    }
}

/// Why Open in Results cannot open `row`'s task, if it cannot.
#[must_use]
pub fn results_refusal(model: &Model, row: &TaskRow) -> Option<String> {
    if run_index(model, row.task).is_none() {
        return Some(retired(row));
    }
    row.result
        .is_none()
        .then(|| "The task has no result yet.".to_owned())
}

/// Select `row`'s task: its run, and its result where it has one, become
/// the active result every view of it shows, the dock's plot among them.
pub fn show_task(model: &mut Model, row: &TaskRow) {
    let Some(index) = run_index(model, row.task) else {
        return;
    };
    let _ = match row.result {
        Some(result) => model.simulation.select_run_analysis(index, result),
        None => model.simulation.select_run(index),
    };
}

/// Open the deck the engine read for `row`'s task in the Netlist workspace.
pub fn open_netlist(app: &mut impl WorkbenchHost, row: &TaskRow) {
    if let Some(refusal) = netlist_refusal(app.model(), row) {
        app.workbench_mut().prompt(refusal);
        return;
    }
    app.workbench_mut().outbox.push(RevealExecutedDeck {
        seq: row.run,
        point: row.task.task,
    });
}

/// The line of its run's log `row`'s task starts at, or for a failed task
/// the first error it wrote: what Open log shows.
fn log_line(run: &SimulationRun, row: &TaskRow) -> Option<(usize, LogSeverity)> {
    let started = (row.started? * 1_000.0) as u64;
    let ended = row.ended.map(|ended| (ended * 1_000.0).ceil() as u64);
    let lines = run.log.lines();
    let within = |unix_ms: u64| unix_ms >= started && ended.is_none_or(|ended| unix_ms <= ended);
    let failure = (row.state == TaskState::Failed)
        .then(|| {
            lines
                .iter()
                .position(|line| within(line.unix_ms) && line.severity == LogSeverity::Error)
        })
        .flatten();
    failure
        .or_else(|| lines.iter().position(|line| line.unix_ms >= started))
        .map(|index| (index, lines[index].severity))
}

/// Open the Console on the log of `row`'s run, at the task's lines.
pub fn open_log(app: &mut impl WorkbenchHost, row: &TaskRow) {
    let Some(index) = run_index(app.model(), row.task) else {
        app.workbench_mut().prompt(retired(row));
        return;
    };
    let line = log_line(&app.model().simulation.retained.runs[index], row);
    let workbench = app.workbench_mut();
    let channel = ConsoleChannel::Run(row.run);
    match line {
        Some((line, severity)) => workbench
            .console_view
            .show_line(channel, line as u64, severity),
        None => workbench.console_view.open(channel),
    }
    workbench.open_console();
    workbench.console_page = ConsolePage::Console;
}

/// Open `row`'s task in Results: its run, on its analysis.
pub fn open_in_results(app: &mut impl WorkbenchHost, row: &TaskRow) {
    if let Some(refusal) = results_refusal(app.model(), row) {
        app.workbench_mut().prompt(refusal);
        return;
    }
    show_task(app.model_mut(), row);
    app.execute(ids::OPEN_RUN_IN_RESULTS);
}

/// A command the bar and the row menu offer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunsCommand {
    OpenNetlist,
    OpenLog,
    OpenInResults,
    CopyMessage,
}

impl RunsCommand {
    const BAR: [Self; 3] = [Self::OpenNetlist, Self::OpenLog, Self::OpenInResults];
    const MENU: [Self; 4] = [
        Self::OpenNetlist,
        Self::OpenLog,
        Self::OpenInResults,
        Self::CopyMessage,
    ];

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::OpenNetlist => "Open netlist",
            Self::OpenLog => "Open log",
            Self::OpenInResults => "Open in Results",
            Self::CopyMessage => "Copy message",
        }
    }

    /// Why it cannot act on `row`, if it cannot.
    fn refusal(self, model: &Model, row: Option<&TaskRow>) -> Option<String> {
        let Some(row) = row else {
            return Some(NOTHING_SELECTED.to_owned());
        };
        match self {
            Self::OpenNetlist => netlist_refusal(model, row),
            Self::OpenLog => run_index(model, row.task).is_none().then(|| retired(row)),
            Self::OpenInResults => results_refusal(model, row),
            Self::CopyMessage => None,
        }
    }
}

/// Carry out `command` on the selected task: what the bar's buttons do.
pub fn act_on_selected(app: &mut impl WorkbenchHost, command: RunsCommand) {
    let Some(selected) = app.workbench().runs_view.selected else {
        app.workbench_mut().prompt(NOTHING_SELECTED.to_owned());
        return;
    };
    let row = task_rows(app.model())
        .into_iter()
        .find(|row| row.task == selected);
    match row {
        Some(row) => act(app, command, &row, None),
        None => app
            .workbench_mut()
            .prompt("That task's run is no longer retained.".to_owned()),
    }
}

fn act(app: &mut impl WorkbenchHost, command: RunsCommand, row: &TaskRow, ui: Option<&Ui>) {
    match command {
        RunsCommand::OpenNetlist => open_netlist(app, row),
        RunsCommand::OpenLog => open_log(app, row),
        RunsCommand::OpenInResults => open_in_results(app, row),
        RunsCommand::CopyMessage => {
            if let Some(ui) = ui {
                ui.ctx().copy_text(row.copied_message());
            }
        }
    }
}

/// A time as values and muted units: `1 min 4 s` as `1`, ` min `, `4`, ` s`.
fn time_runs(words: &str) -> Vec<TextRun> {
    let mut runs: Vec<TextRun> = Vec::new();
    for (index, part) in words.split(' ').enumerate() {
        let numeric = part
            .chars()
            .next()
            .is_some_and(|first| first.is_ascii_digit());
        let spaced = if index == 0 {
            part.to_owned()
        } else {
            format!(" {part}")
        };
        match (numeric, runs.last_mut()) {
            (true, _) => runs.push(TextRun::Value(spaced)),
            (false, Some(TextRun::Muted(muted))) => muted.push_str(&spaced),
            (false, _) => runs.push(TextRun::Muted(spaced)),
        }
    }
    runs
}

/// The page's columns, in order.
const HEADS: [&str; 7] = [
    "Run", "Test", "Analysis", "Corner", "State", "Time", "Message",
];

/// A solving task's State. The followed task's is a bar as far across as it
/// has gone, the share beside it, or a sweep while the engine does not say;
/// while it is stopped, the same bar dimmed beside "Stopping". Its words read
/// out "Running, 4%". A task solving beside it reads "Running" behind the
/// busy mark, dimmed while it is stopped.
fn progress_cell(state: TaskState) -> Option<Cell> {
    let (reach, stopping) = match state {
        TaskState::Running(reach) => (reach, false),
        TaskState::Stopping(reach) => (reach, true),
        _ => return None,
    };
    let Reach::Followed(percent) = reach else {
        let cell = Cell::text(state.words()).busy();
        return Some(if stopping { cell.dimmed() } else { cell });
    };
    let figures = match percent {
        _ if stopping => vec![TextRun::Value("Stopping".to_owned())],
        Some(percent) => vec![
            TextRun::Value(percent.to_string()),
            TextRun::Muted("%".to_owned()),
        ],
        None => Vec::new(),
    };
    let done = percent.map(|percent| f32::from(percent) / 100.0);
    let cell = Cell::progress(state.words(), done, figures);
    Some(if stopping { cell.dimmed() } else { cell })
}

/// One row's cells at `now`. What a task does not know yet, or has none
/// of, is a faint dash; only a success's message is left blank.
fn cells(row: &TaskRow, now: f64) -> Vec<Cell> {
    let words = |text: &str| {
        if text.is_empty() {
            Cell::absent()
        } else {
            Cell::text(text)
        }
    };
    let state = match (progress_cell(row.state), row.state.problem()) {
        (Some(bar), _) => bar,
        (None, Some(problem)) => Cell::problem(row.state.words(), problem),
        (None, None) => Cell::text(row.state.words()),
    }
    .sort_by(SortKey::Status(row.state.severity()));
    let time = row.seconds(now).map_or_else(
        || Cell::absent().sort_by(SortKey::Missing),
        |seconds| {
            let words = crate::quantity::format_elapsed(seconds);
            Cell::runs(time_runs(&words)).sort_by(SortKey::Number(seconds))
        },
    );
    let message = if row.message.is_empty() {
        Cell::empty()
    } else {
        Cell::text(&row.message).hint(row.copied_message())
    };
    vec![
        Cell::number(row.run.to_string()).sort_by(SortKey::Number(row.run as f64)),
        words(&row.test),
        words(&row.analysis),
        words(&row.corner),
        state,
        time,
        message,
    ]
}

/// A line per waiting run between the bar and the table, as tall as a row of
/// the table and ruled under like one: its name, how many tasks it holds and
/// that it waits, muted, with its Remove at the line's end. Returns the run
/// whose Remove was pressed.
fn waiting_lines(ui: &mut Ui, waiting: &[QueuedRun]) -> Option<u64> {
    use crate::ui::theme::{self, FontWeight};
    use crate::ui::tokens::{self, Tokens};
    use crate::ui::widgets::table::{LineHeights, TABLE_EDGE_INSET};

    let t = Tokens::get(ui.ctx());
    let height = LineHeights::standard(&t).row;
    let font = theme::sans(tokens::FS_1, FontWeight::Regular);
    let mut removed = None;
    for run in waiting {
        let (rect, _) = ui.allocate_exact_size(
            egui::vec2(ui.available_width(), height),
            egui::Sense::hover(),
        );
        let inner = rect.shrink2(egui::vec2(TABLE_EDGE_INSET, 0.0));
        let mut end = ui.new_child(
            UiBuilder::new()
                .max_rect(inner)
                .layout(Layout::right_to_left(Align::Center)),
        );
        let remove = Button::new("Remove").compact().show(&mut end);
        if remove
            .on_hover_text("Take this run out of the queue before it starts.")
            .clicked()
        {
            removed = Some(run.ticket);
        }
        let room = (end.min_rect().left() - inner.left() - TABLE_EDGE_INSET).max(0.0);
        let (name, tasks) = waiting_words(run);
        let mut job = egui::text::LayoutJob::default();
        job.wrap.max_width = room;
        job.wrap.max_rows = 1;
        job.wrap.break_anywhere = true;
        job.wrap.overflow_character = Some('\u{2026}');
        job.append(
            &name,
            0.0,
            egui::TextFormat::simple(font.clone(), t.color.text),
        );
        job.append(
            &format!(" \u{b7} {tasks} \u{b7} queued"),
            0.0,
            egui::TextFormat::simple(font.clone(), t.color.text_dim),
        );
        let galley = ui.painter().layout_job(job);
        let at = pos2(inner.left(), rect.center().y - galley.size().y * 0.5);
        ui.painter().galley(at, galley, t.color.text);
        ui.painter().hline(
            rect.x_range(),
            rect.bottom() - 0.5,
            egui::Stroke::new(1.0, t.color.border),
        );
    }
    removed
}

/// The Runs page: its bar, the runs waiting behind the running one, and the
/// table of tasks.
pub fn page(ui: &mut Ui, app: &mut impl WorkbenchHost) {
    let (revision, rows) = cached_rows(ui, app.model());
    let now = crate::time_compat::unix_epoch().as_secs_f64();
    let view = &app.workbench().runs_view;
    let filter = view.state;
    let shown = rows
        .iter()
        .enumerate()
        .filter(|(_, row)| row.state.kept_by(filter))
        .map(|(index, _)| index)
        .collect::<Vec<_>>();
    let selected = view
        .selected
        .and_then(|task| shown.iter().position(|&index| rows[index].task == task));
    let lead = selected.map(|at| &rows[shown[at]]);

    // The bar stands on the tab strip's rule, over the body's top inset, as
    // every page's toolbar does.
    let area = Rect::from_min_max(
        pos2(
            ui.max_rect().left(),
            ui.cursor().top() - CONSOLE_BODY_PADDING_TOP,
        ),
        ui.max_rect().right_bottom(),
    );
    let mut page = ui.new_child(
        UiBuilder::new()
            .max_rect(area)
            .layout(Layout::top_down(Align::Min)),
    );
    page.spacing_mut().item_spacing.y = 0.0;
    let model = app.model();
    let refusals = RunsCommand::BAR.map(|command| command.refusal(model, lead));
    let mut query = app.workbench().runs_view.filter.clone();
    let mut state_choice = None;
    let pressed = PageBar::new().show(&mut page, |ui| {
        PageBarFilter::new("workbench.console.runs", "Filter tasks").show(ui, &mut query);
        let choices = RunTaskFilter::ALL.map(|filter| filter.label().to_owned());
        let current = RunTaskFilter::ALL
            .iter()
            .position(|choice| *choice == filter)
            .unwrap_or(0);
        state_choice = page_bar_kind(
            ui,
            "workbench.console.runs.state",
            "State",
            &choices,
            current,
        );
        let mut pressed = None;
        for (command, refusal) in RunsCommand::BAR.into_iter().zip(&refusals) {
            let response = Button::new(command.label())
                .enabled(refusal.is_none())
                .show(ui);
            match refusal {
                Some(reason) => {
                    response.on_disabled_hover_text(reason.as_str());
                }
                None if response.clicked() => pressed = Some(command),
                None => {}
            }
        }
        pressed
    });
    let view = &mut app.workbench_mut().runs_view;
    view.filter = query;
    if let Some(choice) = state_choice.and_then(|index| RunTaskFilter::ALL.get(index)) {
        view.state = *choice;
    }
    if let Some(ticket) = waiting_lines(&mut page, waiting_runs(app.model())) {
        remove_waiting_run(app.model_mut(), ticket);
    }

    if rows.is_empty() {
        page.add_space(CONSOLE_BODY_PADDING_TOP);
        super::padded(&mut page, |ui| {
            super::muted(
                ui,
                "No runs yet. Every task of a run is listed here as it runs.",
            );
        });
        ui.advance_cursor_after_rect(area);
        return;
    }

    let keys = shown
        .iter()
        .map(|&index| {
            let task = rows[index].task;
            RowKey::Text(format!("{}/{}", task.run, task.task))
        })
        .collect::<Vec<_>>();
    let table_rows = shown
        .iter()
        .map(|&index| cells(&rows[index], now))
        .collect::<Vec<_>>();
    let last = HEADS.len() - 1;
    let columns = HEADS
        .iter()
        .enumerate()
        .map(|(column, head)| {
            let width =
                fitted_standard_width(&page, head, table_rows.iter().map(|row| &row[column]));
            match column {
                0 | 5 => Column::number(*head, width).align(ColumnAlign::Right),
                column if column == last => Column::name(*head, width),
                _ => Column::words(*head, width),
            }
        })
        .collect::<Vec<_>>();
    let view = &mut app.workbench_mut().runs_view;
    view.table.filter = view.filter.clone();
    // A task chosen from elsewhere, as a failed run chooses its first failed
    // task, is brought into view.
    let reveal = match selected {
        Some(at) if view.table.selected_row() != Some(at) => {
            view.table.select(at, Some(keys[at].clone()));
            true
        }
        None => {
            view.table.selection = None;
            false
        }
        Some(_) => false,
    };
    let response = DataTable::new("workbench.console.runs", &columns, shown.len())
        .state(&mut view.table)
        .keys(&keys)
        .standard_rows()
        .revision(revision)
        .reveal_selection(reveal)
        .max_height(page.available_height())
        .show(&mut page, |index| table_rows[index].clone());
    let chosen = view.table.selected_row().map(|at| rows[shown[at]].clone());
    if response.selection_changed {
        view.selected = chosen.as_ref().map(|row| row.task);
        if let Some(row) = &chosen {
            show_task(app.model_mut(), row);
        }
    }
    if let Some(at) = response.activate
        && let Some(&index) = shown.get(at)
    {
        open_in_results(app, &rows[index]);
    }
    if let Some(command) = pressed
        && let Some(row) = &chosen
    {
        act(app, command, row, Some(&page));
    }
    let menu_row = row_menu(&page, app, response.context_menu, |at| {
        shown.get(at).map(|&index| &rows[index])
    });
    if let Some((row, command)) = menu_row {
        act(app, command, &row, Some(&page));
    }
    ui.advance_cursor_after_rect(area);
}

/// The row menu: the bar's commands and Copy message, on the row the reader
/// right-clicked. Returns the row and the command taken.
fn row_menu<'a>(
    ui: &Ui,
    app: &impl WorkbenchHost,
    request: Option<crate::ui::widgets::table::ContextRequest>,
    row_at: impl Fn(usize) -> Option<&'a TaskRow>,
) -> Option<(TaskRow, RunsCommand)> {
    let id = egui::Id::new("workbench.console.runs.menu");
    let at = id.with("at");
    if let Some(request) = request
        && let Some(row) = row_at(request.cell.row)
    {
        ui.ctx()
            .data_mut(|data| data.insert_temp(at, (row.clone(), request.position)));
    }
    let (row, position) = ui
        .ctx()
        .data(|data| data.get_temp::<(TaskRow, egui::Pos2)>(at))?;
    if request.is_none() && !egui::Popup::is_id_open(ui.ctx(), id) {
        return None;
    }
    let mut taken = None;
    egui::Popup::new(
        id,
        ui.ctx().clone(),
        egui::PopupAnchor::Position(position),
        egui::LayerId::new(egui::Order::Foreground, id),
    )
    .kind(egui::PopupKind::Menu)
    .open_memory(
        request
            .is_some()
            .then_some(egui::SetOpenCommand::Bool(true)),
    )
    .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
    .show(|ui| {
        ui.set_min_width(160.0);
        for command in RunsCommand::MENU {
            if command == RunsCommand::CopyMessage {
                ui.separator();
            }
            let refusal = command.refusal(app.model(), Some(&row));
            let response = ui.add_enabled(refusal.is_none(), egui::Button::new(command.label()));
            match refusal {
                Some(reason) => {
                    response.on_disabled_hover_text(reason);
                }
                None if response.clicked() => {
                    taken = Some(command);
                    ui.close();
                }
                None => {}
            }
        }
    });
    taken.map(|command| (row, command))
}
