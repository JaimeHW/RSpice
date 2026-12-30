//! File actions.
//!
//! New, open, save, and the recent-files list, including the confirmation
//! flow that runs first when the current document has unsaved changes.

use crate::workbench::app::RSpiceApp;
use rspice_app_project::workbench::tools::project_launcher::recent_rows::RecentRowAction;
use rspice_app_state::diagnostics::{LogSeverity, LogSource};
use rspice_app_workbench::workbench::app::dialogs::confirmation_state::{
    ConfirmationAction, ConfirmationResponse,
};
use rspice_app_workbench::workbench::framework::feature::ModelsPort;

impl RSpiceApp {
    /// Internal: Actually open a schematic (after confirmation)
    pub(in crate::workbench) fn do_file_open(&mut self) {
        let (state, io) = (&mut self.state, self.file_workflow_io.as_ref());
        crate::workbench::workflows::file_actions::action_file_open_with_io(state, io);
    }

    /// Handle user response to save confirmation dialog
    ///
    /// This is called when the user clicks Yes, No, or Cancel in the
    /// save confirmation dialog. Commercial EDA pattern:
    /// - Yes: Save first, then execute pending action
    /// - No: Discard changes and execute pending action
    /// - Cancel: Close dialog, do nothing
    pub(crate) fn handle_confirmation_response(&mut self, response: ConfirmationResponse) {
        let pending = self.state.workbench.confirmation_dialog.pending_action;
        let pending_path = self.state.workbench.confirmation_dialog.pending_path.take();
        let pending_recent_kind = self
            .state
            .workbench
            .confirmation_dialog
            .pending_recent_kind
            .take();
        let pending_example = self
            .state
            .workbench
            .confirmation_dialog
            .pending_example
            .take();
        self.state.workbench.confirmation_dialog.close();

        match response {
            ConfirmationResponse::Cancel => {
                self.cloud.publishing.web.take();
            }
            ConfirmationResponse::Yes if pending == Some(ConfirmationAction::StopAndExit) => {
                self.execute_pending_action(ConfirmationAction::StopAndExit, None, None, None);
            }
            // A pack holds the project as saved: it never goes on unsaved.
            ConfirmationResponse::No if pending.is_some_and(|action| !action.offers_discard()) => {}
            ConfirmationResponse::No => {
                // Discard changes and proceed
                //
                // A cancelled picker, a failed open or a close called off
                // still owns all the old drafts. Replacement, or RSpice
                // closing, releases them.
                if let Some(action) = pending {
                    self.execute_pending_action(
                        action,
                        pending_path,
                        pending_recent_kind,
                        pending_example,
                    );
                }
            }
            ConfirmationResponse::Yes => {
                // Save first, then proceed
                let (state, io) = (&mut self.state, self.file_workflow_io.as_ref());
                let outcome = crate::workbench::workflows::file_actions::save_everything(state, io);
                if outcome.authorizes_immediate_destructive_action() {
                    if let Some(action) = pending
                        && let Some(left_out) = self.left_out_of_leaving(action)
                    {
                        let dialog = &mut self.state.workbench.confirmation_dialog;
                        dialog.show(action);
                        dialog.pending_path = pending_path;
                        dialog.pending_recent_kind = pending_recent_kind;
                        dialog.pending_example = pending_example;
                        dialog.review_hint = Some(left_out);
                        return;
                    }
                    if let Some(action) = pending {
                        self.execute_pending_action(
                            action,
                            pending_path,
                            pending_recent_kind,
                            pending_example,
                        );
                    }
                    return;
                }
                match outcome {
                    rspice_app_project::workbench::workflows::project_workflow::SaveRequestOutcome::CanonicalPending(
                        transaction,
                    ) => {
                        if let Some(action) = pending {
                            self.state.workbench.confirmation_dialog.await_canonical_save(
                                transaction,
                                action,
                                pending_path,
                                pending_recent_kind,
                                pending_example,
                            );
                        }
                    }
                    rspice_app_project::workbench::workflows::project_workflow::SaveRequestOutcome::CopyOnly => {
                        self.state.record(
                            LogSeverity::Warning,
                            LogSource::Studio,
                            "Downloaded a copy, but the project itself was not saved. The pending action did not continue and unsaved work remains open.",
                        );
                        self.state.workbench.confirmation_dialog.visible = pending.is_some();
                        self.state.workbench.confirmation_dialog.pending_action = pending;
                        self.state.workbench.confirmation_dialog.pending_path = pending_path;
                        self.state.workbench.confirmation_dialog.pending_recent_kind =
                            pending_recent_kind;
                        self.state.workbench.confirmation_dialog.pending_example = pending_example;
                    }
                    rspice_app_project::workbench::workflows::project_workflow::SaveRequestOutcome::CopyPending
                    | rspice_app_project::workbench::workflows::project_workflow::SaveRequestOutcome::Cancelled
                    | rspice_app_project::workbench::workflows::project_workflow::SaveRequestOutcome::Failed(_) => {}
                    rspice_app_project::workbench::workflows::project_workflow::SaveRequestOutcome::CanonicalComplete => {
                        unreachable!("canonical completion returned through the authorization gate")
                    }
                }
            }
        }
    }

