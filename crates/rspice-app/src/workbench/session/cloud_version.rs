//! A project of the cloud takes the place of the open one: from its file on
//! this computer, or as another version that has arrived.

use std::path::PathBuf;

use crate::workbench::app::RSpiceApp;
use crate::workbench::app::project_transactions::LeavesLiveSession;
use crate::workbench::menu_bar::require_project_save_confirmation_if_dirty;
use rspice_app_services::services::recent_files::{RecentFile, RecentKind};
use rspice_app_services::workbench::lifecycle::project_lifecycle::working_stamp;
use rspice_app_workbench::workbench::app::dialogs::confirmation_state::ConfirmationAction;

#[cfg(not(target_arch = "wasm32"))]
use crate::workbench::app::cloud_version::InFront;
#[cfg(not(target_arch = "wasm32"))]
use crate::workbench::app_state::AppState;
#[cfg(not(target_arch = "wasm32"))]
use crate::workbench::features;
#[cfg(not(target_arch = "wasm32"))]
use rspice_app_cloud::workbench::cloud::CloudFeature;

#[cfg(target_arch = "wasm32")]
mod browser;

const TAKES: ConfirmationAction = ConfirmationAction::TakeCloudVersion;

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
