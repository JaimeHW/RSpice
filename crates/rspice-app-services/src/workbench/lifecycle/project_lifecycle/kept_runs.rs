//! The runs a project's file holds stay in it until the reader deletes them.
//!
//! The run history records each deletion the reader made and each run the
//! limit on kept runs dropped. A run the file holds that the history lacks
//! without such a record was lost some other way, a session that could not
//! keep its results or a history put back from a checkpoint say: it is put
//! back into the history before the project is written, so no write takes it
//! out of the file.

use super::{LifecycleParts, LogSeverity, LogSource};

/// Put back into the history each run the project's file holds that the
/// history lacks without having deleted it, and say so: whatever lost it,
/// the next write never takes it out of the file.
pub(super) fn keep_runs_of_file(parts: &mut LifecycleParts<'_>) {
    let Some(accepted) = parts.platform.project_lifecycle.accepted() else {
        return;
    };
    let held = parts.model.simulation.retained.left_out_runs.len();
    let kept = crate::io::keep_runs_of_file(
        &accepted.baseline().simulation_results,
        &mut parts.model.simulation,
    );
    report_left_out_runs(parts, held);
    if !kept.is_empty() {
        parts.model.record(
            LogSeverity::Info,
            LogSource::Studio,
            format!(
                "The project file holds {} that the run history did not: {}. {} back in the \
                 history.",
                if kept.len() == 1 { "a run" } else { "runs" },
                kept.join(", "),
                if kept.len() == 1 { "It is" } else { "They are" },
            ),
        );
    }
}

/// Take the run history of the project's file, just read at a start, for the
/// one the stored session holds: the file's runs, without those the session
/// deleted and its file still held, and the session's runs the file does not
/// hold yet. A session stored without its runs starts with all of the file's.
pub(super) fn take_runs_of_file(parts: &mut LifecycleParts<'_>) {
    let Some(accepted) = parts.platform.project_lifecycle.accepted() else {
        return;
    };
    let file = &accepted.baseline().simulation_results;
    let simulation = &mut parts.model.simulation;
    // A run whose results the session could not keep is read from the file,
    // which keeps them beside it.
    let unread = |run: &rspice_app_state::state::SimulationRun| {
        run.unread_results().is_some()
            && file.runs.iter().any(|held| held.run_id == Some(run.run_id))
    };
    if simulation.retained.runs.iter().any(unread) {
        simulation.retained.runs.retain(|run| !unread(run));
    }
    let held = simulation.retained.left_out_runs.len();
    crate::io::keep_runs_of_file(file, simulation);
    report_left_out_runs(parts, held);
}

/// Say which runs of the file could not be read, past the `known` first.
fn report_left_out_runs(parts: &mut LifecycleParts<'_>, known: usize) {
    if let Some(warning) = rspice_project::left_out_runs_warning(
        &parts.model.simulation.retained.left_out_runs[known..],
    ) {
        parts
            .model
            .report_warning("Some runs did not open", warning);
    }
}

/// The segments of the runs deleted since the project opened: they can be
/// restored until it closes, so their results stay in its folder with the
/// ones its file reads.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn deleted_segments(
    model: &super::Model,
) -> Vec<rspice_formats::project_results::StoredSegment> {
    let retained = &model.simulation.retained;
    retained
        .deleted_runs
        .iter()
        .flat_map(|run| {
            rspice_formats::project_results::ProjectSimulationRun::from(run).stored_segments()
        })
        .chain(
            retained
                .deleted_left_out_runs
                .iter()
                .flat_map(rspice_formats::project_results::LeftOutRun::segments),
        )
        .collect()
}

/// After a save: forget the deletions no file waits for any more.
pub(super) fn settle_deletions(parts: &mut LifecycleParts<'_>) {
    if let Some(accepted) = parts.platform.project_lifecycle.accepted() {
        let written = &accepted.baseline().simulation_results.runs;
        parts
            .model
            .simulation
            .retained
            .runs
            .forget_deleted(|deleted| {
                written.iter().any(|run| run.run_id == Some(*deleted))
                    || written
                        .left_out
                        .iter()
                        .any(|run| run.run_id == Some(*deleted))
            });
    }
}
