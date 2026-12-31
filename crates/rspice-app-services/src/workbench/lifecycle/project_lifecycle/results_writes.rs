//! The result history's own writes. On the desktop a run's results, and the
//! plots and cursors that view them, are written to the project file as they
//! change, as a simulator writes its results beside the design: once a run
//! ends, or half a second after the reader last changed a plot. A write
//! carries the accepted project with the working result history and nothing
//! else, keeps no checkpoint of the version it replaces, says nothing when it
//! works, and never marks the project unsaved while it can be made. Results
//! it could not write, because the file changed on disk, the disk is full or
//! the project is open read-only, are unsaved work: Save writes them and
//! closing asks. A project never saved has no file to write to: its first
//! save writes its results with the rest. A run made on changes the file does
//! not hold yet, a model file added since the last save say, is written like
//! any other: it keeps the setup and the design it was made from, so it reads
//! as out of date until those changes are saved.
//!
//! A run leaves the file only because the reader deleted it, or the limit on
//! kept runs did: the history records each such deletion, and a run the
//! file holds that the history lacks without one is put back
//! ([`super::kept_runs`]) before anything is written.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

use rspice_app_state::state::notices::NoticeOffer;
use rspice_formats::project_results::RefusedRun;
use rspice_project::lifecycle::DirtyComparison;
use rspice_project::persistence::PersistenceError;

use super::{
    AfterResultsKept, CanonicalSave, DestinationAuthority, LifecycleHost, LifecycleParts,
    LifecycleSource, LifecycleSourceMut, LifecycleView, PlatformState, ProjectLifecycleError,
    PublishedSave, ResultsSave, ResultsSaveStep, SaveScope, TransactionId, WorkingStamp,
    accepted_generation, begin_results_save, canonical_native_path, dirty_answer, save_native,
    take_finished_results_save, working_stamp,
};

/// How long the result history stands unchanged before it is written: a
/// plot zoomed or a cursor dragged writes once, when the reader stops.
const SETTLED: Duration = Duration::from_millis(500);

/// How long leaving the project waits for a write off the frame to stop or
/// end, before it writes the results itself.
const STOP_PATIENCE: Duration = Duration::from_secs(5);

/// The project file being written with the latest results, on a thread of its
/// own: the reader works on, and a later frame takes in what was written.
#[derive(Clone)]
pub struct ResultsFileWrite {
    shared: Arc<FileWriteShared>,
    /// The project and accepted version it was made from.
    from: (u64, u64),
    /// The working state it was made from.
    stamp: WorkingStamp,
}

/// What the thread hands back: the file as written, or `None` when it was
/// stopped before it wrote.
type FileWritten = Result<Option<PublishedSave>, ProjectLifecycleError>;

#[derive(Default)]
struct FileWriteShared {
    cancel: AtomicBool,
    written: Mutex<Option<FileWritten>>,
    ended: Condvar,
}

impl FileWriteShared {
    fn end(&self, written: FileWritten) {
        *self.written.lock().unwrap_or_else(PoisonError::into_inner) = Some(written);
        self.ended.notify_all();
    }
}

impl std::fmt::Debug for ResultsFileWrite {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ResultsFileWrite")
            .field("from", &self.from)
            .finish_non_exhaustive()
    }
}

impl ResultsFileWrite {
    /// Write what `save` holds. One that could not be captured, and one no
    /// thread could be started for, has ended with that failure already.
    fn start(
        save: Result<CanonicalSave, ProjectLifecycleError>,
        from: (u64, u64),
        stamp: WorkingStamp,
    ) -> Self {
        let shared = Arc::new(FileWriteShared::default());
        let worker = Arc::clone(&shared);
        let started = save.and_then(|save| {
            std::thread::Builder::new()
                .name("rspice-write-results".to_owned())
                .spawn(move || {
                    let written = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        save.publish(|| worker.cancel.load(Ordering::Relaxed))
                    }));
                    worker.end(written.unwrap_or_else(|_| Err(not_written("writing them failed"))));
                })
                .map_err(|error| not_written(&error.to_string()))
        });
        if let Err(error) = started {
            shared.end(Err(error));
        }
        Self {
            shared,
            from,
            stamp,
        }
    }

    /// Ask the write to stop, which it does only while the file is not
    /// replaced yet, and wait at most `patience` for its thread to end.
    /// Returns whether it ended.
    fn stop_and_wait(&self, patience: Duration) -> bool {
        self.shared.cancel.store(true, Ordering::Relaxed);
        let written = self
            .shared
            .written
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let (written, _) = self
            .shared
            .ended
            .wait_timeout_while(written, patience, |written| written.is_none())
            .unwrap_or_else(PoisonError::into_inner);
        written.is_some()
    }
}

fn not_written(why: &str) -> ProjectLifecycleError {
    ProjectLifecycleError::Persistence(PersistenceError::Platform(why.to_owned()))
}

