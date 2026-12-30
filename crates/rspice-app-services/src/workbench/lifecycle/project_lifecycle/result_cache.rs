//! Result snapshots keyed by every input to their persisted projection.
//!
//! Retained run and deck owners provide mutation identities. Selection,
//! overlays, retention, and the sequence counter are compared by exact value.
//! An unchanged lookup only clones the immutable result snapshot handle.
//!
//! Two snapshots are held. A save, a session and every decision read the
//! whole one, which records every run's signals. The dirty check reads the
//! one of the runs' headers: a run is immutable once written, so its
//! identity is what tells one retained history from another, and a run that
//! ends, however many signals it wrote, is compared without copying or
//! digesting any of them.

use std::cell::RefCell;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::io::ProjectSimulationResults;
use crate::product::DatasetId;
use crate::state::{ExecutedDeckArchive, RunHistoryRevision, SimulationState};

#[derive(Debug, Clone, Default)]
pub struct ResultCache {
    /// The results as a save writes them.
    whole: RefCell<Option<CachedResults>>,
    /// The results as the dirty check reads them: each run by its header.
    headers: RefCell<Option<CachedHeaders>>,
}

/// Issues the stamp of each captured snapshot, unique for the process.
static NEXT_SNAPSHOT_STAMP: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone)]
struct CachedResults {
    key: ResultKey,
    snapshot: ProjectSimulationResults,
}

#[derive(Debug, Clone)]
struct CachedHeaders {
    key: ResultKey,
    /// Names the results' identity: two caches holding the same stamp hold
    /// results that compare equal. Kept while the runs' headers do not
    /// change, so a run streaming its samples moves no stamp.
    stamp: u64,
    identity: Option<rspice_vocabulary::product::ContentDigest>,
    snapshot: ProjectSimulationResults,
}

/// Every input to the persisted projection, by identity or by value.
#[derive(Debug, Clone)]
struct ResultKey {
    history: RunHistoryRevision,
    left_out_runs: Vec<rspice_formats::project_results::LeftOutRun>,
    decks: ExecutedDeckArchive,
    imported_transient_checkpoints:
        rspice_results::transient_checkpoint::TransientCheckpointLibrary,
    next_run_id: u64,
    retained_dataset_limit: Option<usize>,
    disk_per_run_bytes: Option<u64>,
    /// The run and analysis the reader shows.
    shown: (Option<rspice_vocabulary::product::RunId>, Option<usize>),
    overlay_dataset_ids: Vec<DatasetId>,
    overlaid_signals: rspice_vocabulary::source_revision::SourceRevision,
}

impl ResultKey {
    fn of(state: &SimulationState) -> Self {
        Self {
            history: state.retained.runs.revision(),
            left_out_runs: state.retained.left_out_runs.clone(),
            decks: state.retained.executed_decks.clone(),
            imported_transient_checkpoints: state.retained.imported_transient_checkpoints.clone(),
            next_run_id: state.retained.next_run_id,
            retained_dataset_limit: state.retained.retained_dataset_limit,
            disk_per_run_bytes: state.retained.disk_per_run_bytes,
            shown: state
                .view
                .shown
                .of_the_reader(state.view.active_analysis_idx),
            overlay_dataset_ids: state.view.overlay_dataset_ids.clone(),
            overlaid_signals: state.view.overlaid_signals.revision(),
        }
    }

