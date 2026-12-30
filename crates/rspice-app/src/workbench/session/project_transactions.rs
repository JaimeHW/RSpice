//! The shell's transactions over the whole project, carried out where a
//! feature's own work asks for one.
//!
//! A feature holds only its part of the application, so it cannot close or
//! replace the open project itself. It hands the shell what it needs between
//! the steps of its work, and the shell runs the transaction there, in the
//! same frame and the same order as if the feature had run it, and tells the
//! feature how it went.

use crate::workbench::app::project_transactions::{
    LeavesLiveSession, hold_before_leaving, hold_for_live_session,
};
use crate::workbench::app_state::AppState;
use crate::workbench::app_state::services_access::{self, apply_workspace_pruned};
use rspice_app_project::workbench::app::dialogs::project::new_project::NewProjectDialogState;
#[cfg(target_arch = "wasm32")]
use rspice_app_project::workbench::workflows::file_workflow::BrowserSchematic;
use rspice_app_project::workbench::workflows::file_workflow::{self, SchematicLoadOrigin};
#[cfg(target_arch = "wasm32")]
use rspice_app_project::workbench::workflows::project_workflow::BrowserProjectOpen;
use rspice_app_project::workbench::workflows::project_workflow::{
    self, ClosedProject, LoadedProject, NewProject, NewProjectParams, OpenedProject,
    ProjectLoadOrigin, SaveParts, SaveRequestOutcome,
};
#[cfg(not(target_arch = "wasm32"))]
use rspice_app_services::io::SchematicIoError;
use rspice_app_services::io::{FileWorkflowIo, ProjectSnapshot};
use rspice_app_services::workbench::lifecycle::project_lifecycle::SaveScope;
#[cfg(not(target_arch = "wasm32"))]
use rspice_app_services::workbench::lifecycle::project_lifecycle::{self, AfterResultsKept};
#[cfg(not(target_arch = "wasm32"))]
use rspice_app_services::workbench::lifecycle::project_lifecycle::{
    DestinationAuthority, SavedVersion,
};
use rspice_app_services::workbench::lifecycle::project_lifecycle::{
    LifecycleParts, PersistenceBinding, ProjectCloseDestination, ProjectLifecycleError,
    RevertReviewToken, has_unsaved_changes_fresh,
};
use rspice_app_state::diagnostics::{LogSeverity, LogSource};
use rspice_app_state::product::TransactionId;
#[cfg(not(target_arch = "wasm32"))]
use rspice_app_state::state::notices::NoticeSubject;
use rspice_app_state::state::write_policy::LocalSafeModeOptions;
use rspice_app_state::state::{SchematicState, ViewType};
#[cfg(test)]
use rspice_app_state::workbench::app_state::model::LibraryRemoval;
#[cfg(doc)]
use rspice_app_state::workbench::app_state::model::Model;
use rspice_app_state::workbench::examples::{EXAMPLES, Example, load_example};
use rspice_app_state::workbench::workspace::Workspace;
use rspice_app_workbench::workbench::framework::feature::ModelsPort;
use rspice_app_workbench::workbench::framework::requests;

#[cfg(not(target_arch = "wasm32"))]
use rspice_project::ProjectIoError;
use rspice_project::lifecycle::SaveContinuationEvent;

use rspice_app_design::workbench::app::actions::workspace::symbol_document::run_active_symbol_pin_checks;
use rspice_app_project::workbench::app::dialogs::project::configuration_dialogs::{
    Leaving, show_configuration_page_in,
};
use rspice_app_services::services::recent_files::RecentKind;
#[cfg(not(target_arch = "wasm32"))]
use rspice_app_services::workbench::slots::platform::ChangedSchematicFile;
use rspice_app_workbench::workbench::app::dialogs::confirmation_state::ConfirmationAction;

#[cfg(not(target_arch = "wasm32"))]
mod canonical_save;
#[cfg(not(target_arch = "wasm32"))]
mod changed_sources;
#[cfg(all(not(target_arch = "wasm32"), test))]
pub(crate) use changed_sources::ChangedSourceAnswer;
mod file_review;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use canonical_save::PendingProjectSave;
#[cfg(not(target_arch = "wasm32"))]
mod project_pack;
mod utf8;
#[cfg(all(test, not(target_arch = "wasm32")))]
pub(crate) use project_pack::pack_into_for_tests;

/// Replacing the open project with a new one: the project's phases over its
/// own parts, with the shell's steps between them, in the order the
/// replacement has always run.
impl AppState {
    /// Replace the session with a new project under `params`.
    ///
    /// Returns the exact refusal so a dialog can hold itself open beside the
    /// prompt rather than closing over a project that was never created.
    pub(crate) fn create_new_project_with(
        &mut self,
        params: &NewProjectParams,
    ) -> Result<(), String> {
        let announcement = project_workflow::new_project_announcement(params);
        replace_with_new_project(self, params, announcement)
    }

    /// Create the project New project describes. On the desktop its folder
    /// is made and its file written at once, so the project is on disk
    /// before its first edit and checkpoints and autosave have a file to
    /// belong to. In the browser it is written by its first save.
    ///
    /// Returns the refusal for the dialog to hold itself open beside.
    pub(crate) fn create_reviewed_project(
        &mut self,
        dialog: &NewProjectDialogState,
    ) -> Result<(), String> {
        if let Err(refusal) = dialog.creatable() {
            self.prompt_warning(format!("New project not created. {refusal}"));
            return Err(refusal);
        }
        #[cfg(not(target_arch = "wasm32"))]
        let (file, made_folder) = match dialog
            .project_file()
            .and_then(|file| project_workflow::make_project_folder(&file).map(|made| (file, made)))
        {
            Ok(place) => place,
            Err(refusal) => {
                self.prompt_warning(format!("New project not created. {refusal}"));
                return Err(refusal);
            }
        };
        if let Err(refusal) = self.create_new_project_with(&dialog.params()) {
            #[cfg(not(target_arch = "wasm32"))]
            if made_folder && let Some(folder) = file.parent() {
                let _ = std::fs::remove_dir(folder);
            }
            return Err(refusal);
        }
        #[cfg(not(target_arch = "wasm32"))]
        self.save_project_as_to_path(&file);
        Ok(())
    }

    /// Replace the session with a new project for a netlist being opened as
    /// one, named and announced as [`project_workflow::netlist_project`] says.
    pub(crate) fn create_netlist_project(&mut self, display_name: &str) {
        let (params, announcement) = project_workflow::netlist_project(display_name);
        let _ = replace_with_new_project(self, &params, announcement);
    }

    /// Replace the session with a new project for another program's
    /// schematic imported with none open, named and announced as
    /// [`project_workflow::imported_schematic_project`] says. The refusal, if
    /// the project could not be made.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn create_imported_schematic_project(
        &mut self,
        display_name: &str,
    ) -> Result<(), String> {
        let (params, announcement) = project_workflow::imported_schematic_project(display_name);
        replace_with_new_project(self, &params, announcement)
    }
}

/// The replacement every creator shares. The new project is built off
/// to the side and installed with the drawing the editor opens on; the
/// editor takes that drawing, the previous project's execution context
/// is retired under `announcement`, the new project takes the session's
/// first plan, and the features let go of what they kept of the
/// previous one.
fn replace_with_new_project(
    state: &mut AppState,
    params: &NewProjectParams,
    announcement: String,
) -> Result<(), String> {
    project_workflow::refuse_new_project(&mut state.model, &mut state.workbench, params)?;
    let NewProject {
        library_manager,
        workspace,
        model_library_manager,
    } = project_workflow::build_new_project(&mut state.model, params);
    let schematic = state.new_schematic_document();
    project_workflow::install_project_drawing(
        &mut state.model,
        library_manager,
        workspace,
        schematic,
    );
    state.design.schematic_snap = state.model.schematic.session.editor.snap_engine.clone();
    state.bump_active_schematic_epoch();
    state.replace_project_execution_context(announcement);
    project_workflow::settle_new_project(
        &mut state.model,
        &mut state.platform,
        model_library_manager,
    );
    services_access::reset_for_new_project(state);
    Ok(())
}

/// Opening a schematic file: on the no-project screen its drawing replaces
/// the one in front, and inside a project it is added as a new cell view;
/// the project's phases over its own parts, with the shell's steps between
/// them, in the order each has always run.
impl AppState {
    /// Apply a schematic read from `origin`: inside a project it is added
    /// as a new cell view, and otherwise its drawing replaces the one in
    /// front. Returns whether it was applied.
    pub(crate) fn apply_loaded_schematic(
        &mut self,
        schematic: SchematicState,
        origin: SchematicLoadOrigin<'_>,
    ) -> bool {
        // Inside a project a schematic file is added to it, never poured over
        // the cell view the user has open.
        if self.platform.project_lifecycle.is_open() {
            return self.import_loaded_schematic(schematic, origin);
        }
        let schematic =
            file_workflow::prepare_loaded_schematic(&mut self.platform, schematic, origin);
        replace_active_schematic_document(self, schematic);
        self.clear_design_execution_context();
        file_workflow::settle_loaded_schematic(&mut self.model, &mut self.platform, origin);
        self.workbench.activate(Workspace::Design);
        true
    }

    /// Open the schematic the browser read, its file's name kept as the next
    /// save's suggestion. Returns whether it was applied.
    #[cfg(target_arch = "wasm32")]
    pub(crate) fn open_browser_schematic(&mut self, opened: BrowserSchematic) -> bool {
        self.apply_loaded_schematic(
            opened.schematic,
            SchematicLoadOrigin::BrowserImport(&opened.name),
        )
    }

    /// Open a schematic dropped on the browser window, from the bytes the
    /// drop handed over: it comes into the open project, or opens on its own.
    /// Returns whether it was applied.
    #[cfg(target_arch = "wasm32")]
    pub(crate) fn open_dropped_schematic(&mut self, name: &str, bytes: &[u8]) -> bool {
        let schematic = std::str::from_utf8(bytes)
            .map_err(|error| error.to_string())
            .and_then(|text| {
                rspice_app_services::io::schematic_io::load_schematic_text(text, None)
                    .map_err(|error| error.to_string())
            });
        match schematic {
            Ok(schematic) => self.open_browser_schematic(BrowserSchematic {
                schematic,
                name: name.to_owned(),
            }),
            Err(error) => {
                self.report_failure(
                    "Schematic not opened",
                    format!("{name} could not be read: {error}"),
                );
                false
            }
        }
    }

