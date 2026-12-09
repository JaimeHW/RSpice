//! The document bar's Models tabs: the workspace's pinned root, then each
//! model open for editing.

use crate::workbench::slots::ModelsState;
use crate::workbench::state::WorkspaceDocumentId;

use crate::workbench::state::workbench_session::WorkspaceDocument;

/// The Models workspace's documents: its root, then a tab per model open
/// for editing, marked while it has changes not saved.
pub fn models_documents(state: &ModelsState) -> Vec<WorkspaceDocument> {
    let mut documents = vec![WorkspaceDocument {
        id: WorkspaceDocumentId::Models,
        library: None,
        name: "Parts".to_owned(),
        kind: None,
        dirty: false,
    }];
    documents.extend(
        state
            .workspace
            .documents
            .iter()
            .map(|document| WorkspaceDocument {
                id: WorkspaceDocumentId::ModelDocument(document.key.clone()),
                library: None,
                name: document.name.clone(),
                kind: None,
                dirty: document.dirty() || document.new,
            }),
    );
    documents
}

/// The document in front of the Models workspace.
pub fn models_page_document(state: &ModelsState) -> WorkspaceDocumentId {
    state.workspace.front.clone().map_or(
        WorkspaceDocumentId::Models,
        WorkspaceDocumentId::ModelDocument,
    )
}
