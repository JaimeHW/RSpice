//! Return edges out of a retained dataset.
//!
//! Everything in the studio flows into a run; these are the resolutions that
//! let a reader walk back out of one. Each resolves the whole destination —
//! workspace, page, and selection — before anything navigates, so a hop that
//! cannot land says why instead of arriving somewhere with the object lost.

use crate::state::{RetainedSimulationState, SimulationState};
use crate::ui::widgets::NotificationAction;
use crate::workbench::app_state::Model;
use crate::workbench::documents::result_document::{ResultsReads, waveform_plotted};
use crate::workbench::framework::command_registry::ids;
use crate::workbench::framework::feature::Execute;
use crate::workbench::state::ConsoleChannel;
use crate::workbench::state::WorkbenchSession;
use crate::workbench::state::plan_provenance::{self, ProducingPlanHop};
use rspice_results::counterpart::counterpart;
use rspice_results::result_presentation::{AnalysisPresentationKey, SourceWaveformPresentationKey};
use rspice_results_ui::selection::ResultBrowserSelectionKey;
use std::collections::HashSet;

/// What the browser's ticks say: every curve the strips draw, the active
/// run's, those of the runs overlaid on them and the single signals of other
/// runs, and the quantities ticked that have no curve.
pub(crate) fn ticked_result_quantities(
    model: &Model,
    results: &crate::workbench::documents::result_document::ResultsState,
) -> HashSet<ResultBrowserSelectionKey> {
    let mut ticked = results.session.checked_result_quantities.clone();
    let simulation = &model.simulation;
    let Some(active) = simulation.active_run() else {
        return ticked;
    };
    ticked.extend(
        crate::workbench::documents::result_document::browser_plot::picked_signals(simulation)
            .into_iter()
            .cloned()
            .map(ResultBrowserSelectionKey::Waveform),
    );
    let revision = simulation.retained.runs.revision();
    let indices = &results.session.signal_indices;
    let overlaid = simulation
        .view
        .overlay_dataset_ids
        .iter()
        .filter_map(|dataset| simulation.retained.run_by_dataset_id(*dataset))
        .collect::<Vec<_>>();
    for analysis in &active.analyses {
        let analysis_key = AnalysisPresentationKey::new(active.dataset_id, analysis);
        let matches = overlaid
            .iter()
            .filter_map(|run| {
                let other = counterpart(active, analysis, run).ok()?;
                let other_key = AnalysisPresentationKey::new(run.dataset_id, other);
                Some((other_key, other, indices.index(&revision, other_key, other)))
            })
            .collect::<Vec<_>>();
        // The columns whose tick to read. With the analysis indexed, those
        // its dataset plots and those the reader or the open saved pane
        // names, for no other column can be on the plot: a tick after a
        // million-device run is not a walk of a million columns.
        let columns: Box<dyn Iterator<Item = usize>> =
            match indices.index(&revision, analysis_key, &analysis.data) {
                Some(index) => {
                    let mut columns = index.plotted().to_vec();
                    let named = results
                        .session
                        .waveform_visibility
                        .keys()
                        .filter(|key| key.analysis() == analysis_key)
                        .map(SourceWaveformPresentationKey::source_name)
                        .chain(pane_trace_labels(model, results, analysis_key));
                    for name in named {
                        columns.extend(index.columns_named(&analysis.data, name));
                    }
                    columns.sort_unstable();
                    columns.dedup();
                    Box::new(columns.into_iter())
                }
                None => Box::new(0..analysis.waveforms.len()),
            };
        for column in columns {
            let waveform = &analysis.waveforms[column];
            let key = SourceWaveformPresentationKey::new(analysis_key, &waveform.name);
            if !waveform_plotted(model, results, &key, &waveform.name, waveform.visible) {
                continue;
            }
            ticked.insert(ResultBrowserSelectionKey::Waveform(key));
            for (other_key, other, other_index) in &matches {
                let overlays = match other_index {
                    Some(index) => index.columns_named(other, &waveform.name).next().is_some(),
                    None => other.waveforms.iter().any(|w| w.name == waveform.name),
                };
                if overlays {
                    ticked.insert(ResultBrowserSelectionKey::Waveform(
                        SourceWaveformPresentationKey::new(*other_key, &waveform.name),
                    ));
                }
            }
        }
    }
    ticked
}

