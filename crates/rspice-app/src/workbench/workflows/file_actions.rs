//! The File menu's schematic open and save actions, and the save of
//! everything the open project and its files have unsaved, over an injectable
//! `FileWorkflowIo` so the tests run them without a disk or a file picker.

use crate::workbench::app_state::AppState;
use rspice_app_models::workbench::surfaces::workspace::{EditSave, save_edit};
use rspice_app_project::workbench::workflows::project_workflow::SaveRequestOutcome;
use rspice_app_services::io::FileWorkflowIo;
use rspice_app_workbench::workbench::framework::feature::ModelsPort;

pub(in crate::workbench) fn action_file_open_with_io(
    state: &mut AppState,
    io: &(impl FileWorkflowIo + ?Sized),
) {
    state.open_schematic_from_dialog_with_io(io);
}

pub(in crate::workbench) fn action_file_save_with_io(
    state: &mut AppState,
    io: &(impl FileWorkflowIo + ?Sized),
) -> bool {
    state.save_schematic_with_io(io)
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
    let mut left_out = None;
    if ModelsPort::model_editor_has_unsaved_changes(&*state.models) {
        let models = &mut state.models.workspace;
        match save_edit(models, &mut state.model, &state.platform) {
            Ok(EditSave::Saved(_)) => {}
            // The project waits for the model, and is saved with it.
            Ok(EditSave::Reading) => {
                if let Some(transaction) = models.wait_for_edit_save() {
                    return SaveRequestOutcome::CanonicalPending(transaction);
                }
            }
            Err(error) => {
                state.report_failure("Model not saved", error.clone());
                left_out = Some(error);
            }
        }
    }
    save_with_model(state, left_out)
}

/// Save everything unsaved but the model being edited, which is saved by now,
/// or is not and `left_out` says why.
pub(crate) fn save_with_model(
    state: &mut AppState,
    mut left_out: Option<String>,
) -> SaveRequestOutcome {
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
    let written = action_file_save_with_io(state, file_workflow_io);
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
