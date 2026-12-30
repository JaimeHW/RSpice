//! Per-document occurrences and navigation projections.

use super::*;
use rspice_design::occurrence::{DocumentOccurrence, OccurrencePrune};

impl ProjectWorkspace {
    pub fn active_key(&self) -> String {
        self.active_view.key()
    }

    pub fn active_display_path(&self) -> String {
        self.active_view.display_path()
    }

    /// The type of the active document, or `None` while no open document is
    /// the active view: nothing is open there to have a type.
    pub fn active_view_type(&self) -> Option<ViewType> {
        self.open_views
            .iter()
            .find(|open| open.reference == self.active_view)
            .map(|open| open.view_type)
    }

    /// Whether the active document is a Verilog, Verilog-A or Verilog-AMS
    /// view: a project source the code editor edits and the compiler reads.
    pub fn active_view_is_hdl_source(&self) -> bool {
        self.active_view_type()
            .is_some_and(|view_type| view_type.is_hdl_source())
    }

    pub fn active_schematic_reference(&self) -> CellViewRef {
        if self.active_view_type() == Some(ViewType::Symbol) {
            return CellViewRef::new(
                &self.active_view.library,
                &self.active_view.cell,
                DEFAULT_SCHEMATIC_VIEW,
            );
        }
        self.active_view.clone()
    }

    /// The occurrence the active document is editing.
    pub fn active_occurrence(&self) -> Option<&DocumentOccurrence> {
        self.open_views
            .iter()
            .find(|open| open.reference == self.active_view)
            .map(|open| &open.occurrence)
    }

    /// The cell view at the top of the occurrence the active document is
    /// editing: itself, unless it was descended into from another.
    pub fn occurrence_root(&self) -> &CellViewRef {
        self.active_occurrence()
            .map_or(&self.active_view, |occurrence| &occurrence.root)
    }

    /// The active document's occurrence, or the root occurrence its reference
    /// implies while no document claims it.
    pub fn active_occurrence_or_root(&self) -> DocumentOccurrence {
        self.active_occurrence()
            .cloned()
            .unwrap_or_else(|| DocumentOccurrence::rooted(self.active_view.clone()))
    }

    pub fn set_active_occurrence(&mut self, occurrence: DocumentOccurrence) {
        let active = self.active_view.clone();
        if let Some(open) = self
            .open_views
            .iter_mut()
            .find(|open| open.reference == active)
        {
            occurrence.debug_assert_opens(&open.reference);
            open.occurrence = occurrence;
            open.gone = None;
        }
        self.project_active_occurrence();
    }

    /// Take every document that was opened through one of the `moved`
    /// instances of `drawing` along into the block they went into: `instance`
    /// of `block`, which stands in their place.
    pub fn move_occurrences_into_block(
        &mut self,
        drawing: &CellViewRef,
        moved: &[String],
        instance: &str,
        block: &CellViewRef,
    ) {
        for open in &mut self.open_views {
            let through = (open.occurrence).moved_into_block(drawing, moved, instance, block);
            if let Some(occurrence) = through {
                open.occurrence = occurrence;
            }
        }
        self.project_active_occurrence();
    }

    /// Show the active document as its cell alone while an instance it was
    /// opened through is not in the design, and through that instance again
    /// once it is back.
    pub fn settle_active_occurrence(&mut self) {
        let active = |open: &OpenCellView| open.reference == self.active_view;
        let Some(index) = self.open_views.iter().position(active) else {
            return;
        };
        let open = &self.open_views[index];
        let settled = match &open.gone {
            Some(gone) if self.leads_somewhere(gone) == Some(true) => (gone.clone(), None),
            _ if self.leads_somewhere(&open.occurrence) == Some(false) => (
                DocumentOccurrence::rooted(open.reference.clone()),
                Some(open.occurrence.clone()),
            ),
            _ => return,
        };
        let open = &mut self.open_views[index];
        (open.occurrence, open.gone) = settled;
        self.project_active_occurrence();
    }