    /// Reset the current schematic to a new empty document.
    #[cfg(test)]
    pub(crate) fn create_new_schematic(&mut self) {
        let schematic = self.new_schematic_document();
        replace_active_schematic_document(self, schematic);
        self.clear_design_execution_context();
        self.record(
            LogSeverity::Info,
            LogSource::Studio,
            "Created a new schematic.",
        );
    }

    /// Open a schematic, first offering any checkpoint that is eligible under its
    /// exact saved-source binding (native only; the web build has no checkpoint
    /// files).
    pub(crate) fn load_schematic_from_path_with_io(
        &mut self,
        path: &std::path::Path,
        io: &(impl FileWorkflowIo + ?Sized),
    ) -> bool {
        // A bound checkpoint from an interrupted session is reviewed before the
        // saved source. Legacy or changed-source checkpoints only interrupt this
        // open when they are strictly newer; stale evidence remains in Recovery.
        #[cfg(not(target_arch = "wasm32"))]
        match rspice_app_services::workbench::lifecycle::recovery_checkpoint::autosave_restore_candidate(path) {
            Ok(Some(candidate)) => {
                self.platform.pending_autosave_restore = Some(candidate);
                return true;
            }
            Ok(None) => {}
            Err(error) => {
                self.record(LogSeverity::Warning, LogSource::Studio, error);
            }
        }
        self.load_schematic_bypassing_autosave(path, io)
    }

    /// The actual load, with no checkpoint interception — the restore
    /// dialog's own paths must not re-trigger it.
    pub(crate) fn load_schematic_bypassing_autosave(
        &mut self,
        path: &std::path::Path,
        io: &(impl FileWorkflowIo + ?Sized),
    ) -> bool {
        match io.load_schematic(path) {
            Ok(schematic) => {
                self.apply_loaded_schematic(schematic, SchematicLoadOrigin::PersistentPath(path))
            }
            Err(e) => {
                self.report_failure(
                    "Schematic not opened",
                    format!("{} could not be read. {e}.", file_label(path)),
                );
                false
            }
        }
    }

    /// Add a schematic read from `origin` to the open project as a new cell
    /// view, recording how it went. Returns whether it was added.
    pub(crate) fn import_loaded_schematic(
        &mut self,
        schematic: SchematicState,
        origin: SchematicLoadOrigin<'_>,
    ) -> bool {
        match self.import_loaded_schematic_as_cell_view(schematic, origin) {
            Ok(reference) => {
                self.record(
                    LogSeverity::Info,
                    LogSource::Studio,
                    format!(
                        "Imported {} as {}.",
                        origin.display_label(),
                        reference.display_path()
                    ),
                );
                true
            }
            Err(error) => {
                self.report_failure(
                    "Schematic not added to the project",
                    format!("{} was not added: {error}.", origin.display_label()),
                );
                false
            }
        }
    }

    /// Add a loaded schematic to the open project as a new cell, and open it.
    ///
    /// The cell is named after the file (its stem, with anything but letters,
    /// digits and underscores replaced), made unique in the library of the
    /// active view, and given one schematic view holding the file's drawing.
    /// The active cell view is not touched. The drawing now belongs to the
    /// project, so it keeps no file binding and is unsaved until the project is.
    pub(crate) fn import_loaded_schematic_as_cell_view(
        &mut self,
        mut schematic: SchematicState,
        origin: SchematicLoadOrigin<'_>,
    ) -> Result<rspice_app_state::state::CellViewRef, String> {
        use rspice_app_state::state::{Cell, CellViewRef, ProjectLibraryMutation, View};

        let library = self.model.workspace.content.active_view.library.clone();
        let Some(existing) = self.model.library_manager.get_library(&library) else {
            return Err(format!(
                "library \u{201c}{library}\u{201d} is not in this project"
            ));
        };
        if existing.read_only {
            return Err(format!("library \u{201c}{library}\u{201d} is read only"));
        }
        let name = file_workflow::unique_cell_name(
            existing,
            &file_workflow::cell_name_from_file(origin.file_stem()),
        );
        let mut cell = Cell::new(&name);
        cell.add_view(View::new("schematic", ViewType::Schematic));
        let mut candidate_libraries = self.model.library_manager.clone();
        let Some(mut candidate_library) = candidate_libraries.edit_library(&library) else {
            return Err(format!(
                "library \u{201c}{library}\u{201d} is not in this project"
            ));
        };
        candidate_library.add_cell(cell);
        let mutation =
            self.model
                .preflight_project_library_mutation(ProjectLibraryMutation::CreateCell {
                    library: library.clone(),
                    cell: name.clone(),
                })?;

        schematic.session.current_file = None;
        schematic.session.is_dirty = true;
        schematic.session.editor.snap_engine = self.design.schematic_snap.clone();
        schematic.reconcile_grid_pitch_runtime();
        self.model.library_manager = candidate_libraries;
        let reference = CellViewRef::new(&library, &name, "schematic");
        self.model
            .workspace
            .insert_schematic_editor(reference.key(), schematic);
        self.model.publish_project_library_mutation(mutation);
        self.open_workspace_view(reference.clone());
        Ok(reference)
    }

    /// Open the schematic file the reader picks: on the desktop through the
    /// dialog `io` shows, in the browser through its file picker.
    pub(crate) fn open_schematic_from_dialog_with_io(
        &mut self,
        io: &(impl FileWorkflowIo + ?Sized),
    ) {
        #[cfg(target_arch = "wasm32")]
        {
            let _ = io;
            match file_workflow::start_browser_schematic_import() {
                Ok(()) => self.prompt("Choose an RSpice schematic file to open."),
                Err(error) => self.report_failure("Schematic not opened", error),
            }
        }

        #[cfg(not(target_arch = "wasm32"))]
        match io.show_open_dialog() {
            Ok(path) => {
                let _ = self.load_schematic_from_path_with_io(&path, io);
            }
            #[cfg(not(target_arch = "wasm32"))]
            Err(SchematicIoError::Cancelled) => {
                // User cancelled - no message needed
            }
            Err(e) => self.report_failure("Schematic not opened", format!("{e}.")),
        }
    }
}

/// A file as a notice names it: its name, or its whole path where it has
/// none.
fn file_label(path: &std::path::Path) -> String {
    file_workflow::file_name_string(path).unwrap_or_else(|| path.display().to_string())
}

/// Make `schematic` the drawing in front, under the session's snap settings,
/// with the workspace's copy of it kept in step.
fn replace_active_schematic_document(state: &mut AppState, mut schematic: SchematicState) {
    // Loaded document data owns the grid pitch; the active device session owns
    // snap targets and radius. Install both authorities before publishing the
    // new active buffer, then mirror the derived pitch back into the session.
    schematic.session.editor.snap_engine = state.design.schematic_snap.clone();
    schematic.reconcile_grid_pitch_runtime();
    state.model.schematic = schematic;
    state.design.schematic_snap = state.model.schematic.session.editor.snap_engine.clone();
    state.bump_active_schematic_epoch();
    match state.model.workspace.content.active_view_type() {
        Some(ViewType::Schematic | ViewType::Testbench) => {
            state.sync_active_schematic_to_workspace();
        }
        _ => {
            let reference = state.model.workspace.content.active_schematic_reference();
            let dirty = state.model.schematic.session.is_dirty;
            state
                .model
                .workspace
                .insert_schematic_editor(reference.key(), state.model.schematic.clone());
            if let Some(open_view) = state
                .model
                .workspace
                .content
                .open_views
                .iter_mut()
                .find(|open_view| open_view.reference == reference)
            {
                open_view.dirty = dirty;
            }
        }
    }
}

/// Saving the standalone schematic, to its own file or where the reader
/// picks, through the file I/O the caller passes.
impl AppState {
    /// Write the standalone schematic to `path` through `io`. A path the
    /// reader can reopen clears its unsaved mark, and becomes its file when
    /// `update_current_file` says so; a browser download leaves it unsaved.
    /// That path was picked in the file dialog, which asked about replacing
    /// what it holds; the schematic's own file is replaced only as the
    /// version opened. Returns whether it was written.
    pub(crate) fn save_schematic_to_path_with_io(
        &mut self,
        path: &std::path::Path,
        update_current_file: bool,
        io: &(impl FileWorkflowIo + ?Sized),
    ) -> bool {
        let keep_backup = self
            .model
            .preferences
            .toggle(rspice_app_state::workbench::preferences::TogglePreference::KeepSaveBackup);
        let schematic = &self.model.schematic;
        let opened = schematic.session.file_digest;
        let saved = match opened.filter(|_| !update_current_file) {
            Some(opened) => io.save_schematic_over(schematic, path, opened, keep_backup),
            None => io.save_schematic(schematic, path, keep_backup),
        };
        match saved {
            Ok(saved) => {
                let saved_path_is_reopenable = io.saved_paths_are_reopenable();
                let session = &mut self.model.schematic.session;
                if saved_path_is_reopenable && update_current_file {
                    session.current_file = Some(path.to_path_buf());
                }
                if session.current_file.as_deref() == Some(path) {
                    session.file_digest = saved.digest;
                }
                if let Some(error) = saved.backup_error {
                    self.model.report_warning(
                        "Backup not kept",
                        format!(
                            "{} was saved, but its previous version could not be kept as a \
                             backup. {error}.",
                            file_label(path)
                        ),
                    );
                }
                if saved_path_is_reopenable {
                    self.platform.browser_schematic_save_name = None;
                    self.model.schematic.session.is_dirty = false;
                    // Retire only the checkpoint whose writer lease and committed
                    // identity prove this process owns these exact bytes. Foreign,
                    // legacy, or replaced recovery evidence is retained.
                    #[cfg(not(target_arch = "wasm32"))]
                    {
                        if let Err(error) =
                            rspice_app_services::workbench::lifecycle::recovery_checkpoint::cleanup_checkpoint(
                                path,
                            )
                        {
                            self.record(
                                LogSeverity::Warning,
                                LogSource::Studio,
                                format!(
                                    "Saved {}, but its recovery checkpoint could not be removed: \
                                     {error}",
                                    path.display()
                                ),
                            );
                        }
                    }
                }
                self.sync_active_schematic_to_workspace();
                if saved_path_is_reopenable {
                    self.remember_recent_file(
                        rspice_app_services::services::recent_files::RecentKind::Schematic,
                        path,
                    );
                    if let Some(name) = file_workflow::file_name_string(path) {
                        self.prompt(format!("Saved {name}"));
                    }
                    self.record(
                        LogSeverity::Info,
                        LogSource::Studio,
                        format!("Saved schematic {}.", path.display()),
                    );
                } else {
                    self.platform.browser_schematic_save_name =
                        file_workflow::file_name_string(path);
                    self.record(
                        LogSeverity::Info,
                        LogSource::Studio,
                        format!("Downloaded a copy of the schematic: {}.", path.display()),
                    );
                }
                true
            }
            #[cfg(not(target_arch = "wasm32"))]
            // A question, not a failure: the reader chooses which version the
            // file keeps.
            Err(SchematicIoError::ChangedOnDisk { path, found }) => {
                self.record(
                    LogSeverity::Warning,
                    LogSource::Studio,
                    format!(
                        "Not saved: {} changed on disk after it was opened here.",
                        file_label(&path)
                    ),
                );
                self.platform.changed_schematic_file = Some(ChangedSchematicFile { path, found });
                false
            }
            Err(e) => {
                self.report_failure(
                    "Schematic not saved",
                    format!("{} could not be written. {e}.", file_label(path)),
                );
                false
            }
        }
    }

