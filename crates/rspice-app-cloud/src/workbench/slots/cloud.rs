//! The cloud feature's dialogs: the update check, published pages and live
//! sessions; and what the sessions it runs show other features.

use crate::workbench::framework::feature::{CloudSessionPort, HostsResult, LiveCursor};
use crate::workbench::live_session::CloudHandles;

/// What the cloud feature keeps open between frames.
#[derive(Debug, Clone, Default)]
pub struct CloudState {
    /// Check for updates, and the check in flight.
    pub update_check: crate::workbench::app::dialogs::update_check::UpdateCheckDialogState,

    /// The windows about published pages that are open.
    pub windows: crate::workbench::publish::PublishWindows,

    /// The live session's panel under the title bar.
    pub live_panel: crate::workbench::chrome::live_panel::LivePanelState,
}

impl CloudSessionPort for CloudHandles {
    fn account_holder(&self) -> Option<String> {
        let cloud = self.account.snapshot();
        let principal = cloud.principal.as_ref().filter(|_| cloud.signed_in())?;
        principal
            .display_name
            .clone()
            .or_else(|| principal.email.clone())
            .filter(|name| !name.is_empty())
    }

    fn live_cursors(&self, view: &str) -> Vec<LiveCursor> {
        (self.live.pointers(view).into_iter())
            .map(|(app, name, x, y)| LiveCursor {
                app: app.as_u128(),
                name,
                x,
                y,
            })
            .collect()
    }

    fn hosts_results(&self) -> Vec<HostsResult> {
        self.live.hosts_results()
    }
}
