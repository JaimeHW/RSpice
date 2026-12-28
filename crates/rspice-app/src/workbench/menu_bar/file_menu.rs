//! File action layer: dirty-state confirmations, project/file IO dispatch,
//! exports and application exit. Rendering lives in the workbench title bar.

use crate::workbench::app_state::AppState;
use rspice_app_project::workbench::workflows::project_workflow::SaveRequestOutcome;
use rspice_app_services::io::FileWorkflowIo;
use rspice_app_workbench::workbench::app::dialogs::confirmation_state::ConfirmationAction;
use rspice_app_workbench::workbench::framework::feature::ModelsPort;

/// Every action reachable from the File menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FileMenuAction {
    NewProject,
    OpenProject,
    SaveProjectAs,
    SaveProjectCopy,
    PackProjectWithResults,
    RevertActiveDocument,
    CloseActiveDocument,
    CloseProject,
    Open,
    Save,
    OpenNetlist,
    ExportCsvWaveforms,
    ImportVerilogA,
    Exit,
}

pub(crate) fn dispatch_file_menu_action(
    state: &mut AppState,
    action: FileMenuAction,
    file_workflow_io: &(impl FileWorkflowIo + ?Sized),
) {
    // A save writes everything else when the text of a field does not read,
    // and an exit asks about it.
    let goes_on = matches!(
        action,
        FileMenuAction::Save
            | FileMenuAction::SaveProjectAs
            | FileMenuAction::SaveProjectCopy
            | FileMenuAction::PackProjectWithResults
            | FileMenuAction::Exit
    );
    if !state.commit_pending_inspector_edit() && !goes_on {
        return;
    }
    match action {
        FileMenuAction::NewProject => {
            if require_project_save_confirmation_if_dirty(state, ConfirmationAction::ProjectNew) {
                return;
            }
            crate::workbench::app::project_transactions::open_new_project_dialog(state);
        }
        FileMenuAction::OpenProject => {
            if require_project_save_confirmation_if_dirty(state, ConfirmationAction::ProjectOpen) {
                return;
            }
            state.open_project();
        }
        FileMenuAction::SaveProjectAs => {
            state.save_project_as();
        }
        FileMenuAction::SaveProjectCopy => {
            state.save_project_copy();
        }
        FileMenuAction::PackProjectWithResults => {
            #[cfg(not(target_arch = "wasm32"))]
            state.pack_project_with_results();
            #[cfg(target_arch = "wasm32")]
            state.prompt_warning(
                "Pack with results needs RSpice for desktop: the browser keeps no results folder.",
            );
        }
        FileMenuAction::Save => {
            let _ = save_everything(state, file_workflow_io);
        }
        FileMenuAction::RevertActiveDocument => {
            state.request_revert_active_document();
        }
        FileMenuAction::CloseActiveDocument => {
            state.close_active_document();
        }
        FileMenuAction::CloseProject => {
            state.request_close_project();
        }
        FileMenuAction::Open => {
            // Inside a project the file is imported as a new cell view and
            // nothing open is replaced, so there is nothing to save first.
            if !state.platform.project_lifecycle.is_open()
                && require_save_confirmation_if_dirty(state, ConfirmationAction::FileOpen)
            {
                return;
            }
            crate::workbench::workflows::file_actions::action_file_open_with_io(
                state,
                file_workflow_io,
            );
        }
        FileMenuAction::OpenNetlist => {
            state.open_deck();
        }
        // The format is asked first; the frame runs the export once it is
        // answered, because the picker is a dialog that lives across frames.
        FileMenuAction::ExportCsvWaveforms => {
            super::open_dataset_export_picker(state);
        }
        FileMenuAction::ImportVerilogA => {
            // Import creates cell views; it never touches the one in front.
            // The picked file becomes cells of its own, which the import form
            // names before any is created, whatever view is open.
            let veriloga = &mut state.code.source_editing.veriloga;
            veriloga.import_requested = true;
        }
        FileMenuAction::Exit => request_exit(state),
    }
}