    /// Save the standalone schematic to its file, or ask where when it has
    /// none. Returns whether it was written.
    pub(crate) fn save_schematic_with_io(&mut self, io: &(impl FileWorkflowIo + ?Sized)) -> bool {
        if let Some(path) = self.model.schematic.session.current_file.clone() {
            self.save_schematic_to_path_with_io(&path, false, io)
        } else {
            self.save_schematic_as_with_io(io)
        }
    }

    /// Ask where to save the standalone schematic, then write it there.
    /// Returns whether it was written.
    pub(crate) fn save_schematic_as_with_io(
        &mut self,
        io: &(impl FileWorkflowIo + ?Sized),
    ) -> bool {
        let default_name =
            file_workflow::schematic_save_dialog_default_name(&self.model, &self.platform);

        match io.show_save_dialog(default_name.as_deref()) {
            Ok(path) => self.save_schematic_to_path_with_io(&path, true, io),
            #[cfg(not(target_arch = "wasm32"))]
            Err(SchematicIoError::Cancelled) => {
                // User cancelled - no message needed
                false
            }
            Err(e) => {
                self.report_failure("Schematic not saved", format!("{e}."));
                false
            }
        }
    }
}

/// Closing the open project without saving it, and opening the project the
/// restored session holds at startup: the project's phases over its own
/// parts, with the shell's steps between them, in the order each has always
/// run.
impl AppState {
    /// Close the open project without saving it, leaving the reader at
    /// `destination`. Returns whether it closed.
    pub(crate) fn close_project_discard(&mut self, destination: ProjectCloseDestination) -> bool {
        let ProjectCloseDestination::SafeMode(options) = destination else {
            return close_project_discard(self, destination);
        };
        match enter_safe_mode(self, options) {
            Ok(()) => true,
            Err(error) => {
                self.model.report_failure("Safe mode did not start", error);
                false
            }
        }
    }

    /// Bind the project the restored session holds, then apply Projects and
    /// files ▸ On startup. Called once the session and preferences are
    /// restored, because the choice is read from them. A session saved after
    /// Close Project starts with no project whichever is chosen.
    /// The project RSpice ended with, when it ended without closing, is opened
    /// in place of the session's, whichever is chosen.
    pub(crate) fn open_session_project(&mut self) {
        #[cfg(not(target_arch = "wasm32"))]
        let left_open = self.open_project_left_open();
        #[cfg(target_arch = "wasm32")]
        let left_open = false;
        if !left_open {
            services_access::initialize_from_session(self);
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            if !left_open {
                self.apply_startup_project_choice();
            }
            rspice_app_services::workbench::app_state::session::autosave::start_left_project_search(
                self, None,
            );
        }
    }

    /// Open the recovered project the reader chose, which has no file, in
    /// place of the open one: all it holds is unsaved work. Returns whether
    /// it opened.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn open_chosen_left_project(&mut self) -> bool {
        use rspice_app_services::workbench::app_state::session::autosave;
        use rspice_app_services::workbench::lifecycle::project_lifecycle;
        let Some(left) = self.platform.left_projects.chosen.take() else {
            return false;
        };
        let transaction = match project_lifecycle::begin_project_replacement(self) {
            Ok(transaction) => transaction,
            Err(error) => {
                lifecycle_error(self, error, "Project open blocked");
                return false;
            }
        };
        let opened = self.apply_loaded_project_authorized(
            *left.project,
            ProjectLoadOrigin::Recovered(left.autosave.project_name()),
            None,
            transaction,
        );
        if opened {
            project_lifecycle::hold_as_never_saved(self);
            autosave::recovered_work_kept(&mut self.platform, left.autosave);
        }
        opened
    }

    /// Open the project a window had open when RSpice ended without closing,
    /// which looks for the work that window left. Returns whether it is open.
    /// One RSpice ended with again right after it was opened so is left
    /// closed, since it may be what ends RSpice, and so is the session's older
    /// project.
    #[cfg(not(target_arch = "wasm32"))]
    fn open_project_left_open(&mut self) -> bool {
        use rspice_app_services::services::open_windows::LeftOpen;

        match self.platform.left_open.take() {
            None => false,
            Some(LeftOpen::Open(path)) => {
                let window = self.platform.open_window.clone();
                let opening_again = |opening| {
                    if let Some(window) = &window {
                        window.opening_again(opening);
                    }
                };
                opening_again(true);
                let opened = self.load_project_from_path(&path);
                opening_again(false);
                if opened {
                    self.record(
                        LogSeverity::Warning,
                        LogSource::Studio,
                        format!(
                            "RSpice did not close properly last time. It opened {} again, which \
                             was open then.",
                            path.display()
                        ),
                    );
                }
                opened
            }
            Some(LeftOpen::LeaveClosed(path)) => {
                self.record(
                    LogSeverity::Warning,
                    LogSource::Studio,
                    format!(
                        "RSpice ended twice without closing properly while {} was open, so it was \
                         not opened this time. It is still in the recent files.",
                        path.display()
                    ),
                );
                if self.model.workspace.content.project.path.is_some() {
                    close_project_discard(self, ProjectCloseDestination::EmptyWorkbench);
                }
                false
            }
        }
    }

    /// "Start with no project" closes the reopened project when that loses
    /// nothing, as Close Project would without asking. Unsaved work keeps it
    /// open. Desktop only: the browser binds its project file after startup,
    /// once its storage answers, so there is nothing settled to close here.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn apply_startup_project_choice(&mut self) {
        if project_workflow::startup_keeps_project(&self.model, &self.platform) {
            return;
        }
        if self.closing_loses_nothing() {
            close_project_discard(self, ProjectCloseDestination::EmptyWorkbench);
        } else {
            project_workflow::report_startup_project_kept(&mut self.model, &self.platform);
        }
    }
}

/// The close every route shares. The empty project left open is built off
/// to the side; the previous project's execution context is retired under
/// the close's announcement before the empty project is installed with the
/// drawing the editor opens on; the editor takes that drawing, the empty
/// project takes the session's first plan and model catalog, the features
/// let go of what they kept of the closed project, and the reader lands on
/// the no-project screen, where the project of a live session's host opens
/// next if that is what the close made room for.
///
/// The latest runs go into the project's file first, while the project is
/// whole. When they cannot, the project stays open and what is lost is asked
/// about, as unsaved work, the next time.
fn close_project_discard(state: &mut AppState, destination: ProjectCloseDestination) -> bool {
    if project_workflow::refuse_project_close(&mut state.model, &mut state.workbench) {
        return false;
    }
    #[cfg(not(target_arch = "wasm32"))]
    if let Err(error) = project_lifecycle::keep_results_before_leaving(state) {
        state.prompt_warning(format!(
            "The project stays open because its latest results could not be written: {error}"
        ));
        return false;
    }
    let ClosedProject {
        library_manager,
        workspace,
        announcement,
    } = project_workflow::build_closed_project(&state.model);
    let schematic = state.new_schematic_document();
    state.replace_project_execution_context(announcement);
    project_workflow::install_project_drawing(
        &mut state.model,
        library_manager,
        workspace,
        schematic,
    );
    state.design.schematic_snap = state.model.schematic.session.editor.snap_engine.clone();
    state.bump_active_schematic_epoch();
    project_workflow::settle_closed_project(&mut state.model, &mut state.platform);
    services_access::mark_project_closed(state);
    state.project.project_launcher_open = false;
    state.workbench.activate(Workspace::Project);
    if destination == ProjectCloseDestination::HostsProject {
        state.workbench.outbox.push(requests::OpenHostsProject);
    }
    true
}

/// Opening a project read from a file, a browser import or binding, or the
/// host of a live session, in place of the open one: the project's phases over
/// its own parts, with the shell's steps between them, in the order the open
/// has always run.
impl AppState {
    /// Replace the open project with `project`, read from `origin` under the
    /// replacement `transaction` reserved for it, and accept it under
    /// `binding`. Returns whether it opened.
    pub(crate) fn apply_loaded_project_authorized(
        &mut self,
        project: ProjectSnapshot,
        origin: ProjectLoadOrigin<'_>,
        binding: Option<PersistenceBinding>,
        transaction: TransactionId,
    ) -> bool {
        // A Verilog-A source kept in files is read from them, so the project
        // opens on what the disk holds. The text the project file keeps is
        // what it holds where that text is an unsaved edit, as in a copy of
        // recovered work, and when a file cannot be read.
        let mut project = project;
        if !self.platform.results_elsewhere.is_empty() {
            project
                .file
                .warn_of_missing_results(&self.platform.results_elsewhere);
        }
        #[cfg(target_arch = "wasm32")]
        let unread: Vec<String> = Vec::new();
        #[cfg(not(target_arch = "wasm32"))]
        let unread = {
            let folder = project
                .file
                .workspace
                .project
                .data_root()
                .map(std::path::Path::to_path_buf);
            rspice_app_state::state::workspace::read_source_files(
                &mut project.file.workspace.project_sources,
                folder.as_deref(),
            )
            .problems
        };
        let lifecycle = LifecycleParts {
            model: &mut self.model,
            platform: &mut self.platform,
            workspace: self.workbench.workspace,
            presentation: &*self.results.results,
        };
        let Some(LoadedProject {
            announcement,
            install,
            restore,
        }) = project_workflow::prepare_loaded_project(
            lifecycle,
            &mut self.workbench,
            project,
            origin,
            transaction,
        )
        else {
            return false;
        };
        self.replace_project_execution_context(announcement);
        project_workflow::install_loaded_project(&mut self.model, install);
        self.restore_active_schematic_from_workspace();
        let OpenedProject {
            result_signal_sets,
            accepted_baseline,
            mut report,
        } = project_workflow::restore_loaded_simulation(&mut self.model, restore);
        report.needs_a_look.extend(unread);
        self.restore_result_signal_sets(result_signal_sets);
        rspice_app_results::workbench::documents::result_document::forget_replaced_project(
            &mut self.results_parts(),
        );
        project_workflow::report_opened_project(
            &mut self.model,
            &mut self.platform,
            origin,
            report,
        );
        self.model.report_missing_model_files();
        services_access::accept_loaded_project(self, accepted_baseline, binding);
        // What the stored rule deck holds that this build does not apply, on the
        // page before anything is checked under it.
        self.publish_rule_deck_issues();
        true
    }

