//! Hierarchy candidates preserve design authority without copying their documents again.
use super::super::component::Component;
use super::super::hierarchy::{HierarchyDocument, HierarchySource};
use super::super::sheet_move::{SheetMove, SheetMoveError, SheetMoveSource, move_to_sheet};
use super::Schematic;
use super::history::EditHistory;
use crate::resolved_symbol::ResolvedCellSymbol;
use std::collections::HashSet;

impl Schematic {
    pub fn hierarchy_source<'a>(
        &'a self,
        selected_components: &'a HashSet<u64>,
        selected_count: usize,
    ) -> HierarchySource<'a> {
        HierarchySource {
            document: &self.document,
            identity: &self.identity,
            topology_version: self.topology_version,
            selected_components,
            selected_count,
        }
    }

    /// Move the parts `source` names to another sheet, with the wires only
    /// they use, and join what that cuts. `symbol` gives the authored symbol
    /// a placed cell is drawn with. An error leaves the drawing half changed,
    /// so the caller edits a copy; nothing goes on its undo history.
    pub fn move_to_sheet<'s>(
        &mut self,
        source: &SheetMoveSource<'_>,
        symbol: impl Fn(&Component) -> Option<&'s ResolvedCellSymbol>,
    ) -> Result<SheetMove, SheetMoveError> {
        self.count_reference_names();
        let moved = move_to_sheet(&mut self.document, &mut self.identity, source, symbol)?;
        self.invalidate_topology();
        Ok(moved)
    }

    /// Count the names of the parts held now as used, before some of them are
    /// taken out of reach of an edit that names a new part.
    pub fn count_reference_names(&mut self) {
        self.identity.count_reference_names(&self.document);
    }

    pub fn clone_with_hierarchy_document(&self, candidate: HierarchyDocument) -> Self {
        Self {
            document: candidate.document.into(),
            identity: candidate.identity,
            topology_version: self
                .topology_version
                .wrapping_add(candidate.topology_changes),
            content_version: self.content_version,
            by_others: self.by_others,
            history: self.history.clone(),
            position: super::Position::UNNAMED,
        }
    }

    pub fn from_hierarchy_document(candidate: HierarchyDocument) -> Self {
        Self {
            document: candidate.document.into(),
            identity: candidate.identity,
            topology_version: candidate.topology_changes,
            content_version: 0,
            by_others: super::ByOthers::default(),
            history: EditHistory::default(),
            position: super::Position::UNNAMED,
        }
    }
}