    /// Whether each instance on `occurrence` is placed in the drawing above it
    /// and stands on the cell the occurrence opens there: the cell it places,
    /// or one a configuration runs in its place. `None` where a drawing on the
    /// way is not at hand to tell.
    fn leads_somewhere(&self, occurrence: &DocumentOccurrence) -> Option<bool> {
        for (drawing, step) in occurrence.masters().zip(&occurrence.steps) {
            let drawing = self.schematic_buffers.get(&drawing.key())?.document();
            let opened = &step.master;
            let placed = (drawing.components.iter())
                .find(|component| component.name.eq_ignore_ascii_case(&step.instance_name))
                .and_then(|component| component.library_cell.as_ref());
            let stands = placed.is_some_and(|placed| {
                (placed.library.eq_ignore_ascii_case(&opened.library)
                    && placed.cell.eq_ignore_ascii_case(&opened.cell))
                    || self.runs_in_place_of_another(&opened.library, &opened.cell)
            });
            if !stands {
                return Some(false);
            }
        }
        Some(true)
    }

    /// Whether a configuration of the project runs `library`/`cell` in the
    /// place of a cell the design places.
    fn runs_in_place_of_another(&self, library: &str, cell: &str) -> bool {
        self.configuration_sets.configurations().iter().any(|set| {
            let instances = set.overrides().iter().map(|binding| &binding.target);
            let cells = set.cell_bindings().iter().map(|binding| &binding.target);
            instances
                .chain(cells)
                .flatten()
                .any(|target| target.names(library, cell))
        })
    }

    /// Root at its own reference every document whose occurrence does not
    /// end there, as only a damaged tab record can. It never invents a step:
    /// such a document is a root, not a guessed descent.
    fn root_stray_occurrences(&mut self) {
        for open in &mut self.open_views {
            if open.occurrence.terminal_master() != &open.reference {
                open.occurrence = DocumentOccurrence::rooted(open.reference.clone());
            }
        }
    }

    /// Refresh the session-global breadcrumb from the active document.
    ///
    /// The two vectors are a read-only projection for surfaces that have not
    /// moved onto the per-document occurrence yet; the occurrence on the open
    /// document is the authority, and this is the only writer.
    pub fn project_active_occurrence(&mut self) {
        let occurrence = self.active_occurrence_or_root();
        self.hierarchy_stack = occurrence.masters().cloned().collect();
        self.hierarchy_instances = occurrence
            .steps
            .iter()
            .map(|step| step.instance_name.clone())
            .collect();
    }

    /// Publish prepared instance-name changes while retaining each tab's
    /// chosen root and master. Breadcrumbs derive from the resulting records.
    pub(crate) fn replace_document_occurrences(
        &mut self,
        occurrences: Vec<(CellViewRef, DocumentOccurrence)>,
    ) {
        if occurrences.is_empty() {
            return;
        }
        for (reference, occurrence) in occurrences {
            if let Some(open) = self
                .open_views
                .iter_mut()
                .find(|open| open.reference == reference)
            {
                open.occurrence = occurrence;
            }
        }
        self.project_active_occurrence();
    }

    /// Display labels for the active occurrence: the root cell, then the
    /// instance descended through at each level.
    #[cfg(any(test, feature = "test-support"))]
    pub fn occurrence_labels(&self) -> Vec<String> {
        self.active_occurrence_or_root().labels()
    }

    /// The occurrence the active document is editing, as an instance path.
    pub fn occurrence_path(&self) -> rspice_vocabulary::hierarchy_path::InstancePath {
        self.active_occurrence_or_root().instance_path()
    }

    /// Levels on the active occurrence, counting the design root.
    pub fn occurrence_depth(&self) -> usize {
        self.active_occurrence_or_root().depth()
    }

    /// Whether the active document was opened as a read-only hierarchy
    /// reference.
    pub fn active_read_only_reference(&self) -> bool {
        self.is_read_only_reference(&self.active_view)
    }

    /// Whether `view` is open as a read-only hierarchy reference.
    pub fn is_read_only_reference(&self, view: &CellViewRef) -> bool {
        self.open_views
            .iter()
            .find(|open| open.reference == *view)
            .is_some_and(|open| open.read_only_reference)
    }

    pub fn set_active_read_only_reference(&mut self, read_only: bool) {
        let active = self.active_view.clone();
        if let Some(open) = self
            .open_views
            .iter_mut()
            .find(|open| open.reference == active)
        {
            open.read_only_reference = read_only;
        }
    }

    /// Re-root the active document's occurrence at the document itself —
    /// what a prune leaves behind once whatever it was reached through is
    /// gone.
    pub fn reroot_active_occurrence(&mut self) {
        let reference = self.active_view.clone();
        self.set_active_occurrence(DocumentOccurrence::rooted(reference));
    }

