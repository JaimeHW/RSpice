//! The document bar's Verify tab: the workspace is one document.

use crate::workbench::design_system::WorkbenchIcon;
use crate::workbench::state::{Workspace, WorkspaceDocumentId};

use crate::workbench::state::workbench_session::WorkspaceDocument;

/// The Verify workspace's one document.
pub fn verification_documents() -> Vec<WorkspaceDocument> {
    vec![WorkspaceDocument {
        id: WorkspaceDocumentId::Verification,
        label: Workspace::Verify.label().to_owned(),
        icon: WorkbenchIcon::Verify,
        dirty: false,
    }]
}
