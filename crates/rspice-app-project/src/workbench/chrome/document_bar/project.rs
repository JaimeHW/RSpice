//! The document bar's Project tab: the workspace's one document. Its pages
//! are the tabs under it, which name the page in front.

use crate::workbench::state::WorkspaceDocumentId;

use crate::workbench::state::workbench_session::{DocumentStanding, WorkspaceDocument};

/// The Project workspace's one document, the project.
pub fn project_documents() -> Vec<WorkspaceDocument> {
    vec![WorkspaceDocument {
        id: WorkspaceDocumentId::Project,
        library: None,
        name: "Project".to_owned(),
        kind: None,
        dirty: false,
        standing: DocumentStanding::Current,
    }]
}
