//! Persisted open-document identity, occurrence, and access marking.

use rspice_design::{library::ViewType, occurrence::DocumentOccurrence};
use rspice_design_model::cell_view::CellViewRef;
use serde::{Deserialize, Serialize};

/// One open view tab in the workspace.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OpenCellView {
    pub reference: CellViewRef,
    pub view_type: ViewType,
    pub dirty: bool,
    /// The exact occurrence this document is editing. Its terminal master is
    /// always `reference`.
    pub occurrence: DocumentOccurrence,
    /// The occurrence it had before an instance on the way was taken out of
    /// the design, kept for this session: once Undo puts the instance back,
    /// the document is reached through it again.
    #[serde(skip)]
    pub gone: Option<DocumentOccurrence>,
    /// Whether this document was opened as a read-only hierarchy reference.
    /// The marking belongs to the tab, so returning to it later still refuses
    /// writes.
    pub read_only_reference: bool,
}

impl OpenCellView {
    pub fn new(reference: CellViewRef, view_type: ViewType) -> Self {
        Self {
            occurrence: DocumentOccurrence::rooted(reference.clone()),
            gone: None,
            reference,
            view_type,
            dirty: false,
            read_only_reference: false,
        }
    }
}
