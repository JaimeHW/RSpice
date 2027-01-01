//! A project of the cloud takes the place of the open one: from its file on
//! this computer, or as another version that has arrived.

use std::path::PathBuf;

use crate::workbench::app::RSpiceApp;
use crate::workbench::app::project_transactions::LeavesLiveSession;
use crate::workbench::app_state::AppState;
use crate::workbench::menu_bar::require_project_save_confirmation_if_dirty;
use rspice_app_services::services::recent_files::{RecentFile, RecentKind};
use rspice_app_services::workbench::lifecycle::project_lifecycle::working_stamp;
use rspice_app_state::state::{CellViewRef, SheetId};
use rspice_app_state::workbench::workspace::Workspace;
use rspice_app_workbench::workbench::app::dialogs::confirmation_state::ConfirmationAction;
use rspice_app_workbench::workbench::framework::requests::SheetRequest;

#[cfg(not(target_arch = "wasm32"))]
use crate::workbench::features;
#[cfg(not(target_arch = "wasm32"))]
use rspice_app_cloud::workbench::cloud::CloudFeature;

#[cfg(target_arch = "wasm32")]
mod browser;

#[cfg(target_arch = "wasm32")]
pub(crate) use browser::CloudVersion;

const TAKES: ConfirmationAction = ConfirmationAction::TakeCloudVersion;

/// What was in front before another version of the project took its place.
struct InFront {
    workspace: Workspace,
    view: CellViewRef,
    sheet: Option<SheetId>,
}

impl InFront {
    fn of(state: &AppState) -> Self {
        Self {
            workspace: state.workbench.workspace,
            view: state.model.workspace.content.active_view.clone(),
            sheet: state.model.active_sheet_id(),
        }
    }

    /// Go back there, as far as the new version has it.
    fn show(self, app: &mut RSpiceApp) {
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

impl RSpiceApp {
    pub(crate) fn open_cloud_file(&mut self, file: PathBuf) {
        self.open_recent_file(RecentFile {
            kind: RecentKind::Project,
            path: file,
            opened_at_unix_ms: 0,
            pinned: false,
            missing: false,
            project_name: String::new(),
        });
    }

    /// Ask what becomes of changes that were not saved, before another
    /// version of the project takes its place. What the person let go before
    /// is not asked again.
    pub(crate) fn answer_cloud_version(&mut self) {
        self.take_fields();
        let stamp = working_stamp(&self.state);
        if self.cloud.saves.may_take_over(&stamp)
            || !require_project_save_confirmation_if_dirty(&mut self.state, TAKES)
        {
            self.take_cloud_version();
        }
    }

    /// Go on with the version that takes the place of the open project, and
    /// put it there once it is here.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn take_cloud_version(&mut self) {
        let stamp = working_stamp(&self.state);
        let Some(coming) = CloudFeature::go_over(&mut features::cx(self), stamp) else {
            return;
        };
        let in_front = InFront::of(&self.state);
        let file = coming.file.clone();
        let put = |state: &mut AppState| {
            let taken = coming.place()?;
            let elsewhere = &mut state.platform.results_elsewhere;
            elsewhere.extend(taken.missing_results().iter().cloned());
            Ok(taken)
        };
        let end = (self.state).open_replaced_project(&file, put, |taken| taken.put_back());
        if end.is_ok() {
            in_front.show(self);
        }
        CloudFeature::went_over(&mut features::cx(self), end);
    }

    /// Give the version up when the person kept the open project.
    pub(crate) fn poll_cloud_version(&mut self) {
        #[cfg(target_arch = "wasm32")]
        self.follow_cloud_version();
        if !self.cloud.saves.waits_to_take_over() {
            return;
        }
        let state = &self.state;
        let leaves = state.project.configuration_dialog.leaving.as_ref();
        let session = state.shell.leaves_live_session.as_ref();
        let is_asked = state.workbench.confirmation_dialog.asks_about(TAKES)
            || leaves.is_some_and(|leaves| leaves.action == TAKES)
            || session.is_some_and(
                |session| matches!(session, LeavesLiveSession::To(to) if to.action == TAKES),
            );
        if !is_asked {
            self.cloud.saves.keep_open_project();
        }
    }
}