    /// Open the project the browser read: a copy imported from a picked
    /// file, or the project a browser binding opened, whose binding is then
    /// settled. Returns whether it opened.
    #[cfg(target_arch = "wasm32")]
    pub(crate) fn open_browser_project(&mut self, open: BrowserProjectOpen) -> bool {
        match open {
            BrowserProjectOpen::Import {
                project,
                name,
                transaction,
            } => self.apply_loaded_project_authorized(
                project,
                ProjectLoadOrigin::BrowserImport(&name),
                None,
                transaction,
            ),
            BrowserProjectOpen::Canonical(open) => {
                let opened = self.apply_loaded_project_authorized(
                    open.project,
                    ProjectLoadOrigin::BrowserCanonical(&open.display_name),
                    Some(open.binding.clone()),
                    open.transaction,
                );
                project_workflow::settle_browser_canonical_open(
                    &self.model,
                    &mut self.platform,
                    opened,
                    open.handle_id,
                    open.display_name,
                    open.binding,
                )
            }
        }
    }

    /// Open the project file the reader picks in place of the open project.
    /// Returns whether it opened.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn open_project(&mut self) -> bool {
        match rspice_app_services::io::show_open_project_dialog() {
            Ok(path) if rspice_app_services::io::project_pack::is_pack(&path) => {
                self.open_pack(path)
            }
            Ok(path) => self.load_project_from_path(&path),
            Err(ProjectIoError::Cancelled) => false,
            Err(error) => {
                self.report_failure("Project open failed", error.to_string());
                false
            }
        }
    }

    /// Ask the browser for a project file to open in place of the open
    /// project. Returns whether the picker opened.
    #[cfg(target_arch = "wasm32")]
    pub(crate) fn open_project(&mut self) -> bool {
        self.open_browser_file(false)
    }

    /// Opening as a copy must never retain a handle to the original file.
    #[cfg(target_arch = "wasm32")]
    pub(crate) fn open_browser_file(&mut self, as_copy: bool) -> bool {
        let transaction =
            match rspice_app_services::workbench::lifecycle::project_lifecycle::begin_project_replacement(self) {
                Ok(transaction) => transaction,
                Err(error) => {
                    lifecycle_error(self, error, "Project open blocked");
                    return false;
                }
            };
        let context =
            rspice_app_services::workbench::lifecycle::project_lifecycle::browser_operation_context(
                &self.model,
                &self.platform,
            );
        match project_workflow::start_browser_project_import(transaction, context, as_copy) {
            Ok(()) => {
                self.prompt("Choose an RSpice project file to open.");
                true
            }
            Err(error) => {
                rspice_app_services::workbench::lifecycle::project_lifecycle::cancel_transaction(
                    &mut self.platform,
                );
                self.report_failure("Project open failed", error);
                false
            }
        }
    }

    /// Open a project dropped on the browser window, from the bytes the drop
    /// handed over, in place of the open project. The browser gives a drop no
    /// file to save back to, so its first save asks where, offering the
    /// dropped file's name. Returns whether it opened.
    #[cfg(target_arch = "wasm32")]
    pub(crate) fn open_dropped_project(&mut self, path: &std::path::Path, bytes: &[u8]) -> bool {
        let name = path.file_name().map_or_else(
            || path.display().to_string(),
            |name| name.to_string_lossy().into_owned(),
        );
        let transaction =
            match rspice_app_services::workbench::lifecycle::project_lifecycle::begin_project_replacement(self) {
                Ok(transaction) => transaction,
                Err(error) => {
                    lifecycle_error(self, error, "Project open blocked");
                    return false;
                }
            };
        let project = std::str::from_utf8(bytes)
            .map_err(|error| error.to_string())
            .and_then(|text| {
                rspice_app_services::io::project_io::load_project_text(text, None)
                    .map_err(|error| error.to_string())
            });
        match project {
            Ok(project) => self.open_browser_project(BrowserProjectOpen::Import {
                project,
                name,
                transaction,
            }),
            Err(error) => {
                rspice_app_services::workbench::lifecycle::project_lifecycle::cancel_transaction(
                    &mut self.platform,
                );
                self.report_failure(
                    "Project open failed",
                    format!("{name} could not be read: {error}"),
                );
                false
            }
        }
    }

    /// Open another version of the open project, which its file `binding`
    /// has already. Returns whether it opened.
    #[cfg(target_arch = "wasm32")]
    pub(crate) fn open_browser_version(
        &mut self,
        project: ProjectSnapshot,
        binding: PersistenceBinding,
        transaction: TransactionId,
    ) -> bool {
        let PersistenceBinding::Browser {
            handle_id,
            binding: kept,
        } = &binding;
        let (handle_id, name) = (*handle_id, kept.display_name.clone());
        let origin = ProjectLoadOrigin::BrowserCanonical(&name);
        let opened = self.apply_loaded_project_authorized(
            project,
            origin,
            Some(binding.clone()),
            transaction,
        );
        opened
            && project_workflow::settle_browser_canonical_open(
                &self.model,
                &mut self.platform,
                opened,
                handle_id,
                name,
                binding,
            )
    }

    /// Reopen the recent project the browser keeps under `path`, through the
    /// file handle it kept, in place of the open project. Returns whether the
    /// read started.
    #[cfg(target_arch = "wasm32")]
    pub(crate) fn open_browser_recent(&mut self, path: &std::path::Path) -> bool {
        let Some(recent) = rspice_app_services::services::recent_files::BrowserRecent::of(path)
        else {
            self.report_failure(
                "Project open failed",
                format!(
                    "{} is not a project this browser keeps. Open it with Open project.",
                    path.display()
                ),
            );
            return false;
        };
        let transaction =
            match rspice_app_services::workbench::lifecycle::project_lifecycle::begin_project_replacement(self) {
                Ok(transaction) => transaction,
                Err(error) => {
                    lifecycle_error(self, error, "Project open blocked");
                    return false;
                }
            };
        let context =
            rspice_app_services::workbench::lifecycle::project_lifecycle::browser_operation_context(
                &self.model,
                &self.platform,
            );
        match project_workflow::start_browser_recent_open(transaction, context, &recent) {
            Ok(()) => {
                self.prompt(format!("Opening {}\u{2026}", recent.file_name));
                true
            }
            Err(error) => {
                rspice_app_services::workbench::lifecycle::project_lifecycle::cancel_transaction(
                    &mut self.platform,
                );
                self.report_failure("Project open failed", error);
                false
            }
        }
    }

    /// Open the project at `path` in place of the open project. Returns
    /// whether it opened.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn load_project_from_path(&mut self, path: &std::path::Path) -> bool {
        let transaction =
            match rspice_app_services::workbench::lifecycle::project_lifecycle::begin_project_replacement(self) {
                Ok(transaction) => transaction,
                Err(error) => {
                    lifecycle_error(self, error, "Project open blocked");
                    return false;
                }
            };
        match rspice_app_services::workbench::lifecycle::project_lifecycle::read_native_binding(
            path,
        ) {
            Ok((project, binding)) => self.open_read_project(project, binding, transaction),
            Err(error) => {
                rspice_app_services::workbench::lifecycle::project_lifecycle::cancel_transaction(
                    &mut self.platform,
                );
                rspice_app_services::workbench::app_state::session::autosave::start_unopened_project_search(&mut self.platform, path, error.to_string());
                let mut message = error.to_string();
                if error.cause().is_some()
                    && let Some(way_back) = self.damaged_file_checkpoint_page(path)
                {
                    message.push(' ');
                    message.push_str(way_back);
                }
                self.report_failure_with_cause("Project open failed", message, error.cause());
                false
            }
        }
    }

    /// Open `project`, read from the file `binding` names, in place of the
    /// open one.
    #[cfg(not(target_arch = "wasm32"))]
    fn open_read_project(
        &mut self,
        project: ProjectSnapshot,
        binding: PersistenceBinding,
        transaction: TransactionId,
    ) -> bool {
        let path = binding.canonical_path.clone();
        self.apply_loaded_project_authorized(
            project,
            ProjectLoadOrigin::PersistentPath(&path),
            Some(binding),
            transaction,
        )
    }

    /// Open the project file at `path` in place of the open project, once
    /// `put` has put another version of it there. The version before is kept as
    /// a checkpoint. When the new one does not open, `put_back` brings the one
    /// before back, and the open project stays.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn open_replaced_project<T>(
        &mut self,
        path: &std::path::Path,
        put: impl FnOnce(&mut Self) -> Result<T, String>,
        put_back: impl FnOnce(T) -> Result<(), String>,
    ) -> Result<T, String> {
        use rspice_app_services::workbench::lifecycle::project_checkpoint;

        let transaction = project_lifecycle::begin_project_replacement(self)
            .map_err(|error| format!("The project stays open: {error}."))?;
        let budget = project_checkpoint::budget_bytes(&self.model);
        let kept = project_checkpoint::before_replacing(path, budget);
        let put = match kept.and_then(|()| put(self)) {
            Ok(put) => put,
            Err(why) => {
                project_lifecycle::cancel_transaction(&mut self.platform);
                return Err(why);
            }
        };
        let why = match project_lifecycle::read_native_binding(path) {
            Ok((project, binding)) => {
                if self.open_read_project(project, binding, transaction) {
                    return Ok(put);
                }
                "This version could not be opened.".to_owned()
            }
            Err(error) => format!("This version could not be opened: {error}."),
        };
        project_lifecycle::cancel_transaction(&mut self.platform);
        Err(match put_back(put) {
            Ok(()) => why,
            Err(left) => format!("{why} {left}"),
        })
    }

    /// Open the last session's project as its file holds it now, where the
    /// file changed since RSpice last closed.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn open_changed_session_project(
        &mut self,
        project: ProjectSnapshot,
        binding: PersistenceBinding,
    ) {
        use rspice_app_services::workbench::lifecycle::project_lifecycle;
        let path = binding.canonical_path.clone();
        match project_lifecycle::begin_project_replacement(self) {
            Ok(transaction) => {
                if self.open_read_project(project, binding, transaction) {
                    self.model.report_warning(
                        "Project file changed",
                        format!(
                            "{} changed since RSpice last closed, so it was opened as it is now.",
                            path.display()
                        ),
                    );
                }
            }
            Err(error) => lifecycle_error(self, error, "Project open blocked"),
        }
    }

    /// Where the reader opens a checkpoint of the damaged project file at
    /// `path` in its place, said as what to do: History when it is the open
    /// project's own file, the launcher's Recovery page when it is a recent
    /// project; nothing when the file keeps no checkpoint, or no page lists
    /// them (the offer to open one, which follows, is then the only way).
    #[cfg(not(target_arch = "wasm32"))]
    fn damaged_file_checkpoint_page(&self, path: &std::path::Path) -> Option<&'static str> {
        let same = |other: &std::path::Path| {
            other == path
                || std::fs::canonicalize(other)
                    .ok()
                    .zip(std::fs::canonicalize(path).ok())
                    .is_some_and(|(other, path)| other == path)
        };
        let kept = rspice_app_services::workbench::lifecycle::project_checkpoint::list_beside(path)
            .is_ok_and(|catalog| !catalog.checkpoints.is_empty());
        if !kept {
            return None;
        }
        if self
            .platform
            .project_lifecycle
            .canonical_native_path()
            .is_some_and(same)
        {
            return Some("Restore its latest checkpoint from History.");
        }
        self.platform
            .recent_files
            .iter()
            .any(|recent| {
                recent.kind == rspice_app_services::services::recent_files::RecentKind::Project
                    && same(&recent.path)
            })
            .then_some("Open its latest checkpoint from the launcher's Recovery page.")
    }
}