    /// The sentence that names a field whose text the save before `action`
    /// left out. An action that leaves the project would lose it, so the
    /// question comes back with it.
    fn left_out_of_leaving(&self, action: ConfirmationAction) -> Option<String> {
        self.state
            .shell
            .left_out
            .clone()
            .filter(|_| action != ConfirmationAction::PackWithResults)
    }

    pub(in crate::workbench) fn handle_save_continuation_event(
        &mut self,
        event: rspice_project::lifecycle::SaveContinuationEvent,
    ) {
        let saved = event.authorizes_destructive_action() || event.needs_another_save();
        let pending = self
            .state
            .workbench
            .confirmation_dialog
            .take_canonical_save(event.transaction());
        // A question that comes back with the field says it itself.
        let asks_again = pending
            .as_ref()
            .is_some_and(|pending| self.left_out_of_leaving(pending.action).is_some());
        if saved && !asks_again {
            self.state.say_left_out();
        }
        let Some(pending) = pending else {
            return;
        };
        if saved && let Some(left_out) = self.left_out_of_leaving(pending.action) {
            self.state
                .workbench
                .confirmation_dialog
                .restore_continuation_for_review_because(pending, left_out);
        } else if event.authorizes_destructive_action()
            && ModelsPort::model_editor_has_unsaved_changes(&*self.state.models)
        {
            // The save could not write the model, or it was edited since.
            self.state
                .workbench
                .confirmation_dialog
                .restore_continuation_for_review_because(
                    pending,
                    "The model you are editing has changes that are not saved. Save or discard them before continuing.",
                );
        } else if event.authorizes_destructive_action()
            && (self.state.external_work()
                || self
                    .state
                    .project
                    .configuration
                    .is_dirty(&self.state.model.workspace.content.configuration_sets))
        {
            self.state
                .workbench
                .confirmation_dialog
                .restore_continuation_for_review_because(
                    pending,
                    "Review edits made while saving before continuing.",
                );
        } else if event.authorizes_destructive_action() {
            self.execute_pending_action(
                pending.action,
                pending.path,
                pending.recent_kind,
                pending.example,
            );
        } else if event.needs_another_save() {
            // The prompt is back, so it says why in its footer.
            self.state
                .workbench
                .confirmation_dialog
                .restore_continuation_for_review_because(
                    pending,
                    "The project was saved, but edits made while the save was pending are not in it. Review and save them before continuing.",
                );
        } else {
            self.state
                .workbench
                .confirmation_dialog
                .restore_continuation_for_review(pending);
            // The save path has already recorded why the save did not
            // complete; this answers only for the action that waited on it.
            if event.failure_message().is_some() {
                self.state.prompt_warning(
                    "The pending action did not continue because the project was not saved.",
                );
            }
        }
    }

    pub(in crate::workbench) fn begin_close_project_after_save(
        &mut self,
        destination: rspice_app_services::workbench::lifecycle::project_lifecycle::ProjectCloseDestination,
    ) {
        let (state, io) = (&mut self.state, self.file_workflow_io.as_ref());
        match crate::workbench::workflows::file_actions::save_everything(state, io) {
            rspice_app_project::workbench::workflows::project_workflow::SaveRequestOutcome::CanonicalComplete => {
                self.state.workbench.project_review_dialog.close();
                self.state.close_project_discard(destination);
            }
            rspice_app_project::workbench::workflows::project_workflow::SaveRequestOutcome::CanonicalPending(
                transaction,
            ) => {
                self.state.workbench.project_review_dialog.close();
                self.state.workbench.confirmation_dialog.await_canonical_save(
                    transaction,
                    ConfirmationAction::CloseProject(destination),
                    None,
                    None,
                    None,
                );
            }
            rspice_app_project::workbench::workflows::project_workflow::SaveRequestOutcome::CopyOnly => {
                self.state.record(
                    LogSeverity::Warning,
                    LogSource::Studio,
                    "Downloaded a copy, but the project itself was not saved. It stays open with its unsaved changes.",
                );
            }
            rspice_app_project::workbench::workflows::project_workflow::SaveRequestOutcome::CopyPending
            | rspice_app_project::workbench::workflows::project_workflow::SaveRequestOutcome::Cancelled
            | rspice_app_project::workbench::workflows::project_workflow::SaveRequestOutcome::Failed(_) => {}
        }
    }

    /// Execute a pending action after confirmation dialog
    pub(crate) fn execute_pending_action(
        &mut self,
        action: ConfirmationAction,
        path: Option<std::path::PathBuf>,
        recent_kind: Option<rspice_app_services::services::recent_files::RecentKind>,
        example: Option<String>,
    ) {
        self.execute_pending_action_with_project_open(
            action,
            path,
            recent_kind,
            example,
            crate::workbench::app_state::AppState::open_project,
        );
    }