fn require_save_confirmation_if_dirty(state: &mut AppState, action: ConfirmationAction) -> bool {
    if !state.file_changes() {
        return false;
    }

    state.workbench.confirmation_dialog.show(action);
    true
}

fn request_exit(state: &mut AppState) {
    // An exit already answered is waiting for the simulation to stop.
    if state.shell.exit_once_run_stops || state.wait_for_deck_save() {
        return;
    }
    // A save copying its results to another volume asks whether to wait for it first.
    if state.results_copy_running() {
        state.shell.quit_while_saving = true;
        return;
    }
    if crate::workbench::app::project_transactions::hold_for_configuration_edits(
        state,
        ConfirmationAction::Exit,
        None,
    ) {
        return;
    }
    // Text a field refused is in no save: the reader puts it right, gives it
    // up, or exits without it.
    if ModelsPort::has_unsaved_authoring_changes(&*state.models) || state.shell.left_out.is_some() {
        state
            .workbench
            .confirmation_dialog
            .show(ConfirmationAction::Exit);
        state.name_refused_text();
    } else if !require_save_confirmation_if_dirty(state, ConfirmationAction::Exit) {
        if state.model.simulation.execution.has_active_execution() {
            state
                .workbench
                .confirmation_dialog
                .show(ConfirmationAction::StopAndExit);
        } else {
            state.shell.exit_requested = true;
        }
    }
}

/// Save everything unsaved: the files of the open decks, the model being
/// edited, and the project with every document of it. Every Save the reader
/// chooses is this one, in the menu and in a question asked before the
/// project is left. What cannot be saved is named and keeps nothing else
/// from being saved, but the save is then not complete, and what waits on it
/// does not go on. With no project open, the deck files and the standalone
/// schematic.
pub(crate) fn save_everything(
    state: &mut AppState,
    file_workflow_io: &(impl FileWorkflowIo + ?Sized),
) -> SaveRequestOutcome {
    if !state.platform.project_lifecycle.is_open() {
        return save_without_project(state, file_workflow_io);
    }
    // Why the save is not complete, though the project file may be.
    let mut left_out = None;
    if ModelsPort::model_editor_has_unsaved_changes(&*state.models)
        && let Err(error) = rspice_app_models::workbench::surfaces::workspace::save_edit(
            &mut state.models.workspace,
            &mut state.model,
            &state.platform,
        )
    {
        state.report_failure("Model not saved", error.clone());
        left_out = Some(error);
    }
    let configurations = &state.model.workspace.content.configuration_sets;
    if let Some(name) = state.project.configuration.unapplied_edits(configurations) {
        let edits = format!(
            "The edits to {name} are not applied, so the save leaves them out. Apply them on the Configuration page to save them with the project, or discard them."
        );
        state
            .model
            .report_warning("Configuration edits not saved", edits.clone());
        left_out.get_or_insert(edits);
    }
    let saved = state.save_project_scope(
        rspice_app_services::workbench::lifecycle::project_lifecycle::SaveScope::AllDocuments,
    );
    match (saved, left_out) {
        (SaveRequestOutcome::CanonicalComplete, Some(why)) => SaveRequestOutcome::Failed(why),
        (saved, _) => saved,
    }
}

/// Save the files of the open decks and the standalone schematic, with no
/// project open.
fn save_without_project(
    state: &mut AppState,
    file_workflow_io: &(impl FileWorkflowIo + ?Sized),
) -> SaveRequestOutcome {
    let files = SaveRequestOutcome::CanonicalComplete;
    #[cfg(not(target_arch = "wasm32"))]
    let files = if rspice_app_code::workbench::documents::deck_files::unsaved_files(
        &state.code.netlist,
    ) > 0
    {
        let files = state.save_project_scope(
            rspice_app_services::workbench::lifecycle::project_lifecycle::SaveScope::AllDocuments,
        );
        if !state.standalone_dirty() {
            return files;
        }
        files
    } else {
        files
    };
    let written = crate::workbench::workflows::file_actions::action_file_save_with_io(
        state,
        file_workflow_io,
    );
    if files != SaveRequestOutcome::CanonicalComplete {
        files
    } else if !written {
        SaveRequestOutcome::Cancelled
    } else if state.model.schematic.session.is_dirty {
        SaveRequestOutcome::CopyOnly
    } else {
        SaveRequestOutcome::CanonicalComplete
    }
}

