//! The document bar's Models tab: the workspace's pinned root document.

use crate::workbench::state::WorkspaceDocumentId;

use crate::workbench::state::workbench_session::{DocumentStanding, WorkspaceDocument};

/// The Models workspace's one document, its pinned root.
pub fn models_documents() -> Vec<WorkspaceDocument> {
    vec![WorkspaceDocument {
        id: WorkspaceDocumentId::Models,
        library: None,
        name: "Models".to_owned(),
        kind: None,
        dirty: false,
        standing: DocumentStanding::Current,
    }]
}