    fn execute_pending_action_with_project_open(
        &mut self,
        action: ConfirmationAction,
        path: Option<std::path::PathBuf>,
        recent_kind: Option<rspice_app_services::services::recent_files::RecentKind>,
        example: Option<String>,
        open_project: impl FnOnce(&mut crate::workbench::app_state::AppState) -> bool,
    ) {
        match action {
            ConfirmationAction::ProjectNew => match example {
                // An example opens as a new project the reader then saves.
                Some(example) => self.state.project.examples_confirmed = Some(example),
                // The confirmation resolved what happens to the *current*
                // project; the new one still has to be named before it exists.
                None => crate::workbench::app::project_transactions::open_new_project_dialog(
                    &mut self.state,
                ),
            },
            #[cfg(target_arch = "wasm32")]
            ConfirmationAction::ProjectOpenCopy => {
                self.state.open_browser_file(true);
            }
            ConfirmationAction::ProjectOpen => {
                let opened = open_project(&mut self.state);
                #[cfg(target_arch = "wasm32")]
                let _ = opened;
                #[cfg(not(target_arch = "wasm32"))]
                if opened {
                    self.restore_workspace_after_project_load();
                }
            }
            ConfirmationAction::CloseProject(destination) => {
                self.state.close_project_discard(destination);
            }
            ConfirmationAction::FileOpen => self.do_file_open(),
            ConfirmationAction::OpenRecent => {
                if let (Some(path), Some(kind)) = (path, recent_kind) {
                    self.do_open_recent(path, kind);
                }
            }
            #[cfg(not(target_arch = "wasm32"))]
            ConfirmationAction::OpenRecovered => {
                if self.state.open_chosen_left_project() {
                    self.restore_workspace_after_project_load();
                }
            }
            ConfirmationAction::OpenShared => self.open_shared_project(),
            // The frame update closes the window. What was given up goes only
            // once RSpice really closes, since the close can still be called off.
            // A simulation is stopped first, so that what it has is kept.
            ConfirmationAction::Exit | ConfirmationAction::StopAndExit => {
                let running = self.state.model.simulation.execution.has_active_execution();
                self.state.shell.exit_once_run_stops = running;
                self.state.shell.exit_requested = !running;
            }
            // The browser never asks: it packs nothing, having no results folder.
            ConfirmationAction::PackWithResults => {
                #[cfg(not(target_arch = "wasm32"))]
                self.state.pack_project_with_results();
            }
        }
    }

    /// Whether `path`'s file is there to open. A file that is gone marks its
    /// recent row missing and says so in a notice; the row stays, so the
    /// reader can locate the file or remove the row, and a drive that comes
    /// back opens it again.
    pub(crate) fn found_recent_file(&mut self, path: &std::path::Path) -> bool {
        use rspice_app_services::services::recent_files::mark_missing;

        // A browser recent is read through the handle the browser kept, and
        // the read says when its file is gone.
        if cfg!(target_arch = "wasm32") || path.exists() {
            mark_missing(&mut self.state.platform.recent_files, path, false);
            return true;
        }
        mark_missing(&mut self.state.platform.recent_files, path, true);
        let name = path.file_stem().map_or_else(
            || path.display().to_string(),
            |stem| stem.to_string_lossy().into_owned(),
        );
        self.state.report_failure(
            format!("Could not open {name}"),
            format!(
                "{} was not found. Locate the file, or remove it from the recent list.",
                path.display()
            ),
        );
        false
    }

    /// Pin, unpin or remove a recent row. Locate… is the shell's, since it
    /// asks for a file: [`Self::pick_located_recent`].
    pub(crate) fn edit_recent_row(&mut self, action: &RecentRowAction) {
        use rspice_app_services::services::recent_files::set_pinned;
        let platform = &mut self.state.platform;
        match action {
            RecentRowAction::TogglePin(path) => {
                let pinned = platform
                    .recent_files
                    .iter()
                    .any(|recent| &recent.path == path && recent.pinned);
                let path = path.clone();
                platform.change_recent_files(move |recent_files| {
                    set_pinned(recent_files, &path, !pinned);
                });
            }
            RecentRowAction::Remove(path) => {
                let path = path.clone();
                platform.change_recent_files(move |recent_files| {
                    recent_files.retain(|recent| recent.path != path);
                });
            }
            RecentRowAction::Locate(_) => {}
        }
    }

    /// Point `from`'s recent row at `to`, where the reader found the file.
    /// Returns the row as it now stands, to open.
    #[cfg(any(test, not(target_arch = "wasm32")))]
    pub(crate) fn locate_recent_file(
        &mut self,
        from: &std::path::Path,
        to: &std::path::Path,
    ) -> Option<rspice_app_services::services::recent_files::RecentFile> {
        let (from, to) = (from.to_owned(), to.to_owned());
        self.state
            .platform
            .change_recent_files(move |recent_files| {
                rspice_app_services::services::recent_files::relocate(recent_files, &from, &to)
            })
    }

