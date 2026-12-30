//! The application half of the platform services.
//!
//! The services read and write the shared model and their own state. What a
//! service reads of a feature, and what a project change resets in one, is
//! supplied here by the state that holds them all, in the order the service
//! did it when it held them itself.

use rspice_design::drc::DrcResult;

use crate::workbench::app_state::AppState;
use crate::workbench::app_state::session::serialization::{
    PartOfSession, SessionPart, WithoutRuns,
};
use rspice_app_design::workbench::app::actions::workspace::symbol_document::revert_active_symbol_with;
#[cfg(not(target_arch = "wasm32"))]
use rspice_app_project::workbench::workflows::file_workflow;
#[cfg(not(target_arch = "wasm32"))]
use rspice_app_services::io::FileWorkflowIo;
use rspice_app_services::io::ProjectSnapshot;
use rspice_app_services::workbench::app_state::session::autosave;
#[cfg(not(target_arch = "wasm32"))]
use rspice_app_services::workbench::app_state::session::autosave::AutosaveRestore;
use rspice_app_services::workbench::lifecycle::project_lifecycle::{
    self, CellViewRevert, LifecycleHost, LifecycleParts, LifecycleSource, LifecycleSourceMut,
    LifecycleView, PersistenceBinding, ProjectDocumentId, ProjectLifecycleError, RevertFollowUp,
    RevertReviewToken,
};
use rspice_app_services::workbench::lifecycle::recovery::{self, RecoveryCandidate};
use rspice_app_state::diagnostics::{LogSeverity, LogSource};
use rspice_app_state::state::{CellViewRef, ViewType};
use rspice_app_state::workbench::app_state::model::WorkspacePruned;

impl LifecycleSource for AppState {
    fn lifecycle_view(&self) -> LifecycleView<'_> {
        LifecycleView {
            model: &self.model,
            platform: &self.platform,
            workspace: self.workbench.workspace,
            presentation: &*self.results.results,
        }
    }
}

impl LifecycleSourceMut for AppState {
    fn lifecycle_parts(&mut self) -> LifecycleParts<'_> {
        LifecycleParts {
            model: &mut self.model,
            platform: &mut self.platform,
            workspace: self.workbench.workspace,
            presentation: &*self.results.results,
        }
    }
}

impl LifecycleHost for AppState {
    fn run_active_design_checks(&mut self) -> Result<DrcResult, String> {
        Self::run_active_design_checks(self)
    }
}

/// Carry out what a catalog change left outside the model, in the order
/// of [`WorkspacePruned`]'s fields: the drawing sync's prompt, the
/// editor's reload of the schematic now in front, and the Verilog-A compile
/// evidence that names a source whose owner moved.
pub(crate) fn apply_workspace_pruned(state: &mut AppState, pruned: WorkspacePruned) {
    let WorkspacePruned {
        prompt,
        restore_active_schematic,
        void_veriloga_evidence: voided,
    } = pruned;
    if let Some(prompt) = prompt {
        state.prompt(prompt);
    }
    if restore_active_schematic {
        state.restore_active_schematic_from_workspace();
    }
    void_veriloga_evidence(state, &voided);
}

/// Forget the Verilog-A compiles of `sources`, running, waiting or kept:
/// their sources were deleted or moved to another owner.
pub(crate) fn void_veriloga_evidence(
    state: &mut AppState,
    sources: &[rspice_app_state::state::ProjectSourceId],
) {
    if !sources.is_empty() {
        state.code.source_editing.veriloga.compiles.forget(sources);
    }
}

/// Test setters for whether a project is open, for every test in the crate.
#[cfg(test)]
impl AppState {
    pub(crate) fn open_project_session(&mut self) {
        project_lifecycle::open_project_session_for_test(self);
    }

    pub(crate) fn close_project_session(&mut self) {
        project_lifecycle::close_project_session_for_test(self);
    }
}