/// Closing a document or the project, or reverting the active document:
/// the refusals answered, the review asked for, and the close carried out
/// at once when it loses nothing.
impl AppState {
    /// Ask the reader to review reverting the active document to what its
    /// project last saved. Returns whether the review opened.
    pub(crate) fn request_revert_active_document(&mut self) -> bool {
        // A file of a deck on disk in front reverts on its own, once the
        // reader agrees, as a step Undo takes back.
        #[cfg(not(target_arch = "wasm32"))]
        if self.workbench.workspace == Workspace::Netlist
            && let Some(question) =
                rspice_app_code::workbench::documents::deck_files::discard::DeckChoice::reverting(
                    &self.code.netlist,
                )
        {
            if self.code.deck_choice.is_none() {
                self.code.deck_choice = Some(Box::new(question));
            }
            return true;
        }
        if self.external_work() && self.workbench.workspace == Workspace::Netlist {
            let refusal = self
                .workbench
                .messages()
                .text(rspice_app_workbench::workbench::localization::MessageId::NetlistRevertProjectWithEditedFiles);
            self.prompt_warning(refusal);
            return false;
        }
        match rspice_app_services::workbench::lifecycle::project_lifecycle::prepare_revert_active_document(self) {
            Ok(token) => {
                self.workbench.project_review_dialog.show_revert(token);
                true
            }
            Err(error) => {
                lifecycle_error(self, error, "Revert review unavailable");
                false
            }
        }
    }

    /// Close the active document; the project keeps its data. Returns
    /// whether it closed.
    pub(crate) fn close_active_document(&mut self) -> bool {
        match crate::workbench::app_state::services_access::close_active_document(self) {
            Ok(()) => {
                self.prompt("Closed the document; the project keeps its data.");
                true
            }
            Err(error) => {
                lifecycle_error(self, error, "Close document failed");
                false
            }
        }
    }

    /// Close the project, asking first only when something would be lost: an
    /// unsaved document or model candidate, or a local run that has to stop. A
    /// clean, idle project closes at once. Either way the close leaves the
    /// application on the no-project landing, not in the project launcher.
    pub(crate) fn request_close_project(&mut self) -> bool {
        if self.wait_for_deck_save() {
            return false;
        }
        if !self.platform.project_lifecycle.is_open() {
            lifecycle_error(
                self,
                ProjectLifecycleError::NoProject,
                "Close project unavailable",
            );
            return false;
        }
        self.request_close(ProjectCloseDestination::EmptyWorkbench)
    }

    /// Close what is open and leave the reader at `destination`, asking what
    /// [`Self::request_close_project`] asks. Returns whether it closed or
    /// asked.
    pub(crate) fn request_close(&mut self, destination: ProjectCloseDestination) -> bool {
        if self.wait_for_deck_save() {
            return false;
        }
        if hold_before_leaving(self, ConfirmationAction::CloseProject(destination), None) {
            return true;
        }
        if self.closing_loses_nothing() {
            return self.close_project_discard(destination);
        }
        self.review_close(destination);
        true
    }

    /// Whether closing the open project loses nothing: no unsaved document or
    /// model candidate, no text a field refused and still holds, no
    /// configuration edits left unapplied, and no local run that would have to
    /// stop. A project never saved to a file always has something to lose.
    pub(crate) fn closing_loses_nothing(&self) -> bool {
        !self.external_work()
            && self.shell.left_out.is_none()
            && !self.model.simulation.execution.has_active_execution()
            && !ModelsPort::model_editor_has_unsaved_changes(&*self.models)
            && !self
                .project
                .configuration
                .is_dirty(&self.model.workspace.content.configuration_sets)
            && rspice_app_services::workbench::lifecycle::project_lifecycle::dirty_documents_fresh(
                self,
            )
            .is_empty()
    }
}

/// Reverting the active document to what its project last saved, answered
/// from the revert review: the shell's revert over the whole project, then
/// the project's report of it.
impl AppState {
    /// Revert the document `token` reviewed. Returns whether it was reverted.
    pub(crate) fn confirm_revert_active_document(&mut self, token: &RevertReviewToken) -> bool {
        let reverted = services_access::confirm_revert_active_document(self, token);
        project_workflow::report_revert(&mut self.model, &mut self.workbench, token, reverted)
    }
}

/// Saving the open project: the inspector's pending inline edit committed
/// before the save reads the drawing, and again after the desktop's save
/// dialog, then the project's save over its parts.
impl AppState {
    /// Save `scope` of the open project where it saves: its own file, a file
    /// the reader picks, or the browser's. Returns how the save went.
    pub(crate) fn save_project_scope(&mut self, scope: SaveScope) -> SaveRequestOutcome {
        #[cfg(not(target_arch = "wasm32"))]
        if self.shell.project_save.is_some()
            || self.code.file_save.is_some()
            || self.code.save_as_task.is_some()
            || self.code.held_source_save.is_some()
            || self.code.utf8_question.is_some()
        {
            let message = ProjectLifecycleError::TransactionInProgress.to_string();
            self.prompt_warning(message.clone());
            return SaveRequestOutcome::Failed(message);
        }
        // Text the inspector refuses stays in its field, and everything else
        // is saved. The command that saves names the field.
        let _ = self.commit_inline_component_edit();
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(asked) = self
            .hold_save_for_changed_sources()
            .or_else(|| self.hold_save_for_utf8())
        {
            return asked;
        }
        #[cfg(not(target_arch = "wasm32"))]
        if rspice_app_code::workbench::documents::deck_files::unsaved_files(&self.code.netlist) > 0
        {
            let transaction = TransactionId::new();
            let started = self.code.start_file_save(
                rspice_app_code::workbench::documents::deck_files::SaveScope::Unsaved,
                Some(transaction),
                self.workbench.messages(),
            );
            let written = match started {
                Err(why) => Err(why),
                Ok(()) => match self.code.poll_file_save() {
                    None => return SaveRequestOutcome::CanonicalPending(transaction),
                    Some(written) => written,
                },
            };
            return self.save_after_files(scope, written);
        }
        self.save_after_files(scope, Ok(Vec::new()))
    }

    /// Whether a save is still being written, which says how it went once it
    /// is done.
    pub(crate) fn save_is_running(&self) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        return self.shell.project_save.is_some()
            || self.code.file_save.is_some()
            || self.platform.results_save.is_some();
        #[cfg(target_arch = "wasm32")]
        false
    }

    /// After what the status line says of a save, name the field whose text
    /// it left out, if there is one.
    pub(crate) fn say_left_out(&mut self) {
        let Some(left_out) = self.shell.left_out.clone() else {
            return;
        };
        let said = self.workbench.prompt.as_ref().map(|said| said.text.trim());
        let text = match said {
            Some(said) if said.contains(&left_out) => return,
            Some(said) => format!("{}. {left_out}", said.trim_end_matches('.')),
            None => left_out,
        };
        self.workbench.prompt_warning(text);
    }

    /// Save the project once the open decks' files are `written`: the paths
    /// saved, or why one was not. A deck that could not be written does not
    /// keep the project from being saved. The reader is told of it, and what
    /// waits on the save does not go on.
    fn save_after_files(
        &mut self,
        scope: SaveScope,
        written: Result<Vec<String>, String>,
    ) -> SaveRequestOutcome {
        match written {
            Ok(external) => self.save_beside_files(scope, external, true),
            #[cfg(not(target_arch = "wasm32"))]
            Err(why) => {
                let saved = self.save_beside_files(scope, Vec::new(), false);
                self.files_failed(&why);
                match saved {
                    SaveRequestOutcome::CanonicalComplete => SaveRequestOutcome::Failed(why),
                    saved => saved,
                }
            }
            #[cfg(target_arch = "wasm32")]
            Err(why) => SaveRequestOutcome::Failed(why),
        }
    }

    /// Save the project beside the files `external` just written. With
    /// `all_written` false a file is still unsaved, and the reader is told
    /// so by the caller.
    fn save_beside_files(
        &mut self,
        scope: SaveScope,
        external: Vec<String>,
        all_written: bool,
    ) -> SaveRequestOutcome {
        #[cfg(not(target_arch = "wasm32"))]
        if !external.is_empty() {
            self.log_saved_files(&external);
            // The user can edit while a file worker runs. Take what the
            // inspector holds before even deciding whether the project is
            // clean.
            let _ = self.commit_inline_component_edit();
        }
        #[cfg(target_arch = "wasm32")]
        let _ = (external, all_written);
        // A symbol in front is checked with every save, so the Problems page
        // states what the save wrote. The checks are advice: whatever they
        // find, the save goes ahead.
        if self.workbench.workspace == Workspace::Design
            && self.model.workspace.content.active_view_type() == Some(ViewType::Symbol)
        {
            let facts = self.slot_facts();
            run_active_symbol_pin_checks(&mut self.model, facts);
        }
        // A save with nothing changed writes nothing, and says so. The latest
        // runs, which keep themselves, are written all the same.
        #[cfg(not(target_arch = "wasm32"))]
        {
            // The decks' files are the whole save when no project is open,
            // when they are all that changed in a project open read-only, or
            // when they are all there is to a project that has no file yet.
            let files_only = (!external.is_empty() || !all_written)
                && if !self.platform.project_lifecycle.is_open() {
                    true
                } else if self.model.safe_mode.project_read_only() {
                    !has_unsaved_changes_fresh(self)
                } else {
                    project_lifecycle::holds_only_deck_files(self)
                };
            if files_only || project_lifecycle::nothing_to_save(self) {
                if !files_only {
                    let _ = project_lifecycle::keep_results_now(self);
                }
                let wrote = !external.is_empty();
                (self.platform.project_lifecycle).saved_without_its_file(wrote);
                if !external.is_empty() {
                    self.prompt(format!("Saved {}", external.join(", ")));
                } else if all_written {
                    self.prompt("Nothing to save");
                }
                return SaveRequestOutcome::CanonicalComplete;
            }
        }
        save_scope_for_platform(self, scope)
    }

    /// Replace the session with a blank default project.
    #[cfg(test)]
    pub(crate) fn create_new_project(&mut self) {
        let _ = self.create_new_project_with(&NewProjectParams::default());
    }

    /// Save the whole open project to `path`, as the reader picked it.
    /// Returns whether it was written.
    #[cfg(all(not(target_arch = "wasm32"), test))]
    pub(crate) fn save_project_to_path(&mut self, path: &std::path::Path) -> bool {
        self.save_project_scope_to(
            SaveScope::AllDocuments,
            path,
            DestinationAuthority::UserSelected,
        )
        .is_ok()
    }

    /// Save `scope` of the open project to `path` under `authority`.
    #[cfg(all(not(target_arch = "wasm32"), test))]
    pub(crate) fn save_project_scope_to(
        &mut self,
        scope: SaveScope,
        path: &std::path::Path,
        authority: DestinationAuthority,
    ) -> Result<(), String> {
        save_native_scope(self, scope, path, authority, None)
    }

    /// Save a copy of the open project through the browser. Returns whether
    /// the save started.
    #[cfg(target_arch = "wasm32")]
    pub(crate) fn save_project_copy_in_browser(&mut self) -> bool {
        project_workflow::save_project_copy_in_browser(save_parts(self))
    }

    /// Take the browser save that finished since the last frame, if one
    /// did, over the save's parts. Returns what the save continues with.
    #[cfg(target_arch = "wasm32")]
    pub(crate) fn poll_browser_project_save(&mut self) -> Option<SaveContinuationEvent> {
        project_workflow::poll_browser_project_save(save_parts(self))
    }
}

