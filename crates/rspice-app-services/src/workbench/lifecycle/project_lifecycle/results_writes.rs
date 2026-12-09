//! The result history's own writes. On the desktop a run's results, and the
//! plots and cursors that view them, are written to the project file as they
//! change, as a simulator writes its results beside the design: once a run
//! ends, or half a second after the reader last changed a plot. A write
//! carries the accepted project with the working result history and nothing
//! else, keeps no checkpoint of the version it replaces, says nothing when it
//! works, and never marks the project unsaved. A project never saved has no
//! file to write to: its first save writes its results with the rest. A run
//! made on changes to the project its file does not hold yet, a model file
//! added since the last save say, waits the same way: the file cannot name a
//! run of a project it is not, so the next save writes it with those changes.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rspice_project::lifecycle::DirtyComparison;
use rspice_project::persistence::PersistenceError;

use super::{
    AfterResultsKept, DestinationAuthority, LifecycleHost, LifecycleSource, LifecycleSourceMut,
    LifecycleView, PlatformState, ProjectLifecycleError, SaveScope, WorkingStamp,
    accepted_generation, begin_results_save, canonical_native_path, dirty_answer, save_native,
    take_finished_results_save, working_stamp,
};

/// How long the result history stands unchanged before it is written: a
/// plot zoomed or a cursor dragged writes once, when the reader stops.
const SETTLED: Duration = Duration::from_millis(500);

/// How long leaving the project waits for a write placing results off the
/// frame to stop, before it writes them itself.
const STOP_PATIENCE: Duration = Duration::from_secs(5);

/// What the result history's writes keep between frames.
#[derive(Debug, Clone, Default)]
pub struct ResultsWrites {
    /// The working state the result history was last seen changing to, and
    /// when.
    changed: Option<(WorkingStamp, Instant)>,
    /// Whether a run was under way at the last frame.
    running: bool,
    /// The working state a write failed at: none is tried again until the
    /// project moves.
    failed: Option<WorkingStamp>,
    /// The project and accepted version a write found the file changed on
    /// disk over, by epoch and generation: none is tried again until a save
    /// settles which version the file holds.
    stopped: Option<(u64, u64)>,
}

/// Whether the result history differs from the one the project file holds,
/// waiting for its own write, as held for the working state: a run, or the
/// reader's change to a plot, since the file was last written.
pub fn results_unsaved(state: &dyn LifecycleSource) -> bool {
    dirty_answer::read(&state.lifecycle_view(), DirtyComparison::results_unsaved)
}

/// Where the results' own write goes now: the open project's own file, when
/// the project has been saved, this window may write it, no save, open or
/// close is under way, no write met the file changed on disk since the
/// version it holds was settled, and every run was made on the project as
/// its file holds it.
fn destination(state: &dyn LifecycleSource) -> Option<PathBuf> {
    let view = state.lifecycle_view();
    let lifecycle = &view.platform.project_lifecycle;
    let writable = lifecycle.is_open()
        && lifecycle.accepted().is_some()
        && !ran_on_unsaved_changes(&view)
        && !lifecycle.operation_in_progress()
        && view.platform.results_save.is_none()
        && view.platform.results_writes.stopped != Some(version(view.platform))
        && !view.model.safe_mode.project_read_only()
        && !view.model.live_write_locks.mirror;
    writable
        .then(|| canonical_native_path(view.platform))
        .flatten()
}

/// Whether a run the result history holds was made on changes to the
/// project its file does not hold yet: the file cannot name a run of a
/// project it is not, so its results wait for the save that writes them.
fn ran_on_unsaved_changes(view: &LifecycleView<'_>) -> bool {
    let Some(accepted) = view.platform.project_lifecycle.accepted() else {
        return false;
    };
    let saved = accepted.baseline().workspace.project.revision();
    view.model
        .simulation
        .retained
        .runs
        .iter()
        .filter_map(|run| run.prepared_receipt())
        .any(|receipt| receipt.project_revision() > saved)
}

/// The open project and its accepted version, by epoch and generation.
fn version(platform: &PlatformState) -> (u64, u64) {
    (
        platform.project_lifecycle.authority.epoch(),
        accepted_generation(platform),
    )
}

/// Write the result history to the open project's file at `path` now, on
/// this thread, the results it names kept beside the file first. A failure
/// is said once, on the Console and in a notice, and is not tried again until
/// the project moves.
pub fn write_results(
    state: &mut dyn LifecycleHost,
    path: &Path,
    authority: DestinationAuthority,
) -> Result<(), ProjectLifecycleError> {
    let written = save_native(state, SaveScope::Results, path, authority);
    match &written {
        Ok(()) => state.lifecycle_parts().platform.results_writes.failed = None,
        Err(error) => results_write_failed(state, error),
    }
    written
}

