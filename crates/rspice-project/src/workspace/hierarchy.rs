//! Resolve hierarchy against project authority and explicit source metadata.

use super::ProjectWorkspace;
use crate::ProjectLibraries;
use rspice_design::configuration_set::{ConfigurationSet, ConfigurationSetId, names_view};
use rspice_design::hierarchy::{
    self, HierarchyContext, HierarchyDocuments, HierarchyResolution, HierarchySchematic,
    HierarchySourceFiles,
};
use rspice_design::projection::{ProjectionSources, SchematicSource};
use rspice_design::schematic::owned::Schematic;
use rspice_design_model::cell_view::CellViewRef;
use rspice_vocabulary::hierarchy_path::InstancePathPattern;
use std::collections::BTreeMap;

/// Borrowed project authority plus host metadata for one hierarchy operation.
pub struct ProjectHierarchy<'a, S, F> {
    pub workspace: &'a ProjectWorkspace,
    pub libraries: &'a ProjectLibraries,
    pub sources: S,
    pub source_files: F,
    pub active_overlay: Option<(&'a CellViewRef, SchematicSource<'a>)>,
}

impl<S: ProjectionSources, F: HierarchySourceFiles> ProjectHierarchy<'_, S, F> {
    pub fn resolve(&self) -> HierarchyResolution {
        self.with_authority(
            self.workspace.simulation_root_reference(),
            self.workspace.configuration_sets.active(),
        )
    }

    /// Inspect an exact root/configuration without changing the active plan.
    pub fn resolve_for_reference(
        &self,
        root: &CellViewRef,
        configuration: Option<ConfigurationSetId>,
    ) -> Result<HierarchyResolution, String> {
        root.validate_name_segments()
            .map_err(|error| error.to_string())?;
        let configuration = configuration
            .map(|id| {
                self.workspace
                    .configuration_sets
                    .find(id)
                    .ok_or_else(|| "The hierarchy configuration no longer exists.".to_owned())
            })
            .transpose()?;
        if let Some(configuration) = configuration
            && !configuration.root().key().eq_ignore_ascii_case(&root.key())
        {
            return Err("The hierarchy configuration belongs to a different root.".to_owned());
        }
        Ok(self.with_authority(root.clone(), configuration))
    }

    /// The instance and pattern bindings of `configuration` where an instance
    /// they bind places a cell of `library`, or its `cell`: each path as it is
    /// written, and whether every instance it binds places one. Given a
    /// `view`, only those that search the placed cell for it, naming no cell
    /// to run instead. The hierarchy is resolved only where there is such a
    /// binding.
    pub fn instance_bindings_in_scope(
        &self,
        configuration: &ConfigurationSet,
        library: &str,
        cell: Option<&str>,
        view: Option<&str>,
    ) -> Result<Vec<(String, bool)>, String> {
        let bindings = configuration
            .definition()
            .overrides
            .iter()
            .filter(|binding| {
                view.is_none_or(|view| {
                    binding.target.is_none()
                        && names_view(&binding.executable_views, &binding.stop_view, view)
                })
            })
            .collect::<Vec<_>>();
        if bindings.is_empty() {
            return Ok(Vec::new());
        }
        let resolution =
            self.resolve_for_reference(configuration.root(), Some(configuration.id()))?;
        let mut found = Vec::new();
        for binding in bindings {
            let pattern = InstancePathPattern::parse(&binding.instance_path)
                .map_err(|error| error.to_string())?;
            let (mut this, mut other) = (false, false);
            for row in &resolution.bindings {
                let placed = row.placed.as_ref().unwrap_or(&row.reference);
                let same = placed.library.eq_ignore_ascii_case(library)
                    && cell.is_none_or(|cell| placed.cell.eq_ignore_ascii_case(cell));
                let known = if same { &mut this } else { &mut other };
                *known = *known || row.occurrences.iter().any(|path| pattern.matches(&path));
            }
            if this {
                found.push((binding.instance_path.clone(), !other));
            }
        }
        Ok(found)
    }

    fn with_authority(
        &self,
        root: CellViewRef,
        configuration: Option<&ConfigurationSet>,
    ) -> HierarchyResolution {
        let context = HierarchyContext {
            documents: self,
            libraries: self.libraries.catalog(),
            project_id: self.workspace.project.id(),
            project_sources: &self.workspace.project_sources,
            source_files: &self.source_files,
        };
        hierarchy::resolve_hierarchy(context, root, configuration).0
    }

    pub(crate) fn schematic_reference_sources(&self) -> BTreeMap<String, &Schematic> {
        let active = self.active_overlay.map(|(reference, _)| reference.key());
        let mut sources: BTreeMap<_, _> = self
            .workspace
            .schematic_buffers
            .iter()
            .filter(|(key, _)| {
                !active
                    .as_ref()
                    .is_some_and(|active| key.eq_ignore_ascii_case(active))
            })
            .map(|(key, design)| (key.clone(), design))
            .collect();
        if let Some((reference, source)) = self.active_overlay {
            sources.insert(reference.key(), source.schematic);
        }
        sources
    }
}

impl<S: ProjectionSources, F: HierarchySourceFiles> HierarchyDocuments
    for ProjectHierarchy<'_, S, F>
{
    fn find_schematic(&self, reference: &CellViewRef) -> Option<HierarchySchematic<'_>> {
        let schematic = if let Some((overlay_reference, schematic)) = self.active_overlay
            && overlay_reference
                .key()
                .eq_ignore_ascii_case(&reference.key())
        {
            Some(schematic)
        } else {
            self.workspace
                .schematic_buffers
                .iter()
                .find(|(key, _)| key.eq_ignore_ascii_case(&reference.key()))
                .map(|(key, design)| self.sources.schematic_source(key, design))
        }?;
        Some(HierarchySchematic {
            document: schematic.schematic.document(),
            modified: schematic.modified,
        })
    }
}
