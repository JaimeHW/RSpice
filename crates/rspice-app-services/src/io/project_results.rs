//! Application capture and restoration of portable project results.
use crate::state::{AnalysisResult, RetainedTrace, SimulationRun, SimulationState};
use rspice_formats::project_results::*;

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    /// Captures of the retained results whole, each a record of every
    /// signal of every run.
    pub static WHOLE_RESULT_CAPTURES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

pub fn capture_simulation_results(state: &SimulationState) -> ProjectSimulationResults {
    if state.retained.runs.is_empty() && state.retained.left_out_runs.is_empty() {
        // Clearing datasets preserves both their allocation history and
        // the project's retention decision across save and session restore.
        return capture_simulation_results_without_runs(state);
    }
    #[cfg(any(test, feature = "test-support"))]
    WHOLE_RESULT_CAPTURES.with(|captures| captures.set(captures.get() + 1));
    with_runs(state, state.retained.runs.iter().map(capture_run).collect())
}

/// [`capture_simulation_results`] with each run by its header alone
/// ([`ProjectSimulationRun::header_of`]): what tells the retained results apart
/// for a dirty check, which reads no signal. Never a file's results: it does
/// not validate.
pub fn capture_simulation_result_headers(state: &SimulationState) -> ProjectSimulationResults {
    if state.retained.runs.is_empty() && state.retained.left_out_runs.is_empty() {
        return capture_simulation_results_without_runs(state);
    }
    with_runs(
        state,
        state
            .retained
            .runs
            .iter()
            .map(|run| ProjectSimulationRun::header_of(&run.data))
            .collect(),
    )
}

fn with_runs(state: &SimulationState, runs: Vec<ProjectSimulationRun>) -> ProjectSimulationResults {
    ProjectSimulationResultsData {
        runs: ProjectRuns::new(runs, state.retained.left_out_runs.clone()),
        imported_transient_checkpoints: state.retained.imported_transient_checkpoints.clone(),
        next_run_id: next_run_id(state),
        retained_dataset_limit: state.retained.retained_dataset_limit,
        disk_per_run_bytes: state.retained.disk_per_run_bytes,
        active_run_stable_id: state.reader_run().map(|run| run.run_id),
        active_dataset_id: state.reader_run().map(|run| run.dataset_id),
        active_analysis_sequence: state.reader_analysis().map(|analysis| analysis.id),
        overlay_dataset_ids: state.view.overlay_dataset_ids.clone(),
        overlaid_signals: state.view.overlaid_signals.listed(),
        executed_decks: ProjectExecutedDecks::from_archive(
            &state.retained.executed_decks,
            state
                .retained
                .runs
                .iter()
                .map(|run| run.id)
                .chain(state.retained.left_out_runs.iter().filter_map(|run| run.id)),
        ),
        ..ProjectSimulationResultsData::default()
    }
    .into()
}

/// The record a project or session keeps of `run`, naming the results store segments its
/// samples are in.
///
/// A finished analysis is kept in the store as it is retained; one the store could not take
/// then is written to it now, into the record and not the history, so the file still holds no
/// samples. An analysis still running keeps only its record: its samples are a preview the
/// finished result replaces, whether it holds them in memory or reads them from the run's
/// segment as it grows.
pub fn capture_run(run: &SimulationRun) -> ProjectSimulationRun {
    // A preview drawn from the segment holds nothing in memory, and recording each of its
    // columns is what froze the window, half a minute at a time, while a million-device run
    // drew its preview: the record is taken again whenever the preview grows.
    let previews = run
        .analyses
        .iter()
        .any(|analysis| analysis.is_live_partial());
    if !previews && !run.holds_samples_in_memory() {
        return ProjectSimulationRun::from(run);
    }
    let mut kept = run.clone();
    for analysis in &mut kept.data.analyses {
        if analysis.is_live_partial() {
            analysis.waveforms.clear();
            continue;
        }
        let ended = run.segment_end_of(&analysis.label);
        if let Err(error) =
            crate::state::run_store::store_analysis_ending(&mut analysis.data, ended)
        {
            log::warn!("{}: {error}", analysis.label);
        }
    }
    ProjectSimulationRun::from(&kept)
}

/// The results with every run left out: the imported resume inputs, the
/// retention limit, and the run counter, so the next run is not numbered as
/// one of the runs that were left out.
pub fn capture_simulation_results_without_runs(
    state: &SimulationState,
) -> ProjectSimulationResults {
    ProjectSimulationResultsData {
        imported_transient_checkpoints: state.retained.imported_transient_checkpoints.clone(),
        next_run_id: next_run_id(state),
        retained_dataset_limit: state.retained.retained_dataset_limit,
        disk_per_run_bytes: state.retained.disk_per_run_bytes,
        ..ProjectSimulationResultsData::default()
    }
    .into()
}