    fn matches(&self, state: &SimulationState) -> bool {
        // Adding state requires an explicit persisted-versus-runtime choice.
        let SimulationState {
            retained:
                crate::state::RetainedSimulationState {
                    runs,
                    left_out_runs,
                    executed_decks,
                    imported_transient_checkpoints,
                    next_run_id,
                    retained_dataset_limit,
                    disk_per_run_bytes,
                    // Runtime: Preferences supplies it at each dispatch.
                    preferred_dataset_limit: _,
                    // Derived: each frame judges it from the runs and the
                    // plan's limits, both persisted, so it never is.
                    yield_evidence: _,
                    verification: _,
                    // Derived: read from the shown run and the test's
                    // outputs, both persisted.
                    late_outputs: _,
                    // Derived: judged each frame from the runs' kept setups,
                    // the test and the design, all persisted.
                    kept_setups: _,
                    // Runtime: the model restates it from the saved
                    // documents and the tests before anything that may prune.
                    datasets_in_use: _,
                    // Runtime: the Console says it on the next frame.
                    dropped_by_limit: _,
                    // Runtime: restorable until the project closes, never saved.
                    deleted_left_out_runs: _,
                    deleted_runs: _,
                    deleted_decks: _,
                },
            view:
                crate::state::SimulationViewState {
                    // The run and analysis the reader shows; what a saved
                    // document reads over them meanwhile is runtime.
                    shown,
                    active_analysis_idx,
                    overlay_dataset_ids,
                    overlaid_signals,
                    // Runtime: the reader's overlay setting for the session.
                    overlay_previous: _,
                    waveforms: _,
                    data_version: _,
                    node_to_waveform: _,
                    ground_node: _,
                },
            execution:
                crate::state::SimulationExecutionState {
                    is_running: _,
                    trigger_simulation: _,
                    trigger_abort: _,
                    preparing_candidate: _,
                    active_execution: _,
                    abort_request: _,
                    run_intent: _,
                    progress: _,
                    status: _,
                    reported_progress: _,
                    phase: _,
                    live_window: _,
                    live_preview_note: _,
                    disk_paused: _,
                    resume_disk_pause: _,
                    task_progress: _,
                    planned_tasks: _,
                    ended: _,
                    started_tasks: _,
                    queued_runs: _,
                    queued_tests: _,
                    cancel_queued_run: _,
                    run_again: _,
                },
            source:
                crate::state::SimulationSourceState {
                    netlist_content: _,
                    cross_probe: _,
                    manual_deck_path: _,
                },
        } = state;
        self.history == runs.revision()
            && self.left_out_runs == *left_out_runs
            && self.decks.shares_content_with(executed_decks)
            && self
                .imported_transient_checkpoints
                .shares_content_with(imported_transient_checkpoints)
            && self.next_run_id == *next_run_id
            && self.retained_dataset_limit == *retained_dataset_limit
            && self.disk_per_run_bytes == *disk_per_run_bytes
            && self.shown == shown.of_the_reader(*active_analysis_idx)
            && self.overlay_dataset_ids == *overlay_dataset_ids
            && self.overlaid_signals == overlaid_signals.revision()
    }
}

impl ResultCache {
    pub fn capture(&self, state: &SimulationState) -> ProjectSimulationResults {
        let mut cached = self.whole.borrow_mut();
        if let Some(held) = cached.as_ref().filter(|held| held.key.matches(state)) {
            return held.snapshot.clone();
        }
        cached
            .insert(CachedResults {
                key: ResultKey::of(state),
                snapshot: crate::io::capture_simulation_results(state),
            })
            .snapshot
            .clone()
    }

    /// The results with each run by its header, as the dirty check compares
    /// them ([`crate::io::capture_simulation_result_headers`]).
    pub fn headers(&self, state: &SimulationState) -> ProjectSimulationResults {
        self.with_headers(state, |held| held.snapshot.clone())
    }

    /// The stamp of the results' identity as `state` holds them: equal
    /// stamps, results that compare equal. Moves only when the runs' headers,
    /// the selection or another persisted input changed, never because a
    /// run's samples did.
    pub fn stamp(&self, state: &SimulationState) -> u64 {
        self.with_headers(state, |held| held.stamp)
    }

    fn with_headers<R>(
        &self,
        state: &SimulationState,
        read: impl FnOnce(&CachedHeaders) -> R,
    ) -> R {
        let mut cached = self.headers.borrow_mut();
        if let Some(held) = cached.as_ref().filter(|held| held.key.matches(state)) {
            return read(held);
        }
        let snapshot = crate::io::capture_simulation_result_headers(state);
        let identity = rspice_project::registry::digest(&snapshot.identity()).ok();
        let stamp = cached
            .as_ref()
            .filter(|held| identity.is_some() && held.identity == identity)
            .map_or_else(
                || NEXT_SNAPSHOT_STAMP.fetch_add(1, Ordering::Relaxed),
                |held| held.stamp,
            );
        read(cached.insert(CachedHeaders {
            key: ResultKey::of(state),
            stamp,
            identity,
            snapshot,
        }))
    }
}
