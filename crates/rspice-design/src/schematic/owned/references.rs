//! Prepared structural-reference changes retain their live source borrow.
use super::super::{
    component::Component, component_references as reference_edit, design_note::DesignNote,
    find_replace::Replacement, history::SchematicSnapshot, probe::SchematicProbe,
};
use super::Schematic;
use std::collections::BTreeMap;
pub struct PreparedComponentTransaction<'a> {
    schematic: &'a mut Schematic,
    components: Vec<Component>,
}
impl PreparedComponentTransaction<'_> {
    pub fn changes_document(&self) -> bool {
        self.schematic.document.components != self.components
    }
    pub fn has_pending_operation(&self) -> bool {
        self.schematic.pending_operation_id().is_some()
    }
    /// The drawing's parts with the change made.
    pub fn into_components(self) -> Vec<Component> {
        self.components
    }
}

/// Probe values remapped and validated for an upper project reference transaction.
pub struct PreparedProbeReferences {
    probes: Vec<SchematicProbe>,
}
impl PreparedProbeReferences {
    pub fn apply_to(self, candidate: &mut Schematic) {
        candidate.document.probes = self.probes;
    }
}

/// The expressions and directives of a drawing that follow the nets renamed on
/// it, and the nets and parts renamed inside the cells it places, for an upper
/// project reference transaction.
pub struct PreparedExpressionReferences {
    components: Option<Vec<Component>>,
    notes: Option<Vec<DesignNote>>,
}
impl PreparedExpressionReferences {
    pub fn apply_to(self, candidate: &mut Schematic) {
        if let Some(components) = self.components {
            candidate.document.components = components;
        }
        if let Some(notes) = self.notes {
            candidate.document.design_notes = notes;
        }
        candidate.invalidate_topology();
    }
}

impl Schematic {
    /// Make `components` the drawing's parts. What was wired to a pin this
    /// moves is for the caller to carry; see
    /// [`crate::schematic::redrawn_pins::redrawn_parts`].
    pub fn put_components(&mut self, components: Vec<Component>) {
        self.document.components = components;
        self.invalidate_topology();
    }
    pub fn prepare_component_transaction(
        &mut self,
        expected: &Component,
        candidate: Component,
    ) -> Result<PreparedComponentTransaction<'_>, String> {
        let components =
            reference_edit::prepare_component_edit(&self.document, expected, candidate)?;
        Ok(PreparedComponentTransaction {
            schematic: self,
            components,
        })
    }
    /// Several instances replaced by their edited candidates as one
    /// transaction, none of them renamed.
    pub fn prepare_components_transaction(
        &mut self,
        edits: &[(Component, Component)],
    ) -> Result<PreparedComponentTransaction<'_>, String> {
        if edits
            .iter()
            .any(|(expected, candidate)| candidate.name != expected.name)
        {
            return Err("An edit of several instances cannot rename one.".to_owned());
        }
        let components = reference_edit::prepare_several_component_edits(&self.document, edits)?;
        Ok(PreparedComponentTransaction {
            schematic: self,
            components,
        })
    }
    pub fn renamed_reference_candidate(
        &self,
        names: &BTreeMap<u64, String>,
    ) -> Result<Self, String> {
        let mut candidate = self.clone();
        candidate.document.components =
            reference_edit::prepare_component_renames(&self.document, names)?;
        candidate.invalidate_topology();
        Ok(candidate)
    }
    /// The document a prepared replacement leaves once its values are
    /// changed, as a reference candidate: every listed net name changed, and
    /// each instance rename carried into the other instances that name it, as
    /// a manual rename carries it. Returns the candidate and how many texts
    /// changed.
    pub fn replaced_names_reference_candidate(
        &self,
        replacement: &Replacement,
    ) -> Result<(Self, usize), String> {
        let mut candidate = self.clone();
        let mut changed = replacement.rename_nets(&mut candidate.document);
        let names: BTreeMap<u64, String> = (replacement.renames().iter())
            .filter(|found| {
                candidate.document.components.iter().any(|component| {
                    component.id == found.object_id && component.name == found.before
                })
            })
            .map(|found| (found.object_id, found.after.clone()))
            .collect();
        changed += names.len();
        candidate.document.components =
            reference_edit::prepare_component_renames(&candidate.document, &names)?;
        candidate.invalidate_topology();
        Ok((candidate, changed))
    }
    pub fn reference_history_candidate(&self, target: &SchematicSnapshot) -> Self {
        let mut candidate = self.clone();
        candidate.apply_snapshot(target);
        candidate.document.probes.clone_from(&self.document.probes);
        candidate
    }
    pub fn prepare_probe_reference_update(
        &self,
        mappings: &crate::references::PathMappings,
    ) -> Result<Option<PreparedProbeReferences>, String> {
        crate::references::remap_schematic_probes(&self.document.probes, mappings)
            .map(|probes| probes.map(|probes| PreparedProbeReferences { probes }))
    }
    /// Whether an expression or a directive of this drawing reads a name
    /// inside a cell it places.
    pub fn reads_inside_a_cell(&self) -> bool {
        reference_edit::reads_inside_a_cell(&self.document.components)
            || crate::references::directives_read_inside_a_cell(&self.document.design_notes)
    }
    /// `mappings` are the paths an edit moves, each from this drawing down.
    pub fn prepare_expression_reference_update(
        &self,
        mappings: &crate::references::PathMappings,
    ) -> Result<Option<PreparedExpressionReferences>, String> {
        let components = reference_edit::follow_renames(&self.document.components, mappings)?;
        let notes =
            crate::references::follow_nets_in_directives(&self.document.design_notes, mappings);
        Ok((components.is_some() || notes.is_some())
            .then_some(PreparedExpressionReferences { components, notes }))
    }
}