    /// Ask where `recent`'s file went and point its row there. `None` when
    /// the reader cancels, and always in the browser, which has no paths.
    pub(crate) fn pick_located_recent(
        &mut self,
        recent: &rspice_app_services::services::recent_files::RecentFile,
    ) -> Option<rspice_app_services::services::recent_files::RecentFile> {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let to = rspice_app_services::io::project_io::show_open_project_dialog().ok()?;
            self.locate_recent_file(&recent.path, &to)
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = recent;
            None
        }
    }

    /// Open an entry from the recent-files list, prompting to save first when
    /// the current document has unsaved changes.
    pub(crate) fn open_recent_file(
        &mut self,
        recent: rspice_app_services::services::recent_files::RecentFile,
    ) {
        if !self.found_recent_file(&recent.path) {
            return;
        }
        self.take_fields();
        if recent.kind == rspice_app_services::services::recent_files::RecentKind::Project
            && crate::workbench::app::project_transactions::hold_for_configuration_edits(
                &mut self.state,
                ConfirmationAction::OpenRecent,
                Some((recent.path.clone(), recent.kind)),
            )
        {
            return;
        }
        let replaced = match recent.kind {
            rspice_app_services::services::recent_files::RecentKind::Project =>
                self.state.leaving_loses_work() || ModelsPort::model_editor_has_unsaved_changes(&*self.state.models),
            // Inside a project, the import only touches the active design.
            rspice_app_services::services::recent_files::RecentKind::Schematic =>
                self.state.standalone_dirty() ||
                rspice_app_services::workbench::lifecycle::project_lifecycle::has_unsaved_changes_fresh(&self.state),
        };
        if replaced {
            self.state
                .workbench
                .confirmation_dialog
                .show_recent(recent.path, recent.kind);
            self.state.name_refused_text();
        } else {
            self.do_open_recent(recent.path, recent.kind);
        }
    }

    /// Internal: actually open a recent file (after any confirmation). A
    /// file that went while the reader was asked is reported as one that
    /// was gone before.
    fn do_open_recent(
        &mut self,
        path: std::path::PathBuf,
        kind: rspice_app_services::services::recent_files::RecentKind,
    ) {
        use rspice_app_services::services::recent_files::RecentKind;

        if !self.found_recent_file(&path) {
            return;
        }

        let opened = match kind {
            RecentKind::Project => {
                #[cfg(not(target_arch = "wasm32"))]
                {
                    let opened = self.state.load_project_from_path(&path);
                    if opened {
                        self.restore_workspace_after_project_load();
                    }
                    opened
                }
                // A dropped project opens from the bytes the drop handed
                // over. A recent one the browser reads later, through the
                // handle it kept, and it opens when the read comes back.
                #[cfg(target_arch = "wasm32")]
                match take_dropped(&path) {
                    Some(bytes) => {
                        let opened = self.state.open_dropped_project(&path, &bytes);
                        if opened {
                            self.restore_workspace_after_project_load();
                        }
                        opened
                    }
                    None => {
                        self.state.open_browser_recent(&path);
                        false
                    }
                }
            }
            RecentKind::Schematic => {
                #[cfg(target_arch = "wasm32")]
                if let Some(bytes) = take_dropped(&path) {
                    let name = path.file_name().map_or_else(
                        || path.display().to_string(),
                        |name| name.to_string_lossy().into_owned(),
                    );
                    if self.state.open_dropped_schematic(&name, &bytes) {
                        self.state
                            .workbench
                            .activate(rspice_app_state::workbench::workspace::Workspace::Design);
                    }
                    return;
                }
                let (state, io) = (&mut self.state, self.file_workflow_io.as_ref());
                state.load_schematic_from_path_with_io(&path, io)
            }
        };

        if opened {
            self.state
                .workbench
                .activate(rspice_app_state::workbench::workspace::Workspace::Design);
        }
    }

    /// Open the project of somebody's page, once the reader has said what
    /// becomes of the open one.
    pub(crate) fn answer_shared_project(&mut self) {
        let asks = crate::workbench::menu_bar::require_project_save_confirmation_if_dirty(
            &mut self.state,
            ConfirmationAction::OpenShared,
        );
        if !asks {
            self.open_shared_project();
        }
    }

    /// The project opens as a new one, which has no file yet. Nothing of it
    /// is lost while nobody changes it: its page still has it.
    fn open_shared_project(&mut self) {
        use rspice_app_project::workbench::workflows::project_workflow::ProjectLoadOrigin;
        use rspice_app_services::workbench::lifecycle::project_lifecycle;

        let Some(shared) = self.cloud.publishing.web.take() else {
            return;
        };
        let transaction = match project_lifecycle::begin_project_replacement(&mut self.state) {
            Ok(transaction) => transaction,
            Err(error) => {
                self.state
                    .report_failure("Project open blocked", error.to_string());
                return;
            }
        };
        let opened = self.state.apply_loaded_project_authorized(
            shared.project,
            ProjectLoadOrigin::Shared(&shared.url),
            None,
            transaction,
        );
        if opened {
            project_lifecycle::reset_for_new_project(&mut self.state);
            self.restore_workspace_after_project_load();
            self.state
                .workbench
                .activate(rspice_app_state::workbench::workspace::Workspace::Design);
        }
    }

    pub(crate) fn restore_workspace_after_project_load(&mut self) {
        self.state.restore_active_schematic_from_workspace();
        self.state
            .results
            .analysis
            .clear_transient_specialized_viewer_data();
    }
}

#[cfg(target_arch = "wasm32")]
thread_local! {
    /// The project or schematic last dropped on the browser window, under
    /// the path its open is asked for by, until that open takes it.
    static DROPPED: std::cell::RefCell<Option<(std::path::PathBuf, std::sync::Arc<[u8]>)>> =
        const { std::cell::RefCell::new(None) };
}

/// Keep the contents the browser handed over for a dropped file under
/// `path`, until the open asked for by that path takes them.
#[cfg(target_arch = "wasm32")]
pub(in crate::workbench) fn keep_dropped(path: std::path::PathBuf, bytes: std::sync::Arc<[u8]>) {
    DROPPED.with(|kept| *kept.borrow_mut() = Some((path, bytes)));
}