/// Restore the session's project. A session saved with no project open
/// restores onto the no-project landing: its workspace is the placeholder
/// Close Project left behind, and it is never bound or opened.
///
/// The session keeps no unsaved project work: it is written when the
/// application closes, after the reader saved or gave up that work. A
/// project it left with changes its file does not hold opens as saved, and
/// the autosave another session left newer than the file is looked for and
/// offered once.
pub(crate) fn initialize_from_session(state: &mut AppState) {
    if !state.platform.project_lifecycle.is_open() {
        state
            .workbench
            .activate(rspice_app_state::workbench::workspace::Workspace::Project);
        return;
    }
    if let Some((project, binding)) = project_lifecycle::bind_restored_project(state) {
        #[cfg(not(target_arch = "wasm32"))]
        state.open_changed_session_project(project, binding);
        #[cfg(target_arch = "wasm32")]
        let _ = (project, binding);
        return;
    }
    // The browser has no exit to ask about unsaved work at: its session keeps
    // that work, and the autosave the last session left is looked for once
    // the project is bound again (in the browser, when its binding restore
    // lands).
    if rspice_app_services::workbench::lifecycle::durable_records::browser_records().is_some() {
        #[cfg(not(target_arch = "wasm32"))]
        if state.platform.project_lifecycle.binding().is_some() {
            autosave::start_restart_search(&mut state.lifecycle_parts());
        }
        return;
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        // The session keeps no unsaved project work: a closed window left it
        // in an autosave, which the open offers back, and File > Exit saved
        // it or gave it up.
        let saved = project_lifecycle::canonical_native_path(&state.platform);
        match saved {
            Some(path) if project_lifecycle::has_unsaved_changes(state) => {
                state.load_project_from_path(&path);
            }
            _ => autosave::start_recovered_work_search(&state.model, &mut state.platform, None),
        }
    }
}

/// What the Project workspace shows of the project going away: the
/// feature's selections, and its navigator's filter, which names that
/// project's libraries, configurations and checkpoints. Design's search box
/// is Find's text, and its hits, ticks and current hit were that project's.
/// The Stimulus Library's filter named that project's stimuli. Text left in a
/// field of Simulate or Verify was typed for that project's tests.
fn forget_project_presentation(state: &mut AppState) {
    use rspice_app_state::workbench::workspace::Workspace;

    // The project going away had its unsaved work saved or given up.
    autosave::project_left(&mut state.platform);
    state.project.on_project_changed();
    state.simulate.on_project_changed();
    if let Some(left_out) = state.shell.left_out.take()
        && let Some(said) = &state.workbench.prompt
        && said.text.contains(&left_out)
    {
        state.workbench.prompt = None;
    }
    for workspace in [Workspace::Project, Workspace::Design, Workspace::Stimulus] {
        state
            .workbench
            .navigator_trees
            .filter_mut(workspace)
            .clear();
    }
    state.design.find_replace.forget_hits();
    state.design.navigator.forget_project();
}

/// Accept a loaded project as the open one, after resetting what the
/// features kept of the project it replaces.
pub(crate) fn accept_loaded_project(
    state: &mut AppState,
    baseline: ProjectSnapshot,
    binding: Option<PersistenceBinding>,
) {
    state.models.on_project_changed();
    state.design.on_project_changed();
    state.model.clear_project_design_history();
    forget_project_presentation(state);
    project_lifecycle::accept_loaded_project(state, baseline, binding);
    // An autosave another session left of the project just opened.
    autosave::start_recovered_work_search(&state.model, &mut state.platform, None);
}

/// Start a new, unsaved project, after resetting what the features kept of
/// the project it replaces.
pub(crate) fn reset_for_new_project(state: &mut AppState) {
    state.models.on_project_changed();
    state.design.on_project_changed();
    state.model.clear_project_design_history();
    forget_project_presentation(state);
    project_lifecycle::reset_for_new_project(state);
}

/// Take the project another window, or another tab of this browser, holds
/// for writing all the same.
pub(crate) fn open_anyway(state: &mut AppState) -> bool {
    let opened = project_lifecycle::open_anyway(state);
    if opened {
        // A project open read-only is not looked at for recovered work.
        autosave::start_recovered_work_search(&state.model, &mut state.platform, None);
    }
    opened
}

/// Close the open project, after resetting what the features kept of it.
pub(crate) fn mark_project_closed(state: &mut AppState) {
    state.models.on_project_changed();
    state.design.on_project_changed();
    state.model.clear_project_design_history();
    forget_project_presentation(state);
    project_lifecycle::mark_project_closed(state);
}

/// Close the active cell view's presentation, leaving its design in the
/// project.
pub(crate) fn close_active_document(state: &mut AppState) -> Result<(), ProjectLifecycleError> {
    project_lifecycle::require_open_project(&state.platform)?;
    if !project_lifecycle::can_close_active_document(state) {
        return Err(ProjectLifecycleError::LastPresentedDocument);
    }
    // Capture the live editor before removing only its presentation record.
    state.cancel_schematic_drag();
    state.sync_active_schematic_to_workspace();
    let closing = state.model.workspace.content.active_view.clone();
    state.model.workspace.content.close_view(&closing);
    state.restore_active_schematic_from_workspace();
    project_lifecycle::refresh_registry(state)
}

/// Revert the active document to the accepted project, as the confirmed
/// review describes it.
pub(crate) fn confirm_revert_active_document(
    state: &mut AppState,
    token: &RevertReviewToken,
) -> Result<(), ProjectLifecycleError> {
    project_lifecycle::validate_revert_review(state, token)?;
    revert_document(state, token.document().clone())
}

