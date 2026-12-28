//! What of the workspace counts as the project's content.

use super::ProjectWorkspace;
use crate::ProjectDescriptor;
use crate::publication::ProjectPublication;
use rspice_design::deck::ProjectDeck;
use rspice_design::project_sources::ProjectSourceRegistry;
use rspice_design::schematic::owned::Schematic;
use rspice_design::stamped::Stamped;
use rspice_simulation_contract::plan_payload::SimulationPlanPayloadRecord;
use std::collections::HashMap;

/// Every part of the workspace that, changed since the last save, leaves the
/// project unsaved. A field added to the workspace does not compile until it
/// is named in [`WorkspaceContent::from`]: counted here, or left out there
/// with the reason.
pub(crate) struct WorkspaceContent<'a> {
    pub project: &'a ProjectDescriptor,
    pub configuration_sets: &'a Stamped<rspice_design::configuration_set::ConfigurationSetCatalog>,
    pub design_management:
        &'a Stamped<rspice_design_model::design_management::DesignManagementCatalog>,
    pub design_rules: &'a Stamped<rspice_design::drc::DesignRuleDeck>,
    pub standard_value_series: rspice_vocabulary::quantity::ESeries,
    pub hardcopy_setups: &'a rspice_hardcopy_contract::HardcopySetupStore,
    pub hardcopy_source_sets: &'a [rspice_hardcopy_contract::sources::HardcopySourceSet],
    pub schematic_buffers: &'a HashMap<String, Schematic>,
    pub simulation_plan_payloads: &'a [SimulationPlanPayloadRecord],
    pub visualization_documents:
        &'a [rspice_results::visualization_document::VisualizationDocument],
    pub stimulus_library: &'a rspice_design::stimulus_library::library::StimulusLibrary,
    pub decks: &'a [ProjectDeck],
    pub project_sources: &'a ProjectSourceRegistry,
    pub publication: &'a ProjectPublication,
}

impl<'a> From<&'a ProjectWorkspace> for WorkspaceContent<'a> {
    fn from(workspace: &'a ProjectWorkspace) -> Self {
        let ProjectWorkspace {
            project,
            configuration_sets,
            design_management,
            design_rules,
            standard_value_series,
            schematic_buffers,
            simulation_plan_payloads,
            hardcopy_setups,
            hardcopy_source_sets,
            visualization_documents,
            stimulus_library,
            decks,
            project_sources,
            publication,
            // The active plan's specifications, which its payload holds.
            specs: _,
            // Where the reader stands. It is saved with the project, and
            // moving around in the project changes nothing in it.
            active_view: _,
            open_views: _,
            hierarchy_stack: _,
            hierarchy_instances: _,
            // Whether the schematic the project started with has been opened
            // or drawn on. What was drawn on it is counted as the drawing.
            no_schematic_yet: _,
            // Records the application keeps by itself: what was printed, and
            // when each view last changed. Printing changes no design.
            hardcopy_receipts: _,
            visualization_documents_changed_at: _,
            // What earlier compiles said of the sources of a library that is
            // not read at the moment. Reading the library moves it to the
            // sources, and the reader edits none of it.
            library_compiles: _,
            // The session's own marks, which are never written.
            decks_dirty: _,
            project_sources_dirty: _,
            project_metadata_dirty: _,
            visualization_documents_dirty: _,
            visualization_documents_modified: _,
            visualization_documents_unstamped: _,
            hardcopy_setups_dirty: _,
            hardcopy_receipts_dirty: _,
            hardcopy_source_sets_dirty: _,
        } = workspace;
        Self {
            project,
            configuration_sets,
            design_management,
            design_rules,
            standard_value_series: *standard_value_series,
            hardcopy_setups,
            hardcopy_source_sets,
            schematic_buffers,
            simulation_plan_payloads,
            visualization_documents,
            stimulus_library,
            decks,
            project_sources,
            publication,
        }
    }
}