/// The names of the traces of the open saved pane on `analysis`, whose ticks
/// it decides.
fn pane_trace_labels<'a>(
    model: &'a Model,
    results: &crate::workbench::documents::result_document::ResultsState,
    analysis: AnalysisPresentationKey,
) -> Vec<&'a str> {
    let Some(context) = results
        .session
        .persistent_pane_context
        .filter(|context| context.analysis == analysis)
    else {
        return Vec::new();
    };
    model
        .workspace
        .content
        .visualization_document(context.document_id)
        .map(|document| {
            document
                .traces()
                .iter()
                .filter(|trace| trace.pane_id == context.pane_id)
                .map(|trace| trace.label.as_str())
                .collect()
        })
        .unwrap_or_default()
}

/// Whether "Export result dataset…" has a displayed view to write.
///
/// The export writes the *displayed* result view, and that resolution starts
/// at the active Results document. Offering the command whenever any dataset
/// was retained meant pressing it from another workspace produced a console
/// warning instead of a file.
pub(crate) fn dataset_export_is_resolvable(state: ResultsReads<'_>) -> bool {
    use crate::workbench::state::{Workspace, WorkspaceDocumentId};

    state.model.simulation.retained.has_results()
        && matches!(
            state.workbench.documents.active(Workspace::Results),
            Some(
                WorkspaceDocumentId::ResultDataset(_)
                    | WorkspaceDocumentId::VisualizationDocument(_)
            )
        )
}

/// Select the newest run that actually holds a dataset, for Results to
/// open on.
///
/// The controls that say "the results" without naming a run — the status
/// bar's engine chip, the split-stage toggle — mean the newest materialized
/// one. Returns false when there is none, so the caller states that rather
/// than navigating to an empty document.
pub(crate) fn select_newest_retained_run(simulation: &mut SimulationState) -> bool {
    simulation
        .retained
        .newest_retained_result_run_index()
        .is_some_and(|index| simulation.select_run(index))
}

/// Take the navigation offer a notice carried, and say whether it selected
/// a run for Results to open on.
///
/// A retained notice can outlive what it points at — history is pruned, a
/// project is closed — so the run is re-resolved by its display sequence at
/// the moment the offer is taken, and a lost run is reported rather than
/// leaving the click to do nothing.
pub(crate) fn follow_notification_action(
    model: &mut Model,
    workbench: &mut WorkbenchSession,
    action: NotificationAction,
) -> bool {
    match action {
        NotificationAction::OpenRunInResults { run_sequence } => {
            let selected = model.simulation.select_run_by_sequence(run_sequence);
            if !selected {
                workbench
                    .prompt_warning(RetainedSimulationState::retired_run_message(run_sequence));
            }
            selected
        }
        NotificationAction::OpenRunInVerify { run_sequence } => {
            workbench
                .outbox
                .push(crate::workbench::framework::requests::ShowRunInVerify { run_sequence });
            false
        }
        // The dock's plot, where the reader is still on a page that plots in
        // the dock; elsewhere, Results, so the offer always shows the plot
        // it names.
        NotificationAction::ShowPlot { run_sequence } => {
            if !model.simulation.select_run_by_sequence(run_sequence) {
                workbench
                    .prompt_warning(RetainedSimulationState::retired_run_message(run_sequence));
                return false;
            }
            if workbench.plots_in_dock() {
                workbench.show_plot_page();
                return false;
            }
            true
        }
        NotificationAction::ShowInConsole { log_id } => {
            workbench.show_log_line(&model.log_buffer, log_id);
            false
        }
        // The first file missing now: one located since the notice was
        // raised is not asked about again.
        NotificationAction::LocateModelFile => {
            if model.model_files_need_looking_at() {
                model.look_at_model_files();
            }
            match model.missing_model_files().into_iter().next() {
                Some(library) => workbench
                    .outbox
                    .push(crate::workbench::framework::requests::LocateModelFile { library }),
                None => workbench
                    .prompt("Every model file of the project is where the project expects it."),
            }
            false
        }
        NotificationAction::Save => {
            workbench.outbox.push(Execute(ids::SAVE));
            false
        }
        NotificationAction::OpenPublishedPage { page } => {
            workbench
                .outbox
                .push(crate::workbench::framework::requests::OpenPublishedPage { page });
            false
        }
        NotificationAction::ShowPublishing => {
            workbench.outbox.push(Execute(ids::PUBLISH));
            false
        }
        NotificationAction::ShowInProblems => {
            workbench.show_problem_findings();
            false
        }
    }
}

