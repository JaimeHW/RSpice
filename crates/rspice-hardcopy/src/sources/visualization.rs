//! What the pages of a result document are called and known by.

use super::compact_display;
use rspice_results::visualization_document::{Page, Pane, PaneId, VisualizationDocument};
use rspice_vocabulary::product::{ProjectId, ResultDocumentId};

/// What a printed pane is called: its document and the pane, with the page
/// between them where the document has more than one.
pub fn visualization_pane_title(
    document: &VisualizationDocument,
    page: &Page,
    pane: &Pane,
) -> String {
    let mut parts = vec![document.title()];
    if document.pages().len() > 1 {
        parts.push(&page.title);
    }
    parts.push(&pane.title);
    compact_display(&parts.join(" · "), "Result document pane")
}

pub fn visualization_document_pane_source_key(
    project_id: ProjectId,
    document_id: ResultDocumentId,
    pane_id: PaneId,
) -> String {
    format!(
        "project:{}:result-document:{}:pane:{}",
        project_id.as_uuid(),
        document_id,
        pane_id.get()
    )
}
