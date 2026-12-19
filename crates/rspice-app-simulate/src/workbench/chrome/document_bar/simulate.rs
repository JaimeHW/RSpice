//! The document bar's Verify tab: the workspace is one document.

use crate::workbench::state::{Workspace, WorkspaceDocumentId};

use crate::workbench::state::workbench_session::{DocumentStanding, WorkspaceDocument};

/// The Verify workspace's one document.
pub fn verification_documents() -> Vec<WorkspaceDocument> {
    vec![WorkspaceDocument {
        id: WorkspaceDocumentId::Verification,
        library: None,
        name: Workspace::Verify.label().to_owned(),
        kind: None,
        dirty: false,
        standing: DocumentStanding::Current,
    }]
}