pub(crate) fn revert_document(
    state: &mut AppState,
    id: ProjectDocumentId,
) -> Result<(), ProjectLifecycleError> {
    // Revert can cross document boundaries (for example configuration roots,
    // cell catalogs, source ownership, and editor focus). Build and validate
    // the complete result away from live state so a failed registry rebuild
    // can never leave a partially reverted project behind.
    let mut candidate = state.clone();
    revert_document_in_place(&mut candidate, id)?;
    project_lifecycle::refresh_registry(&mut candidate)?;
    state.commit_candidate(candidate);
    Ok(())
}

fn revert_document_in_place(
    state: &mut AppState,
    id: ProjectDocumentId,
) -> Result<(), ProjectLifecycleError> {
    // Where the open stimulus stands, read before the revert replaces the
    // library it is in.
    let stimulus_place = state.design.stimulus_place(&state.model);
    let renamed = id == ProjectDocumentId::ProjectConfiguration && return_to_saved_names(state)?;
    let follow_up = project_lifecycle::revert_document_model(&mut state.lifecycle_parts(), id)?;
    match follow_up {
        RevertFollowUp::None => {}
        RevertFollowUp::ProjectStructure(baseline) => {
            restore_project_structure(state, &baseline, renamed)?;
        }
        RevertFollowUp::CellView(baseline, reference) => {
            revert_cell_view(state, &baseline, &reference)?;
        }
        RevertFollowUp::StimulusLibrary => {
            state.model.forget_stimulus_steps();
            if let Some(said) = state
                .design
                .on_stimuli_reverted(stimulus_place, &state.model)
            {
                state.workbench.prompt(said);
            }
        }
        RevertFollowUp::NetlistSource => {
            state.code.on_project_changed();
            *state.model.netlist_artifacts = Default::default();
            *state.runs.manual_run = Default::default();
            project_lifecycle::finish_netlist_source_revert(&mut state.model);
        }
    }
    Ok(())
}

fn revert_cell_view(
    state: &mut AppState,
    baseline: &ProjectSnapshot,
    reference: &CellViewRef,
) -> Result<(), ProjectLifecycleError> {
    // A symbol in front is reverted as a symbol edit is made: the wires its
    // placed instances hold follow the pins back to where they were saved.
    let symbol = state.model.workspace.content.active_view == *reference
        && state.model.workspace.content.active_view_type() == Some(ViewType::Symbol);
    let reverted = if symbol {
        revert_active_symbol_with(&mut state.design.symbol, &mut state.model, |model| {
            project_lifecycle::revert_cell_view(model, baseline, reference)
        })
    } else {
        project_lifecycle::revert_cell_view(&mut state.model, baseline, reference)
    };
    match reverted? {
        CellViewRevert::Removed { source_changed } => {
            state.prune_workspace_after_view_deleted(
                &reference.library,
                &reference.cell,
                &reference.view,
            );
            if source_changed {
                state.code.source_editing.veriloga = Default::default();
            }
        }
        CellViewRevert::Restored { active } => {
            // The symbol's editor reads the restored drawing anew; the sheet
            // behind it is not the document that was reverted.
            if symbol {
                state.bump_active_schematic_epoch();
            } else if active {
                state.restore_active_schematic_from_workspace();
            }
            if project_lifecycle::revert_cell_view_sources(&mut state.model, baseline, reference)? {
                state.code.source_editing.veriloga = Default::default();
                // What a source kept in files was saved as is what its files
                // hold, which may have changed since the project was saved.
                rspice_app_code::workbench::documents::source_editing::read_veriloga_files(
                    &mut state.model,
                    &mut state.code.source_editing,
                );
            }
        }
    }
    Ok(())
}