    /// Prune every open document's occurrence to what still exists.
    ///
    /// A document whose root master is gone closes; one that passes through a
    /// master that is gone keeps the deepest prefix still entirely valid and
    /// re-targets onto that prefix's terminal master, because an occurrence
    /// step is only ever created by descending into a schematic. Nothing is
    /// invented to fill a gap. Returns whether any occurrence changed.
    pub fn retain_valid_occurrences(&mut self, is_valid: impl Fn(&CellViewRef) -> bool) -> bool {
        let mut pruned = false;
        self.open_views.retain_mut(
            |open| match open.occurrence.retain_valid_prefix(&is_valid) {
                OccurrencePrune::Intact => true,
                OccurrencePrune::Truncated => {
                    open.reference = open.occurrence.terminal_master().clone();
                    open.view_type = ViewType::Schematic;
                    pruned = true;
                    true
                }
                OccurrencePrune::Rootless => {
                    pruned = true;
                    false
                }
            },
        );
        // A document re-targeted onto a master another tab already shows is
        // the same document twice; the first one keeps it.
        let mut seen = HashSet::new();
        self.open_views
            .retain(|open| seen.insert(open.reference.key()));
        if !self
            .open_views
            .iter()
            .any(|open| open.reference == self.active_view)
            && let Some(next) = self.open_views.first()
        {
            self.active_view = next.reference.clone();
        }
        self.project_active_occurrence();
        pruned
    }

    /// Rewrite the masters a library, cell, or view rename moved, on every
    /// open document's occurrence. Callers remap `active_view` and each
    /// document's `reference` first, so the terminal-master invariant holds
    /// across the whole transaction.
    pub fn remap_occurrence_masters(&mut self, mut remap: impl FnMut(&mut CellViewRef)) {
        for open in &mut self.open_views {
            for master in open.occurrence.masters_mut() {
                remap(master);
            }
            open.occurrence.debug_assert_opens(&open.reference);
            for master in open.gone.iter_mut().flat_map(|gone| gone.masters_mut()) {
                remap(master);
            }
        }
        self.project_active_occurrence();
    }

    /// Root any stray document and refresh the breadcrumb projection from
    /// the active document. Restoring a document never re-targets which one
    /// is active.
    pub fn restore_occurrences(&mut self) {
        self.root_stray_occurrences();
        self.project_active_occurrence();
    }

    pub fn close_view(&mut self, reference: &CellViewRef) {
        if self.open_views.len() <= 1 {
            return;
        }

        self.open_views.retain(|open| &open.reference != reference);
        if &self.active_view == reference
            && let Some(next) = self.open_views.last().cloned()
        {
            self.active_view = next.reference;
        }
        self.project_active_occurrence();
    }

    /// The unsaved mark on the active document's tab, when it has one.
    pub fn active_dirty(&self) -> Option<bool> {
        self.open_views
            .iter()
            .find(|open| open.reference == self.active_view)
            .map(|open| open.dirty)
    }

    pub fn set_active_dirty(&mut self, dirty: bool) {
        if let Some(open) = self
            .open_views
            .iter_mut()
            .find(|open| open.reference == self.active_view)
        {
            open.dirty = dirty;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The active document's type is the open document's, and nothing when
    /// no open document is the active view: no type is made up for it.
    #[test]
    fn the_active_view_type_is_the_open_documents_and_none_without_one() {
        let mut workspace = ProjectWorkspace::default();
        assert_eq!(workspace.active_view_type(), Some(ViewType::Schematic));

        let symbol = CellViewRef::new("work", "amp", "symbol");
        workspace
            .open_views
            .push(OpenCellView::new(symbol.clone(), ViewType::Symbol));
        workspace.active_view = symbol;
        assert_eq!(workspace.active_view_type(), Some(ViewType::Symbol));
        assert_eq!(
            workspace.active_schematic_reference(),
            CellViewRef::new("work", "amp", DEFAULT_SCHEMATIC_VIEW)
        );

        let gone = CellViewRef::new("work", "amp", "gone");
        workspace.active_view = gone.clone();
        assert_eq!(workspace.active_view_type(), None);
        assert_eq!(workspace.active_schematic_reference(), gone);
    }
}
