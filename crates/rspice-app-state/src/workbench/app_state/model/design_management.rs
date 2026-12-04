//! The one route a design-management change takes into the project.

use super::Model;
use crate::product::ObjectRevision;
use crate::state::DesignManagementCatalog;
use crate::workbench::app_state::design_history::DesignManagementHistoryEntry;

impl Model {
    /// Publish `candidate` as the project's design management, recorded as
    /// one undo step called `description` that restores `before`.
    ///
    /// This is the one route a design-management change takes: its renames
    /// reach the drawings in the same step, and a run prepared from the old
    /// catalog is not reused.
    pub fn publish_design_management_candidate(
        &mut self,
        description: &str,
        before: DesignManagementCatalog,
        candidate: DesignManagementCatalog,
    ) -> Result<ObjectRevision, String> {
        candidate.validate().map_err(|error| error.to_string())?;
        let schematic_tx = self.prepare_design_management_schematic_transaction(&candidate)?;
        let owner = self.workspace.content.active_schematic_reference();
        let committed_revision = self
            .workspace
            .content
            .replace_design_management(candidate)
            .map_err(|error| error.to_string())?;
        self.apply_design_management_schematic_transaction(&schematic_tx);
        let after = (*self.workspace.content.design_management).clone();
        self.record_design_management_transaction(DesignManagementHistoryEntry {
            description: description.to_owned(),
            owner,
            before,
            after,
            before_schematics: schematic_tx.before,
            after_schematics: schematic_tx.after,
            references: schematic_tx.references,
            committed_revision,
        });
        self.design_execution_epoch = self.design_execution_epoch.wrapping_add(1);
        self.netlist_artifacts.current_generation_input_digest = None;
        Ok(committed_revision)
    }
}