/// Open a recovery checkpoint as a comparison workspace in place of the open
/// work; the saved project and the checkpoint stay as they are. The
/// comparison is a new project that belongs to no file: its first save asks
/// where to write, so it can never land on the project it replaced.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn open_comparison(
    state: &mut AppState,
    candidate: &RecoveryCandidate,
) -> Result<(), String> {
    let comparison = recovery::prepare_comparison(&state.model, candidate)?;
    state.replace_project_execution_context(format!(
        "Opened recovery comparison for '{}'; the saved project and checkpoint are unchanged.",
        candidate.display_name
    ));
    let baseline_notice = recovery::install_comparison_design(&mut state.model, comparison);
    state.bump_active_schematic_epoch();
    recovery::reset_comparison_execution(&mut state.model);
    reset_for_new_project(state);
    state
        .workbench
        .activate(rspice_app_state::workbench::workspace::Workspace::Design);
    if let Some(notice) = baseline_notice {
        state.record(LogSeverity::Warning, LogSource::Studio, notice);
    }
    Ok(())
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn open_comparison(
    _state: &mut AppState,
    _candidate: &RecoveryCandidate,
) -> Result<(), String> {
    Err(recovery::comparison_unavailable())
}

/// Put a checkpoint's project back in the open project as unsaved changes:
/// its libraries, documents, simulation plan, models and results, its top
/// cell and its description. The project keeps who it is: its file and its
/// revision.
pub(crate) fn restore_checkpoint_in_place(
    state: &mut AppState,
    mut checkpoint: ProjectSnapshot,
) -> Result<(), String> {
    if state.model.safe_mode.project_read_only() {
        return Err("The project is open read-only.".to_owned());
    }
    if state.model.simulation.execution.has_active_execution() {
        return Err("A simulation is running.".to_owned());
    }
    let current = &state.model.workspace.content.project;
    if checkpoint.file.workspace.project.id() != current.id() {
        return Err("The checkpoint belongs to another project.".to_owned());
    }
    let (simulation_plan, model_library_manager, warnings) =
        match checkpoint.file.execution_context.take() {
            Some(mut context) => {
                let unread = context.read_path_variables(state.model.preferences.path_variables());
                let (plan, manager, mut warnings) =
                    rspice_app_services::io::restore_execution_context(context).map_err(|error| {
                        format!("The checkpoint's simulation setup cannot be read: {error}")
                    })?;
                warnings.extend(unread);
                (plan, manager, warnings)
            }
            None => (
                rspice_app_state::workbench::app_state::sim_setup::SimSetupState::new_with_user_preferences(
                    &state.model.preferences,
                ),
                rspice_app_state::workbench::workspace::default_model_library_manager(),
                vec!["The checkpoint has no simulation setup; the default setup was restored".to_owned()],
            ),
        };
    let mut project = current.clone();
    let restored = &checkpoint.file.workspace.project;
    project.root_library = restored.root_library.clone();
    project.top_cell = restored.top_cell.clone();
    project.top_view = restored.top_view.clone();
    project.description = restored.description.clone();
    project
        .set_include_search_paths(restored.include_search_paths().to_vec())
        .map_err(|error| format!("The checkpoint's include search paths are not valid: {error}"))?;
    checkpoint.file.workspace.project = project;
    // The file is the same project of the cloud as before, whenever the
    // checkpoint was made.
    checkpoint.file.workspace.cloud = state.model.workspace.content.cloud;
    // Libraries kept in folders of their own are read as they are now, and
    // the checkpoint's unsaved edits to them go back over them, unsaved.
    let unsaved_library_files = std::mem::take(&mut checkpoint.file.unsaved_library_files);
    let mut library_files = state.model.read_referenced_libraries(&mut checkpoint.file);
    state.model.restore_unsaved_library_files(
        &mut checkpoint.file,
        &mut library_files,
        unsaved_library_files,
    );
    // The model being edited with changes not saved goes back to the
    // editor, still not saved.
    let unsaved_model_edit = checkpoint.file.unsaved_model_edit.take();

    let mut candidate = state.clone();
    candidate.cancel_schematic_drag();
    candidate.clear_design_execution_context();
    candidate
        .model
        .library_manager
        .replace_catalog_from_snapshot(&checkpoint.file.libraries)?;
    candidate.model.workspace = rspice_app_state::state::ProjectWorkspace::from_parts(
        checkpoint.file.workspace,
        checkpoint.workspace_session,
    );
    candidate.model.library_files = library_files;
    candidate.model.sim_setup = simulation_plan;
    candidate.model.model_library_manager = model_library_manager;
    candidate.restore_active_schematic_from_workspace();
    candidate.bump_active_schematic_epoch();
    candidate.model.simulation = rspice_app_state::state::SimulationState::default();
    rspice_app_services::io::restore_simulation_results(
        checkpoint.file.simulation_results,
        &mut candidate.model.simulation,
    )
    .map_err(|error| format!("The checkpoint's results cannot be read: {error}"))?;
    candidate
        .model
        .workspace
        .content
        .project
        .validate()
        .map_err(|error| format!("The restored project is not valid: {error}"))?;
    // What the features kept of the project before, and its edit history,
    // describe documents the restore replaced.
    candidate.models.on_project_changed();
    candidate.model.recovered_model_edit = unsaved_model_edit;
    candidate.design.on_project_changed();
    candidate.code.on_project_changed();
    candidate.model.clear_project_design_history();
    project_lifecycle::refresh_registry(&mut candidate).map_err(|error| error.to_string())?;
    state.model.release_library_locks();
    state.commit_candidate(candidate);
    for warning in warnings {
        state.record(LogSeverity::Warning, LogSource::Studio, warning);
    }
    state.model.report_missing_model_files();
    Ok(())
}

/// Give every library and cell the saved project holds under another name
/// that name back, with the edits made in it since and everything that names
/// it. Whether there was anything to give back.
fn return_to_saved_names(state: &mut AppState) -> Result<bool, ProjectLifecycleError> {
    let steps = state.model.steps_to_saved_names();
    for step in &steps {
        let pruned = state
            .model
            .take_step_to_saved_names(step)
            .map_err(ProjectLifecycleError::InvalidState)?;
        if let Some(pruned) = pruned {
            apply_workspace_pruned(state, pruned);
        }
    }
    Ok(!steps.is_empty())
}

/// Put the saved project's libraries and cells in place of the open ones,
/// each cell with its documents. The project's edit history goes when that
/// changed any cell: its steps describe the libraries that were replaced.
fn restore_project_structure(
    state: &mut AppState,
    baseline: &ProjectSnapshot,
    renamed: bool,
) -> Result<(), ProjectLifecycleError> {
    let replaced = project_lifecycle::replace_project_structure(&mut state.model, baseline)?;
    for reference in &replaced.removed {
        state.prune_workspace_after_view_deleted(
            &reference.library,
            &reference.cell,
            &reference.view,
        );
    }
    let sources = project_lifecycle::restore_structure_sources(
        &mut state.model,
        baseline,
        &replaced.restored,
    )?;
    void_veriloga_evidence(state, &sources);
    if !replaced.restored.is_empty() {
        // The drawing in front places the cells that came back.
        state.sync_active_schematic_to_workspace();
        state.restore_active_schematic_from_workspace();
    }
    if renamed || !replaced.removed.is_empty() || !replaced.restored.is_empty() {
        state.model.clear_project_design_history();
    }
    state
        .model
        .workspace
        .ensure_library_model(&mut state.model.library_manager);
    Ok(())
}

impl AppState {
    /// Save the session under eframe's application key.
    pub(crate) fn store_session(&mut self, storage: &mut dyn eframe::Storage) {
        self.keep_session(true, |text| {
            storage.set_string(eframe::APP_KEY, text);
            Ok(())
        });
    }

    /// Save the session with `write`, as the desktop keeps it when the
    /// application closes. What cannot be kept is noted for the next start.
    /// Without `with_runs` it is kept without its runs, whose results may take
    /// long to copy.
    pub(crate) fn keep_session(
        &mut self,
        with_runs: bool,
        write: impl FnOnce(String) -> std::io::Result<()>,
    ) {
        // A stored run's results are kept in the session's own folder first: the session names
        // them, and this process's store is gone by the next launch. Without them the session
        // is kept without its runs.
        #[cfg(not(target_arch = "wasm32"))]
        let segments = self
            .platform
            .project_lifecycle
            .result_cache
            .capture(&self.model.simulation)
            .stored_segments();
        #[cfg(not(target_arch = "wasm32"))]
        let results_kept = with_runs
            && rspice_app_services::io::result_segments::keep_session_segments(segments.clone())
                .inspect_err(|error| {
                    log::warn!("the session keeps no runs: {error}");
                    self.platform.not_kept.push(format!(
                        "The results of the last session's runs could not be kept: {error}."
                    ));
                })
                .is_ok();
        #[cfg(target_arch = "wasm32")]
        let results_kept = with_runs;
        let encoded = if results_kept {
            serde_json::to_string(&*self)
        } else {
            serde_json::to_string(&WithoutRuns(self))
        };
        // Where this fails the stored session stays, with the results it reads.
        if let Err(error) = encoded.map_err(std::io::Error::from).and_then(write) {
            log::error!("the session could not be stored: {error}");
            #[cfg(not(target_arch = "wasm32"))]
            self.platform.not_kept.push(format!(
                "The layout and the open documents could not be kept: {error}."
            ));
            return;
        }
        // Safe mode stores the session it replaced, whose runs are not these.
        #[cfg(not(target_arch = "wasm32"))]
        if self.state_safe_mode_session_snapshot().is_none() {
            // A session kept without its runs reads none.
            let read = if results_kept { segments } else { Vec::new() };
            rspice_app_services::io::result_segments::release_unread_session_segments(&read);
        }
    }

    /// Keep the session as the browser does when its page is left: the
    /// project's unsaved work as an autosave, and the runs when they changed,
    /// each written in a browser task; then the session itself, at once, in
    /// local storage, because the page may be gone before a task runs. The
    /// session names the runs record it goes with.
    ///
    /// Only what changed since the page last kept it is encoded and written:
    /// the project's working content, or, when the autosave holds the project
    /// as it is, the name of that record in its place; and the layout and
    /// selections around it. A session kept with nothing changed writes
    /// nothing.
    ///
    /// It is kept under the keys of this tab, and the list of stored sessions
    /// says when.
    pub(crate) fn keep_browser_session(&mut self, storage: &mut dyn eframe::Storage) {
        use rspice_app_services::workbench::app_state::session::browser_session::{
            self,
            tabs::{SESSIONS_KEY, StoredSessions},
        };
        if rspice_app_services::workbench::lifecycle::durable_records::browser_records().is_none() {
            return;
        }
        autosave::write_now(self, None);
        browser_session::keep_runs(&self.model, &mut self.platform, None);
        let before = self.platform.session_parts.clone();
        let kept = if self.state_safe_mode_session_snapshot().is_some() {
            self.keep_whole_session(storage)
        } else {
            self.keep_session_parts(storage)
        };
        // A session that would not encode leaves the stored one as it was,
        // as eframe's own encoder does.
        let Some(kept) = kept else {
            return;
        };
        let record = self.platform.session_runs.record;
        if kept && self.platform.session_parts.runs_record != Some(record) {
            let key = self.platform.tab_session.runs_record_key();
            match record {
                Some(record) => storage.set_string(&key, record.to_string()),
                None => storage.remove_string(&key),
            }
            self.platform.session_parts.runs_record = Some(record);
        }
        if kept && self.platform.session_parts != before {
            let stored = storage.get_string(SESSIONS_KEY);
            let mut sessions = StoredSessions::read(stored.as_deref());
            sessions.keep(
                &self.platform.tab_session,
                rspice_app_state::time_compat::unix_epoch().as_secs(),
            );
            storage.set_string(SESSIONS_KEY, sessions.text());
        }
        browser_session::session_written(&mut self.model, &mut self.platform, kept);
    }

    /// Safe mode keeps the session it replaced, whole, in place of the parts.
    fn keep_whole_session(&mut self, storage: &mut dyn eframe::Storage) -> Option<bool> {
        let tab = self.platform.tab_session.clone();
        let kept = kept_in(storage, &tab.shell_key(), encoded(&WithoutRuns(self))?);
        if kept {
            storage.remove_string(&tab.project_key());
            storage.remove_string(&tab.autosave_key());
            *self.platform.session_parts = Default::default();
        }
        Some(kept)
    }

    /// Keep the parts of the session that changed since the page last kept
    /// them. The project goes first: a part refused for want of room leaves
    /// the session as it was kept before.
    fn keep_session_parts(&mut self, storage: &mut dyn eframe::Storage) -> Option<bool> {
        use rspice_app_services::workbench::app_state::session::browser_session::KeptProject;
        let tab = self.platform.tab_session.clone();
        let stamp = project_lifecycle::working_stamp(self);
        let holding = self
            .platform
            .project_autosave
            .record_holding(&stamp)
            .filter(|_| self.platform.project_lifecycle.is_open())
            .map(str::to_owned);
        let parts = &self.platform.session_parts;
        let unchanged = parts.project.as_ref().is_some_and(|kept| {
            kept.stamp == stamp && (kept.autosave.is_none() || kept.autosave == holding)
        });
        if !unchanged {
            let project_id = self.model.workspace.content.project.id().to_string();
            // The autosave is named over a project part this page kept of the
            // same project, which a start falls back on when it is gone.
            let named = holding.filter(|_| parts.project_part_of.as_ref() == Some(&project_id));
            let kept = match named {
                Some(record) => {
                    if !kept_in(storage, &tab.autosave_key(), record.clone()) {
                        return Some(false);
                    }
                    KeptProject {
                        stamp,
                        autosave: Some(record),
                    }
                }
                None => {
                    let project = encoded(&PartOfSession(self, SessionPart::Project))?;
                    if !kept_in(storage, &tab.project_key(), project) {
                        return Some(false);
                    }
                    storage.remove_string(&tab.autosave_key());
                    self.platform.session_parts.project_part_of = Some(project_id);
                    KeptProject {
                        stamp,
                        autosave: None,
                    }
                }
            };
            self.platform.session_parts.project = Some(kept);
        }
        let shell = encoded(&PartOfSession(self, SessionPart::Shell))?;
        if self.platform.session_parts.shell.as_ref() != Some(&shell) {
            if !kept_in(storage, &tab.shell_key(), shell.clone()) {
                return Some(false);
            }
            self.platform.session_parts.shell = Some(shell);
        }
        Some(true)
    }
}

/// The session, or a part of it, as stored text; `None`, said in the log,
/// when it does not encode.
fn encoded(session: &impl serde::Serialize) -> Option<String> {
    serde_json::to_string(session)
        .inspect_err(|error| log::error!("The session could not be encoded: {error}"))
        .ok()
}

/// Write `text` under `key`. Local storage refuses a write it has no room for
/// and keeps what it held, saying nothing: the text is read back to know.
fn kept_in(storage: &mut dyn eframe::Storage, key: &str, text: String) -> bool {
    storage.set_string(key, text.clone());
    storage.get_string(key).is_some_and(|stored| stored == text)
}

/// A browser start reopened the project with the unsaved work its session
/// kept, and recovered work was found for it. When the session brought back
/// just what the autosave holds, the project is put back as saved and the
/// autosave offered, as the desktop offers it at a start. When the reader has
/// worked on since, or the session kept work the autosave does not hold, that
/// work stays and nothing is asked: the autosave is kept until a save.
pub(crate) fn settle_restart_offer(state: &mut AppState) {
    let autosave = &mut state.platform.project_autosave;
    if autosave.offer.is_none() {
        return;
    }
    let Some(stamp) = autosave.restart_stamp.take() else {
        return;
    };
    if !project_lifecycle::has_unsaved_changes(state) {
        return;
    }
    let Some(offer) = state.platform.project_autosave.offer.take() else {
        return;
    };
    // Runs the session could not keep, when storage was full, are still in
    // the autosave: their absence is not newer work.
    let runs_left_out = state.model.simulation.retained.runs.is_empty();
    // A session that named the autosave in place of its project was brought
    // back from it.
    let brought_back_from_it =
        state.platform.project_autosave.restart_from == Some(offer.autosave.checkpoint_id());
    let session_holds_the_autosave = stamp == project_lifecycle::working_stamp(state)
        && (brought_back_from_it || project_lifecycle::snapshot(state)
            .ok()
            .and_then(|working| {
                rspice_app_services::workbench::lifecycle::project_checkpoint::differences_between(
                    &working,
                    &offer.project,
                )
                .ok()
            })
            .is_some_and(|differences| {
                differences.iter().all(|difference| {
                    runs_left_out
                        && difference.document
                            == project_lifecycle::ProjectDocumentId::ResultHistory
                })
            }));
    let saved = state.platform.project_lifecycle.accepted_snapshot();
    match saved {
        Ok(saved) if session_holds_the_autosave => {
            match restore_checkpoint_in_place(state, saved) {
                Ok(()) => state.platform.project_autosave.offer = Some(offer),
                Err(error) => {
                    log::warn!("the saved project was not put back before the offer: {error}");
                }
            }
        }
        _ => {
            state.record(
                LogSeverity::Info,
                LogSource::Studio,
                "The unsaved changes this session brought back stay open. The autosave the last \
                 session left is kept until you save.",
            );
        }
    }
}

/// The recovered-work question an open or a start raised: Keep puts the
/// autosave back in the open project as unsaved changes; Open the saved
/// project keeps it until the next save; Discard deletes it.
pub(crate) fn process_recovered_work_dialog(state: &mut AppState, ctx: &egui::Context) {
    use autosave::RecoveredWorkAnswer;
    let Some(answer) = autosave::recovered_work_dialog(&mut state.platform, ctx) else {
        return;
    };
    match answer {
        RecoveredWorkAnswer::Keep(found) => {
            let when = rspice_app_state::time_compat::local_stamp(found.autosave.created_unix_ms());
            match restore_checkpoint_in_place(state, *found.project) {
                Ok(()) => {
                    autosave::recovered_work_kept(&mut state.platform, found.autosave);
                    state.prompt(format!(
                        "Kept the changes recovered from {when}; save to keep them in the project file."
                    ));
                }
                Err(error) => {
                    state.report_failure("Recovered changes not kept", error);
                    // The autosave still holds them, so they are offered again.
                    autosave::start_recovered_work_search(
                        &state.model,
                        &mut state.platform,
                        Some(ctx),
                    );
                }
            }
        }
        RecoveredWorkAnswer::OpenSaved(found) => state.prompt(format!(
            "Opened the saved project. The recovered changes are kept as \u{201c}{}\u{201d} until you save.",
            found.autosave.title()
        )),
        RecoveredWorkAnswer::Discard(found) => {
            autosave::discard_recovered_work(found);
            // Another window may have left work of its own.
            autosave::start_recovered_work_search(&state.model, &mut state.platform, Some(ctx));
        }
    }
}

/// The question a start raised about unsaved work of a project with no file:
/// open it, once what is open now is saved or given up; delete it, and ask
/// about the next; or leave it for the next start.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn process_left_project_dialog(state: &mut AppState, ctx: &egui::Context) {
    use autosave::LeftProjectAnswer;
    match autosave::left_project_dialog(&mut state.platform, ctx) {
        Some(LeftProjectAnswer::Open(left)) => {
            let open = state.model.workspace.content.project.id().to_string();
            // What is open now may be an older version of the same project.
            let ask = left.autosave.project_id() != open && state.leaving_loses_work();
            state.platform.left_projects.chosen = Some(left);
            let action = rspice_app_workbench::workbench::app::dialogs::confirmation_state::ConfirmationAction::OpenRecovered;
            if ask {
                state.workbench.confirmation_dialog.show(action);
                state.name_refused_text();
            } else {
                state.open_chosen_left_project();
            }
        }
        Some(LeftProjectAnswer::Discard(left)) => {
            autosave::discard_left_project(left);
            autosave::start_left_project_search(state, Some(ctx));
        }
        Some(LeftProjectAnswer::Later) | None => {}
    }
}

