//! Transactional project/document lifecycle.
//!
//! The accepted project baseline is intentionally separate from the mutable
//! workbench state. A save replaces it with the complete working set: every
//! unsaved document of the project goes with the one in front. The results'
//! own write, which no reader asks for, takes only the result history over.

mod accepted_project;
#[cfg(not(target_arch = "wasm32"))]
mod canonical_save;
#[cfg(not(target_arch = "wasm32"))]
pub use canonical_save::{CanonicalSave, PublishedSave};
#[cfg(target_arch = "wasm32")]
mod browser_open_lock;
mod dirty_answer;
mod kept_runs;
#[cfg(not(target_arch = "wasm32"))]
mod open_access;
mod persistence;
mod result_cache;
#[cfg(not(target_arch = "wasm32"))]
mod results_writes;
#[cfg(not(target_arch = "wasm32"))]
mod save_conflict;

#[cfg(target_arch = "wasm32")]
pub use browser_open_lock::{follow as follow_browser_open_lock, open_anyway};
#[cfg(not(target_arch = "wasm32"))]
pub use open_access::open_anyway;
#[cfg(target_arch = "wasm32")]
pub(crate) use persistence::{
    publish_browser_checkpoint, start_browser_checkpoint_prune, start_browser_checkpoint_publish,
};
#[cfg(not(target_arch = "wasm32"))]
use results_writes::results_held_back;
#[cfg(not(target_arch = "wasm32"))]
pub use results_writes::{
    ResultsFileWrite, ResultsWrites, keep_results_before_leaving, keep_results_now,
    results_unsaved, results_write_failed, start_results_write, take_finished_results_write,
    write_results, write_results_when_settled,
};
#[cfg(not(target_arch = "wasm32"))]
pub use rspice_project::persistence::native::DestinationAuthority;
#[cfg(not(target_arch = "wasm32"))]
use rspice_project::persistence::native::{NativeCopyDestination, NativeSaveDestination};
#[cfg(not(target_arch = "wasm32"))]
use save_conflict::version_to_replace;
#[cfg(not(target_arch = "wasm32"))]
pub use save_conflict::{
    ConflictDifference, ConflictSide, SaveConflict, SavedVersion, conflict_for,
};
use std::rc::Rc;
mod registry;
mod source;

#[cfg(not(target_arch = "wasm32"))]
use std::path::Path;
use std::path::PathBuf;

pub(crate) use crate::product::TransactionId;
pub use dirty_answer::WorkingStamp;
#[cfg(any(test, feature = "test-support"))]
pub use dirty_answer::{DIRTY_AUDITS, DIRTY_RECOMPUTES, hold_accepted_answer, without_audit};
#[cfg(any(test, feature = "test-support", target_arch = "wasm32"))]
pub use persistence::BrowserBindingBackend;
pub use persistence::{BrowserBindingReceipt, NativeBindingReceipt, PersistenceBinding};
#[cfg(target_arch = "wasm32")]
pub use persistence::{BrowserWriteTarget, read_saved_project};
pub use registry::ProjectDocumentId;
#[cfg(target_arch = "wasm32")]
pub use rspice_project::lifecycle::BrowserOperationContext;
use rspice_project::lifecycle::{DirtyComparison, ProjectLifecycle};
#[cfg(target_arch = "wasm32")]
use rspice_project::lifecycle::{PreparedBrowserSave, StagedBrowserSave};
pub use rspice_project::lifecycle::{ProjectLifecycleError, RevertReviewToken, SaveScope};
pub use source::{
    LifecycleHost, LifecycleParts, LifecycleSource, LifecycleSourceMut, LifecycleView,
    SignalSetSource,
};

use crate::diagnostics::{LogSeverity, LogSource};
use crate::io::ProjectSnapshot;
#[cfg(target_arch = "wasm32")]
use crate::product::ContentDigest;
use crate::state::project_snapshot::SnapshotSessionCapture;
use crate::state::{CellViewRef, ProjectOpenFact};
use crate::workbench::lifecycle::project_checkpoint;
// The lower-tier state the lifecycle and its sibling services work on.
pub use crate::workbench::slots::platform::PlatformState;
pub(in crate::workbench) use rspice_app_state::workbench::app_state::{
    model::Model, sim_setup::SimSetupState,
};
use rspice_project::{ProjectWorkingSet, SnapshotContent};

#[cfg(target_arch = "wasm32")]
thread_local! {
    static BROWSER_BINDING_RESTORE_RESULTS: std::cell::RefCell<std::collections::VecDeque<BrowserRestoreCompletion>> =
        const { std::cell::RefCell::new(std::collections::VecDeque::new()) };
}

#[cfg(target_arch = "wasm32")]
struct BrowserRestoreCompletion {
    context: BrowserOperationContext,
    result: persistence::BrowserRestoreResult,
}

#[cfg(target_arch = "wasm32")]
#[derive(Debug, Clone)]
struct BrowserConflict {
    binding: PersistenceBinding,
    observed_digest: ContentDigest,
}

/// Where the validated close-project transaction should leave the user.
///
/// This is runtime-only intent. It travels with the close itself, through the
/// review dialog's request and a browser canonical-save continuation, so the
/// close completes the exact originally requested transition without
/// inferring intent from whichever surface is visible later.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProjectCloseDestination {
    /// The no-project landing: `Workspace::Project` with nothing open.
    EmptyWorkbench,
    /// The same landing, where the project of the live session's host opens
    /// next.
    HostsProject,
    /// Safe mode, started with these options once the project has closed.
    SafeMode(crate::state::write_policy::LocalSafeModeOptions),
}

#[derive(Debug, Clone, Default)]
pub struct ProjectLifecycleState {
    pub authority: ProjectLifecycle,
    accepted_session: Rc<crate::state::workspace::WorkspaceSession>,
    accepted_binding: Option<PersistenceBinding>,
    #[cfg(not(target_arch = "wasm32"))]
    unreadable_native_binding: Option<persistence::UnreadableNativeBinding>,
    /// This window's hold on the open project's file, while it has one.
    #[cfg(not(target_arch = "wasm32"))]
    open_lease: Option<Rc<crate::io::durable_file::open_lease::OpenLease>>,
    /// A save that met its file changed since this window opened it, waiting
    /// for the reader's answer.
    #[cfg(not(target_arch = "wasm32"))]
    pub save_conflict: Option<SaveConflict>,
    /// The Saves that finished since [`Self::take_finished_saves`].
    finished_saves: Vec<FinishedSave>,
    pub result_cache: result_cache::ResultCache,
    /// The dirty comparison held for the working state it was made for.
    dirty_answer: dirty_answer::DirtyAnswer,
    /// The generated netlist's input digest, held the same way.
    netlist_input: dirty_answer::NetlistInput,
    #[cfg(target_arch = "wasm32")]
    browser_reconnect_binding: Option<PersistenceBinding>,
    #[cfg(target_arch = "wasm32")]
    browser_conflict: Option<BrowserConflict>,
}

/// A Save that somebody asked for, and that is in the project's file. RSpice
/// writes results into the file by itself, which is none.
#[derive(Debug, Clone)]
pub struct FinishedSave {
    pub binding: PersistenceBinding,
    /// The project of the cloud that the saved file says it is.
    pub cloud: Option<rspice_project::cloud::CloudBinding>,
    /// What the saved file holds apart from its results.
    pub design: Option<crate::product::ContentDigest>,
    /// Whether the project changed since the Save before. It did not when
    /// there was nothing to save.
    pub is_new: bool,
}

impl ProjectLifecycleState {
    /// The Saves that finished since the last call, the first one first.
    pub fn take_finished_saves(&mut self) -> Vec<FinishedSave> {
        std::mem::take(&mut self.finished_saves)
    }

    /// Say that somebody saved the project when its file had nothing to take.
    /// `is_new` when a file that it reads was written.
    pub fn saved_without_its_file(&mut self, is_new: bool) {
        let (Some(binding), Some(accepted)) = (self.accepted_binding.clone(), self.accepted())
        else {
            return;
        };
        let finished = FinishedSave {
            binding,
            cloud: accepted.baseline().workspace.cloud,
            design: self.saved_design(),
            is_new,
        };
        self.finished_saves.push(finished);
    }

    /// Whether a Save of a project in the cloud finished that nobody took yet.
    pub fn has_saves_for_cloud(&self) -> bool {
        (self.finished_saves.iter()).any(|saved| saved.cloud.is_some())
    }

    /// What the project's file holds apart from its results: the same as long
    /// as nobody saves a change.
    pub fn saved_design(&self) -> Option<crate::product::ContentDigest> {
        let fingerprints = self.accepted()?.fingerprints().ok()?;
        Some(fingerprints.saved_content_digest())
    }

    pub const fn is_open(&self) -> bool {
        self.authority.is_open()
    }

    /// The one writer of the model's copy of whether a project is open.
    ///
    /// Every transition that changes [`Self::is_open`] calls this in the same
    /// call, so model code reading the copy never sees an answer the lifecycle
    /// no longer gives.
    fn publish_open(&self, fact: &mut ProjectOpenFact) {
        fact.set_from_lifecycle(self.is_open());
    }

    /// A restored session that recorded no open project starts with its
    /// project closed. A restore builds a fresh lifecycle, so there is nothing
    /// else to clear.
    pub fn close_restored_session(&mut self, fact: &mut ProjectOpenFact) {
        self.authority.close_project();
        self.publish_open(fact);
    }

    pub fn operation_in_progress(&self) -> bool {
        self.authority.operation_in_progress()
    }

    pub fn accepted(&self) -> Option<&rspice_project::AcceptedProject> {
        self.authority.accepted()
    }

