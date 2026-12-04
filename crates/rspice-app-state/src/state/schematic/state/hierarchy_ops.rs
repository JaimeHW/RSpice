//! Editor state around headless hierarchy candidates.
use super::super::{
    hierarchy::{
        HierarchyExtractionCandidate, HierarchyExtractionPlan, HierarchyExtractionTerminal,
        HierarchyNetConnectivity,
    },
    hierarchy_edit::HierarchySource,
};
use super::*;
use std::collections::HashMap;

impl SchematicState {
    /// The selection as hierarchy extraction reads it: its instances, and
    /// how many objects it holds besides the whole wires, junctions and net
    /// labels a selection box takes with them, which the plan places itself,
    /// and the notes and shapes, which stay on the sheet.
    fn hierarchy_source(&self) -> HierarchySource<'_> {
        let selection = &self.session.editor.selection;
        self.design.hierarchy_source(
            &selection.components,
            selection.count()
                - selection.wires.len()
                - selection.junctions.len()
                - selection.net_labels.len()
                - selection.design_notes.len()
                - selection.documentation_shapes.len(),
        )
    }

    pub fn plan_hierarchy_extraction(
        &self,
        terminals: &[HierarchyExtractionTerminal],
        connectivity: &HierarchyNetConnectivity,
        component_bounds: &HashMap<u64, (i32, i32, i32, i32)>,
    ) -> Result<HierarchyExtractionPlan, super::super::hierarchy::HierarchyExtractionError> {
        if self.session.read_only {
            return Err(super::super::hierarchy::HierarchyExtractionError::ReadOnly);
        }
        self.hierarchy_source()
            .plan_hierarchy_extraction(terminals, connectivity, component_bounds)
    }

    /// The parent and child the plan makes. `place_child` gives the step
    /// that sets the child's drawing on its sheet, from the drawing as made.
    pub fn materialize_hierarchy_extraction(
        &self,
        plan: &HierarchyExtractionPlan,
        library: &str,
        cell: &str,
        view: &str,
        place_child: impl FnOnce(&SchematicDocument) -> Point,
    ) -> Result<HierarchyExtractionCandidate, super::super::hierarchy::HierarchyExtractionError>
    {
        if self.session.read_only {
            return Err(super::super::hierarchy::HierarchyExtractionError::ReadOnly);
        }
        let mut candidate = self.hierarchy_source().materialize_hierarchy_extraction(
            plan,
            library,
            cell,
            view,
            self.session.editor.preview_rotation,
            self.session.editor.preview_mirror_h,
        )?;
        let child_step = place_child(&candidate.child.document);
        candidate.child.document.translate(child_step);
        let mut parent =
            self.clone_with_design(self.design.clone_with_hierarchy_document(candidate.parent));
        parent.session.is_dirty = true;
        parent
            .session
            .editor
            .selection
            .select_only_component(candidate.instance_id);
        let mut child = Self::default();
        child.design =
            rspice_design::schematic::owned::Schematic::from_hierarchy_document(candidate.child);
        child.session.is_dirty = true;
        Ok(HierarchyExtractionCandidate {
            parent,
            child,
            instance_id: candidate.instance_id,
            instance_name: candidate.instance_name,
            binding: candidate.binding,
            child_step,
        })
    }

    // The document was already cloned by its owner. Clone only editor/session
    // fields here so candidate materialization does not copy that document twice.
    pub(crate) fn clone_with_design(
        &self,
        design: rspice_design::schematic::owned::Schematic,
    ) -> Self {
        Self {
            design,
            session: self.session.clone(),
        }
    }
}