/// What the result history's writes keep between frames.
#[derive(Debug, Clone, Default)]
pub struct ResultsWrites {
    /// The working state the result history was last seen changing to, and
    /// when.
    changed: Option<(WorkingStamp, Instant)>,
    /// Whether a run was under way at the last frame.
    running: bool,
    /// The open project, by epoch, and the working state a write failed at:
    /// none is tried again until the project moves.
    failed: Option<(u64, WorkingStamp)>,
    /// The project and accepted version a write found the file changed on
    /// disk over, by epoch and generation: none is tried again until a save
    /// settles which version the file holds.
    stopped: Option<(u64, u64)>,
    /// The runs the last save could not keep as runs that open again.
    refused: Vec<RefusedRun>,
}

/// Whether the result history differs from the one the project file holds,
/// waiting for its own write, as held for the working state: a run, or the
/// reader's change to a plot, since the file was last written.
pub fn results_unsaved(state: &dyn LifecycleSource) -> bool {
    dirty_answer::read(&state.lifecycle_view(), DirtyComparison::results_unsaved)
}

/// Whether the results that wait to be written will not be written on their
/// own: a write failed or met the file changed on disk, or the project is
/// open read-only and holds a run its file does not. They are unsaved work
/// until a save writes them or the reader leaves them.
pub(super) fn results_held_back(view: &LifecycleView<'_>, compared: &DirtyComparison) -> bool {
    if !compared.results_unsaved() || view.model.safe_mode.hosts_project() {
        return false;
    }
    let writes = &view.platform.results_writes;
    writes
        .failed
        .as_ref()
        .is_some_and(|(epoch, _)| *epoch == view.platform.project_lifecycle.authority.epoch())
        || writes.stopped == Some(version(view.platform))
        || (view.model.safe_mode.project_read_only() && holds_a_run_its_file_lacks(view))
}

fn holds_a_run_its_file_lacks(view: &LifecycleView<'_>) -> bool {
    let Some(accepted) = view.platform.project_lifecycle.accepted() else {
        return false;
    };
    let written = &accepted.baseline().simulation_results.runs;
    view.model
        .simulation
        .retained
        .runs
        .iter()
        .any(|run| written.iter().all(|held| held.run_id != Some(run.run_id)))
}

/// After a save: the results are in the file, so a write of them that failed
/// before it is made good.
pub(super) fn settle_after_save(parts: &mut LifecycleParts<'_>) {
    parts.platform.results_writes.failed = None;
}

/// Name each run a save could not keep as a run that opens again, once for
/// each reason: the design and the other runs were saved all the same.
pub(super) fn report_refused_runs(parts: &mut LifecycleParts<'_>, refused: Vec<RefusedRun>) {
    let said = std::mem::take(&mut parts.platform.results_writes.refused);
    for run in &refused {
        if said.contains(run) {
            continue;
        }
        let RefusedRun {
            label,
            reason,
            kept,
            ..
        } = run;
        let fate = if *kept {
            "Its record and its results stay in the project file."
        } else {
            "It is lost when the project closes; export its results to keep them."
        };
        parts.model.report_warning(
            "Run not saved in full",
            format!(
                "{label} will not be in the run history when the project opens again. {fate} \
                 The design and the other runs were saved. Cause: {reason}."
            ),
        );
    }
    parts.platform.results_writes.refused = refused;
}

/// Where the results' own write goes now: the open project's own file, when
/// the project has been saved, this window may write it, no save, open or
/// close is under way, and no write met the file changed on disk since the
/// version it holds was settled.
fn destination(state: &dyn LifecycleSource) -> Option<PathBuf> {
    let view = state.lifecycle_view();
    let lifecycle = &view.platform.project_lifecycle;
    let writable = lifecycle.is_open()
        && lifecycle.accepted().is_some()
        && !lifecycle.operation_in_progress()
        && view.platform.results_save.is_none()
        && view.platform.results_writes.stopped != Some(version(view.platform))
        && !view.model.safe_mode.project_read_only()
        && !view.model.safe_mode.hosts_project();
    writable
        .then(|| canonical_native_path(view.platform))
        .flatten()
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
    let written = save_native(state, SaveScope::Results, path, authority).map(|_| ());
    if let Err(error) = &written {
        results_write_failed(state, error);
    }
    written
}

/// Write the result history to the open project's file at `path` on a thread
/// of its own, the results it names kept beside the file already. A later
/// frame takes in how it ended ([`take_finished_results_write`]), a write
/// that could not start included.
pub fn start_results_write(state: &mut dyn LifecycleHost, path: &Path) {
    let save = CanonicalSave::capture_results(state, path);
    let stamp = working_stamp(state);
    let platform = state.lifecycle_parts().platform;
    let write = ResultsFileWrite::start(save, version(platform), stamp);
    platform.results_save = Some(ResultsSave {
        transaction: TransactionId::new(),
        then: own_write(path),
        step: ResultsSaveStep::Writing(Box::new(write)),
    });
}