/// The contents of the file dropped under `path`, once.
#[cfg(target_arch = "wasm32")]
pub(in crate::workbench) fn take_dropped(path: &std::path::Path) -> Option<std::sync::Arc<[u8]>> {
    DROPPED.with(|kept| {
        let mut kept = kept.borrow_mut();
        if kept.as_ref().is_some_and(|(dropped, _)| dropped == path) {
            kept.take().map(|(_, bytes)| bytes)
        } else {
            None
        }
    })
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use rspice_app_services::io::{FileWorkflowIo, SchematicIoError, WaveformDataset};
    use rspice_app_services::workbench::workflows::export_workflow::{
        ExportWorkflowIo, SaveDialogConfig,
    };
    use rspice_app_state::simulation::plan::AnalysisKind;
    use rspice_app_state::state::{Component, ComponentType, Point, SchematicState};
    use std::cell::RefCell;
    use std::path::{Path, PathBuf};
    use std::rc::Rc;

    #[derive(Debug)]
    struct TestFileWorkflowIo {
        saved_paths: Rc<RefCell<Vec<PathBuf>>>,
        saved_paths_are_reopenable: bool,
    }

    impl FileWorkflowIo for TestFileWorkflowIo {
        #[cfg(not(target_arch = "wasm32"))]
        fn show_open_dialog(&self) -> Result<PathBuf, SchematicIoError> {
            Err(SchematicIoError::Cancelled)
        }

        fn show_save_dialog(
            &self,
            _default_name: Option<&str>,
        ) -> Result<PathBuf, SchematicIoError> {
            Err(SchematicIoError::Cancelled)
        }

        fn load_schematic(&self, _path: &Path) -> Result<SchematicState, SchematicIoError> {
            Err(SchematicIoError::Cancelled)
        }

        fn save_schematic(
            &self,
            _schematic: &SchematicState,
            path: &Path,
            _keep_backup: bool,
        ) -> Result<(), SchematicIoError> {
            self.saved_paths.borrow_mut().push(path.to_path_buf());
            Ok(())
        }

        fn saved_paths_are_reopenable(&self) -> bool {
            self.saved_paths_are_reopenable
        }
    }

    #[derive(Debug, Default)]
    struct TestExportWorkflowIo;

    impl ExportWorkflowIo for TestExportWorkflowIo {
        fn show_save_dialog(
            &self,
            _config: SaveDialogConfig<'_>,
        ) -> Result<Option<PathBuf>, String> {
            Ok(None)
        }

        fn write_text_file(&self, _path: &Path, _contents: &str) -> Result<(), String> {
            Ok(())
        }

        fn write_waveform_csv(
            &self,
            _dataset: &WaveformDataset,
            _path: &Path,
        ) -> Result<(), String> {
            Ok(())
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn test_app_with_file_io(
        state: crate::workbench::app_state::AppState,
        file_io: TestFileWorkflowIo,
    ) -> RSpiceApp {
        let project_id = state.model.workspace.content.project.id();
        RSpiceApp {
            state,
            first_frame: false,
            autosave_last: None,
            applied_theme: None,
            last_window_title: String::new(),
            symbol_library: None,
            simulation_controller:
                rspice_app_runs::simulation::controller::SimulationController::new(),
            code: rspice_app_code::workbench::documents::source_editing::SourceHandles {
                project_id,
            },
            cloud: rspice_app_cloud::workbench::live_session::CloudHandles {
                account:
                    rspice_app_cloud::services::cloud_account::CloudAccountService::unconfigured(),
                live_session: rspice_app_cloud::workbench::live_session::LiveSessionEngine::default(
                ),
                publishing: rspice_app_cloud::workbench::publish::Publishing::default(),
            },
            file_workflow_io: Box::new(file_io),
            read_system_contrast: crate::workbench::system_contrast::read,
            export_workflow_io: Box::new(TestExportWorkflowIo),
        }
    }

    fn insert_ac_analysis(
        state: &mut crate::workbench::app_state::AppState,
    ) -> rspice_app_state::product::AnalysisInstanceId {
        state
            .model
            .sim_setup
            .analysis_plan
            .as_mut()
            .expect("current project owns a stable plan")
            .insert(AnalysisKind::Ac)
            .expect("AC analysis inserts")
            .0
    }

    fn has_ac_analysis(setup: &rspice_simulation_contract::setup_state::SimulationSetup) -> bool {
        setup
            .stable_analysis_plan()
            .expect("current project owns a stable plan")
            .instances()
            .iter()
            .any(|instance| instance.kind() == AnalysisKind::Ac)
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn unique_temp_path(prefix: &str, extension: &str) -> PathBuf {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system time after epoch")
            .as_nanos();
        std::env::temp_dir().join(format!(
            "{prefix}-{}-{unique}.{extension}",
            std::process::id()
        ))
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn remove_project_artifacts(path: &Path) {
        let _ = std::fs::remove_file(path);
        let _ = std::fs::remove_file(path.with_extension("rspiceproj.bak"));
        let mut lock = path.as_os_str().to_os_string();
        lock.push(".rspice.lock");
        let _ = std::fs::remove_file(PathBuf::from(lock));
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn project_save_never_falls_through_to_legacy_schematic_io_in_any_workspace() {
        use rspice_app_services::workbench::lifecycle::project_lifecycle::{
            DestinationAuthority, SaveScope,
        };
        use rspice_app_state::workbench::workspace::Workspace;

        for workspace in [
            Workspace::Project,
            Workspace::Design,
            Workspace::Simulate,
            Workspace::Results,
            Workspace::Verify,
            Workspace::Models,
            Workspace::Netlist,
        ] {
            let project_path = unique_temp_path("rspice-project-save-routing", "rspiceproj");
            let schematic_path = unique_temp_path("rspice-legacy-save-routing", "rsch");
            let saved_paths = Rc::new(RefCell::new(Vec::new()));
            let mut state = crate::workbench::app_state::AppState::default();
            rspice_app_services::workbench::lifecycle::project_lifecycle::save_native(
                &mut state,
                SaveScope::AllDocuments,
                &project_path,
                DestinationAuthority::UserSelected,
            )
            .expect("seed canonical project");
            state.workbench.activate(workspace);
            state.model.schematic.session.current_file = Some(schematic_path);
            state.model.schematic.session.is_dirty = true;
            state.model.workspace.content.set_active_dirty(true);
            let mut app = test_app_with_file_io(
                state,
                TestFileWorkflowIo {
                    saved_paths: Rc::clone(&saved_paths),
                    saved_paths_are_reopenable: true,
                },
            );

            let (state, io) = (&mut app.state, app.file_workflow_io.as_ref());
            assert_eq!(
                crate::workbench::workflows::file_actions::save_everything(state, io),
                rspice_app_project::workbench::workflows::project_workflow::SaveRequestOutcome::CanonicalComplete,
                "lifecycle save failed in {workspace:?}"
            );
            assert!(
                saved_paths.borrow().is_empty(),
                "project Save fell through to standalone schematic I/O in {workspace:?}"
            );

            remove_project_artifacts(&project_path);
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn cancelled_project_open_after_discard_confirmation_keeps_live_schematic() {
        let mut state = crate::workbench::app_state::AppState::default();
        state
            .model
            .schematic
            .document_mut_for_test()
            .components
            .push(Component::new(
                42,
                ComponentType::Resistor,
                Point::new(10, 20),
            ));
        state.model.schematic.session.is_dirty = true;
        let active_key = state.model.workspace.content.active_key();
        assert!(
            state
                .model
                .workspace
                .content
                .schematic_buffers
                .get(&active_key)
                .is_none_or(|schematic| schematic.document().components.is_empty()),
            "test requires unsynced live schematic state"
        );

        let mut app = test_app_with_file_io(
            state,
            TestFileWorkflowIo {
                saved_paths: Rc::new(RefCell::new(Vec::new())),
                saved_paths_are_reopenable: true,
            },
        );

        app.execute_pending_action_with_project_open(
            ConfirmationAction::ProjectOpen,
            None,
            None,
            None,
            |_state| false,
        );

        assert_eq!(app.state.model.schematic.document().components.len(), 1);
        assert_eq!(app.state.model.schematic.document().components[0].id, 42);
        assert!(app.state.model.schematic.session.is_dirty);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_recent_project_and_a_recent_schematic_open_once_everything_here_is_saved() {
        use rspice_app_services::workbench::lifecycle::project_lifecycle::{
            DestinationAuthority, SaveScope,
        };

        let source = unique_temp_path("rspice-recent-source", "rspiceproj");
        let target_project = unique_temp_path("rspice-recent-target", "rspiceproj");
        let target_schematic = unique_temp_path("rspice-recent-target", "rsch");

        let mut target_state = crate::workbench::app_state::AppState::default();
        target_state
            .model
            .workspace
            .content
            .project
            .rename("Recent target project")
            .expect("valid target name");
        rspice_app_services::workbench::lifecycle::project_lifecycle::save_native(
            &mut target_state,
            SaveScope::AllDocuments,
            &target_project,
            DestinationAuthority::UserSelected,
        )
        .expect("create recent target project");

        let mut project_source = crate::workbench::app_state::AppState::default();
        project_source
            .workbench
            .activate(rspice_app_state::workbench::workspace::Workspace::Design);
        rspice_app_services::workbench::lifecycle::project_lifecycle::save_native(
            &mut project_source,
            SaveScope::AllDocuments,
            &source,
            DestinationAuthority::UserSelected,
        )
        .expect("create source project");
        let active_key = project_source.model.workspace.content.active_key();
        project_source
            .model
            .schematic
            .add_component(ComponentType::Resistor, Point::new(7, 3));
        let project_ac_id = insert_ac_analysis(&mut project_source);
        project_source.remember_recent_file(
            rspice_app_services::services::recent_files::RecentKind::Project,
            &target_project,
        );
        let project_recent = project_source
            .platform
            .recent_files
            .iter()
            .find(|recent| recent.path == target_project)
            .cloned()
            .expect("typed project recent entry");
        let mut project_app = test_app_with_file_io(
            project_source,
            TestFileWorkflowIo {
                saved_paths: Rc::new(RefCell::new(Vec::new())),
                saved_paths_are_reopenable: true,
            },
        );

        project_app.open_recent_file(project_recent);
        assert_eq!(
            project_app
                .state
                .workbench
                .confirmation_dialog
                .pending_recent_kind,
            Some(rspice_app_services::services::recent_files::RecentKind::Project)
        );
        project_app.handle_confirmation_response(ConfirmationResponse::Yes);

        let saved_source =
            rspice_app_services::io::load_project_file(&source).expect("reload Save All source");
        assert_eq!(
            saved_source
                .file
                .workspace
                .schematic_buffers
                .get(&active_key)
                .expect("saved active design")
                .document()
                .components
                .len(),
            1
        );
        assert_eq!(
            saved_source
                .file
                .execution_context
                .expect("saved project execution context")
                .simulation_plan
                .stable_analysis_plan()
                .expect("saved project owns a stable plan")
                .instance(project_ac_id)
                .expect("Save All retains the exact AC identity")
                .kind(),
            AnalysisKind::Ac,
            "opening a recent project must Save All before replacement"
        );
        assert_eq!(
            project_app.state.model.workspace.content.project.name(),
            "Recent target project"
        );

        std::fs::write(&target_schematic, b"placeholder for test I/O")
            .expect("create schematic recent path");
        let mut schematic_source = crate::workbench::app_state::AppState::default();
        schematic_source
            .workbench
            .activate(rspice_app_state::workbench::workspace::Workspace::Design);
        rspice_app_services::workbench::lifecycle::project_lifecycle::save_native(
            &mut schematic_source,
            SaveScope::AllDocuments,
            &source,
            DestinationAuthority::UserSelected,
        )
        .expect("reset source baseline");
        schematic_source
            .model
            .schematic
            .add_component(ComponentType::Capacitor, Point::new(8, 4));
        let schematic_ac_id = insert_ac_analysis(&mut schematic_source);
        schematic_source.remember_recent_file(
            rspice_app_services::services::recent_files::RecentKind::Schematic,
            &target_schematic,
        );
        let schematic_recent = schematic_source
            .platform
            .recent_files
            .iter()
            .find(|recent| recent.path == target_schematic)
            .cloned()
            .expect("typed schematic recent entry");
        let mut schematic_app = test_app_with_file_io(
            schematic_source,
            TestFileWorkflowIo {
                saved_paths: Rc::new(RefCell::new(Vec::new())),
                saved_paths_are_reopenable: true,
            },
        );

        schematic_app.open_recent_file(schematic_recent);
        assert_eq!(
            schematic_app
                .state
                .workbench
                .confirmation_dialog
                .pending_recent_kind,
            Some(rspice_app_services::services::recent_files::RecentKind::Schematic)
        );
        schematic_app.handle_confirmation_response(ConfirmationResponse::Yes);

        let saved =
            rspice_app_services::io::load_project_file(&source).expect("reload the saved project");
        assert_eq!(
            saved
                .file
                .workspace
                .schematic_buffers
                .get(&schematic_app.state.model.workspace.content.active_key())
                .expect("saved active schematic")
                .document()
                .components
                .len(),
            1
        );
        assert!(
            has_ac_analysis(
                &saved
                    .file
                    .execution_context
                    .expect("saved execution context")
                    .simulation_plan
            ),
            "opening a recent schematic saves the whole project first"
        );
        assert_eq!(
            schematic_app
                .state
                .model
                .sim_setup
                .stable_analysis_plan()
                .expect("live plan retained")
                .instance(schematic_ac_id)
                .expect("AC identity retained")
                .kind(),
            AnalysisKind::Ac
        );

        remove_project_artifacts(&source);
        remove_project_artifacts(&target_project);
        let _ = std::fs::remove_file(target_schematic);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn close_project_review_counts_documents_and_active_run_blocks_discard() {
        use rspice_app_services::workbench::lifecycle::project_lifecycle::{
            DestinationAuthority, SaveScope,
        };

        let path = unique_temp_path("rspice-close-review", "rspiceproj");
        let mut state = crate::workbench::app_state::AppState::default();
        rspice_app_services::workbench::lifecycle::project_lifecycle::save_native(
            &mut state,
            SaveScope::AllDocuments,
            &path,
            DestinationAuthority::UserSelected,
        )
        .expect("seed canonical project");
        assert_eq!(
            rspice_app_services::workbench::lifecycle::project_lifecycle::dirty_document_count(
                &state
            ),
            0
        );

        state
            .model
            .schematic
            .add_component(ComponentType::Resistor, Point::new(2, 4));
        insert_ac_analysis(&mut state);
        assert_eq!(
            rspice_app_services::workbench::lifecycle::project_lifecycle::dirty_document_count(
                &state
            ),
            2
        );
        assert!(state.request_close_project());
        assert!(matches!(
            state.workbench.project_review_dialog.request.as_ref(),
            Some(rspice_app_workbench::workbench::app::dialogs::confirmation_state::ProjectReviewRequest::CloseProject(_))
        ));

        let project_id = state.model.workspace.content.project.id();
        state.model.simulation.execution.is_running = true;
        assert!(!state.close_project_discard(
            rspice_app_services::workbench::lifecycle::project_lifecycle::ProjectCloseDestination::EmptyWorkbench,
        ));
        assert!(state.platform.project_lifecycle.is_open());
        assert_eq!(state.model.workspace.content.project.id(), project_id);
        assert!(matches!(
            state.workbench.project_review_dialog.request.as_ref(),
            Some(rspice_app_workbench::workbench::app::dialogs::confirmation_state::ProjectReviewRequest::CloseProject(_))
        ));

        // Cancel closes only the review; every project-owned draft remains.
        state.workbench.project_review_dialog.close();
        assert!(state.workbench.project_review_dialog.request.is_none());
        assert!(state.platform.project_lifecycle.is_open());
        assert_eq!(
            rspice_app_services::workbench::lifecycle::project_lifecycle::dirty_document_count(
                &state
            ),
            2
        );
        remove_project_artifacts(&path);
    }

    /// With nothing unsaved and nothing running there is nothing to protect,
    /// so Close Project closes at once instead of asking.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_clean_idle_close_skips_the_review_and_lands_on_the_no_project_workspace() {
        use rspice_app_services::workbench::lifecycle::project_lifecycle::{
            DestinationAuthority, SaveScope,
        };

        let path = unique_temp_path("rspice-clean-close", "rspiceproj");
        let mut state = crate::workbench::app_state::AppState::default();
        rspice_app_services::workbench::lifecycle::project_lifecycle::save_native(
            &mut state,
            SaveScope::AllDocuments,
            &path,
            DestinationAuthority::UserSelected,
        )
        .expect("seed canonical project");
        state
            .workbench
            .activate(rspice_app_state::workbench::workspace::Workspace::Design);

        assert!(state.request_close_project());

        assert!(state.workbench.project_review_dialog.request.is_none());
        assert!(!state.platform.project_lifecycle.is_open());
        assert!(!state.project.project_launcher_open);
        assert_eq!(
            state.workbench.workspace,
            rspice_app_state::workbench::workspace::Workspace::Project
        );
        remove_project_artifacts(&path);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn save_all_and_close_publishes_every_dirty_document_before_closing() {
        use rspice_app_services::workbench::lifecycle::project_lifecycle::{
            DestinationAuthority, SaveScope,
        };

        let path = unique_temp_path("rspice-save-all-close", "rspiceproj");
        let saved_paths = Rc::new(RefCell::new(Vec::new()));
        let mut state = crate::workbench::app_state::AppState::default();
        rspice_app_services::workbench::lifecycle::project_lifecycle::save_native(
            &mut state,
            SaveScope::AllDocuments,
            &path,
            DestinationAuthority::UserSelected,
        )
        .expect("seed canonical project");
        let active_key = state.model.workspace.content.active_key();
        state
            .model
            .schematic
            .add_component(ComponentType::Capacitor, Point::new(3, 8));
        let close_ac_id = insert_ac_analysis(&mut state);
        state.request_close_project();
        let mut app = test_app_with_file_io(
            state,
            TestFileWorkflowIo {
                saved_paths: Rc::clone(&saved_paths),
                saved_paths_are_reopenable: true,
            },
        );

        app.begin_close_project_after_save(
            rspice_app_services::workbench::lifecycle::project_lifecycle::ProjectCloseDestination::EmptyWorkbench,
        );

        assert!(!app.state.platform.project_lifecycle.is_open());
        // Saving first changes nothing about where the close lands.
        assert!(!app.state.project.project_launcher_open);
        assert_eq!(
            app.state.workbench.workspace,
            rspice_app_state::workbench::workspace::Workspace::Project
        );
        assert!(app.state.workbench.project_review_dialog.request.is_none());
        assert!(saved_paths.borrow().is_empty());
        let persisted =
            rspice_app_services::io::load_project_file(&path).expect("reload closed project");
        assert_eq!(
            persisted
                .file
                .workspace
                .schematic_buffers
                .get(&active_key)
                .expect("saved active schematic")
                .document()
                .components
                .len(),
            1
        );
        assert_eq!(
            persisted
                .file
                .execution_context
                .expect("saved execution context")
                .simulation_plan
                .stable_analysis_plan()
                .expect("saved project owns a stable plan")
                .instance(close_ac_id)
                .expect("save-and-close retains the exact AC identity")
                .kind(),
            AnalysisKind::Ac
        );
        remove_project_artifacts(&path);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn external_change_prevents_save_and_close_and_retains_review_and_work() {
        use rspice_app_services::workbench::lifecycle::project_lifecycle::{
            DestinationAuthority, SaveScope,
        };

        let path = unique_temp_path("rspice-close-external-change", "rspiceproj");
        let mut state = crate::workbench::app_state::AppState::default();
        rspice_app_services::workbench::lifecycle::project_lifecycle::save_native(
            &mut state,
            SaveScope::AllDocuments,
            &path,
            DestinationAuthority::UserSelected,
        )
        .expect("seed canonical project");
        state
            .model
            .schematic
            .add_component(ComponentType::Inductor, Point::new(6, 10));
        state.request_close_project();
        std::fs::write(&path, b"external owner replaced this project snapshot")
            .expect("simulate external replacement");
        let mut app = test_app_with_file_io(
            state,
            TestFileWorkflowIo {
                saved_paths: Rc::new(RefCell::new(Vec::new())),
                saved_paths_are_reopenable: true,
            },
        );

        app.begin_close_project_after_save(
            rspice_app_services::workbench::lifecycle::project_lifecycle::ProjectCloseDestination::EmptyWorkbench,
        );

        assert!(app.state.platform.project_lifecycle.is_open());
        assert_eq!(app.state.model.schematic.document().components.len(), 1);
        assert!(matches!(
            app.state.workbench.project_review_dialog.request.as_ref(),
            Some(rspice_app_workbench::workbench::app::dialogs::confirmation_state::ProjectReviewRequest::CloseProject(_))
        ));
        assert!(
            rspice_app_services::workbench::lifecycle::project_lifecycle::has_unsaved_changes(
                &app.state
            )
        );
        remove_project_artifacts(&path);
    }
}
