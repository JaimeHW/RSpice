//! What the application holds while another version from the cloud takes the
//! place of the open project: what was in front before, and in the browser the
//! step that the exchange is at.

use crate::workbench::app::RSpiceApp;
use crate::workbench::app_state::AppState;
use rspice_app_state::state::{CellViewRef, SheetId};
use rspice_app_state::workbench::workspace::Workspace;
use rspice_app_workbench::workbench::framework::requests::SheetRequest;

#[cfg(target_arch = "wasm32")]
pub(crate) use browser::CloudVersion;
#[cfg(target_arch = "wasm32")]
pub(in crate::workbench) use browser::{Slot, Step, Undone};

#[cfg(target_arch = "wasm32")]
mod browser;

/// What was in front before another version of the project took its place.
pub(in crate::workbench) struct InFront {
    workspace: Workspace,
    view: CellViewRef,
    sheet: Option<SheetId>,
}

impl InFront {
    pub(in crate::workbench) fn of(state: &AppState) -> Self {
        Self {
            workspace: state.workbench.workspace,
            view: state.model.workspace.content.active_view.clone(),
            sheet: state.model.active_sheet_id(),
        }
    }

    /// Go back there, as far as the new version has it.
    pub(in crate::workbench) fn show(self, app: &mut RSpiceApp) {
        app.restore_workspace_after_project_load();
        let state = &mut app.state;
        if state.model.cell_view_type(&self.view).is_some() {
            state.open_workspace_view(self.view);
        }
        let sheets = state.model.active_sheet_catalog();
        if let Some(sheet) = self.sheet
            && state.model.active_sheet_id() != Some(sheet)
            && sheets.is_some_and(|sheets| sheets.find(sheet).is_some())
        {
            state.workbench.outbox.push(SheetRequest::Open(sheet));
        }
        state.workbench.activate(self.workspace);
    }
}