/// A save whose results are kept beside its file before the file is written.
#[cfg(not(target_arch = "wasm32"))]
impl AppState {
    /// Run the first checks of the kept results a project open or a save left, and read again
    /// each run whose check ended, or say which cannot be read. While any runs, asks for the
    /// frames that show how far it got.
    pub(crate) fn poll_segment_checks(&mut self, ctx: &egui::Context) {
        let checks = rspice_app_services::io::result_segments::poll_segment_checks(
            &mut self.model.simulation,
            &mut self.platform.segment_checks,
        );
        if let Some(warning) =
            rspice_formats::project_results::runs_without_results_warning(&checks.unread)
        {
            self.model
                .report_warning(rspice_project::RESULTS_DID_NOT_OPEN, warning);
        }
        if checks.running {
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
        }
    }

    /// Finish the save whose results have been kept since the last frame, if one has: write
    /// its file, or say why it was not written. Returns what the save continues with. While
    /// the results are still being kept, asks for the frame that shows how far it got.
    pub(crate) fn poll_results_save(
        &mut self,
        ctx: &egui::Context,
    ) -> Option<SaveContinuationEvent> {
        self.platform.results_save.as_ref()?;
        // The results' own write says nothing when it works, and a failure
        // once, as its own.
        if let Some((transaction, written)) = project_lifecycle::take_finished_results_write(self) {
            return Some(match written {
                Ok(()) => SaveContinuationEvent::Saved(transaction),
                Err(error) => SaveContinuationEvent::Failed(transaction, error.to_string()),
            });
        }
        let Some((save, outcome)) =
            project_lifecycle::take_finished_results_save(&mut self.platform)
        else {
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
            return None;
        };
        let transaction = save.transaction;
        if let AfterResultsKept::Save {
            scope: SaveScope::Results,
            path,
            ..
        } = &save.then
        {
            return Some(match outcome {
                Err(rspice_results::store_reader::PlaceError::Cancelled) => {
                    SaveContinuationEvent::Cancelled(transaction)
                }
                Err(rspice_results::store_reader::PlaceError::Io(error)) => {
                    let error = ProjectLifecycleError::Persistence(
                        rspice_project::persistence::PersistenceError::Platform(format!(
                            "the results could not be kept beside the project: {error}"
                        )),
                    );
                    let message = error.to_string();
                    project_lifecycle::results_write_failed(self, &error);
                    SaveContinuationEvent::Failed(transaction, message)
                }
                Ok(()) => {
                    project_lifecycle::start_results_write(self, path);
                    ctx.request_repaint_after(std::time::Duration::from_millis(100));
                    return None;
                }
            });
        }
        // A save to the project's own file is written off the frame too, under
        // the transaction it holds.
        if outcome.is_ok()
            && let AfterResultsKept::Save {
                scope,
                path,
                authority,
                over,
            } = &save.then
            && writes_off_the_frame(*scope, *authority)
        {
            match self.start_project_save(path, over.as_ref(), Some(transaction)) {
                Some(SaveRequestOutcome::CanonicalPending(_)) => return None,
                Some(SaveRequestOutcome::Failed(why)) => {
                    project_lifecycle::cancel_transaction_if(&mut self.platform, transaction);
                    return Some(SaveContinuationEvent::Failed(transaction, why));
                }
                _ => {}
            }
        }
        project_lifecycle::cancel_transaction_if(&mut self.platform, transaction);
        Some(match outcome {
            Err(rspice_results::store_reader::PlaceError::Cancelled) => {
                self.record(
                    LogSeverity::Info,
                    LogSource::Studio,
                    "The save was cancelled: the project file was left as it was, and the \
                     project keeps its unsaved changes.",
                );
                SaveContinuationEvent::Cancelled(transaction)
            }
            Err(rspice_results::store_reader::PlaceError::Io(error)) => {
                let message = format!("the results could not be kept beside the project: {error}");
                self.model.report_failure_about(
                    NoticeSubject::ProjectSave,
                    "Project save failed",
                    message.clone(),
                );
                SaveContinuationEvent::Failed(transaction, message)
            }
            Ok(()) => match save.then {
                AfterResultsKept::Save {
                    scope,
                    path,
                    authority,
                    over,
                } => match save_native_scope(self, scope, &path, authority, over.as_ref()) {
                    Ok(()) => SaveContinuationEvent::Saved(transaction),
                    Err(error) => SaveContinuationEvent::Failed(transaction, error),
                },
                AfterResultsKept::SaveCopy { path } => {
                    if self.write_project_copy(&path) {
                        SaveContinuationEvent::Saved(transaction)
                    } else {
                        SaveContinuationEvent::Failed(
                            transaction,
                            "the copy of the project was not written".to_owned(),
                        )
                    }
                }
            },
        })
    }

    /// Stop the save whose results are being copied: nothing of the copy is left, the project
    /// file is untouched and the project keeps its unsaved changes.
    pub(crate) fn cancel_results_save(&mut self) {
        if let Some(save) = &self.shell.project_save {
            save.cancel();
        }
        if let Some(placement) = self
            .platform
            .results_save
            .as_ref()
            .and_then(|save| save.placement())
        {
            placement.cancel();
        }
    }
}

/// Saving the project at another file, or a copy of it: the inspector's
/// pending edit committed, a guest in a live session refused what they may
/// not save, then the file the reader picks written.
impl AppState {
    /// Replace `over`, the version of the open project's file another writer
    /// saved, with this window's project, as the reader chose. The decks'
    /// files were written before that version was met.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn save_project_over(&mut self, path: &std::path::Path, over: SavedVersion) {
        let _ = save_scope_at(
            self,
            SaveScope::AllDocuments,
            path.to_path_buf(),
            DestinationAuthority::Canonical,
            Some(over),
        );
    }

    /// Save the open project at another file and carry on working in it: the
    /// same project, with its checkpoints and Undo. A browser without the file
    /// picker downloads it instead. Returns whether it saved, or, in the
    /// browser, whether the save started.
    pub(crate) fn save_project_as(&mut self) -> bool {
        let _ = self.commit_inline_component_edit();
        if let Some(message) = self.model.safe_mode.guest_save_refusal(false) {
            self.prompt_warning(message);
            return false;
        }
        let default_name =
            project_workflow::project_save_dialog_default_name(&self.model, &self.platform);

        #[cfg(not(target_arch = "wasm32"))]
        match rspice_app_services::io::show_save_project_dialog(Some(default_name.as_str())) {
            Ok(path) => self.save_project_as_to_path(&path),
            Err(ProjectIoError::Cancelled) => false,
            Err(error) => {
                self.report_failure("Project Save As failed", error.to_string());
                false
            }
        }

        #[cfg(target_arch = "wasm32")]
        {
            let _ = default_name;
            project_workflow::save_project_as_in_browser(save_parts(self))
        }
    }

    /// Save the project at `path` and carry on working there.
    ///
    /// It is the project's own save to a file the reader picked: the project
    /// keeps its identity, its checkpoints follow it and nothing is reloaded,
    /// so Undo carries on. The project location, the recent list, the window
    /// title and the saved session all name the new file; the file it came from
    /// keeps what was last saved to it.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn save_project_as_to_path(&mut self, path: &std::path::Path) -> bool {
        let then = AfterResultsKept::Save {
            scope: SaveScope::AllDocuments,
            path: path.to_path_buf(),
            authority: DestinationAuthority::UserSelected,
            over: None,
        };
        match project_lifecycle::begin_results_save(self, path, then) {
            // It is written once the results it names are kept beside it.
            Ok(Some(_)) => return true,
            Ok(None) => {}
            Err(error) => {
                save_error(self, error, "Project Save As failed");
                return false;
            }
        }
        save_native_scope(
            self,
            SaveScope::AllDocuments,
            path,
            DestinationAuthority::UserSelected,
            None,
        )
        .is_ok()
    }

    /// Write an independent copy of the open project where the reader picks
    /// and carry on in this one, or download one in the browser. Returns
    /// whether it was written, or, in the browser, whether the save started.
    pub(crate) fn save_project_copy(&mut self) -> bool {
        let _ = self.commit_inline_component_edit();
        if let Some(message) = self.model.safe_mode.guest_save_refusal(true) {
            self.prompt_warning(message);
            return false;
        }

        #[cfg(not(target_arch = "wasm32"))]
        {
            let default_name = format!(
                "{} copy.rspiceproj",
                project_workflow::project_save_dialog_default_name(&self.model, &self.platform)
                    .trim_end_matches(".rspiceproj")
            );
            match rspice_app_services::io::show_save_project_dialog(Some(default_name.as_str())) {
                Ok(path) => self.save_project_copy_to_path(&path),
                Err(ProjectIoError::Cancelled) => false,
                Err(error) => {
                    self.report_failure("Project copy failed", error.to_string());
                    false
                }
            }
        }

        #[cfg(target_arch = "wasm32")]
        self.save_project_copy_in_browser()
    }

    /// Write an independent copy of the project at `path`: a new project, its
    /// own identity and a history that starts there. The open project, its
    /// file and its Undo are untouched.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn save_project_copy_to_path(&mut self, path: &std::path::Path) -> bool {
        let then = AfterResultsKept::SaveCopy {
            path: path.to_path_buf(),
        };
        match project_lifecycle::begin_results_save(self, path, then) {
            Ok(Some(_)) => return true,
            Ok(None) => {}
            Err(error) => {
                lifecycle_error(self, error, "Project copy failed");
                return false;
            }
        }
        self.write_project_copy(path)
    }

    /// Write the copy at `path`, its results already kept beside it.
    #[cfg(not(target_arch = "wasm32"))]
    fn write_project_copy(&mut self, path: &std::path::Path) -> bool {
        if let Err(error) =
            rspice_app_services::workbench::lifecycle::project_lifecycle::save_project_copy_native(
                self, path,
            )
        {
            lifecycle_error(self, error, "Project copy failed");
            return false;
        }
        let file = path.file_name().map_or_else(
            || path.display().to_string(),
            |file| file.to_string_lossy().into_owned(),
        );
        self.prompt(format!("Saved a copy as {file}"));
        self.record(
            LogSeverity::Info,
            LogSource::Studio,
            format!("Saved a copy of the project at {}.", path.display()),
        );
        true
    }
}