fn next_run_id(state: &SimulationState) -> u64 {
    let max_run_id = state
        .retained
        .runs
        .iter()
        .map(|run| run.id)
        .max()
        .unwrap_or(0);
    state.retained.next_run_id.max(max_run_id)
}
#[cfg(any(test, feature = "test-support"))]
pub fn simulation_state_from_results(
    results: ProjectSimulationResults,
) -> Result<SimulationState, String> {
    let mut state = SimulationState::default();
    restore_simulation_results(results, &mut state)?;
    Ok(state)
}
pub fn restore_simulation_results(
    results: ProjectSimulationResults,
    state: &mut SimulationState,
) -> Result<(), String> {
    let data = results.restore_with(restore_analysis)?;
    let runs = data
        .runs
        .into_iter()
        .map(SimulationRun::from_restored)
        .collect();
    state.retained.retained_dataset_limit = data.retained_dataset_limit;
    state.retained.disk_per_run_bytes = data.disk_per_run_bytes;
    state.restore_run_history(
        runs,
        data.next_run_id,
        data.active_run_stable_id,
        data.active_dataset_id,
        data.active_analysis_sequence,
        (
            data.overlay_dataset_ids,
            data.overlaid_signals.into_iter().collect(),
        ),
    );
    // After the history, because restoring it drops whatever decks and
    // records this session was holding for a different project.
    state.retained.left_out_runs = data.left_out;
    state.retained.executed_decks = data.executed_decks;
    state.retained.imported_transient_checkpoints = data.imported_transient_checkpoints;
    Ok(())
}

/// Put back into the history each run `file`, the project's file, holds that
/// the history lacks without having deleted it, and the names of those put
/// back. A run leaves the file only for a deletion the history records.
pub fn keep_runs_of_file(
    file: &ProjectSimulationResults,
    state: &mut SimulationState,
) -> Vec<String> {
    let retained = &state.retained;
    // A run held or deleted here, whether the file holds the run or only its record.
    let settled = |id: &rspice_vocabulary::product::RunId| {
        retained.runs.iter().any(|run| run.run_id == *id) || retained.runs.deleted().contains(id)
    };
    let records = retained
        .left_out_runs
        .iter()
        .chain(&retained.deleted_left_out_runs);
    let left_out: Vec<LeftOutRun> = file
        .runs
        .left_out
        .iter()
        .filter(|record| {
            !record.run_id.as_ref().is_some_and(settled)
                && !records
                    .clone()
                    .any(|known| known.is_of_the_same_run_as(record))
        })
        .cloned()
        .collect();
    let missing: Vec<&ProjectSimulationRun> = file
        .runs
        .iter()
        .filter(|run| {
            run.run_id.as_ref().is_some_and(|id| {
                !settled(id) && !records.clone().any(|known| known.run_id == Some(*id))
            })
        })
        .collect();
    if missing.is_empty() && left_out.is_empty() {
        return Vec::new();
    }
    state.retained.left_out_runs.extend(left_out);
    state.retained.next_run_id = state.retained.next_run_id.max(file.next_run_id);
    let names = missing.iter().map(|run| run.label.clone()).collect();
    let decks = file
        .executed_decks
        .clone()
        .into_archive()
        .unwrap_or_default();
    let decks = missing
        .iter()
        .map(|run| run.id)
        .chain(state.retained.left_out_runs.iter().filter_map(|run| run.id))
        .filter(|id| state.retained.executed_decks.get(*id).is_none())
        .filter_map(|id| decks.get(id).cloned())
        .collect();
    let mut runs = Vec::with_capacity(missing.len());
    for run in missing {
        match restore_project_run(run.clone()) {
            Ok(run) => runs.push(run),
            Err(reason) => state
                .retained
                .left_out_runs
                .extend(LeftOutRun::refused(run, reason)),
        }
    }
    state.put_runs_back(runs, decks);
    names
}
/// Restore one run from its project record, exactly as a project restores
/// each run of its history.
pub fn restore_project_run(run: ProjectSimulationRun) -> Result<SimulationRun, String> {
    run.into_run_with(restore_analysis)
        .map(SimulationRun::from_restored)
}
fn restore_analysis(analysis: ProjectAnalysisResult) -> Result<AnalysisResult, String> {
    let data = analysis.into_analysis_with_waveforms(|mut waveform| {
        let color = std::mem::take(&mut waveform.color);
        let visible = waveform.visible;
        RetainedTrace {
            data: waveform.into_waveform(),
            color,
            visible,
        }
    })?;
    Ok(AnalysisResult { data })
}
