//! Bind project authority and the live editor to the headless design projection.
use super::hierarchy::WorkspaceSourceFiles;
use super::*;
pub use rspice_design::projection::DesignProjectionCache;
pub use rspice_design::projection::{
    ConfigurationExecutionPlanError, ConfigurationExecutionProjection, DesignProjection,
    DesignProjectionKey,
};
use rspice_design::projection::{
    ProjectionContext, ProjectionSource, ProjectionSources, SchematicSource,
};
#[cfg(test)]
use rspice_design::projection::{materialization_count, reset_materialization_count};
use rspice_design::stamped::Stamped;
use std::sync::Arc;
#[cfg(test)]
mod tests;

impl ProjectWorkspace {
    pub fn design_projection(
        &self,
        libraries: &LibraryManager,
        active_reference: &CellViewRef,
        active_schematic: &impl ProjectionSource,
    ) -> Result<Arc<DesignProjection>, ConfigurationExecutionPlanError> {
        self.inspect_design_projection(libraries, active_reference, active_schematic)?
            .into_execution()
    }

    pub fn inspect_design_projection(
        &self,
        libraries: &LibraryManager,
        active_reference: &CellViewRef,
        active_schematic: &impl ProjectionSource,
    ) -> Result<Arc<DesignProjection>, ConfigurationExecutionPlanError> {
        self.inspect_candidate_design_projection(
            &self.content.configuration_sets,
            libraries,
            active_reference,
            active_schematic,
            &self.session.design_projection_cache,
        )
    }

    /// The projection with `configuration_sets` in place of the project's
    /// own: what a configuration's edits resolve the design to before they
    /// are applied. The workspace is read where it stands, never copied, and
    /// the projection is remembered in the caller's `cache`, so the
    /// project's own projection is never displaced by a candidate.
    pub fn inspect_candidate_design_projection(
        &self,
        configuration_sets: &Stamped<rspice_design::configuration_set::ConfigurationSetCatalog>,
        libraries: &LibraryManager,
        active_reference: &CellViewRef,
        active_schematic: &impl ProjectionSource,
        cache: &DesignProjectionCache,
    ) -> Result<Arc<DesignProjection>, ConfigurationExecutionPlanError> {
        self.candidate_context(
            configuration_sets,
            self.content.simulation_root_under(configuration_sets),
            cache,
        )
        .inspect_design_projection(libraries.catalog(), active_reference, active_schematic)
    }

    /// The project read from `root` under `configuration_sets`, remembered
    /// in `cache`.
    pub(super) fn candidate_context<'a>(
        &'a self,
        configuration_sets: &'a Stamped<rspice_design::configuration_set::ConfigurationSetCatalog>,
        root: CellViewRef,
        cache: &'a DesignProjectionCache,
    ) -> ProjectionContext<'a, WorkspaceProjectionSources<'a>, WorkspaceSourceFiles> {
        ProjectionContext {
            configuration_sets,
            root,
            cache,
            ..self.projection_context()
        }
    }

    /// A cache for candidate projections, starting from every drawing the
    /// project's own has already materialized.
    pub fn candidate_projection_cache(&self) -> DesignProjectionCache {
        self.session.design_projection_cache.clone()
    }

    pub fn design_projection_key(
        &self,
        libraries: &LibraryManager,
        active_reference: &CellViewRef,
        active_schematic: &impl ProjectionSource,
    ) -> Option<DesignProjectionKey> {
        self.projection_context().design_projection_key(
            libraries.catalog(),
            active_reference,
            active_schematic,
        )
    }

    pub fn configuration_execution_projection(
        &self,
        libraries: &LibraryManager,
        active_reference: &CellViewRef,
        active_schematic: &impl ProjectionSource,
    ) -> Result<ConfigurationExecutionProjection, ConfigurationExecutionPlanError> {
        self.design_projection(libraries, active_reference, active_schematic)
    }

    fn projection_context(
        &self,
    ) -> ProjectionContext<'_, WorkspaceProjectionSources<'_>, WorkspaceSourceFiles> {
        ProjectionContext {
            schematic_buffers: &self.content.schematic_buffers,
            sources: WorkspaceProjectionSources(&self.session.schematic_sessions),
            configuration_sets: &self.content.configuration_sets,
            design_management: &self.content.design_management,
            project_id: self.content.project.id(),
            project_revision: self.content.project.revision(),
            project_sources: &self.content.project_sources,
            root: self.content.simulation_root_reference(),
            source_files: &WorkspaceSourceFiles,
            cache: &self.session.design_projection_cache,
        }
    }
}

pub(super) struct WorkspaceProjectionSources<'a>(
    pub(super) &'a HashMap<String, crate::state::schematic::SchematicSession>,
);

impl ProjectionSources for WorkspaceProjectionSources<'_> {
    fn schematic_source<'a>(
        &'a self,
        key: &str,
        schematic: &'a rspice_design::schematic::owned::Schematic,
    ) -> SchematicSource<'a> {
        let session = self.0.get(key);
        SchematicSource {
            schematic,
            current_file: session.and_then(|session| session.current_file.as_deref()),
            read_only: session.is_some_and(|session| session.read_only),
            modified: session.is_some_and(|session| session.is_dirty),
        }
    }
}