    pub fn binding(&self) -> Option<&PersistenceBinding> {
        self.accepted_binding.as_ref()
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn canonical_native_path(&self) -> Option<&Path> {
        self.binding()
            .map(|binding| binding.canonical_path.as_path())
    }
}

/// Monotonic identity of the accepted canonical baseline. Validation receipts
/// bind this value so a save opened against one baseline cannot publish after
/// a different save, import, or binding restoration has completed.
pub const fn accepted_generation(platform: &PlatformState) -> u64 {
    platform.project_lifecycle.authority.accepted_generation()
}

/// The working project as its owners stamp it: equal stamps, equal working
/// content. Work that captures the project on one frame and commits on a
/// later one compares it to know the project did not move in between.
pub fn working_stamp(state: &dyn LifecycleSource) -> WorkingStamp {
    WorkingStamp::of(&state.lifecycle_view())
}

pub fn snapshot(state: &dyn LifecycleSource) -> Result<ProjectSnapshot, ProjectLifecycleError> {
    capture_snapshot(state, SnapshotContent::Committed)
}

pub fn capture_snapshot(
    state: &dyn LifecycleSource,
    content: SnapshotContent,
) -> Result<ProjectSnapshot, ProjectLifecycleError> {
    capture_snapshot_holding(&state.lifecycle_view(), content, RunRecords::Whole)
}

/// The project as a save writes it, but for what its runs measured: each run
/// is there by its header.
pub fn snapshot_with_run_headers(
    state: &dyn LifecycleSource,
) -> Result<ProjectSnapshot, ProjectLifecycleError> {
    capture_snapshot_holding(
        &state.lifecycle_view(),
        SnapshotContent::Committed,
        RunRecords::Headers,
    )
}

/// How much of each retained run a capture records.
#[derive(Clone, Copy, PartialEq, Eq)]
enum RunRecords {
    /// Every signal, as a save writes it.
    Whole,
    /// The run's header: what a check of the working project reads.
    Headers,
}

fn capture_snapshot_holding(
    state: &LifecycleView<'_>,
    content: SnapshotContent,
    records: RunRecords,
) -> Result<ProjectSnapshot, ProjectLifecycleError> {
    let mut sessions = SnapshotSessionCapture {
        workspace: state.model.workspace.session.clone(),
        active: &state.model.schematic.session,
    };
    let working = ProjectWorkingSet {
        workspace: &state.model.workspace.content,
        active_schematic: state.model.schematic.editor_ref().design,
        libraries: &state.model.library_manager,
    };
    let execution_context = || {
        crate::io::capture_execution_context(
            &state.model.sim_setup,
            &state.model.model_library_manager,
        )
        .map_err(ProjectLifecycleError::InvalidState)
    };
    let signal_sets = || state.presentation.saved_signal_sets();
    let results = &state.platform.project_lifecycle.result_cache;
    let file = match records {
        RunRecords::Whole => working.capture(
            content,
            &mut sessions,
            || results.capture(&state.model.simulation),
            execution_context,
            signal_sets,
        ),
        RunRecords::Headers => working.capture_with_run_headers(
            content,
            &mut sessions,
            || results.headers(&state.model.simulation),
            execution_context,
            signal_sets,
        ),
    }?;
    let mut file = file;
    // A linked model file under a path variable is written by its variable.
    file.path_variables = state.model.preferences.path_variables().clone();
    // A symbol edited in place leaves the sheet it is edited on in front of
    // the layout a save writes.
    if let Some(layout) = &state.model.symbol_in_place_layout {
        layout.apply(&mut file.workspace);
    }
    // Unsaved edits held for a library that could not be read go wherever
    // the project does, until a reading takes them.
    file.unsaved_library_files = state.model.library_files.pending().to_vec();
    Ok(ProjectSnapshot {
        file,
        workspace_session: sessions.workspace,
    })
}

/// Canonical identity of every authoritative input consumed by schematic
/// netlist generation. Result history and independently owned source decks are
/// removed because neither is a generator input; design, hierarchy, project
/// configuration, simulation-plan payloads, project-owned behavioral sources,
/// model bindings, and libraries remain covered by the ordinary document
/// digests. Project sources must stay authenticated because their virtual
/// directive identities and exact bytes affect generated output and execution.
pub fn generated_netlist_input_digest(
    state: &dyn LifecycleSource,
) -> Result<crate::product::ContentDigest, ProjectLifecycleError> {
    // Execution provenance must describe the exact live input consumed by
    // generation, including an edit currently previewed in another window:
    // the working stamp covers the editor's live drawing as well as the
    // buffered one, so the digest held for it is that input's.
    dirty_answer::netlist_input(&state.lifecycle_view())
}

/// Whether the project holds anything a save would keep, as held for the
/// working state: for what is drawn and enabled. A decision that drops or
/// keeps work reads [`has_unsaved_changes_fresh`].
pub fn has_unsaved_changes(state: &dyn LifecycleSource) -> bool {
    let view = state.lifecycle_view();
    // A guest of a live session has nothing to save.
    !view.model.safe_mode.hosts_project()
        && dirty_answer::read(&view, |comparison| holds_unsaved_work(&view, comparison))
}

/// Whether the project `comparison` compared holds anything a save would
/// keep: an edit, or results their own write could not put in the file. The
/// host of a live session saves their project, so a guest has only what has
/// not reached the host.
fn holds_unsaved_work(view: &LifecycleView<'_>, comparison: &DirtyComparison) -> bool {
    if view.model.safe_mode.hosts_project() {
        return view.model.live.unsent;
    }
    comparison.has_unsaved_changes() || results_held_back(view, comparison)
}

/// A browser's results are saved work like the rest of its project.
#[cfg(target_arch = "wasm32")]
const fn results_held_back(_: &LifecycleView<'_>, _: &DirtyComparison) -> bool {
    false
}

/// [`has_unsaved_changes`] from the working project as captured now.
pub fn has_unsaved_changes_fresh(state: &dyn LifecycleSource) -> bool {
    let view = state.lifecycle_view();
    dirty_answer::fresh(&view, |comparison| holds_unsaved_work(&view, comparison))
}

pub fn operation_in_progress(platform: &PlatformState) -> bool {
    platform.project_lifecycle.operation_in_progress()
}

pub fn active_document(state: &dyn LifecycleSource) -> ProjectDocumentId {
    let state = state.lifecycle_view();
    registry::active_document(state.workspace, &state.model.workspace.content.active_view)
}

/// Whether a save would write nothing the reader changed: the project has a
/// saved file this window may write, nothing in the project differs from it,
/// and the results it names are beside it. The result history is no part of
/// the answer while it keeps itself; results its own write could not put in
/// the file are.
#[cfg(not(target_arch = "wasm32"))]
pub fn nothing_to_save(state: &dyn LifecycleSource) -> bool {
    let view = state.lifecycle_view();
    let lifecycle = &view.platform.project_lifecycle;
    if lifecycle.binding().is_none() || lifecycle.accepted().is_none() {
        // A first save writes the whole project.
        return false;
    }
    if view.model.safe_mode.project_read_only() {
        // The save says why it cannot write the project.
        return false;
    }
    if !dirty_answer::fresh(&view, DirtyComparison::results_unsaved) && !results_beside_file(&view)
    {
        // A project opened by a new name reads its results from where it was
        // saved before; the save keeps them beside the name it has now.
        return false;
    }
    // An edit to a library kept in a folder of its own that no save could
    // write there yet is tried again.
    if !view.model.unsaved_library_files().is_empty()
        || !view.model.library_files.pending().is_empty()
    {
        return false;
    }
    !has_unsaved_changes_fresh(state)
}

/// Whether the open project has no file yet and holds nothing but decks kept
/// in files of their own: with those written, a save has nothing to ask a
/// project name for.
#[cfg(not(target_arch = "wasm32"))]
pub fn holds_only_deck_files(state: &dyn LifecycleSource) -> bool {
    let view = state.lifecycle_view();
    let authority = &view.platform.project_lifecycle.authority;
    authority.accepted().is_none()
        && snapshot(state).is_ok_and(|working| authority.holds_only_deck_files(working.file))
}

/// Whether every result the project file names is kept beside the file.
#[cfg(not(target_arch = "wasm32"))]
fn results_beside_file(view: &LifecycleView<'_>) -> bool {
    let Some(path) = canonical_native_path(view.platform) else {
        return true;
    };
    let results = view
        .platform
        .project_lifecycle
        .result_cache
        .capture(&view.model.simulation);
    crate::io::result_segments::segments_to_keep(results.stored_segments(), &path).is_empty()
}

/// Whether the document in front holds anything a save would keep, as held
/// for the working state.
pub fn active_document_is_dirty(state: &dyn LifecycleSource) -> bool {
    let view = state.lifecycle_view();
    dirty_answer::read(&view, |comparison| {
        comparison.document_is_dirty(&active_document(&view))
    })
}

/// Whether the project holds unsaved work, and whether the document in front
/// differs from the saved project (`None` before the first save, or when
/// the working project could not be compared): one read of the answer held
/// for the working state, for a frame that shows both.
pub fn unsaved_work(state: &dyn LifecycleSource) -> (bool, Option<bool>) {
    let view = state.lifecycle_view();
    if view.model.safe_mode.hosts_project() {
        return (false, Some(false));
    }
    dirty_answer::read(&view, |comparison| {
        (
            holds_unsaved_work(&view, comparison),
            comparison.document_differs_from_saved(&active_document(&view)),
        )
    })
}

pub fn refresh_registry(state: &mut dyn LifecycleSourceMut) -> Result<(), ProjectLifecycleError> {
    let state = &mut state.lifecycle_parts();
    let authority = &state.platform.project_lifecycle.authority;
    // The working fingerprints held for the working state, when it was
    // captured whole; a capture that failed is taken again for its error.
    let held = authority.is_open().then(|| {
        dirty_answer::working(&state.lifecycle_view(), |working| {
            working
                .ok()
                .map(|working| authority.registry_from_working(working))
        })
    });
    let comparison = held.flatten().unwrap_or_else(|| {
        authority.prepare_registry_refresh(|| {
            capture_snapshot(state, SnapshotContent::Current).map(|snapshot| snapshot.file)
        })
    });
    let result = state
        .platform
        .project_lifecycle
        .authority
        .finish_registry_refresh(comparison);
    if state.platform.project_lifecycle.is_open() {
        dirty_answer::across_marks(state, apply_registry_dirty_flags);
    }
    result
}

fn apply_registry_dirty_flags(state: &mut LifecycleParts<'_>) {
    if state
        .platform
        .project_lifecycle
        .authority
        .registry()
        .comparison_failed()
    {
        // The working draft could not be compared with accepted content.
        // Preserve its authorship and show pending changes until a successful
        // refresh can establish which documents are actually clean.
        state.model.schematic.session.is_dirty = true;
        state.model.workspace.content.project_metadata_dirty = true;
        state.model.workspace.content.decks_dirty = true;
        state.model.workspace.content.project_sources_dirty = true;
        state
            .model
            .workspace
            .for_each_schematic_editor_mut(|_, schematic| {
                schematic.session.is_dirty = true;
            });
        for view in &mut state.model.workspace.content.open_views {
            view.dirty = true;
        }
        state
            .model
            .library_manager
            .set_all_views_modified_runtime(true);
        return;
    }
    // A guest of a live session saves nothing: no sheet waits for a save.
    let saves = !state.model.safe_mode.hosts_project();
    let cell_dirty = state
        .platform
        .project_lifecycle
        .authority
        .registry()
        .records()
        .iter()
        .filter_map(|record| match &record.id {
            ProjectDocumentId::CellView(reference) => {
                Some((reference.clone(), record.dirty && saves))
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    // Each mark below is written only when it moves: a refresh that changes
    // none leaves the working stamp, and the dirty answer held for it, as it
    // was.
    for (reference, dirty) in &cell_dirty {
        let key = reference.key();
        if state
            .model
            .workspace
            .schematic_editor(&key)
            .is_some_and(|buffer| buffer.is_dirty() != *dirty)
            && let Some(mut buffer) = state.model.workspace.schematic_editor_mut(&key)
        {
            buffer.editor.session.is_dirty = *dirty;
        }
        if state
            .model
            .workspace
            .content
            .open_views
            .iter()
            .any(|open| open.reference == *reference && open.dirty != *dirty)
            && let Some(open) = state
                .model
                .workspace
                .content
                .open_views
                .iter_mut()
                .find(|open| open.reference == *reference)
        {
            open.dirty = *dirty;
        }
        let marked = state
            .model
            .library_manager
            .get_library(&reference.library)
            .and_then(|library| library.get_cell(&reference.cell))
            .and_then(|cell| cell.get_view(&reference.view))
            .map(|view| view.modified);
        if marked.is_some_and(|marked| marked != *dirty) {
            let _ = state.model.library_manager.set_view_modified_runtime(
                &reference.library,
                &reference.cell,
                &reference.view,
                *dirty,
            );
        }
    }
    if let Some((_, dirty)) = cell_dirty
        .iter()
        .find(|(reference, _)| *reference == state.model.workspace.content.active_view)
    {
        state.model.schematic.session.is_dirty = *dirty;
    }
    // Project setup is dirty when it differs from the accepted baseline and at
    // no other time. A flag that only ever turned on left the unsaved marker
    // lit for the rest of the session, including after the save that published
    // the very edit that lit it.
    let metadata_dirty = state
        .platform
        .project_lifecycle
        .authority
        .registry()
        .is_dirty(&ProjectDocumentId::ProjectConfiguration);
    if state.model.workspace.content.project_metadata_dirty != metadata_dirty {
        state.model.workspace.content.project_metadata_dirty = metadata_dirty;
    }
    if let Some(accepted) = state.platform.project_lifecycle.accepted() {
        let (decks, project_sources) = accepted.source_dirty_flags(&state.model.workspace.content);
        let content = &state.model.workspace.content;
        if (content.decks_dirty, content.project_sources_dirty) != (decks, project_sources) {
            let content = &mut *state.model.workspace.content;
            content.decks_dirty = decks;
            content.project_sources_dirty = project_sources;
        }
    }
}

/// Bind the open project the restored session holds to its file. A session
/// saved with no project open is never bound or opened; whoever restores it
/// lands it on the no-project landing instead of calling this.
///
/// The session keeps no unsaved work, so a file that no longer holds the
/// version the session was stored with holds the newer one: its project is
/// returned for the caller to open in place of the session's copy. That copy
/// stays only where the file is missing, cannot be read or is now another
/// project.
pub fn bind_restored_project(
    state: &mut dyn LifecycleSourceMut,
) -> Option<(ProjectSnapshot, PersistenceBinding)> {
    let state = &mut state.lifecycle_parts();
    #[cfg(not(target_arch = "wasm32"))]
    {
        let restored_path = state.model.workspace.content.project.path.clone();
        let receipt = state.platform.native_project_binding_receipt.clone();
        match (restored_path, receipt) {
            (Some(path), Some(receipt)) => {
                let session_project_id = state.model.workspace.content.project.id().to_string();
                let restored =
                    persistence::restore_native_binding(&path, &session_project_id, &receipt);
                if matches!(
                    restored,
                    Err(rspice_project::persistence::PersistenceError::ExternalChange)
                ) && let Ok((project, binding)) = read_native_binding(&path)
                    && project.file.workspace.project.id().to_string() == session_project_id
                {
                    return Some((project, binding));
                }
                match restored {
                    Ok((baseline, binding)) => {
                        let saved_in = baseline.file.version;
                        state
                            .platform
                            .project_lifecycle
                            .restore_project(baseline, binding);
                        kept_runs::take_runs_of_file(state);
                        open_access::claim(state, saved_in);
                        state.platform.browser_project_binding_receipt = None;
                    }
                    Err(error) => {
                        if path.exists() {
                            let canonical_path = persistence::normalize_native_path(&path)
                                .unwrap_or_else(|_| path.clone());
                            state.platform.project_lifecycle.unreadable_native_binding =
                                Some(persistence::UnreadableNativeBinding {
                                    canonical_path,
                                    reason: error.to_string(),
                                });
                        }
                        state.model.record(
                            LogSeverity::Warning,
                            LogSource::Studio,
                            format!(
                                "The project file from the last session was not reopened: {error}. The file was left untouched; open it, or save a copy of the project."
                            ),
                        );
                    }
                }
            }
            (Some(path), None) if path.exists() => {
                let canonical_path =
                    persistence::normalize_native_path(&path).unwrap_or_else(|_| path.clone());
                let reason = "the saved session does not record the file's binding".to_owned();
                state.platform.project_lifecycle.unreadable_native_binding =
                    Some(persistence::UnreadableNativeBinding {
                        canonical_path,
                        reason: reason.clone(),
                    });
                state.model.record(
                    LogSeverity::Warning,
                    LogSource::Studio,
                    format!(
                        "The project file from the last session was not reopened because {reason}; open it to accept its current contents."
                    ),
                );
            }
            (None, Some(_)) => {
                state.model.record(
                    LogSeverity::Warning,
                    LogSource::Studio,
                    "Ignored a saved project-file binding that has no path.",
                );
            }
            (Some(_), None) | (None, None) => {}
        }
    }
    #[cfg(target_arch = "wasm32")]
    {
        if let Some(receipt) = state.platform.browser_project_binding_receipt.clone() {
            let project_id = state.model.workspace.content.project.id().to_string();
            if receipt.project_id != project_id {
                state.platform.browser_project_binding_receipt = None;
                state.model.record(
                    LogSeverity::Warning,
                    LogSource::Studio,
                    "Ignored a saved browser file binding that belongs to a different project.",
                );
            } else {
                state
                    .platform
                    .project_lifecycle
                    .authority
                    .begin_browser_restore();
                let context = browser_operation_context(state.model, state.platform);
                persistence::start_browser_binding_restore(receipt, move |result| {
                    BROWSER_BINDING_RESTORE_RESULTS.with(|queue| {
                        queue
                            .borrow_mut()
                            .push_back(BrowserRestoreCompletion { context, result });
                    });
                    crate::workbench::browser::file_import::request_browser_import_repaint();
                });
            }
        }
    }
    let _ = refresh_registry(state);
    None
}

/// Delete, once a page, the results stores of the projects this browser keeps nothing else of:
/// no file binding, no checkpoint, and not `open` here.
#[cfg(target_arch = "wasm32")]
pub fn sweep_browser_results_stores(open: Option<String>) {
    thread_local! {
        static SWEPT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }
    if !SWEPT.with(|swept| swept.replace(true)) {
        persistence::start_browser_results_sweep(open);
    }
}

#[cfg(target_arch = "wasm32")]
pub fn poll_browser_binding_restore(state: &mut dyn LifecycleSourceMut) {
    let state = &mut state.lifecycle_parts();
    let Some(completion) =
        BROWSER_BINDING_RESTORE_RESULTS.with(|queue| queue.borrow_mut().pop_front())
    else {
        return;
    };
    if !browser_operation_context_is_current(state.model, state.platform, &completion.context) {
        release_restore_result_handle(completion.result);
        return;
    }
    state
        .platform
        .project_lifecycle
        .authority
        .finish_browser_restore();
    match completion.result {
        persistence::BrowserRestoreResult::Missing => {
            state.platform.browser_project_binding_receipt = None;
            state.model.record(
                LogSeverity::Warning,
                LogSource::Studio,
                "The browser has no record of the project's file; choose Save to pick a file again.",
            );
        }
        persistence::BrowserRestoreResult::Restored { baseline, binding } => {
            if baseline.file.workspace.project.id() != state.model.workspace.content.project.id() {
                release_browser_binding_handle(&binding);
                state.model.record(
                    LogSeverity::Warning,
                    LogSource::Studio,
                    "Ignored a saved browser file binding that belongs to a different project.",
                );
                return;
            }
            state
                .platform
                .project_lifecycle
                .accept_project(*baseline, Some(binding));
            kept_runs::take_runs_of_file(state);
            state.platform.native_project_binding_receipt = None;
            let _ = refresh_registry(state);
            crate::workbench::app_state::session::autosave::start_restart_search(state);
        }
        persistence::BrowserRestoreResult::ReconnectRequired { binding } => {
            state.platform.project_lifecycle.browser_reconnect_binding = Some(binding);
            state.model.record(
                LogSeverity::Warning,
                LogSource::Studio,
                "The browser needs permission to write the project file again. Choose Save to reconnect; nothing is overwritten unless the file is unchanged.",
            );
        }
        persistence::BrowserRestoreResult::Conflict {
            binding,
            observed_digest,
            reason,
        } => {
            state.platform.project_lifecycle.browser_conflict = Some(BrowserConflict {
                binding,
                observed_digest,
            });
            state.model.record(
                LogSeverity::Error,
                LogSource::Studio,
                format!(
                    "The project file changed outside RSpice: {reason}. Save is blocked; reopen the project or save a copy."
                ),
            );
        }
        persistence::BrowserRestoreResult::Evicted(reason) => {
            state.platform.browser_project_binding_receipt = None;
            state.model.record(
                LogSeverity::Warning,
                LogSource::Studio,
                format!(
                    "The browser removed the project's file binding: {reason}. Choose Save to pick a file again; downloads remain copies only."
                ),
            );
        }
        persistence::BrowserRestoreResult::Retryable(reason) => {
            state.model.record(
                LogSeverity::Warning,
                LogSource::Studio,
                format!(
                    "The project file could not be reconnected yet: {reason}. Its binding was kept."
                ),
            );
        }
        persistence::BrowserRestoreResult::Unsupported(reason) => {
            state.model.record(
                LogSeverity::Warning,
                LogSource::Studio,
                format!("Saving to a file is unavailable in this browser: {reason}"),
            );
        }
    }
}

/// Accept a loaded project as the open project. The features' own state for
/// the project being replaced is reset first, by whoever holds them.
pub fn accept_loaded_project(
    state: &mut dyn LifecycleSourceMut,
    baseline: ProjectSnapshot,
    binding: Option<PersistenceBinding>,
) {
    let state = &mut state.lifecycle_parts();
    #[cfg(not(target_arch = "wasm32"))]
    let native_receipt = binding
        .as_ref()
        .map(|binding| binding.native_receipt(&baseline.file.workspace.project.id().to_string()));
    #[cfg(target_arch = "wasm32")]
    release_replaced_browser_bindings(&state.platform.project_lifecycle, binding.as_ref());
    state.platform.project_lifecycle.authority.open_session();
    state
        .platform
        .project_lifecycle
        .publish_open(&mut state.model.project_open);
    let saved_in = baseline.file.version;
    state
        .platform
        .project_lifecycle
        .accept_project(baseline, binding);
    #[cfg(not(target_arch = "wasm32"))]
    {
        state.platform.project_lifecycle.unreadable_native_binding = None;
        open_access::claim(state, saved_in);
    }
    #[cfg(target_arch = "wasm32")]
    if saved_in.is_newer() {
        state.model.set_opened_read_only(Some(
            crate::state::write_policy::OpenedReadOnly::SavedByNewer,
        ));
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        state.platform.native_project_binding_receipt = native_receipt;
        state.platform.browser_project_binding_receipt = None;
    }
    #[cfg(target_arch = "wasm32")]
    {
        state.platform.native_project_binding_receipt = None;
        state.platform.browser_project_binding_receipt = state
            .platform
            .project_lifecycle
            .binding()
            .and_then(PersistenceBinding::durable_browser_receipt);
        state.platform.project_lifecycle.browser_reconnect_binding = None;
        state.platform.project_lifecycle.browser_conflict = None;
        state
            .platform
            .project_lifecycle
            .authority
            .clear_browser_pending();
        browser_open_lock::reopened();
    }
    state
        .platform
        .project_lifecycle
        .authority
        .cancel_transaction();
    let _ = refresh_registry(state);
}

/// Reset the lifecycle for a new, unsaved project. The features' own state
/// for the project being replaced is reset first, by whoever holds them.
pub fn reset_for_new_project(state: &mut dyn LifecycleSourceMut) {
    hold_as_never_saved(state);
    mark_pristine(state);
}

/// The open project has no saved version: all it holds is unsaved work,
/// until its first save.
pub fn hold_as_never_saved(state: &mut dyn LifecycleSourceMut) {
    let state = &mut state.lifecycle_parts();
    state.platform.native_project_binding_receipt = None;
    state.platform.browser_project_binding_receipt = None;
    #[cfg(target_arch = "wasm32")]
    {
        clear_browser_handles();
    }
    let mut authority = std::mem::take(&mut state.platform.project_lifecycle.authority);
    authority.reset_for_new_project();
    *state.platform.project_lifecycle = ProjectLifecycleState {
        authority,
        ..ProjectLifecycleState::default()
    };
    state.model.set_opened_read_only(None);
    state
        .platform
        .project_lifecycle
        .publish_open(&mut state.model.project_open);
    let _ = refresh_registry(state);
}

/// Remember the open, never-saved project's content as what it started
/// from, so that replacing, closing or leaving it untouched asks nothing.
/// Called where a project is made new: New project, and the session a first
/// start opens on. Its drawings and tabs carry no unsaved mark from then on.
pub fn mark_pristine(state: &mut dyn LifecycleSourceMut) {
    let state = &mut state.lifecycle_parts();
    if let Ok(snapshot) = capture_snapshot(state, SnapshotContent::Current) {
        state
            .platform
            .project_lifecycle
            .authority
            .mark_pristine(&snapshot.file);
        let _ = refresh_registry(state);
    }
}

/// Whether the open project was never saved and still holds what it started
/// from (see [`mark_pristine`]). A session says so of the project it keeps,
/// so that the next start has nothing of it to save either.
pub fn is_untouched(state: &dyn LifecycleSource) -> bool {
    let lifecycle = &state.lifecycle_view().platform.project_lifecycle;
    lifecycle.is_open() && lifecycle.accepted().is_none() && !has_unsaved_changes_fresh(state)
}

/// Close the open project's lifecycle. The features' own state for the
/// project going away is reset first, by whoever holds them.
pub fn mark_project_closed(state: &mut dyn LifecycleSourceMut) {
    let state = &mut state.lifecycle_parts();
    state.platform.native_project_binding_receipt = None;
    state.platform.browser_project_binding_receipt = None;
    #[cfg(target_arch = "wasm32")]
    {
        clear_browser_handles();
    }
    let mut authority = std::mem::take(&mut state.platform.project_lifecycle.authority);
    authority.close_project();
    *state.platform.project_lifecycle = ProjectLifecycleState {
        authority,
        ..ProjectLifecycleState::default()
    };
    state.model.set_opened_read_only(None);
    state
        .platform
        .project_lifecycle
        .publish_open(&mut state.model.project_open);
}

#[cfg(target_arch = "wasm32")]
fn release_replaced_browser_bindings(
    lifecycle: &ProjectLifecycleState,
    retained: Option<&PersistenceBinding>,
) {
    let retained = browser_binding_handle_id(retained);
    let accepted = lifecycle
        .binding()
        .and_then(|binding| browser_binding_handle_id(Some(binding)));
    let reconnect = browser_binding_handle_id(lifecycle.browser_reconnect_binding.as_ref());
    let conflict = lifecycle
        .browser_conflict
        .as_ref()
        .and_then(|conflict| browser_binding_handle_id(Some(&conflict.binding)));
    for handle_id in [accepted, reconnect, conflict].into_iter().flatten() {
        if Some(handle_id) != retained {
            persistence::release_browser_handle(handle_id);
        }
    }
}

#[cfg(target_arch = "wasm32")]
fn browser_binding_handle_id(binding: Option<&PersistenceBinding>) -> Option<u64> {
    binding.map(|binding| match binding {
        PersistenceBinding::Browser { handle_id, .. } => *handle_id,
    })
}

#[cfg(target_arch = "wasm32")]
fn release_browser_binding_handle(binding: &PersistenceBinding) {
    if let Some(handle_id) = browser_binding_handle_id(Some(binding)) {
        persistence::release_browser_handle(handle_id);
    }
}

#[cfg(target_arch = "wasm32")]
fn release_restore_result_handle(result: persistence::BrowserRestoreResult) {
    match result {
        persistence::BrowserRestoreResult::Restored { binding, .. }
        | persistence::BrowserRestoreResult::ReconnectRequired { binding }
        | persistence::BrowserRestoreResult::Conflict { binding, .. } => {
            release_browser_binding_handle(&binding);
        }
        persistence::BrowserRestoreResult::Missing
        | persistence::BrowserRestoreResult::Evicted(_)
        | persistence::BrowserRestoreResult::Retryable(_)
        | persistence::BrowserRestoreResult::Unsupported(_) => {}
    }
}

#[cfg(target_arch = "wasm32")]
pub fn browser_operation_context(
    model: &Model,
    platform: &PlatformState,
) -> BrowserOperationContext {
    platform
        .project_lifecycle
        .authority
        .browser_operation_context(
            &model.workspace.content.project.id().to_string(),
            platform.browser_project_binding_receipt.as_ref(),
        )
}

#[cfg(target_arch = "wasm32")]
pub fn browser_operation_context_is_current(
    model: &Model,
    platform: &PlatformState,
    context: &BrowserOperationContext,
) -> bool {
    platform
        .project_lifecycle
        .authority
        .browser_operation_context_is_current(
            context,
            &model.workspace.content.project.id().to_string(),
            platform.browser_project_binding_receipt.as_ref(),
        )
}

/// Relinquish app-side authority for a browser promise that the platform may
/// not be able to abort. The operation generation makes every eventual late
/// completion stale, while accepted project/file authority remains intact.
#[cfg(target_arch = "wasm32")]
pub fn cancel_pending_browser_operation(platform: &mut PlatformState) -> bool {
    let Some(restore_was_pending) = platform
        .project_lifecycle
        .authority
        .cancel_browser_operation()
    else {
        return false;
    };
    if restore_was_pending {
        // A cancelled restore established no restart authority.
        platform.browser_project_binding_receipt = None;
    }
    true
}

#[cfg(not(target_arch = "wasm32"))]
pub fn canonical_native_path(platform: &PlatformState) -> Option<PathBuf> {
    platform
        .project_lifecycle
        .canonical_native_path()
        .map(Path::to_path_buf)
}

/// The file of a project, as what belongs to a file on this computer names it.
/// In the browser it is the id under which its storage keeps the project: the
/// name that the project has there can change.
pub fn file_of(binding: &PersistenceBinding) -> PathBuf {
    #[cfg(not(target_arch = "wasm32"))]
    {
        binding.canonical_path.clone()
    }
    #[cfg(target_arch = "wasm32")]
    {
        binding.id().to_string().into()
    }
}

/// The open project's file, as [`file_of`] names it.
pub fn file_of_open_project(platform: &PlatformState) -> Option<PathBuf> {
    platform.project_lifecycle.binding().map(file_of)
}

#[cfg(all(not(target_arch = "wasm32"), any(test, feature = "test-support")))]
pub fn normalize_native_path(path: &Path) -> Result<PathBuf, ProjectLifecycleError> {
    persistence::normalize_native_path(path).map_err(ProjectLifecycleError::from)
}

/// Read the project at `path` to open it. Its kept results are not read whole first: each one
/// not checked yet is checked by a job of its own after the project opens
/// ([`crate::io::result_segments::poll_segment_checks`]), and its run reads as being checked
/// meanwhile.
#[cfg(not(target_arch = "wasm32"))]
pub fn read_native_binding(
    path: &Path,
) -> Result<(ProjectSnapshot, PersistenceBinding), ProjectLifecycleError> {
    rspice_results::store_reader::opening_unchecked(|| persistence::read_native_binding(path))
        .map_err(ProjectLifecycleError::from)
}

/// Write the project to `path` now, on this thread. The library files that
/// could not be written are returned, each with the reason; the project file
/// holds the edits to them.
#[cfg(not(target_arch = "wasm32"))]
pub fn save_native(
    state: &mut dyn LifecycleHost,
    scope: SaveScope,
    path: &Path,
    authority: DestinationAuthority,
) -> Result<Vec<String>, ProjectLifecycleError> {
    save_native_over(state, scope, path, authority, None)
}

/// [`save_native`] once the reader chose to replace `over`, the version of
/// the project's own file another writer saved. A save that finds any other
/// version there than this window holds is refused.
#[cfg(not(target_arch = "wasm32"))]
pub fn save_native_over(
    state: &mut dyn LifecycleHost,
    scope: SaveScope,
    path: &Path,
    authority: DestinationAuthority,
    over: Option<&SavedVersion>,
) -> Result<Vec<String>, ProjectLifecycleError> {
    let _save = crate::io::durable_file::OneSave::begin();
    let mut destination = {
        let state = &mut state.lifecycle_parts();
        require_open_project(state.platform)?;
        require_destination_writable(state.model, state.platform, path, authority)?;
        require_file_in_place(path, authority)?;
        require_file_not_marked_read_only(path)?;
        let destination = NativeSaveDestination::new(
            &persistence::NativeStorage,
            path,
            authority,
            state.platform.project_lifecycle.binding(),
            state
                .platform
                .project_lifecycle
                .unreadable_native_binding
                .as_ref(),
        )?;
        state.platform.project_lifecycle.authority.begin_save()?;
        destination
    };
    let left = leave_file(&mut state.lifecycle_parts(), path);

    let result = (|| {
        // The results' own write carries no design: no symbol is saved, no
        // library file or deck moves.
        let design = scope != SaveScope::Results;
        if design {
            drop_dead_references(state);
            record_saved_view_times(state);
        }
        kept_runs::keep_runs_of_file(&mut state.lifecycle_parts());
        let working = snapshot(state)?;
        let candidate = match scope {
            SaveScope::AllDocuments => working,
            SaveScope::Results => state
                .lifecycle_view()
                .platform
                .project_lifecycle
                .accepted_results_candidate(&working)?,
        };
        // Whatever refuses the save refuses it here, before a library's folder, a source
        // file or the results folder has been written to.
        let mut replacing = None;
        if authority == DestinationAuthority::Canonical {
            let lifecycle = &state.lifecycle_view().platform.project_lifecycle;
            if let Some(binding) = lifecycle.binding() {
                let opened = lifecycle.accepted_snapshot()?;
                replacing = version_to_replace(binding, over.cloned(), &candidate, &opened)?;
                if let Some(saved) = &replacing {
                    destination = NativeSaveDestination::new(
                        &persistence::NativeStorage,
                        path,
                        authority,
                        Some(&saved.bound(binding)),
                        None,
                    )?;
                }
            }
        }
        let ProjectSnapshot {
            mut file,
            workspace_session,
        } = candidate;
        // The segments the file names are in its folder before the file is written, so a
        // project on disk never names results it cannot read.
        keep_result_segments(&file, path)?;
        if design && writes_files_of_its_own(state.lifecycle_parts().model, &file) {
            require_room_for(&file, path)?;
        }
        let (folders, written, held) = if design {
            // A deck kept by its path from the project's folder is kept by its
            // path from the folder the project is saved to, and so is a
            // Verilog-A source kept in files.
            let folders = deck_folders(state.lifecycle_parts().model, path);
            rebase_decks(&mut file.workspace.decks, &folders);
            file.workspace
                .project_sources
                .rebase_files(folders.0.as_deref(), folders.1.as_deref());
            // Each Verilog-A file whose text is not the disk's is written
            // before the project file, and one changed on disk since it was
            // read is never written over: the save stops there.
            let written = rspice_app_state::state::workspace::write_source_files(
                &mut file.workspace.project_sources,
            )
            .map_err(ProjectLifecycleError::SourceFiles)?;
            // A library kept in a folder of its own is written there before the project
            // file, which so never names a revision its folder does not hold; the edits to
            // a file that cannot be written are held in the project file.
            let held = write_library_files(state, &mut file, path)?;
            (Some(folders), written, held)
        } else {
            (None, Vec::new(), Vec::new())
        };
        // The project's Verilog-A sources stand as the saved ones do before
        // the two are compared: kept by their path from the folder saved to,
        // each file written known to hold what it was saved with. A file
        // written stays written when the project file then fails.
        if let Some(folders) = &folders {
            let sources = &mut state
                .lifecycle_parts()
                .model
                .workspace
                .content
                .project_sources;
            sources.rebase_files(folders.0.as_deref(), folders.1.as_deref());
            for (id, logical_path, digest) in written {
                sources.record_disk_text(id, &logical_path, digest);
            }
        }
        let published = destination
            .publish(&persistence::NativeStorage, file, |candidate| {
                prepare_post_save_registry(state, candidate, scope, SnapshotContent::Current)
            })
            .inspect_err(|_| {
                if let Some(folders) = &folders {
                    state
                        .lifecycle_parts()
                        .model
                        .workspace
                        .content
                        .project_sources
                        .rebase_files(folders.1.as_deref(), folders.0.as_deref());
                }
            })?;
        if let Some(folders) = &folders {
            rebase_decks(
                &mut state.lifecycle_parts().model.workspace.content.decks,
                folders,
            );
        }
        // The project's checkpoints follow it from where it was saved before, and the saved
        // version this save replaces, when it changes it, is kept. The results' own write
        // replaces results only, and keeps none.
        let checkpoint_error = design
            .then(|| {
                let view = state.lifecycle_view();
                let lifecycle = &view.platform.project_lifecycle;
                let replaced = match replacing {
                    Some(saved) => Some(*saved.project),
                    None => lifecycle
                        .binding()
                        .filter(|previous| {
                            previous.accepted_digest != published.binding.accepted_digest
                        })
                        .and_then(|_| lifecycle.accepted_snapshot().ok()),
                };
                let project = &published.candidate.workspace.project;
                project_checkpoint::after_save(
                    &project.id().to_string(),
                    project.path.as_deref(),
                    view.model.workspace.content.project.path.as_deref(),
                    replaced.as_ref(),
                    Some(project_checkpoint::SavedAutosaves {
                        before: u64::MAX,
                        window: view.platform.project_autosave.window(),
                    }),
                    project_checkpoint::budget_bytes(view.model),
                )
                .err()
            })
            .flatten();
        let published = PublishedSave {
            saved: ProjectSnapshot {
                file: published.candidate,
                workspace_session,
            },
            binding: published.binding,
            comparison: published.registry,
            scope,
            checkpoint_error,
            may_hold_unread: true,
            refused_runs: published.refused_runs,
            off_frame: false,
        };
        let stamp = working_stamp(state);
        published.adopt(state, &stamp);
        Ok(held)
    })();
    if result.is_err()
        && let Some((page, cloud)) = left
    {
        let content = &mut state.lifecycle_parts().model.workspace.content;
        content.publication = page;
        content.cloud = cloud;
    }
    state
        .lifecycle_parts()
        .platform
        .project_lifecycle
        .authority
        .cancel_transaction();
    result
}

/// Have a project that is saved at another file than its own belong to no
/// published page and to no project of the cloud: both stay with the file
/// they were made for. Returns what the project kept of them, for a save that
/// fails.
#[cfg(not(target_arch = "wasm32"))]
fn leave_file(
    state: &mut LifecycleParts<'_>,
    path: &Path,
) -> Option<(
    rspice_project::publication::ProjectPublication,
    Option<rspice_project::cloud::CloudBinding>,
)> {
    let own = state.platform.project_lifecycle.canonical_native_path()?;
    if persistence::normalize_native_path(path).is_ok_and(|path| path == own) {
        return None;
    }
    let content = &mut state.model.workspace.content;
    let left = (content.publication.clone(), content.cloud);
    content.leave_file();
    Some(left)
}

/// Whether a save of `file` writes files before the project file: those of a
/// library kept in a folder of its own, or a Verilog-A source kept in files.
#[cfg(not(target_arch = "wasm32"))]
fn writes_files_of_its_own(model: &Model, file: &rspice_project::ProjectFile) -> bool {
    file.libraries.references().next().is_some()
        || !model.library_files.pending().is_empty()
        || file
            .workspace
            .project_sources
            .iter_bundles()
            .any(|bundle| !bundle.unsaved_disk_files().is_empty())
}

/// Refuse a save of `file` to `path` whose disk has no room for it.
#[cfg(not(target_arch = "wasm32"))]
fn require_room_for(
    file: &rspice_project::ProjectFile,
    path: &Path,
) -> Result<(), ProjectLifecycleError> {
    let folder = saved_folder(path).unwrap_or_else(|| PathBuf::from("."));
    let Some(free) = rspice_results::store_reader::volume_free_space(&folder)() else {
        return Ok(());
    };
    let needed = file
        .savable()
        .and_then(|savable| savable.written_len())
        .map_err(rspice_project::persistence::PersistenceError::from)?;
    if free >= needed {
        return Ok(());
    }
    Err(
        rspice_project::persistence::PersistenceError::Platform(format!(
            "the disk with {} has no room for the project, which needs {} MB. Nothing was written",
            folder.display(),
            needed.div_ceil(1_000_000),
        ))
        .into(),
    )
}

/// Write the changed files of each library `file` keeps in a folder of its own, its relative
/// paths first rewritten for a project file saved into another folder than its own. The
/// files that could not be written are returned, each with the reason.
#[cfg(not(target_arch = "wasm32"))]
fn write_library_files(
    state: &mut dyn LifecycleHost,
    file: &mut rspice_project::ProjectFile,
    path: &Path,
) -> Result<Vec<String>, ProjectLifecycleError> {
    let model = state.lifecycle_parts().model;
    if file.libraries.references().next().is_none() && model.library_files.pending().is_empty() {
        return Ok(Vec::new());
    }
    let from = model
        .workspace
        .content
        .project
        .path
        .as_deref()
        .and_then(Path::parent)
        .map(Path::to_path_buf);
    if let (Some(from), Some(to)) = (from, saved_folder(path)) {
        model
            .rebase_library_references(file, &from, &to)
            .map_err(ProjectLifecycleError::LibraryFiles)?;
    }
    Ok(model.write_library_files(file))
}

/// The folder the project is kept in now, and the folder of `path`, the
/// file it is saved to.
#[cfg(not(target_arch = "wasm32"))]
fn deck_folders(model: &Model, path: &Path) -> (Option<PathBuf>, Option<PathBuf>) {
    (
        model
            .workspace
            .content
            .project
            .data_root()
            .map(Path::to_path_buf),
        saved_folder(path),
    )
}

/// The folder a project saved at `path` is kept in, spelled as the project
/// will keep it: links resolved, as the folder it is kept in now already
/// is. Paths kept relative to a folder are rewritten between these two
/// spellings, and a folder reached through a link (macOS's temporary
/// folder is one) named two ways is not one folder to a path. The folder
/// of `path` as given only when it cannot be resolved.
#[cfg(not(target_arch = "wasm32"))]
fn saved_folder(path: &Path) -> Option<PathBuf> {
    persistence::normalize_native_path(path)
        .ok()
        .and_then(|resolved| resolved.parent().map(Path::to_path_buf))
        .or_else(|| path.parent().map(Path::to_path_buf))
}

/// Each deck's file, kept from the second of `folders` as it was kept from
/// the first.
#[cfg(not(target_arch = "wasm32"))]
fn rebase_decks(
    decks: &mut [rspice_app_state::state::ProjectDeck],
    (from, to): &(Option<PathBuf>, Option<PathBuf>),
) {
    if from == to {
        return;
    }
    for deck in decks {
        deck.rebase(from.as_deref(), to.as_deref());
    }
}

/// Rewrite, in a copy of the project saved at `path`, each relative library path so it still
/// names the folder it named. The library files themselves are not the copy's to write: it names
/// each folder as it stands on disk, and the open project keeps its unsaved edits.
#[cfg(not(target_arch = "wasm32"))]
fn rebase_copied_library_references(
    model: &Model,
    file: &mut rspice_project::ProjectFile,
    path: &Path,
) -> Result<(), ProjectLifecycleError> {
    let from = model
        .workspace
        .content
        .project
        .path
        .as_deref()
        .and_then(Path::parent);
    match (from, saved_folder(path)) {
        (Some(from), Some(to)) if from != to => file
            .rebase_library_references(from, &to)
            .map_err(ProjectLifecycleError::LibraryFiles),
        _ => Ok(()),
    }
}

/// Keep every segment `file` reads beside the project file at `path`, on this thread. A save
/// started from the application has already placed them off the interface's thread, and this
/// finds them there.
#[cfg(not(target_arch = "wasm32"))]
fn keep_result_segments(
    file: &rspice_project::ProjectFile,
    path: &Path,
) -> Result<(), ProjectLifecycleError> {
    crate::io::result_segments::keep_segments_now(file.simulation_results.stored_segments(), path)
        .map_err(results_not_kept)
}

#[cfg(not(target_arch = "wasm32"))]
fn results_not_kept(error: String) -> ProjectLifecycleError {
    ProjectLifecycleError::Persistence(rspice_project::persistence::PersistenceError::Platform(
        error,
    ))
}

/// What a save does once the results it names are kept beside its file.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug, Clone)]
pub enum AfterResultsKept {
    /// Write the project to `path`, the save the reader asked for.
    Save {
        scope: SaveScope,
        path: PathBuf,
        authority: DestinationAuthority,
        /// The version another writer saved that the reader chose to replace.
        over: Option<SavedVersion>,
    },
    /// Write an independent copy of the project at `path`, a new project
    /// with a history of its own, and carry on in this one.
    SaveCopy { path: PathBuf },
}

/// A save under way on a thread of its own: the results it names being kept beside its file, or
/// the results' own write of the file. A save the reader asked for holds the lifecycle's
/// transaction, so no other save, open or close starts meanwhile, and the project stays as
/// unsaved as it was until the file is written. The results' own write holds none: the reader
/// goes on working while it runs, and a save, close or quit stops it or takes it in first.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug, Clone)]
pub struct ResultsSave {
    pub transaction: TransactionId,
    pub then: AfterResultsKept,
    pub step: ResultsSaveStep,
}

/// How far a [`ResultsSave`] is.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug, Clone)]
pub enum ResultsSaveStep {
    /// The results it names are being kept beside its file.
    Placing(crate::io::result_segments::SegmentPlacement),
    /// The results' own write is writing the file.
    Writing(Box<ResultsFileWrite>),
}

#[cfg(not(target_arch = "wasm32"))]
impl ResultsSave {
    /// The results being kept beside the file, while they are.
    pub const fn placement(&self) -> Option<&crate::io::result_segments::SegmentPlacement> {
        match &self.step {
            ResultsSaveStep::Placing(placement) => Some(placement),
            ResultsSaveStep::Writing(_) => None,
        }
    }
}

/// Start a save to `path` by keeping, off the interface's thread, the results it names that its
/// folder does not hold yet. `None` when the folder holds them all, and the save writes now.
#[cfg(not(target_arch = "wasm32"))]
pub fn begin_results_save(
    state: &mut dyn LifecycleHost,
    path: &Path,
    then: AfterResultsKept,
) -> Result<Option<TransactionId>, ProjectLifecycleError> {
    let own_write = matches!(
        then,
        AfterResultsKept::Save {
            scope: SaveScope::Results,
            ..
        }
    );
    if !own_write {
        // The save the reader asked for writes the results with the rest.
        results_writes::stop_results_write(state)?;
    }
    let state = &mut state.lifecycle_parts();
    require_open_project(state.platform)?;
    let authority = match &then {
        AfterResultsKept::Save { authority, .. } => *authority,
        AfterResultsKept::SaveCopy { .. } => DestinationAuthority::UserSelected,
    };
    require_destination_writable(state.model, state.platform, path, authority)?;
    require_file_in_place(path, authority)?;
    require_file_not_marked_read_only(path)?;
    kept_runs::keep_runs_of_file(state);
    let results = state
        .platform
        .project_lifecycle
        .result_cache
        .capture(&state.model.simulation);
    let plan = crate::io::result_segments::segments_to_keep(results.stored_segments(), path);
    if plan.is_empty() {
        return Ok(None);
    }
    let transaction = if own_write {
        TransactionId::new()
    } else {
        state.platform.project_lifecycle.authority.begin_save()?
    };
    state.platform.results_save = Some(ResultsSave {
        transaction,
        then,
        step: ResultsSaveStep::Placing(crate::io::result_segments::SegmentPlacement::start(
            plan,
            crate::io::result_segments::place_ways(),
        )),
    });
    Ok(Some(transaction))
}

/// The save whose results have finished being kept, with how that went, once one has. It still
/// holds its transaction, which whoever goes on with it lets go or takes over.
#[cfg(not(target_arch = "wasm32"))]
pub fn take_finished_results_save(
    platform: &mut PlatformState,
) -> Option<(
    ResultsSave,
    Result<(), rspice_results::store_reader::PlaceError>,
)> {
    let outcome = platform.results_save.as_ref()?.placement()?.outcome()?;
    Some((platform.results_save.take()?, outcome))
}

/// Take out of the open project what its tests name and it no longer holds,
/// so nothing dead stands in the way of a save: an analysis its test does
/// not have, and a reference run that is gone or cannot be one. The reader
/// is told what was taken out of which test.
fn drop_dead_references(state: &mut dyn LifecycleSourceMut) {
    let state = &mut state.lifecycle_parts();
    let setup = &state.model.sim_setup;
    let workspace = &mut state.model.workspace.content;
    let mut said = workspace.forget_absent_analyses(setup);
    if workspace
        .simulation_plan_payloads
        .iter()
        .any(|record| record.payload.regression_baseline_run.is_some())
    {
        let refused = workspace.reference_runs_that_cannot_stand(
            &state
                .platform
                .project_lifecycle
                .result_cache
                .headers(&state.model.simulation),
        );
        said.extend(workspace.clear_reference_runs(Some(setup), &refused));
    }
    for changed in said {
        state
            .model
            .record(LogSeverity::Warning, LogSource::Studio, changed);
    }
}

/// The cell views a save writes with a change, or `None` for a project never
/// saved, every view of which is new to its file.
fn changed_cell_views(view: &LifecycleView<'_>) -> Option<Vec<CellViewRef>> {
    view.platform.project_lifecycle.authority.accepted()?;
    Some(
        dirty_documents_fresh(view)
            .into_iter()
            .filter_map(|document| match document {
                ProjectDocumentId::CellView(reference) => Some(reference),
                _ => None,
            })
            .collect(),
    )
}

/// Stamp each view a save writes with a change with the time of the save,
/// which the Library page's inspector states: every view of a writable
/// library on a project's first save, else each changed one. The stamp is
/// no part of any document's content, so it makes nothing dirty.
fn record_saved_view_times(state: &mut dyn LifecycleSourceMut) {
    let saved = changed_cell_views(&state.lifecycle_view());
    let now =
        u64::try_from(rspice_app_state::time_compat::unix_epoch().as_millis()).unwrap_or(u64::MAX);
    let libraries = &mut state.lifecycle_parts().model.library_manager;
    match saved {
        None => libraries.record_writable_views_saved_runtime(now),
        Some(saved) => {
            for reference in saved {
                libraries.record_view_saved_runtime(
                    &reference.library,
                    &reference.cell,
                    &reference.view,
                    now,
                );
            }
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub fn save_project_copy_native(
    state: &mut dyn LifecycleSourceMut,
    path: &Path,
) -> Result<(), ProjectLifecycleError> {
    let state = &mut state.lifecycle_parts();
    require_open_project(state.platform)?;
    require_destination_writable(
        state.model,
        state.platform,
        path,
        DestinationAuthority::UserSelected,
    )?;
    require_file_not_marked_read_only(path)?;
    let destination = NativeCopyDestination::new(
        &persistence::NativeStorage,
        path,
        state.platform.project_lifecycle.canonical_native_path(),
        state
            .platform
            .project_lifecycle
            .unreadable_native_binding
            .as_ref(),
    )?;
    state.platform.project_lifecycle.authority.begin_save()?;
    let result = (|| {
        let mut copy = snapshot(state)?;
        copy.file.workspace.leave_file();
        rebase_copied_library_references(state.model, &mut copy.file, path)?;
        let folders = deck_folders(state.model, path);
        rebase_decks(&mut copy.file.workspace.decks, &folders);
        copy.file
            .workspace
            .project_sources
            .rebase_files(folders.0.as_deref(), folders.1.as_deref());
        crate::io::result_segments::keep_segments_and_write(
            copy.file.simulation_results.stored_segments(),
            path,
            results_not_kept,
            || destination.publish(&persistence::NativeStorage, copy.file),
        )
    })();
    state
        .platform
        .project_lifecycle
        .authority
        .cancel_transaction();
    result
}

#[cfg(target_arch = "wasm32")]
pub struct BrowserPreparedSave {
    pub save: PreparedBrowserSave,
    workspace_session: crate::state::workspace::WorkspaceSession,
    pub suggested_name: String,
    pub handle_id: Option<u64>,
    /// The file the project was saved in or opened from before, by name: the
    /// file the reader picks next names a project that goes by this one's.
    saved_in: Option<String>,
    /// The name the save replaced with its file's, once it has.
    pub named_from: Option<String>,
    /// The project belongs to no published page and to no project of the
    /// cloud once it is saved here.
    leaves_file: bool,
}

/// What a browser save writes.
#[cfg(target_arch = "wasm32")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BrowserSaveKind {
    /// The project, to the file it saves to.
    Save,
    /// The project, to a file the reader picks, which it saves to from then
    /// on: its identity, history and checkpoints go with it.
    SaveAs,
    /// An independent copy: a new project, and the open one is unchanged.
    Copy,
}

#[cfg(target_arch = "wasm32")]
pub fn prepare_browser_save(
    state: &mut dyn LifecycleSourceMut,
    kind: BrowserSaveKind,
    suggested_name: String,
) -> Result<BrowserPreparedSave, ProjectLifecycleError> {
    let project_copy = kind == BrowserSaveKind::Copy;
    let state = &mut state.lifecycle_parts();
    require_open_project(state.platform)?;
    // A project another tab holds is kept by saving it to a file of its own,
    // as a desktop window keeps one it cannot write; safe mode writes nothing.
    let opened_elsewhere = state.model.safe_mode.opened_read_only.is_some()
        && !state.model.safe_mode.safe_mode_read_only();
    if kind == BrowserSaveKind::Save || !opened_elsewhere {
        require_project_writable(state.model)?;
    }
    state
        .platform
        .project_lifecycle
        .authority
        .require_browser_binding_ready()?;
    // A file changed outside RSpice blocks saving over it, not saving the
    // project somewhere else.
    if kind == BrowserSaveKind::Save
        && let Some(conflict) = state.platform.project_lifecycle.browser_conflict.as_ref()
    {
        let _ = conflict.observed_digest;
        return Err(ProjectLifecycleError::BrowserExternalChange);
    }
    let transaction = state.platform.project_lifecycle.authority.begin_save()?;
    let context = browser_operation_context(state.model, state.platform);
    let result = (|| {
        drop_dead_references(state);
        if !project_copy {
            record_saved_view_times(state);
        }
        kept_runs::keep_runs_of_file(state);
        let ProjectSnapshot {
            mut file,
            workspace_session,
        } = snapshot(state)?;
        // The page and the project of the cloud stay with the file they were
        // made for.
        let leaves_file = project_copy
            || (kind == BrowserSaveKind::SaveAs
                && state.platform.project_lifecycle.binding().is_some());
        if leaves_file {
            file.workspace.leave_file();
        }
        let staged =
            StagedBrowserSave::new(transaction, context, file, project_copy, &suggested_name)?;
        let existing_binding = (kind == BrowserSaveKind::Save)
            .then(|| {
                state.platform.project_lifecycle.binding().or(state
                    .platform
                    .project_lifecycle
                    .browser_reconnect_binding
                    .as_ref())
            })
            .flatten();
        let saved_in = state
            .platform
            .project_lifecycle
            .binding()
            .or(state
                .platform
                .project_lifecycle
                .browser_reconnect_binding
                .as_ref())
            .or(state
                .platform
                .project_lifecycle
                .browser_conflict
                .as_ref()
                .map(|conflict| &conflict.binding))
            .map(|binding| match binding {
                PersistenceBinding::Browser { binding, .. } => binding.display_name.clone(),
            })
            .or_else(|| state.platform.browser_project_save_name.clone());
        let handle_id = existing_binding.map(|binding| match binding {
            PersistenceBinding::Browser { handle_id, .. } => *handle_id,
        });
        let binding = existing_binding.map(|binding| match binding {
            PersistenceBinding::Browser { binding, .. } => binding,
        });
        // A project already saved keeps the name it was saved under, which a
        // reload does not carry into the default save name.
        let suggested_name = binding.map_or(suggested_name, |binding| binding.display_name.clone());
        // Save as uses a picker when supported. Copies always download.
        let save = staged.bind(binding, || {
            if kind != BrowserSaveKind::Save || persistence::browser_external_canonical_supported()
            {
                BrowserBindingBackend::ExternalFile
            } else if persistence::browser_opfs_supported() {
                BrowserBindingBackend::Opfs
            } else {
                BrowserBindingBackend::ExternalFile
            }
        })?;
        Ok(BrowserPreparedSave {
            save,
            workspace_session,
            suggested_name,
            handle_id,
            saved_in,
            named_from: None,
            leaves_file: leaves_file && !project_copy,
        })
    })();
    if result.is_err() {
        state
            .platform
            .project_lifecycle
            .authority
            .cancel_transaction();
    }
    result
}

#[cfg(target_arch = "wasm32")]
pub fn browser_file_picker_supported() -> bool {
    persistence::browser_file_picker_supported()
}

#[cfg(target_arch = "wasm32")]
pub fn browser_canonical_save_supported() -> bool {
    // IndexedDB restoration is a durable convenience, not a prerequisite for
    // a verified live-session canonical binding. A storage failure is reported
    // explicitly as session-only after the file bytes themselves are saved.
    persistence::browser_external_canonical_supported() || persistence::browser_opfs_supported()
}

#[cfg(target_arch = "wasm32")]
pub fn browser_open_file_picker_supported() -> bool {
    persistence::browser_open_file_picker_supported()
}

/// Write `bytes` through the browser, to the file `target` holds or one the
/// reader picks.
#[cfg(target_arch = "wasm32")]
pub fn start_browser_write(
    target: BrowserWriteTarget,
    persist_binding: bool,
    suggested_name: &str,
    bytes: Vec<u8>,
    complete: impl FnOnce(persistence::BrowserWriteResult) + 'static,
) -> Result<(), String> {
    if bytes.len() as u64 > crate::io::project_io::BROWSER_FILE_BYTES {
        return Err(crate::io::project_io::BROWSER_FILE_TOO_LARGE.to_owned());
    }
    persistence::start_browser_write(
        target,
        persist_binding,
        suggested_name,
        bytes,
        |bytes, _| Ok(std::mem::take(bytes)),
        |_, result| complete(result),
    )
}

/// Write a project save through the browser. The file the reader picks
/// names a default-named project, or one that goes by the name of the file
/// it was saved in, before its bytes are produced, as a desktop save names
/// it after its path, so the file holds the name it is saved under.
#[cfg(target_arch = "wasm32")]
pub fn start_browser_project_write(
    prepared: BrowserPreparedSave,
    persist_binding: bool,
    complete: impl FnOnce(BrowserPreparedSave, persistence::BrowserWriteResult) + 'static,
) -> Result<(), String> {
    if prepared.save.bytes().len() as u64 > crate::io::project_io::BROWSER_FILE_BYTES {
        return Err(crate::io::project_io::BROWSER_FILE_TOO_LARGE.to_owned());
    }
    let target = BrowserWriteTarget {
        handle_id: prepared.handle_id,
        intent: prepared.save.intent().clone(),
    };
    let name = prepared.suggested_name.clone();
    persistence::start_browser_write(
        target,
        persist_binding,
        &name,
        prepared,
        |prepared, picked| {
            if let Some(file_name) = picked {
                prepared.named_from = prepared
                    .save
                    .name_after_file(prepared.saved_in.as_deref(), file_name)
                    .map_err(|error| error.to_string())?;
            }
            prepared
                .save
                .acknowledge_stored_results(
                    rspice_app_state::state::run_store::browser::keeps_segment,
                )
                .map_err(|error| error.to_string())?;
            Ok(prepared.save.take_bytes())
        },
        complete,
    )
}

#[cfg(target_arch = "wasm32")]
pub use persistence::BrowserWriteResult;

#[cfg(target_arch = "wasm32")]
pub use persistence::{
    ReplacedBrowserProject, browser_keeps_project, keep_new_browser_project,
    replace_browser_project,
};

/// The open project's file has what it had, and was written in the meantime:
/// `binding` names it as it is now.
#[cfg(target_arch = "wasm32")]
pub fn follow_restored_browser_project(platform: &mut PlatformState, binding: PersistenceBinding) {
    let lifecycle = &mut platform.project_lifecycle;
    let is_it = (lifecycle.accepted_binding.as_ref()).is_some_and(|open| {
        open.browser_receipt().binding_id == binding.browser_receipt().binding_id
    });
    if is_it {
        platform.browser_project_binding_receipt = binding.durable_browser_receipt();
        lifecycle.accepted_binding = Some(binding);
    }
}

#[cfg(target_arch = "wasm32")]
pub use persistence::BrowserOpenResult;

#[cfg(target_arch = "wasm32")]
pub fn start_browser_open(
    complete: impl FnOnce(persistence::BrowserOpenResult) + 'static,
) -> Result<(), String> {
    persistence::start_browser_open(complete)
}

#[cfg(target_arch = "wasm32")]
pub use persistence::BrowserReopenResult;

/// Reopen the project the browser keeps under `binding_id`.
#[cfg(target_arch = "wasm32")]
pub fn start_browser_binding_reopen(
    binding_id: uuid::Uuid,
    complete: impl FnOnce(persistence::BrowserReopenResult) + 'static,
) {
    persistence::start_browser_binding_reopen(binding_id, complete);
}

#[cfg(target_arch = "wasm32")]
pub fn start_browser_binding_persist(
    binding: PersistenceBinding,
    complete: impl FnOnce(Result<(), String>) + 'static,
) {
    persistence::start_browser_binding_persist(binding, complete);
}

#[cfg(target_arch = "wasm32")]
pub fn release_browser_handle(handle_id: u64) {
    persistence::release_browser_handle(handle_id);
}

#[cfg(target_arch = "wasm32")]
pub fn release_browser_handle_if_unowned(platform: &PlatformState, handle_id: u64) {
    if !browser_handle_is_current(platform, handle_id) {
        persistence::release_browser_handle(handle_id);
    }
}

#[cfg(target_arch = "wasm32")]
fn clear_browser_handles() {
    persistence::clear_browser_handles();
}

#[cfg(target_arch = "wasm32")]
pub fn complete_browser_save(
    state: &mut dyn LifecycleHost,
    prepared: BrowserPreparedSave,
    handle_id: u64,
    publication: rspice_project::lifecycle::BrowserSavePublication,
) -> Result<(), ProjectLifecycleError> {
    let BrowserPreparedSave {
        save,
        workspace_session,
        named_from,
        leaves_file,
        ..
    } = prepared;
    let completion = {
        let state = &mut state.lifecycle_parts();
        state
            .platform
            .project_lifecycle
            .authority
            .complete_browser_save(
                save,
                &state.model.workspace.content.project.id().to_string(),
                state.platform.browser_project_binding_receipt.as_ref(),
                publication,
                || persistence::release_browser_handle(handle_id),
            )?
    };
    if let Some(completion) = completion {
        // The file the save picked named the project; the open project takes
        // the name the file now holds, as a desktop save's does.
        if let Some(before) = named_from {
            let parts = &mut state.lifecycle_parts();
            let project = &mut parts.model.workspace.content.project;
            if project.name() == before {
                let _ = project.rename(completion.candidate.workspace.project.name().to_owned());
            }
        }
        if leaves_file {
            (state.lifecycle_parts().model.workspace.content).leave_file();
        }
        let candidate = ProjectSnapshot {
            file: completion.candidate,
            workspace_session,
        };
        let binding = PersistenceBinding::Browser {
            handle_id,
            binding: completion.binding,
        };
        // The segments the file's runs read.
        let read: Vec<_> = candidate
            .file
            .simulation_results
            .stored_segments()
            .into_iter()
            .map(|segment| segment.digest)
            .collect();
        let project_id = candidate.file.workspace.project.id().to_string();
        finish_successful_save(state, candidate, binding);
        // The project's results store lets go of what neither this file, nor the version it
        // replaced, nor a checkpoint of the project, nor the page reads. A checkpoint that cannot
        // be read lets nothing go.
        wasm_bindgen_futures::spawn_local(async move {
            let Some(records) = super::durable_records::browser_records() else {
                return;
            };
            match super::project_checkpoint::segments_checkpoints_read(
                &*records.checkpoints,
                &project_id,
            )
            .await
            {
                Ok(checkpoints) => rspice_app_state::state::run_store::browser::saved(
                    read,
                    checkpoints
                        .into_iter()
                        .map(rspice_results::store_reader::SegmentDigest),
                ),
                Err(reason) => log::warn!(
                    "the project's results store keeps every segment, as its checkpoints could \
                     not be read: {reason}"
                ),
            }
        });
        state
            .lifecycle_parts()
            .platform
            .project_lifecycle
            .authority
            .cancel_transaction();
    }
    Ok(())
}

#[cfg(any(test, target_arch = "wasm32"))]
fn finish_successful_save(
    state: &mut dyn LifecycleHost,
    candidate: ProjectSnapshot,
    binding: PersistenceBinding,
) {
    let scope = SaveScope::AllDocuments;
    // The browser has already verified publication of this exact candidate.
    // A newer working draft can be invalid without revoking that publication.
    // Adopt its binding even when comparison fails, so the next save expects
    // the bytes actually on disk and recovery retains the written baseline.
    let post_save_registry = match prepare_post_save_registry(
        state,
        &candidate.file,
        scope,
        SnapshotContent::Current,
    ) {
        Ok(registry) => registry,
        Err(error) => {
            let state = &mut state.lifecycle_parts();
            let registry = state
                .platform
                .project_lifecycle
                .authority
                .unverified_registry();
            state.model.report_warning(
                "Edits not saved",
                format!(
                    "The project was saved, but the current draft could not be compared with it: {error}. Current edits remain unsaved; resolve the draft error before saving or closing."
                ),
            );
            registry
        }
    };
    adopt_successful_save(state, candidate, binding, scope, post_save_registry, false);
}

pub fn prepare_post_save_registry(
    state: &dyn LifecycleSource,
    candidate: &rspice_project::ProjectFile,
    scope: SaveScope,
    content: SnapshotContent,
) -> Result<registry::DocumentRegistry, ProjectLifecycleError> {
    let current = capture_snapshot(state, content)?;
    state
        .lifecycle_view()
        .platform
        .project_lifecycle
        .authority
        .prepare_post_save_registry(current.file, candidate, scope)
}

fn rebase_pending_operation_dirty_state(
    state: &mut LifecycleParts<'_>,
    candidate: &ProjectSnapshot,
) {
    if !state.model.schematic.has_pending_operation()
        && !state
            .model
            .workspace
            .content
            .schematic_buffers
            .values()
            .any(|schematic| schematic.pending_operation_id().is_some())
    {
        return;
    }
    // Compare cancellation baselines through the same complete document
    // projection used by dirty indicators. A delayed save may acknowledge an
    // older baseline, and a newer invalid draft cannot be declared clean.
    let comparison = prepare_post_save_registry(
        state,
        &candidate.file,
        SaveScope::AllDocuments,
        SnapshotContent::Committed,
    );
    let dirty = |key: &str| {
        comparison
            .as_ref()
            .ok()
            .and_then(|registry| {
                registry
                    .records()
                    .iter()
                    .find_map(|record| match &record.id {
                        ProjectDocumentId::CellView(reference) if reference.key() == key => {
                            Some(record.dirty)
                        }
                        _ => None,
                    })
            })
            .unwrap_or(true)
    };
    if state.model.schematic.has_pending_operation() {
        let was_dirty = dirty(
            &state
                .model
                .workspace
                .content
                .active_schematic_reference()
                .key(),
        );
        state.model.schematic.set_pending_was_dirty(was_dirty);
    }
    state
        .model
        .workspace
        .for_each_schematic_editor_mut(|key, schematic| {
            if schematic.has_pending_operation() {
                schematic.set_pending_was_dirty(dirty(key));
            }
        });
}

fn adopt_successful_save(
    host: &mut dyn LifecycleHost,
    candidate: ProjectSnapshot,
    binding: PersistenceBinding,
    scope: SaveScope,
    post_save_registry: registry::DocumentRegistry,
    from_worker: bool,
) {
    let state = &mut host.lifecycle_parts();
    #[cfg(not(target_arch = "wasm32"))]
    if scope == SaveScope::Results {
        adopt_results_save(state, candidate, binding, post_save_registry);
        return;
    }
    let cloud = candidate.file.workspace.cloud;
    // The saved version this save replaces, when it changes it, is kept as a
    // checkpoint. It is read before the save becomes the accepted one; on the
    // desktop whoever published the file has kept it already.
    #[cfg(target_arch = "wasm32")]
    let replaced = {
        let saved_digest = |binding: &PersistenceBinding| binding.browser_receipt().accepted_digest;
        state
            .platform
            .project_lifecycle
            .binding()
            .filter(|previous| saved_digest(previous) != saved_digest(&binding))
            .and_then(|_| state.platform.project_lifecycle.accepted_snapshot().ok())
    };
    rebase_pending_operation_dirty_state(state, &candidate);
    // The save wrote each symbol with its pins named as they are now, so
    // those names are the ones Revert to saved returns to.
    // A delayed write may have saved the old draft while the user renamed
    // a pin or edited project settings. Only adopt its baseline in that case.
    let preserve_edits =
        from_worker && (post_save_registry.any_dirty() || post_save_registry.comparison_failed());
    if !preserve_edits {
        state.model.unsaved_pin_renames.clear();
    }
    // The names the save wrote are the ones Revert to saved gives back.
    state
        .model
        .unsaved_library_operations
        .saved_at(candidate.file.workspace.project.revision());
    #[cfg(not(target_arch = "wasm32"))]
    let native_receipt = binding.native_receipt(&candidate.file.workspace.project.id().to_string());
    #[cfg(target_arch = "wasm32")]
    let browser_receipt = binding.durable_browser_receipt();
    #[cfg(target_arch = "wasm32")]
    release_replaced_browser_bindings(&state.platform.project_lifecycle, Some(&binding));
    #[cfg(not(target_arch = "wasm32"))]
    {
        if !preserve_edits {
            state.model.workspace.content.project = candidate.file.workspace.project.clone();
        } else {
            // The edits made while the file was written keep the live
            // descriptor; only the path the save established is taken.
            state.model.workspace.content.project.path =
                candidate.file.workspace.project.path.clone();
        }
    }
    state
        .platform
        .project_lifecycle
        .accept_project(candidate, Some(binding.clone()));
    state.platform.storage_kept.want();
    let lifecycle = &mut state.platform.project_lifecycle;
    let finished = FinishedSave {
        binding,
        cloud,
        design: lifecycle.saved_design(),
        is_new: true,
    };
    lifecycle.finished_saves.push(finished);
    kept_runs::settle_deletions(state);
    #[cfg(not(target_arch = "wasm32"))]
    {
        results_writes::settle_after_save(state);
        state.platform.native_project_binding_receipt = Some(native_receipt);
        state.platform.browser_project_binding_receipt = None;
        open_access::follow_save(state);
    }
    #[cfg(target_arch = "wasm32")]
    {
        state.platform.native_project_binding_receipt = None;
        state.platform.browser_project_binding_receipt = browser_receipt;
        state.platform.project_lifecycle.browser_reconnect_binding = None;
        state.platform.project_lifecycle.browser_conflict = None;
    }
    #[cfg(not(target_arch = "wasm32"))]
    if !preserve_edits {
        state.model.workspace.mark_all_clean();
        state.model.schematic.session.is_dirty = false;
        state.model.library_manager.mark_all_views_clean_runtime();
    }
    #[cfg(target_arch = "wasm32")]
    let _ = scope;
    // Native publication requires a fully built comparison. A browser write
    // may finish while the newer draft is invalid; its registry then marks
    // comparisons unverified. Neither case can erase pending authored edits.
    state
        .platform
        .project_lifecycle
        .authority
        .adopt_registry(post_save_registry);
    apply_registry_dirty_flags(state);
    #[cfg(target_arch = "wasm32")]
    project_checkpoint::start_after_save(state.model, replaced.as_ref());
    report_design_checks_after_save(host);
}

/// Adopt the results' own write: the file holds the accepted project with the
/// working result history, and nothing the reader saves moved. No checkpoint
/// keeps the version it replaced, which differs from it only in its results,
/// and no design check runs.
#[cfg(not(target_arch = "wasm32"))]
fn adopt_results_save(
    state: &mut LifecycleParts<'_>,
    candidate: ProjectSnapshot,
    binding: PersistenceBinding,
    post_save_registry: registry::DocumentRegistry,
) {
    let receipt = binding.native_receipt(&candidate.file.workspace.project.id().to_string());
    state
        .platform
        .project_lifecycle
        .accept_results(candidate, binding);
    kept_runs::settle_deletions(state);
    results_writes::settle_after_save(state);
    state.platform.native_project_binding_receipt = Some(receipt);
    state.platform.browser_project_binding_receipt = None;
    state
        .platform
        .project_lifecycle
        .authority
        .adopt_registry(post_save_registry);
    apply_registry_dirty_flags(state);
}

/// Report what the design checks find, when a completed save was asked to run
/// them.
///
/// The order is the contract. Publication has already happened above, so a
/// finding raised here cannot refuse the save: a check is advice about the
/// drawing, and advice that could veto a save the author explicitly asked for
/// would be a gate wearing a preference's clothes.
///
/// The findings themselves are canonical records, published by the checks
/// this runs: the Problems page lists them, and the canvas badges, the check
/// pill and the finding tour read them. The Console gets one line, because a
/// check having run is a session event. It does not copy a finding as well —
/// a finding restated in the log stands on the page a second time.
fn report_design_checks_after_save(state: &mut dyn LifecycleHost) {
    if !state
        .lifecycle_view()
        .model
        .preferences
        .toggle(rspice_app_state::workbench::preferences::TogglePreference::RunDesignChecksOnSave)
    {
        return;
    }
    let result = match state.run_active_design_checks() {
        Ok(result) => result,
        Err(error) => {
            state.lifecycle_parts().model.record(
                LogSeverity::Warning,
                LogSource::Studio,
                format!("Design checks on save could not run: {error}"),
            );
            return;
        }
    };
    // The rule Check Design states its outcome by, so a check reads the same
    // whether the reader ran it or a save did.
    state
        .lifecycle_parts()
        .model
        .record_check_outcome("Design checks on save", &result);
}

#[cfg(target_arch = "wasm32")]
pub fn record_browser_save_conflict(
    model: &Model,
    platform: &mut PlatformState,
    prepared: &BrowserPreparedSave,
    observed_digest: ContentDigest,
) {
    if !browser_operation_context_is_current(model, platform, prepared.save.context()) {
        return;
    }
    let binding = platform
        .project_lifecycle
        .binding()
        .cloned()
        .or_else(|| platform.project_lifecycle.browser_reconnect_binding.clone());
    if let Some(binding) = binding {
        platform.project_lifecycle.browser_conflict = Some(BrowserConflict {
            binding,
            observed_digest,
        });
    }
}

#[cfg(target_arch = "wasm32")]
pub fn complete_browser_binding_promotion(
    model: &Model,
    platform: &mut PlatformState,
    context: &BrowserOperationContext,
    handle_id: u64,
    result: &Result<(), String>,
) -> bool {
    if !browser_operation_context_is_current(model, platform, context) {
        if !browser_handle_is_current(platform, handle_id) {
            persistence::release_browser_handle(handle_id);
        }
        return false;
    }
    platform
        .project_lifecycle
        .authority
        .finish_browser_promotion();
    if result.is_ok()
        && let Some(PersistenceBinding::Browser { binding, .. }) =
            platform.project_lifecycle.accepted_binding.as_mut()
    {
        binding.persisted_generation = Some(binding.receipt.accepted_generation);
    }
    platform.browser_project_binding_receipt = platform
        .project_lifecycle
        .binding()
        .and_then(PersistenceBinding::durable_browser_receipt);
    true
}

#[cfg(target_arch = "wasm32")]
fn browser_handle_is_current(platform: &PlatformState, handle_id: u64) -> bool {
    let lifecycle = &platform.project_lifecycle;
    lifecycle
        .binding()
        .and_then(|binding| browser_binding_handle_id(Some(binding)))
        .into_iter()
        .chain(browser_binding_handle_id(
            lifecycle.browser_reconnect_binding.as_ref(),
        ))
        .chain(
            lifecycle
                .browser_conflict
                .as_ref()
                .and_then(|conflict| browser_binding_handle_id(Some(&conflict.binding))),
        )
        .any(|current| current == handle_id)
}

#[cfg(target_arch = "wasm32")]
pub fn begin_browser_binding_promotion(
    model: &Model,
    platform: &mut PlatformState,
) -> BrowserOperationContext {
    platform
        .project_lifecycle
        .authority
        .begin_browser_promotion();
    browser_operation_context(model, platform)
}

pub fn prepare_revert_active_document(
    state: &dyn LifecycleSource,
) -> Result<RevertReviewToken, ProjectLifecycleError> {
    let state = &state.lifecycle_view();
    require_open_project(state.platform)?;
    let id = active_document(state);
    if state.model.simulation.execution.has_active_execution()
        && matches!(
            id,
            ProjectDocumentId::SimulationPlan | ProjectDocumentId::ModelCatalog
        )
    {
        return Err(ProjectLifecycleError::ActiveRun);
    }
    state
        .platform
        .project_lifecycle
        .authority
        .prepare_revert(id)
}

/// Check a confirmed revert review against the project as it stands: the
/// review must name the active document, and still be the review the project
/// would give now.
pub fn validate_revert_review(
    state: &dyn LifecycleSource,
    token: &RevertReviewToken,
) -> Result<(), ProjectLifecycleError> {
    let view = &state.lifecycle_view();
    require_open_project(view.platform)?;
    view.platform
        .project_lifecycle
        .authority
        .validate_revert(token, &active_document(view))?;
    let current = prepare_revert_active_document(state)?;
    if current != *token {
        return Err(ProjectLifecycleError::RevertReviewStale);
    }
    Ok(())
}

/// What reverting one document leaves to the features above the lifecycle,
/// to be done before the reverted project is checked and committed.
pub enum RevertFollowUp {
    /// Nothing above the model holds the reverted document.
    None,
    /// The accepted project's libraries and cells replace the open ones;
    /// [`replace_project_structure`] and [`restore_structure_sources`] do the
    /// model's part around the views it prunes.
    ProjectStructure(Box<ProjectSnapshot>),
    /// One cell view goes back to the accepted one; [`revert_cell_view`] does
    /// the model's part.
    CellView(Box<ProjectSnapshot>, CellViewRef),
    /// The stimulus library is the accepted one.
    StimulusLibrary,
    /// The netlist source is the accepted one; [`finish_netlist_source_revert`]
    /// does the rest of the model's part after the features reset.
    NetlistSource,
}

/// Put the model's part of one document back to the accepted project.
pub fn revert_document_model(
    state: &mut LifecycleParts<'_>,
    id: ProjectDocumentId,
) -> Result<RevertFollowUp, ProjectLifecycleError> {
    let baseline = state.platform.project_lifecycle.accepted_snapshot()?;

    let follow_up = match id {
        ProjectDocumentId::ProjectConfiguration => {
            state
                .model
                .workspace
                .content
                .restore_configuration_from(baseline.file.workspace.clone())
                .map_err(|error| ProjectLifecycleError::InvalidState(error.to_string()))?;
            RevertFollowUp::ProjectStructure(Box::new(baseline))
        }
        ProjectDocumentId::CellView(reference) => {
            RevertFollowUp::CellView(Box::new(baseline), reference)
        }
        ProjectDocumentId::SimulationPlan => {
            let context = baseline.file.execution_context.ok_or_else(|| {
                ProjectLifecycleError::InvalidState(
                    "accepted project has no simulation plan".to_owned(),
                )
            })?;
            state.model.sim_setup = SimSetupState {
                setup: context.simulation_plan,
                session: Default::default(),
            };
            state.model.sim_setup.prepare_after_restore();
            state.model.workspace.content.simulation_plan_payloads =
                baseline.file.workspace.simulation_plan_payloads;
            if let Some(plan_id) = state
                .model
                .sim_setup
                .analysis_plan
                .as_ref()
                .map(rspice_app_state::simulation::plan::SimulationPlan::id)
            {
                state
                    .model
                    .workspace
                    .content
                    .sync_legacy_specs_projection(plan_id);
            }
            RevertFollowUp::None
        }
        ProjectDocumentId::ModelCatalog => {
            let context = baseline.file.execution_context.ok_or_else(|| {
                ProjectLifecycleError::InvalidState(
                    "accepted project has no model catalog".to_owned(),
                )
            })?;
            let (_, manager, warnings) = crate::io::restore_execution_context(context)
                .map_err(ProjectLifecycleError::InvalidState)?;
            state.model.model_library_manager = manager;
            for warning in warnings {
                state
                    .model
                    .record(LogSeverity::Warning, LogSource::Studio, warning);
            }
            RevertFollowUp::None
        }
        // The runs and the plots that view them are no document the reader
        // takes back: a run is kept as it ran.
        ProjectDocumentId::ResultHistory => {
            return Err(ProjectLifecycleError::InvalidState(
                "the result history is not reverted: runs are kept as they ran".to_owned(),
            ));
        }
        ProjectDocumentId::StimulusLibrary => {
            state.model.workspace.content.stimulus_library =
                baseline.file.workspace.stimulus_library;
            RevertFollowUp::StimulusLibrary
        }
        ProjectDocumentId::NetlistSource => {
            state.model.workspace.content.decks = baseline.file.workspace.decks;
            state
                .model
                .workspace
                .content
                .project_sources
                .synchronize_project_wide_bundles_from(&baseline.file.workspace.project_sources)
                .map_err(|error| ProjectLifecycleError::InvalidState(error.to_string()))?;
            state.model.workspace.content.decks_dirty = false;
            state.model.workspace.content.project_sources_dirty = false;
            RevertFollowUp::NetlistSource
        }
    };
    Ok(follow_up)
}

/// The model's part of a netlist-source revert that follows the features'
/// reset: the editor holds no deck text, no run is pending on the old one,
/// and execution sees a new design.
pub fn finish_netlist_source_revert(model: &mut Model) {
    model.simulation.source.netlist_content.set(String::new());
    model.simulation.execution.trigger_simulation = false;
    retire_prepared_runs(model);
}

/// The design a run may have been prepared from is no longer the project's:
/// a run or a check prepared from it is dropped, and the netlist is made
/// again. The runs kept in the history stay.
fn retire_prepared_runs(model: &mut Model) {
    model.design_execution_epoch = model.design_execution_epoch.wrapping_add(1);
    model.netlist_artifacts.current_generation_input_digest = None;
}

/// The project documents with unsaved changes, in registry order.
///
/// A project with no accepted baseline, or one whose comparison fails, has
/// nothing to diff against: its configuration stands for the whole unsaved
/// project, as one document.
///
/// As held for the working state: for what is drawn. A decision reads
/// [`dirty_documents_fresh`].
pub fn dirty_documents(state: &dyn LifecycleSource) -> Vec<ProjectDocumentId> {
    let view = state.lifecycle_view();
    dirty_answer::read(&view, |comparison| unsaved_documents(&view, comparison))
}

/// The documents `comparison` found changed, and last the result history when
/// its own write could not put it in the file.
fn unsaved_documents(
    view: &LifecycleView<'_>,
    comparison: &DirtyComparison,
) -> Vec<ProjectDocumentId> {
    if view.model.safe_mode.hosts_project() && !view.model.live.unsent {
        return Vec::new();
    }
    let mut documents = comparison.dirty_documents();
    if results_held_back(view, comparison) {
        documents.push(ProjectDocumentId::ResultHistory);
    }
    documents
}

/// [`dirty_documents`] from the working project as captured now.
pub fn dirty_documents_fresh(state: &dyn LifecycleSource) -> Vec<ProjectDocumentId> {
    let view = state.lifecycle_view();
    dirty_answer::fresh(&view, |comparison| unsaved_documents(&view, comparison))
}

pub fn dirty_document_count(state: &dyn LifecycleSource) -> usize {
    dirty_documents(state).len()
}

pub fn can_close_active_document(state: &dyn LifecycleSource) -> bool {
    let state = state.lifecycle_view();
    state.platform.project_lifecycle.is_open()
        && state.workspace == rspice_app_state::workbench::workspace::Workspace::Design
        && state.model.workspace.content.open_views.len() > 1
}

pub fn begin_project_replacement(
    state: &mut dyn LifecycleHost,
) -> Result<TransactionId, ProjectLifecycleError> {
    {
        let state = state.lifecycle_view();
        if state.model.simulation.execution.has_active_execution() {
            return Err(ProjectLifecycleError::ActiveRun);
        }
        state
            .platform
            .project_lifecycle
            .authority
            .ensure_replacement_available()?;
    }
    // The project's latest runs are in its file before another takes its
    // place; the write leaves the working project as it was. Runs that could
    // not be written keep the project open.
    #[cfg(not(target_arch = "wasm32"))]
    keep_results_before_leaving(state)?;
    let state = &mut state.lifecycle_parts();
    let content =
        registry::content_digest(&capture_snapshot(state, SnapshotContent::Current)?.file)
            .map_err(ProjectLifecycleError::InvalidState)?;
    state
        .platform
        .project_lifecycle
        .authority
        .begin_replacement(content)
}

pub fn cancel_transaction(platform: &mut PlatformState) {
    platform.project_lifecycle.authority.cancel_transaction();
}

pub fn cancel_transaction_if(platform: &mut PlatformState, id: TransactionId) -> bool {
    platform
        .project_lifecycle
        .authority
        .cancel_transaction_if(id)
}

pub fn validate_project_replacement(
    state: &dyn LifecycleSource,
    id: TransactionId,
) -> Result<(), ProjectLifecycleError> {
    let state = &state.lifecycle_view();
    if state.model.simulation.execution.has_active_execution() {
        return Err(ProjectLifecycleError::ActiveRun);
    }
    state
        .platform
        .project_lifecycle
        .authority
        .validate_replacement(id, || {
            registry::content_digest(&capture_snapshot(state, SnapshotContent::Current)?.file)
                .map_err(ProjectLifecycleError::InvalidState)
        })
}

pub fn require_open_project(platform: &PlatformState) -> Result<(), ProjectLifecycleError> {
    platform.project_lifecycle.authority.require_open_project()
}

fn require_project_writable(model: &Model) -> Result<(), ProjectLifecycleError> {
    match model.safe_mode.read_only_reason() {
        Some(reason) => Err(ProjectLifecycleError::ReadOnly(reason)),
        None => Ok(()),
    }
}

/// A save to a file the reader picked may leave a project opened read-only
/// for a place this window can write: that is how a project on a read-only
/// share, or one another window holds, is kept. Safe mode writes nothing,
/// and the open file itself stays as read-only as it was opened.
#[cfg(not(target_arch = "wasm32"))]
fn require_destination_writable(
    model: &Model,
    platform: &PlatformState,
    path: &Path,
    authority: DestinationAuthority,
) -> Result<(), ProjectLifecycleError> {
    let opened_read_only_elsewhere = model.safe_mode.opened_read_only.is_some()
        && !(model.safe_mode.active && model.safe_mode.applied.open_project_read_only);
    if authority == DestinationAuthority::UserSelected && opened_read_only_elsewhere {
        let canonical = platform.project_lifecycle.canonical_native_path();
        let same_file = canonical.is_some_and(|canonical| {
            persistence::normalize_native_path(path).is_ok_and(|picked| picked == canonical)
        });
        if !same_file {
            return Ok(());
        }
    }
    require_project_writable(model)
}

/// A save to the open project's own file finds the file where this window holds it. One
/// renamed, moved or deleted outside RSpice is refused before anything is written: not the
/// file at its old name, not the results beside it, not a folder made again for it. The work
/// stays in the session, for Save As to keep.
#[cfg(not(target_arch = "wasm32"))]
fn require_file_in_place(
    path: &Path,
    authority: DestinationAuthority,
) -> Result<(), ProjectLifecycleError> {
    if authority != DestinationAuthority::Canonical {
        return Ok(());
    }
    match std::fs::symlink_metadata(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            Err(ProjectLifecycleError::FileGone(path.to_path_buf()))
        }
        _ => Ok(()),
    }
}

/// A save never writes over a file marked read-only: one the project was opened from is opened
/// read-only, and this refuses one marked so since, or one a Save As picked.
#[cfg(not(target_arch = "wasm32"))]
fn require_file_not_marked_read_only(path: &Path) -> Result<(), ProjectLifecycleError> {
    match std::fs::metadata(path) {
        Ok(metadata) if metadata.is_file() && metadata.permissions().readonly() => {
            Err(ProjectLifecycleError::FileReadOnly(path.to_path_buf()))
        }
        _ => Ok(()),
    }
}

/// How the model's part of a cell-view revert left the view.
pub enum CellViewRevert {
    /// The accepted project has no such view, so it was removed; the
    /// workspace still names it until it is pruned.
    Removed {
        /// The view's sources changed, so their compiled form is stale.
        source_changed: bool,
    },
    /// The accepted view is back in the library; its sources follow once the
    /// active schematic is restored, by [`revert_cell_view_sources`].
    Restored {
        /// The reverted view is the active one.
        active: bool,
    },
}

/// Put one cell view's design back to the accepted project.
pub fn revert_cell_view(
    model: &mut Model,
    baseline: &ProjectSnapshot,
    reference: &CellViewRef,
) -> Result<CellViewRevert, ProjectLifecycleError> {
    let baseline_view = baseline
        .file
        .libraries
        .get_library(&reference.library)
        .and_then(|library| library.get_cell(&reference.cell))
        .and_then(|cell| cell.get_view(&reference.view))
        .cloned();
    let Some(baseline_view) = baseline_view else {
        let removed = model
            .library_manager
            .edit_library(&reference.library)
            .and_then(|mut library| library.remove_view(&reference.cell, &reference.view))
            .unwrap_or(false);
        if !removed {
            return Err(ProjectLifecycleError::NoAcceptedBaseline);
        }
        retire_prepared_runs(model);
        let source_changed = revert_cell_view_sources(model, baseline, reference)?;
        return Ok(CellViewRevert::Removed { source_changed });
    };
    model
        .library_manager
        .edit_library(&reference.library)
        .and_then(|mut library| library.add_view(&reference.cell, baseline_view))
        .ok_or_else(|| {
            ProjectLifecycleError::InvalidState("active cell no longer exists".to_owned())
        })?;
    let key = reference.key();
    match baseline.clone_schematic_editor(&key) {
        Some(buffer) => {
            model.workspace.insert_schematic_editor(key, buffer);
        }
        None => {
            model.workspace.remove_schematic_editor(&key);
        }
    }
    model
        .workspace
        .content
        .restore_sheets_from(reference, &baseline.file.workspace)
        .map_err(|error| ProjectLifecycleError::InvalidState(error.to_string()))?;
    Ok(CellViewRevert::Restored {
        active: reference == &model.workspace.content.active_view,
    })
}

/// Put one cell view's source bundle back to the accepted project, and say
/// whether that changed it.
pub fn revert_cell_view_sources(
    model: &mut Model,
    baseline: &ProjectSnapshot,
    reference: &CellViewRef,
) -> Result<bool, ProjectLifecycleError> {
    model
        .workspace
        .content
        .project_sources
        .synchronize_cell_view_bundle_from(reference, &baseline.file.workspace.project_sources)
        .map_err(|error| ProjectLifecycleError::InvalidState(error.to_string()))
}

/// The views of the cells a structure revert took out and brought back.
pub struct ReplacedStructure {
    /// Views of the cells only the open project had. The workspace still
    /// names them until they are pruned.
    pub removed: Vec<CellViewRef>,
    /// Views of the cells only the accepted project had. Their sources
    /// follow once the removed views are pruned, by
    /// [`restore_structure_sources`].
    pub restored: Vec<CellViewRef>,
}

/// Put the accepted project's libraries and cells in place of the open ones.
///
/// A cell both hold keeps its documents as they are open. One only the
/// accepted project holds comes back with its views, drawings and sheets, and
/// the drawings placing it read it again. One only the open project holds
/// goes with its sheets.
pub fn replace_project_structure(
    model: &mut Model,
    baseline: &ProjectSnapshot,
) -> Result<ReplacedStructure, ProjectLifecycleError> {
    let accepted = &baseline.file.libraries;
    let removed = views_of_cells_not_in(&model.library_manager, accepted);
    let restored = views_of_cells_not_in(accepted, &model.library_manager);
    model.library_manager = accepted.with_document_content_from(&model.library_manager);
    retire_prepared_runs(model);
    for reference in &removed {
        model
            .workspace
            .content
            .design_management
            .remove_sheet_catalog_for_view(&reference.key())
            .map_err(|error| ProjectLifecycleError::InvalidState(error.to_string()))?;
    }
    for reference in &restored {
        revert_cell_view(model, baseline, reference)?;
    }
    let mut cells = restored
        .iter()
        .map(|reference| (reference.library.clone(), reference.cell.clone()))
        .collect::<Vec<_>>();
    cells.sort();
    cells.dedup();
    model.restore_placements_from(&baseline.file.workspace, &cells);
    Ok(ReplacedStructure { removed, restored })
}

/// Drop the sources of views the project no longer holds, bring back those of
/// the `restored` ones and those only renamed since, and return every source
/// that went or came back.
pub fn restore_structure_sources(
    model: &mut Model,
    baseline: &ProjectSnapshot,
    restored: &[CellViewRef],
) -> Result<Vec<crate::state::ProjectSourceId>, ProjectLifecycleError> {
    let retained = library_view_references(&model.library_manager);
    let mut changed = model
        .workspace
        .content
        .project_sources
        .retain_cell_view_bundles_for(retained);
    for reference in restored {
        if revert_cell_view_sources(model, baseline, reference)? {
            let owner = crate::state::ProjectSourceOwner::cell_view(reference.clone());
            changed.extend(
                model
                    .workspace
                    .content
                    .project_sources
                    .bundle_for_owner(&owner)
                    .map(crate::state::ProjectSourceBundle::id),
            );
        }
    }
    changed.extend(
        model
            .workspace
            .content
            .project_sources
            .restore_unedited_from(&baseline.file.workspace.project_sources)
            .map_err(|error| ProjectLifecycleError::InvalidState(error.to_string()))?,
    );
    Ok(changed)
}

/// Every view `libraries` holds in a cell that `other` does not hold.
fn views_of_cells_not_in(
    libraries: &crate::state::LibraryManager,
    other: &crate::state::LibraryManager,
) -> Vec<CellViewRef> {
    library_view_references(libraries)
        .into_iter()
        .filter(|reference| {
            other
                .get_library(&reference.library)
                .is_none_or(|library| library.get_cell(&reference.cell).is_none())
        })
        .collect()
}

fn library_view_references(libraries: &crate::state::LibraryManager) -> Vec<CellViewRef> {
    libraries
        .libraries_by_key()
        .flat_map(|(library_key, library)| {
            library.cells.iter().flat_map(move |(cell_key, cell)| {
                cell.views
                    .keys()
                    .map(move |view_key| CellViewRef::new(library_key, cell_key, view_key))
            })
        })
        .collect()
}

/// Test setters for whether a project is open, for every test in the crate.
/// They move the lifecycle's authority exactly as a test needs it, with no
/// baseline or binding, and publish the answer the way every transition does.
#[cfg(any(test, feature = "test-support"))]
pub fn open_project_session_for_test(state: &mut dyn LifecycleSourceMut) {
    let parts = state.lifecycle_parts();
    parts.platform.project_lifecycle.authority.open_session();
    parts
        .platform
        .project_lifecycle
        .publish_open(&mut parts.model.project_open);
}

#[cfg(any(test, feature = "test-support"))]
pub fn close_project_session_for_test(state: &mut dyn LifecycleSourceMut) {
    let parts = state.lifecycle_parts();
    parts.platform.project_lifecycle.authority.close_project();
    parts
        .platform
        .project_lifecycle
        .publish_open(&mut parts.model.project_open);
}

#[cfg(test)]
pub(crate) mod test_host;
#[cfg(test)]
mod tests;