/// Answer a lifecycle command that did not take effect.
///
/// A guard that refused the command (no project, a run in progress, another
/// operation pending) answers the gesture; a project that could not be read
/// or written is a failure the session records and tells the user about.
pub(super) fn lifecycle_error(state: &mut AppState, error: ProjectLifecycleError, context: &str) {
    project_workflow::report_lifecycle_error(
        &mut state.model,
        &mut state.workbench,
        error,
        context,
    );
}

/// [`lifecycle_error`] for a save of the project.
#[cfg(not(target_arch = "wasm32"))]
fn save_error(state: &mut AppState, error: ProjectLifecycleError, context: &str) {
    project_workflow::report_save_error(&mut state.model, &mut state.workbench, error, context);
}

#[cfg(not(target_arch = "wasm32"))]
fn save_scope_for_platform(state: &mut AppState, scope: SaveScope) -> SaveRequestOutcome {
    match project_workflow::native_save_destination(
        &mut state.model,
        &mut state.workbench,
        &state.platform,
    ) {
        Ok((path, authority)) => save_scope_at(state, scope, path, authority, None),
        Err(outcome) => outcome,
    }
}

/// Save `scope` to the settled file, off the frame where that can be:
/// `over` is the version another writer saved that the reader chose to
/// replace.
#[cfg(not(target_arch = "wasm32"))]
fn save_scope_at(
    state: &mut AppState,
    scope: SaveScope,
    path: std::path::PathBuf,
    authority: DestinationAuthority,
    over: Option<SavedVersion>,
) -> SaveRequestOutcome {
    let canonical_worker = writes_off_the_frame(scope, authority);
    // A project without results has no segments to place. Leave even the
    // file-presence and read-only checks to the worker in that case. Never
    // bypass an outstanding result write or a possible sidecar placement.
    if !canonical_worker
        || state.platform.results_save.is_some()
        || !state.model.simulation.retained.runs.is_empty()
        || !state
            .model
            .workspace
            .content
            .visualization_documents
            .is_empty()
    {
        let then = AfterResultsKept::Save {
            scope,
            path: path.clone(),
            authority,
            over: over.clone(),
        };
        match project_lifecycle::begin_results_save(state, &path, then) {
            Ok(Some(transaction)) => return SaveRequestOutcome::CanonicalPending(transaction),
            Ok(None) => {}
            Err(error) => {
                let message = error.to_string();
                save_error(state, error, "Project save failed");
                return SaveRequestOutcome::Failed(message);
            }
        }
    }
    if canonical_worker && let Some(outcome) = state.start_project_save(&path, over.as_ref(), None)
    {
        return outcome;
    }
    save_native_scope(state, scope, &path, authority, over.as_ref())
        .map_or_else(SaveRequestOutcome::Failed, |()| {
            SaveRequestOutcome::CanonicalComplete
        })
}

#[cfg(target_arch = "wasm32")]
fn save_scope_for_platform(state: &mut AppState, scope: SaveScope) -> SaveRequestOutcome {
    let _ = scope;
    project_workflow::save_project_in_browser(save_parts(state))
}

/// Whether a save of `scope` under `authority` writes the project's own file
/// on a thread of its own.
#[cfg(not(target_arch = "wasm32"))]
fn writes_off_the_frame(scope: SaveScope, authority: DestinationAuthority) -> bool {
    scope == SaveScope::AllDocuments
        && authority == DestinationAuthority::Canonical
        && rspice_app_code::workbench::documents::deck_files::reads_decks_away()
}

/// The desktop save once its file is settled: the inspector's pending inline
/// edit committed again, since the save dialog may have let the reader make
/// one, then the project's save over its parts.
#[cfg(not(target_arch = "wasm32"))]
fn save_native_scope(
    state: &mut AppState,
    scope: SaveScope,
    path: &std::path::Path,
    authority: DestinationAuthority,
    over: Option<&SavedVersion>,
) -> Result<(), String> {
    let _ = state.commit_inline_component_edit();
    let saved =
        project_workflow::save_native_scope(save_parts(state), scope, path, authority, over);
    // A save that left out a library file that changed on disk since its
    // edits began asks, for each such file, which version to keep.
    if saved.is_err() {
        state
            .project
            .library_files
            .open_changed_on_disk(&state.model);
        // A source file refused for the same reason says so on its page.
        let _ = rspice_app_state::state::workspace::source_files_changed_on_disk(
            &mut state.model.workspace.content.project_sources,
        );
    }
    saved
}

/// What the project's save reads and writes, with the features' facts its
/// design checks read, taken as the save starts.
fn save_parts(state: &mut AppState) -> SaveParts<'_> {
    let facts = state.slot_facts();
    let workspace = state.workbench.workspace;
    SaveParts {
        lifecycle: LifecycleParts {
            model: &mut state.model,
            platform: &mut state.platform,
            workspace,
            presentation: &*state.results.results,
        },
        workbench: &mut state.workbench,
        facts,
    }
}

/// The library catalog's changes, run by the model, with what each leaves
/// outside the model carried out in place, before anything else reads the
/// project, in the order the change once did it itself.
impl AppState {
    /// [`Model::rename_library`], then what it left.
    #[cfg(test)]
    pub(crate) fn rename_library(
        &mut self,
        library: &str,
        new_name: &str,
    ) -> Result<usize, String> {
        let (remapped, pruned) = self.model.rename_library(library, new_name)?;
        apply_workspace_pruned(self, pruned);
        Ok(remapped)
    }

    /// [`Model::delete_library`], then what it left, and only then its
    /// revision: the revision records the catalog the editor's reload leaves.
    #[cfg(test)]
    pub(crate) fn delete_library(&mut self, library: &str) -> Result<usize, String> {
        let LibraryRemoval {
            cells,
            pruned,
            mutation,
        } = self.model.delete_library(library)?;
        apply_workspace_pruned(self, pruned);
        self.model.publish_project_library_mutation(mutation);
        Ok(cells)
    }

    /// [`Model::copy_cell`], stating what its drawing sync had to say.
    #[cfg(test)]
    pub(crate) fn copy_cell(
        &mut self,
        src_library: &str,
        cell: &str,
        dst_library: &str,
        new_name: &str,
    ) -> Result<usize, String> {
        let (outcome, prompt) = self
            .model
            .copy_cell(src_library, cell, dst_library, new_name);
        if let Some(prompt) = prompt {
            self.prompt(prompt);
        }
        outcome
    }

    /// [`Model::rename_cell`], then what it left.
    #[cfg(test)]
    pub(crate) fn rename_cell(
        &mut self,
        library: &str,
        cell: &str,
        new_name: &str,
    ) -> Result<usize, String> {
        let (remapped, pruned) = self.model.rename_cell(library, cell, new_name)?;
        apply_workspace_pruned(self, pruned);
        Ok(remapped)
    }

    /// [`Model::move_cell`], then what it left.
    #[cfg(test)]
    pub(crate) fn move_cell(
        &mut self,
        library: &str,
        cell: &str,
        target_library: &str,
        new_name: &str,
    ) -> Result<usize, String> {
        let (remapped, pruned) = self
            .model
            .move_cell(library, cell, target_library, new_name)?;
        apply_workspace_pruned(self, pruned);
        Ok(remapped)
    }

    /// [`Model::rename_view`], then what it left.
    #[cfg(test)]
    pub(crate) fn rename_view(
        &mut self,
        library: &str,
        cell: &str,
        view: &str,
        new_name: &str,
    ) -> Result<usize, String> {
        let (remapped, pruned) = self.model.rename_view(library, cell, view, new_name)?;
        apply_workspace_pruned(self, pruned);
        Ok(remapped)
    }

    /// [`Model::prune_workspace_after_view_deleted`], then what it left.
    pub(crate) fn prune_workspace_after_view_deleted(
        &mut self,
        library: &str,
        cell: &str,
        view: &str,
    ) {
        let pruned = self
            .model
            .prune_workspace_after_view_deleted(library, cell, view);
        apply_workspace_pruned(self, pruned);
    }
}

/// Bring the Project > Configuration page forward.
pub(in crate::workbench) fn show_configuration_page(state: &mut AppState) {
    show_configuration_page_in(
        &state.platform,
        &mut state.workbench,
        &mut state.project.project_page,
    );
}

