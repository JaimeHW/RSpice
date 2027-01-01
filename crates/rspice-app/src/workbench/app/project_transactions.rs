//! The project transactions over the whole application that the
//! application root's own code calls: the File menu's New project opener
//! and the hold for a live session and for unapplied configuration edits, and the tests' project
//! apply. They sit in the root's layer, below the workflows; the rest sit in
//! `session::project_transactions`, above them.

use crate::workbench::app_state::AppState;
use rspice_app_project::workbench::app::dialogs::project::configuration_dialogs::Leaving;
use rspice_app_project::workbench::app::dialogs::project::new_project::NewProjectDialogState;
#[cfg(test)]
use rspice_app_project::workbench::workflows::project_workflow::ProjectLoadOrigin;
#[cfg(test)]
use rspice_app_project::workbench::workflows::project_workflow::report_lifecycle_error;
#[cfg(test)]
use rspice_app_services::io::ProjectSnapshot;
use rspice_app_services::services::recent_files::{RecentKind, project_folder};
use rspice_app_state::state::workspace::{DEFAULT_PROJECT_LIBRARY, DEFAULT_TOP_CELL};
use rspice_app_state::workbench::examples::Example;
use rspice_app_workbench::workbench::app::dialogs::confirmation_state::ConfirmationAction;

/// Open the transaction with the default location, name, library and top
/// cell. The name is the
/// default project name, numbered past any folder of it in the location, and
/// the dialog opens on it selected, so typing a name replaces it and Enter
/// takes it as it is.
pub(crate) fn open_new_project_dialog(state: &mut AppState) {
    state.project.new_project = NewProjectDialogState {
        open: true,
        location: project_folder(&state.platform.recent_files)
            .map(|folder| folder.display().to_string())
            .unwrap_or_default(),
        library: DEFAULT_PROJECT_LIBRARY.to_owned(),
        top_cell: DEFAULT_TOP_CELL.to_owned(),
        ..NewProjectDialogState::default()
    };
    state.project.new_project.offer_free_name();
}

/// What ends the live session that this window hosts, held while the host is
/// asked about it.
#[derive(Debug, Clone)]
pub(crate) enum LeavesLiveSession {
    To(Leaving),
    Example(Example),
}

/// Ask first when this window hosts a live session of the open project.
/// Returns whether it asks.
pub(crate) fn hold_for_live_session(
    state: &mut AppState,
    leaves: impl FnOnce() -> LeavesLiveSession,
) -> bool {
    if state.model.live.hosting {
        state.shell.leaves_live_session = Some(leaves());
    }
    state.model.live.hosting
}

/// Hold `action`, which takes the open project away, while something has to
/// be answered first: this window hosts a live session of the project, which
/// ends with it, or the Configuration page has edits that are not applied.
/// The question goes on with the action. Returns whether it held the action.
pub(crate) fn hold_before_leaving(
    state: &mut AppState,
    action: ConfirmationAction,
    recent: Option<(std::path::PathBuf, RecentKind)>,
) -> bool {
    let leaving = Leaving { action, recent };
    if hold_for_live_session(state, || LeavesLiveSession::To(leaving.clone())) {
        return true;
    }
    if !state
        .project
        .configuration
        .is_dirty(&state.model.workspace.content.configuration_sets)
    {
        return false;
    }
    state.project.configuration_dialog.leaving = Some(leaving);
    true
}

#[cfg(test)]
pub(crate) fn apply_loaded_project(
    state: &mut AppState,
    project: ProjectSnapshot,
    origin: ProjectLoadOrigin<'_>,
) -> bool {
    let transaction =
        match rspice_app_services::workbench::lifecycle::project_lifecycle::begin_project_replacement(state) {
            Ok(transaction) => transaction,
            Err(error) => {
                report_lifecycle_error(
                    &mut state.model,
                    &mut state.workbench,
                    error,
                    "Project open blocked",
                );
                return false;
            }
        };
    state.apply_loaded_project_authorized(project, origin, None, transaction)
}
