//! The cloud feature's dialogs: the update check, published pages and live
//! sessions; and what the sessions it runs show other features.

use crate::services::live_protocol::CursorLocus;
use crate::workbench::framework::feature::{CloudSessionPort, LiveCursor};
use crate::workbench::live_session::CloudHandles;

/// What the cloud feature keeps open between frames.
#[derive(Debug, Clone, Default)]
pub struct CloudState {
    /// Check for updates, and the check in flight.
    pub update_check: crate::workbench::app::dialogs::update_check::UpdateCheckDialogState,

    /// The windows about published pages that are open.
    pub windows: crate::workbench::publish::PublishWindows,

    /// Live-session lifecycle controls (start review, host roster, guest view).
    pub live_session: crate::workbench::app::dialogs::live_session::LiveSessionDialogState,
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

    /// A peer's cursor counts when it sits on `doc` at a finite point.
    fn live_cursors(&self, doc: &str) -> Vec<LiveCursor> {
        self.live_session
            .peers()
            .filter_map(|peer| match peer.cursor.as_ref() {
                Some(CursorLocus::Canvas {
                    doc: peer_doc,
                    x,
                    y,
                }) if peer_doc == doc && x.is_finite() && y.is_finite() => Some(LiveCursor {
                    principal: peer.identity.principal_id.as_u128(),
                    name: self.live_session.display_name(&peer.identity),
                    x: *x,
                    y: *y,
                }),
                _ => None,
            })
            .collect()
    }
}