/// Go on with `leaving` once the configuration edits are settled: ask about
/// the project's unsaved work first, as the request itself does, or hand back
/// the action to carry out now. An applied edit is unsaved work too: the
/// project changed.
// The shell runs this until the project feature's dialogs read the models port.
pub(crate) fn go_on_leaving(
    state: &mut AppState,
    Leaving { action, recent }: Leaving,
) -> Option<(
    ConfirmationAction,
    Option<std::path::PathBuf>,
    Option<RecentKind>,
)> {
    if let ConfirmationAction::CloseProject(destination) = action {
        state.review_close(destination);
        return None;
    }
    let drafts = if action == ConfirmationAction::Exit {
        ModelsPort::has_unsaved_authoring_changes(&*state.models)
    } else {
        ModelsPort::model_editor_has_unsaved_changes(&*state.models)
    };
    if !drafts && !state.leaving_loses_work() {
        let (path, kind) = recent.unzip();
        return Some((action, path, kind));
    }
    match recent {
        Some((path, kind)) => state.workbench.confirmation_dialog.show_recent(path, kind),
        None => state.workbench.confirmation_dialog.show(action),
    }
    state.name_refused_text();
    None
}

/// Replace the session with a new project holding `example`, named after it,
/// its plan running the example's own analysis.
///
/// The project is not saved: it opens in place, ready to run, and its first
/// Save asks where to keep it.
pub(crate) fn create_example_project(state: &mut AppState, example: Example) -> Result<(), String> {
    let params = NewProjectParams {
        name: example.name.to_owned(),
        ..NewProjectParams::default()
    };
    state.create_new_project_with(&params)?;
    load_example(example.name, &mut state.model.schematic);
    let shown = example.analysis.plan_into(&mut state.model.sim_setup)?;
    state.simulate.active_analysis_instance = Some(shown);
    state.sync_active_schematic_to_workspace();
    Ok(())
}

/// Open `name` as a new, unsaved project.
fn open_example(state: &mut AppState, name: &str) {
    if let Some(example) = EXAMPLES.into_iter().find(|example| example.name == name)
        && let Err(error) = create_example_project(state, example)
    {
        state.prompt_warning(error);
    }
}

/// Open the example New project's prompt let through, once the project it
/// replaces was saved or let go.
pub(crate) fn open_confirmed(state: &mut AppState) {
    if let Some(name) = state.project.examples_confirmed.take() {
        open_example(state, &name);
    }
}

/// Open `example` in place of the open project, asking first about any
/// changes it has, as New project does.
pub(crate) fn request_example(state: &mut AppState, example: Example) {
    if hold_for_live_session(state, || LeavesLiveSession::Example(example)) {
        return;
    }
    if state
        .project
        .configuration
        .is_dirty(&state.model.workspace.content.configuration_sets)
    {
        show_configuration_page(state);
        state.prompt_warning("Apply or discard the configuration edits before opening an example.");
        return;
    }
    let unsaved =
        state.leaving_loses_work() || ModelsPort::model_editor_has_unsaved_changes(&*state.models);
    if unsaved {
        state
            .workbench
            .confirmation_dialog
            .show_example(example.name);
        state.name_refused_text();
    } else {
        open_example(state, example.name);
    }
}

/// Whether a safe-mode request started it, or waits on the close review.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SafeModeStart {
    Started,
    AwaitingReview,
}

/// Start safe mode with `options`. Closing a project that holds unsaved
/// work goes through the close review first, as Close project does; safe
/// mode starts once the review closes the project.
pub(crate) fn start_local_safe_mode(
    state: &mut AppState,
    options: LocalSafeModeOptions,
) -> Result<SafeModeStart, String> {
    rspice_app_services::workbench::lifecycle::recovery::check_safe_mode_start(
        &state.model,
        options,
    )?;
    if options.isolate_prior_documents
        && (state.platform.project_lifecycle.is_open() || state.external_work())
        && (state.model.live.hosting || !state.closing_loses_nothing())
    {
        let destination = ProjectCloseDestination::SafeMode(options);
        if !hold_before_leaving(state, ConfirmationAction::CloseProject(destination), None) {
            state.review_close(destination);
        }
        return Ok(SafeModeStart::AwaitingReview);
    }
    enter_safe_mode(state, options)?;
    Ok(SafeModeStart::Started)
}

/// Enter the safe-mode subset the current runtime can enforce. The exact
/// pre-safe-mode session is serialized before any state is replaced and is
/// used by AppState persistence until this process exits.
fn enter_safe_mode(state: &mut AppState, options: LocalSafeModeOptions) -> Result<(), String> {
    use rspice_app_services::workbench::lifecycle::recovery as services;

    services::check_safe_mode_start(&state.model, options)?;

    // Before the session is protected, which names the file as it is then.
    #[cfg(not(target_arch = "wasm32"))]
    project_lifecycle::keep_results_before_leaving(state)
        .map_err(|error| format!("The latest results could not be written: {error}"))?;
    state.sync_active_schematic_to_workspace();
    let preserved_session = serde_json::to_string(&*state)
        .map_err(|error| format!("The current session could not be protected: {error}"))?;

    if options.isolate_prior_documents && state.platform.project_lifecycle.is_open() {
        if !state.close_project_discard(
            rspice_app_services::workbench::lifecycle::project_lifecycle::ProjectCloseDestination::EmptyWorkbench,
        ) {
            return Err("The current project could not be isolated safely".to_owned());
        }
    } else if options.isolate_prior_documents {
        state.project.project_launcher_open = false;
    }
    if options.reset_layout {
        state.workbench.reset_layout();
    }
    services::activate_safe_mode(&mut state.model, options, preserved_session);
    state
        .workbench
        .activate(rspice_app_state::workbench::workspace::Workspace::Project);
    services::record_safe_mode_started(&mut state.model, options);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replacing_the_active_document_reconciles_document_pitch_and_session_snap_preferences() {
        let mut state = AppState::default();
        state.design.schematic_snap.snap_radius = 8;
        state.design.schematic_snap.snap_to_grid = false;
        state.design.schematic_snap.snap_to_wire_segments = false;
        state.design.schematic_snap.grid_size = 999;
        let mut loaded = SchematicState::default();
        loaded.document_mut_for_test().document_policy.grid_pitch =
            rspice_app_state::state::SchematicGridPitch::Mm1;
        loaded.document_mut_for_test().grid_size = 123;
        loaded.session.editor.snap_engine = rspice_app_state::state::SnapEngine::default();

        replace_active_schematic_document(&mut state, loaded);

        let expected = rspice_app_state::state::SchematicGridPitch::Mm1.canvas_grid_size();
        assert_eq!(
            state.model.schematic.document().document_policy.grid_pitch,
            rspice_app_state::state::SchematicGridPitch::Mm1
        );
        assert_eq!(state.model.schematic.document().grid_size, expected);
        assert_eq!(
            state.model.schematic.session.editor.snap_engine.grid_size,
            expected
        );
        assert_eq!(
            state.model.schematic.session.editor.snap_engine.snap_radius,
            8
        );
        assert!(
            !state
                .model
                .schematic
                .session
                .editor
                .snap_engine
                .snap_to_grid
        );
        assert!(
            !state
                .model
                .schematic
                .session
                .editor
                .snap_engine
                .snap_to_wire_segments
        );
        assert_eq!(
            state.design.schematic_snap,
            state.model.schematic.session.editor.snap_engine
        );
    }

    /// Assert that the body of this module's function `name` runs `steps` in
    /// order, each first found after the one before it. A free fn of that
    /// name is the transaction itself, read before a method that enters it.
    fn assert_runs_in_order(name: &str, steps: &[&str]) {
        const SOURCE: &str = include_str!("project_transactions.rs");
        let definition = format!("fn {name}(");
        let start = SOURCE
            .find(&format!("\n{definition}"))
            .map(|newline| newline + 1)
            .or_else(|| SOURCE.find(&definition))
            .unwrap_or_else(|| panic!("`{definition}` is defined here"))
            + definition.len();
        // The body ends where the next item begins.
        let end = [
            "\n    fn ",
            "\n    pub(crate) fn ",
            "\nfn ",
            "\npub(crate) fn ",
            "\nimpl ",
        ]
        .iter()
        .filter_map(|next| SOURCE[start..].find(next))
        .min()
        .map_or(SOURCE.len(), |offset| start + offset);
        let body = &SOURCE[start..end];
        let mut at = 0;
        for step in steps {
            let found = body[at..]
                .find(step)
                .unwrap_or_else(|| panic!("`{name}` runs `{step}` after the steps before it"));
            at += found + step.len();
        }
    }

    /// A save commits the inspector's pending inline edit before anything
    /// else, and on the desktop commits it again once the save dialog has
    /// settled the file, right before the project's save.
    #[test]
    fn a_save_commits_the_inline_edit_before_the_project_saves() {
        assert_runs_in_order(
            "save_project_scope",
            &[
                "self.commit_inline_component_edit()",
                ".start_file_save(",
                "self.code.poll_file_save()",
                "self.save_after_files(scope, written)",
                "self.save_after_files(scope, Ok(Vec::new()))",
            ],
        );
        assert_runs_in_order(
            "save_beside_files",
            &[
                "self.commit_inline_component_edit()",
                "project_lifecycle::nothing_to_save(",
                "save_scope_for_platform(self, scope)",
            ],
        );
        assert_runs_in_order(
            "save_scope_for_platform",
            &[
                "project_workflow::native_save_destination(",
                "save_scope_at(state, scope, path, authority, None)",
            ],
        );
        assert_runs_in_order(
            "save_scope_at",
            &[
                "state.start_project_save(&path, over.as_ref(), None)",
                "save_native_scope(state, scope, &path, authority, over.as_ref())",
            ],
        );
        assert_runs_in_order(
            "save_native_scope",
            &[
                "state.commit_inline_component_edit()",
                "project_workflow::save_native_scope(save_parts(state), scope, path, authority, over)",
            ],
        );
    }

    /// The empty project a close leaves open holds, as its active view, the
    /// drawing the editor opens on, with the same unsaved mark: the drawing
    /// is saved into its workspace, a value no other step reads, wherever
    /// the close does it among its steps.
    #[test]
    fn a_closed_project_holds_the_drawing_the_editor_opens_on() {
        let mut state = AppState::default();
        assert!(state.close_project_discard(ProjectCloseDestination::EmptyWorkbench));

        let workspace = &state.model.workspace;
        let saved = workspace
            .clone_schematic_editor(&workspace.content.active_key())
            .expect("the empty project opens on its schematic");
        assert_eq!(
            format!("{:?}", saved.document()),
            format!("{:?}", state.model.schematic.document())
        );
        let active = workspace
            .content
            .open_views
            .iter()
            .find(|open| open.reference == workspace.content.active_view)
            .expect("the active view is open");
        assert_eq!(active.dirty, state.model.schematic.session.is_dirty);
    }
}