/// Take in the results' own write once its thread has ended: what the file
/// now holds is what the project was last saved with, and what changed since
/// waits for the next write. A failure is said as [`write_results`] says it.
/// Nothing is taken in for a project that has gone since, or when the write
/// was stopped before the file was replaced.
pub fn take_finished_results_write(
    state: &mut dyn LifecycleHost,
) -> Option<(TransactionId, Result<(), ProjectLifecycleError>)> {
    let platform = state.lifecycle_parts().platform;
    let ResultsSaveStep::Writing(write) = &platform.results_save.as_ref()?.step else {
        return None;
    };
    let written = write
        .shared
        .written
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .take()?;
    let save = platform.results_save.take()?;
    let ResultsSaveStep::Writing(write) = save.step else {
        unreachable!("the completed file write was just taken")
    };
    if write.from != version(platform) {
        return Some((save.transaction, Ok(())));
    }
    let taken = written.map(|published| {
        if let Some(published) = published {
            published.adopt(state, &write.stamp);
        }
    });
    if let Err(error) = &taken {
        results_write_failed(state, error);
    }
    Some((save.transaction, taken))
}

/// What the results' own write to `path` is, among the saves.
fn own_write(path: &Path) -> AfterResultsKept {
    AfterResultsKept::Save {
        scope: SaveScope::Results,
        path: path.to_path_buf(),
        authority: DestinationAuthority::Canonical,
        over: None,
    }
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
        parts.model.report_warning_offering(
            "Results not written",
            "The project file changed on disk after this window wrote it, so the latest \
             results were not written to it. They are unsaved until the project is saved, \
             which asks which version to keep.",
            NoticeOffer::Save,
        );
    } else {
        let epoch = parts.platform.project_lifecycle.authority.epoch();
        parts.platform.results_writes.failed = Some((epoch, stamp));
        parts.model.report_warning_offering(
            "Results not written",
            format!(
                "The latest results were not written to the project file: {error}. They are \
                 unsaved until the next change is written or the project is saved."
            ),
            NoticeOffer::Save,
        );
    }
}

/// Write the result history now, on this thread, when it differs from the
/// one the project file holds: before the project closes, another replaces
/// it, or RSpice quits. A write off the frame is stopped first and made here,
/// or taken in when it has replaced the file. Returns whether it wrote.
pub fn keep_results_now(state: &mut dyn LifecycleHost) -> Result<bool, ProjectLifecycleError> {
    // A write that would not stop is still at work, and the project has no
    // destination for this one.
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

/// [`keep_results_now`] before the project goes, closed or replaced, while
/// it is still whole: the runs it holds are in its file when it opens again.
/// A write that fails has said so and keeps the project open, unless its
/// results were known not to be written before: whoever asked to leave was
/// asked about them then.
pub fn keep_results_before_leaving(
    state: &mut dyn LifecycleHost,
) -> Result<(), ProjectLifecycleError> {
    let known = {
        let view = state.lifecycle_view();
        dirty_answer::fresh(&view, |compared| results_held_back(&view, compared))
    };
    match keep_results_now(state) {
        Err(error) if !known => Err(error),
        Ok(_) | Err(_) => Ok(()),
    }
}

/// Stop the results' own write off the frame, so another write can be made
/// at once: this one, or a save's, which writes the results with the rest. A
/// thread placing results takes back what it placed. One that has begun to
/// replace the file finishes, and what it wrote is taken in. A write that
/// does not end in time leaves the project busy.
pub(super) fn stop_results_write(
    state: &mut dyn LifecycleHost,
) -> Result<(), ProjectLifecycleError> {
    let Some(save) = state.lifecycle_parts().platform.results_save.clone() else {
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
    let ended = match &save.step {
        ResultsSaveStep::Placing(placement) => placement.cancel_and_wait(STOP_PATIENCE),
        ResultsSaveStep::Writing(write) => write.stop_and_wait(STOP_PATIENCE),
    };
    if !ended {
        return Err(ProjectLifecycleError::TransactionInProgress);
    }
    if save.placement().is_some() {
        let _ = take_finished_results_save(state.lifecycle_parts().platform);
    } else {
        let _ = take_finished_results_write(state);
    }
    Ok(())
}

/// Write the result history once it has settled: when a run ends, or when
/// it has stood unchanged for half a second with no pointer button held.
/// Until then, asks for the frame that writes it. The results it names are
/// kept beside the file off the frame when they are not there yet, and the
/// file is written off the frame once they are ([`start_results_write`]).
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
        if writes
            .failed
            .as_ref()
            .is_some_and(|(_, failed)| *failed == stamp)
        {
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
    match begin_results_save(state, &path, own_write(&path)) {
        Ok(Some(_)) => {}
        Ok(None) => start_results_write(state, &path),
        Err(error) => return results_write_failed(state, &error),
    }
    ctx.request_repaint_after(Duration::from_millis(100));
}