fn require_project_save_confirmation_if_dirty(
    state: &mut AppState,
    action: ConfirmationAction,
) -> bool {
    if state.wait_for_deck_save() {
        return true;
    }
    if crate::workbench::app::project_transactions::hold_for_configuration_edits(
        state, action, None,
    ) {
        return true;
    }
    if !state.leaving_loses_work() && !ModelsPort::model_editor_has_unsaved_changes(&*state.models)
    {
        return false;
    }

    state.workbench.confirmation_dialog.show(action);
    state.name_refused_text();
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    /// New, Open, Open netlist and Exit each take the open project away, so
    /// each first asks about configuration edits that are not applied, before
    /// it asks about saving or does anything else.
    #[test]
    fn leaving_the_project_waits_on_configuration_edits_not_applied() {
        let fixture = crate::workbench::examples::hierarchy_reference::build();
        let mut state = fixture.state;
        let catalog = state.model.workspace.content.configuration_sets.clone();
        state
            .project
            .configuration
            .edit(&catalog, fixture.configuration, |definition| {
                definition.stop_views = vec!["schematic".to_owned()];
            });
        assert!(state.project.configuration.is_dirty(&catalog));
        for (action, held) in [
            (FileMenuAction::NewProject, ConfirmationAction::ProjectNew),
            (FileMenuAction::OpenProject, ConfirmationAction::ProjectOpen),
            (FileMenuAction::Exit, ConfirmationAction::Exit),
        ] {
            state.project.configuration_dialog.leaving = None;
            dispatch_file_menu_action(&mut state, action, &NoIo);
            assert_eq!(
                state
                    .project
                    .configuration_dialog
                    .leaving
                    .as_ref()
                    .map(|leaving| leaving.action),
                Some(held),
                "{action:?}"
            );
            assert!(!state.workbench.confirmation_dialog.visible, "{action:?}");
            assert!(!state.shell.exit_requested, "{action:?}");
        }
    }

    /// A project nobody has touched since it was made, by a first start or by
    /// New project, has nothing to save: New project goes straight to its
    /// form. Once it is edited, New project asks first.
    #[test]
    fn an_untouched_project_is_replaced_without_asking_to_save() {
        let mut state = AppState::default();
        dispatch_file_menu_action(&mut state, FileMenuAction::NewProject, &NoIo);
        assert!(!state.workbench.confirmation_dialog.visible, "first start");

        state
            .create_new_project_with(
                &rspice_app_project::workbench::workflows::project_workflow::NewProjectParams {
                    name: "amp".to_owned(),
                    root_library: "amp".to_owned(),
                    top_cell: "top".to_owned(),
                },
            )
            .expect("new project");
        dispatch_file_menu_action(&mut state, FileMenuAction::NewProject, &NoIo);
        assert!(!state.workbench.confirmation_dialog.visible, "new project");

        state
            .model
            .workspace
            .content
            .project
            .rename("amp2")
            .expect("valid name");
        dispatch_file_menu_action(&mut state, FileMenuAction::NewProject, &NoIo);
        assert!(
            state.workbench.confirmation_dialog.visible,
            "edited project"
        );
    }

    struct NoIo;

    impl rspice_app_services::io::FileWorkflowIo for NoIo {
        #[cfg(not(target_arch = "wasm32"))]
        fn show_open_dialog(
            &self,
        ) -> Result<std::path::PathBuf, rspice_app_services::io::SchematicIoError> {
            panic!("unexpected file I/O")
        }
        fn show_save_dialog(
            &self,
            _: Option<&str>,
        ) -> Result<std::path::PathBuf, rspice_app_services::io::SchematicIoError> {
            panic!("unexpected file I/O")
        }
        fn load_schematic(
            &self,
            _: &std::path::Path,
        ) -> Result<
            rspice_app_state::state::SchematicState,
            rspice_app_services::io::SchematicIoError,
        > {
            panic!("unexpected file I/O")
        }
        fn save_schematic(
            &self,
            _: &rspice_app_state::state::SchematicState,
            _: &std::path::Path,
            _: bool,
        ) -> Result<(), rspice_app_services::io::SchematicIoError> {
            panic!("unexpected file I/O")
        }
    }

    /// A save the picker answers with no file: nothing is written.
    struct NoFile;

    impl rspice_app_services::io::FileWorkflowIo for NoFile {
        #[cfg(not(target_arch = "wasm32"))]
        fn show_open_dialog(
            &self,
        ) -> Result<std::path::PathBuf, rspice_app_services::io::SchematicIoError> {
            NoIo.show_open_dialog()
        }
        fn show_save_dialog(
            &self,
            _: Option<&str>,
        ) -> Result<std::path::PathBuf, rspice_app_services::io::SchematicIoError> {
            Err(rspice_app_services::io::SchematicIoError::Io(
                "no file".to_owned(),
            ))
        }
        fn load_schematic(
            &self,
            path: &std::path::Path,
        ) -> Result<
            rspice_app_state::state::SchematicState,
            rspice_app_services::io::SchematicIoError,
        > {
            NoIo.load_schematic(path)
        }
        fn save_schematic(
            &self,
            schematic: &rspice_app_state::state::SchematicState,
            path: &std::path::Path,
            overwrite: bool,
        ) -> Result<(), rspice_app_services::io::SchematicIoError> {
            NoIo.save_schematic(schematic, path, overwrite)
        }
    }

    /// A save goes on without a value the inspector refused, which stays in
    /// its field. A value that reads is in the design before the reader is
    /// asked about unsaved changes.
    #[test]
    fn a_save_leaves_a_refused_draft_out_and_new_project_takes_one_that_reads() {
        use rspice_app_workbench::workbench::state::console_views::{
            InlineEditField, InlineEditSession,
        };
        let mut state = AppState::default();
        state
            .model
            .schematic
            .document_mut_for_test()
            .components
            .clear();
        state.model.schematic.add_component(
            rspice_app_state::state::ComponentType::VoltageSource,
            rspice_app_state::state::Point::origin(),
        );
        state.model.schematic.clear_undo_history();
        state.model.schematic.session.is_dirty = false;
        let expected = state.model.schematic.document().components[0].clone();
        let mut candidate = expected.clone();
        candidate.name = "V9".to_owned();
        let authority = state.inline_edit_authority();
        state.workbench.inline_edit.begin(InlineEditSession {
            expected,
            field: InlineEditField::Instance,
            authority,
            description: "rename instance".to_owned(),
            buffer: "invalid name".to_owned(),
            candidate: None,
            error: Some("Invalid instance designator".to_owned()),
            widget: None,
        });
        // Keep a regressed dispatch on the injectable standalone-file backend;
        // a failed assertion must never open a native project-save picker.
        state.close_project_session();
        dispatch_file_menu_action(&mut state, FileMenuAction::Save, &NoFile);
        assert_eq!(state.model.schematic.document().components[0].name, "V1");
        assert!(
            state
                .workbench
                .inline_edit
                .session()
                .unwrap()
                .error
                .is_some()
        );
        assert!(!state.model.schematic.can_undo());
        assert!(state.model.project_undo_sequence().is_none());
        state.open_project_session();
        state
            .workbench
            .inline_edit
            .set_draft("V9".to_owned(), Ok(candidate));
        dispatch_file_menu_action(&mut state, FileMenuAction::NewProject, &NoIo);
        assert_eq!(state.model.schematic.document().components[0].name, "V9");
        assert!(state.workbench.inline_edit.session().is_none());
        assert_eq!(
            state.workbench.confirmation_dialog.pending_action,
            Some(ConfirmationAction::ProjectNew)
        );
    }
}