/// Ask what to do with a save that met its file changed since this window
/// opened it, and do it: keep the work as a new project, replace the saved
/// file, open the saved file in its place, or write nothing.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn process_save_conflict_dialog(state: &mut AppState, ctx: &egui::Context) {
    use rspice_app_project::workbench::app::dialogs::project::save_conflict::{
        SaveConflictAnswer, save_conflict_dialog,
    };
    let Some(conflict) = state.platform.project_lifecycle.save_conflict.as_ref() else {
        return;
    };
    let Some(answer) = save_conflict_dialog(conflict, ctx) else {
        return;
    };
    let Some(conflict) = state.platform.project_lifecycle.save_conflict.take() else {
        return;
    };
    match answer {
        SaveConflictAnswer::SaveCopy => {
            state.save_project_copy();
        }
        SaveConflictAnswer::SaveOver => {
            state.save_project_over(&conflict.path, conflict.saved);
        }
        SaveConflictAnswer::OpenSaved => {
            use rspice_app_services::workbench::lifecycle::project_checkpoint;
            // The work here is kept before it goes; without that it stays
            // open, and so does the question.
            match project_checkpoint::create(
                state,
                project_checkpoint::ProjectCheckpointReason::OpeningSaved,
            ) {
                Ok(_) => {
                    state.load_project_from_path(&conflict.path);
                }
                Err(error) => {
                    state.report_failure(
                        "The saved project was not opened",
                        format!("The changes here could not be kept as a checkpoint: {error}."),
                    );
                    state.platform.project_lifecycle.save_conflict = Some(conflict);
                }
            }
        }
        SaveConflictAnswer::Keep => {
            state.prompt("Nothing was saved; the changes here are still unsaved.");
        }
    }
}