/// Open the Console on one run's own log, from its latest line.
///
/// Callers offer this only for a run the session still holds; a run dropped
/// between the offer and the click is reported rather than opened as an empty
/// channel.
pub fn open_run_log(model: &Model, workbench: &mut WorkbenchSession, run_sequence: u64) {
    if model
        .simulation
        .retained
        .run_by_sequence(run_sequence)
        .is_none()
    {
        workbench.prompt_warning(RetainedSimulationState::retired_run_message(run_sequence));
        return;
    }
    workbench
        .console_view
        .open(ConsoleChannel::Run(run_sequence));
    open_console_page(workbench);
}

/// Open the Console on one run's own log with line `line` selected and in
/// view: a line a finding names as the one that states it.
///
/// A run dropped since the finding was made is reported rather than opened
/// as an empty channel.
pub fn show_run_line(
    model: &Model,
    workbench: &mut WorkbenchSession,
    run_sequence: u64,
    line: usize,
) {
    let Some(severity) = model
        .simulation
        .retained
        .run_by_sequence(run_sequence)
        .map(|run| run.log.lines().get(line).map(|line| line.severity))
    else {
        workbench.prompt_warning(format!(
            "Run {run_sequence} is no longer in this session, so its log could not be opened."
        ));
        return;
    };
    let view = &mut workbench.console_view;
    match severity {
        Some(severity) => view.show_line(ConsoleChannel::Run(run_sequence), line as u64, severity),
        None => view.open(ConsoleChannel::Run(run_sequence)),
    }
    open_console_page(workbench);
}

/// The run that produced dataset `dataset`, while the session still holds it.
pub fn producing_run(
    runs: &[crate::state::SimulationRun],
    dataset: crate::product::DatasetId,
) -> Option<u64> {
    runs.iter()
        .find(|run| run.dataset_id == dataset)
        .map(|run| run.id)
}

fn open_console_page(workbench: &mut crate::workbench::state::WorkbenchSession) {
    // Opening the dock alone shows whichever page was last shown.
    workbench.open_console();
    workbench.console_page = crate::workbench::state::ConsolePage::Console;
}

/// Resolve the hop to the test that made the run, for the running
/// application.
///
/// One line of glue over the owner in `workbench::state::plan_provenance`, so
/// the dispatcher and the read-only surfaces that draw the same claim cannot
/// drift apart.
pub(crate) fn producing_plan_hop(
    state: ResultsReads<'_>,
) -> Result<ProducingPlanHop, &'static str> {
    plan_provenance::producing_plan_hop(&state.model.simulation, &state.model.sim_setup)
}

/// The run whose executed source the deck hop would open, or why there is
/// none.
///
/// The two refusals are different facts. A session with no run selected has
/// nothing to open. A selected run whose deck the archive no longer holds has
/// something to open and cannot, and the reader has to be told which of the two
/// it is rather than left to infer it from a control that does nothing.
pub(crate) fn task_deck_hop(state: ResultsReads<'_>) -> Result<u64, &'static str> {
    let run = state
        .model
        .simulation
        .active_run()
        .ok_or("no run is selected")?;
    if state
        .model
        .simulation
        .retained
        .executed_decks
        .get(run.id)
        .is_none()
    {
        return Err(crate::state::absent_deck_reason());
    }
    Ok(run.id)
}

/// The run that produced the one check-marked Data Browser quantity, or,
/// with no quantity check-marked, the one run whose curves are on the plot:
/// the log the hop would open.
///
/// The context menus that offer this act on the row they were opened on. The
/// palette has no row, so it acts on the browser's check-marks — and refuses
/// rather than choosing, because five quantities can come from five runs, and
/// picking one silently would be the studio deciding which the reader meant.
pub(crate) fn producer_log_hop(state: ResultsReads<'_>) -> Result<u64, &'static str> {
    if state.model.simulation.active_run().is_none() {
        return Err("no run is selected");
    }
    let checked = &state.results.session.checked_result_quantities;
    let dataset = match checked.len() {
        // Plotted curves are ticks too, and any number of them can come from
        // one run, which is one destination.
        0 => {
            let ticked = ticked_result_quantities(state.model, state.results);
            let datasets = ticked
                .iter()
                .map(ResultBrowserSelectionKey::dataset_id)
                .collect::<HashSet<_>>();
            match (datasets.len(), datasets.into_iter().next()) {
                (1, Some(dataset)) => dataset,
                (0, _) => return Err("check-mark the Data browser quantity whose run log to open"),
                _ => return Err("check-mark exactly one Data browser quantity"),
            }
        }
        1 => checked
            .iter()
            .next()
            .expect("one check-marked quantity")
            .dataset_id(),
        _ => return Err("check-mark exactly one Data browser quantity"),
    };
    producing_run(&state.model.simulation.retained.runs, dataset)
        .ok_or("the run that produced the check-marked quantity is no longer held")
}