/// Say why the results' own write failed, and hold the next one back: until
/// the project moves, or, for a file changed on disk since this window
/// wrote it, until a save settles which version the file holds.
pub fn results_write_failed(state: &mut dyn LifecycleSourceMut, error: &ProjectLifecycleError) {
    let stamp = working_stamp(state);
    let parts = state.lifecycle_parts();
    if matches!(
        error,
        ProjectLifecycleError::Persistence(PersistenceError::ExternalChange)
    ) {
        parts.platform.results_writes.stopped = Some(version(parts.platform));
        parts.model.report_warning(
            "Results not written",
            "The project file changed on disk after this window wrote it, so the latest \
             results were not written to it. Save to choose which version to keep; results \
             are written again after that.",
        );
    } else {
        parts.platform.results_writes.failed = Some(stamp);
        parts.model.report_warning(
            "Results not written",
            format!(
                "The latest results were not written to the project file: {error}. They are \
                 written again at the next change."
            ),
        );
    }
}

/// Write the result history now, on this thread, when it differs from the
/// one the project file holds: before the project closes, another replaces
/// it, or RSpice quits. A write still placing its results off the frame is
/// stopped first and made here. Returns whether it wrote.
pub fn keep_results_now(state: &mut dyn LifecycleHost) -> Result<bool, ProjectLifecycleError> {
    // A write that would not stop is still placing its results, and the
    // project has no destination for this one.
    let _ = stop_results_write(state);
    let Some(path) = destination(state) else {
        return Ok(false);
    };
    if !dirty_answer::fresh(&state.lifecycle_view(), DirtyComparison::results_unsaved) {
        return Ok(false);
    }
    write_results(state, &path, DestinationAuthority::Canonical)?;
    Ok(true)
}

/// [`keep_results_now`] before the project goes, closed or replaced, or
/// RSpice quits: the runs it holds are in its file when it opens again. A
/// write that fails has said so, and the project goes all the same.
pub fn keep_results_before_leaving(state: &mut dyn LifecycleHost) {
    let _ = keep_results_now(state);
}

/// Stop the results' own write placing its results off the frame, waiting
/// for the thread to take back what it placed, so another write can be made
/// at once: this one, or a save's, which writes the results with the rest.
/// A write that does not stop in time leaves the project busy.
pub(super) fn stop_results_write(
    state: &mut dyn LifecycleSourceMut,
) -> Result<(), ProjectLifecycleError> {
    let parts = state.lifecycle_parts();
    let Some(save) = &parts.platform.results_save else {
        return Ok(());
    };
    if !matches!(
        save.then,
        AfterResultsKept::Save {
            scope: SaveScope::Results,
            ..
        }
    ) {
        return Ok(());
    }
    if !save.placement.cancel_and_wait(STOP_PATIENCE) {
        return Err(ProjectLifecycleError::TransactionInProgress);
    }
    let _ = take_finished_results_save(parts.platform);
    Ok(())
}

/// Write the result history once it has settled: when a run ends, or when
/// it has stood unchanged for half a second with no pointer button held.
/// Until then, asks for the frame that writes it. The results it names are
/// kept beside the file off the frame when they are not there yet, and the
/// file is written once they are ([`take_finished_results_save`]).
pub fn write_results_when_settled(
    state: &mut dyn LifecycleHost,
    ctx: &egui::Context,
    pointer_held: bool,
) {
    let run_ended = {
        let parts = state.lifecycle_parts();
        let running = parts.model.simulation.execution.has_active_execution();
        let writes = &mut parts.platform.results_writes;
        let ended = std::mem::replace(&mut writes.running, running) && !running;
        if running {
            writes.changed = None;
            return;
        }
        ended
    };
    if !results_unsaved(state) {
        state.lifecycle_parts().platform.results_writes.changed = None;
        return;
    }
    let Some(path) = destination(state) else {
        return;
    };
    let stamp = working_stamp(state);
    let now = Instant::now();
    {
        let parts = state.lifecycle_parts();
        let writes = &mut parts.platform.results_writes;
        if writes.failed.as_ref() == Some(&stamp) {
            return;
        }
        let since = match &writes.changed {
            Some((seen, since)) if *seen == stamp => *since,
            _ => {
                writes.changed = Some((stamp, now));
                now
            }
        };
        let waited = now.duration_since(since);
        if !run_ended && (waited < SETTLED || pointer_held) {
            if waited < SETTLED {
                ctx.request_repaint_after(SETTLED - waited);
            }
            return;
        }
        writes.changed = None;
    }
    let then = AfterResultsKept::Save {
        scope: SaveScope::Results,
        path: path.clone(),
        authority: DestinationAuthority::Canonical,
    };
    match begin_results_save(state, &path, then) {
        Ok(Some(_)) => ctx.request_repaint_after(Duration::from_millis(100)),
        Ok(None) => {
            let _ = write_results(state, &path, DestinationAuthority::Canonical);
        }
        Err(error) => results_write_failed(state, &error),
    }
}