/// Ask what to do with the save of a schematic opened on its own whose file
/// changed since, and do it: save it under another name, replace the version
/// found, or write nothing.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn process_schematic_conflict_dialog(
    state: &mut AppState,
    io: &dyn FileWorkflowIo,
    ctx: &egui::Context,
) {
    use rspice_app_project::workbench::app::dialogs::project::save_conflict::{
        SaveConflictAnswer, schematic_conflict_dialog,
    };
    let Some(changed) = state.platform.changed_schematic_file.as_ref() else {
        return;
    };
    let name = file_workflow::file_name_string(&changed.path).unwrap_or_default();
    let backup = state
        .model
        .preferences
        .toggle(rspice_app_state::workbench::preferences::TogglePreference::KeepSaveBackup);
    let Some(answer) = schematic_conflict_dialog(&name, backup, ctx) else {
        return;
    };
    let Some(changed) = state.platform.changed_schematic_file.take() else {
        return;
    };
    match answer {
        SaveConflictAnswer::SaveCopy => {
            state.save_schematic_as_with_io(io);
        }
        SaveConflictAnswer::SaveOver => {
            let digest = |state: &mut AppState, digest| {
                std::mem::replace(&mut state.model.schematic.session.file_digest, digest)
            };
            let opened = digest(state, Some(changed.found));
            if !state.save_schematic_to_path_with_io(&changed.path, false, io) {
                digest(state, opened);
            }
        }
        SaveConflictAnswer::OpenSaved | SaveConflictAnswer::Keep => {
            state.prompt("Nothing was saved; the changes here are still unsaved.");
        }
    }
}

/// The restore decision an open deferred: Restore loads the checkpoint as
/// unsaved changes over the file's identity; Discard deletes it and opens the
/// file; Esc opens the file and keeps the checkpoint.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn process_autosave_restore_dialog(
    state: &mut AppState,
    io: &dyn FileWorkflowIo,
    ctx: &egui::Context,
) {
    let Some(choice) = autosave::restore_dialog(&mut state.model, &state.platform, ctx) else {
        return;
    };
    match choice {
        AutosaveRestore::Checkpoint {
            path,
            schematic,
            note,
        } => {
            state.apply_loaded_schematic(
                *schematic,
                file_workflow::SchematicLoadOrigin::PersistentPath(&path),
            );
            state.record(LogSeverity::Info, LogSource::Studio, note);
        }
        AutosaveRestore::SavedFile { path, note } => {
            state.load_schematic_bypassing_autosave(&path, io);
            if let Some(note) = note {
                state.record(LogSeverity::Info, LogSource::Studio, note);
            }
        }
    }
    state.platform.pending_autosave_restore = None;
}
