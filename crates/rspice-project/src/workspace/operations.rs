//! Project source, hardcopy and configuration transactions.

#[cfg(any(test, feature = "test-support"))]
use super::catalog::validate_hardcopy_source_set_catalog;
use super::*;
use rspice_design::configuration_set::{
    ConfigurationSet, ConfigurationSetCatalog, ConfigurationSetId,
};
use rspice_simulation_contract::design_configuration::{DesignConfiguration, PlanDesign};

impl ProjectWorkspace {
    /// Exact testbench root selected for simulation: the active
    /// configuration's root or, with none active (a project without
    /// configuration sets, or one returned to the built-in default), the
    /// project descriptor's top cell view.
    pub fn simulation_root_reference(&self) -> CellViewRef {
        self.simulation_root_under(&self.configuration_sets)
    }

    /// The root simulation would take with `configuration_sets` in place of
    /// the project's own: a configuration's edits before they are applied.
    pub fn simulation_root_under(
        &self,
        configuration_sets: &ConfigurationSetCatalog,
    ) -> CellViewRef {
        configuration_sets.active().map_or_else(
            || self.project.top_reference(),
            |configuration| configuration.root().clone(),
        )
    }

    /// The configuration the design a plan names elaborates under, `None`
    /// for the built-in default. A configuration belongs to its top cell:
    /// its instance paths start there. So a plan that names a cell follows
    /// "Used for runs" only to a configuration of that cell, and one that
    /// names a configuration of another cell is refused, as is one that
    /// names a configuration the catalog no longer holds; neither is ever
    /// answered with another configuration.
    pub fn plan_configuration(
        &self,
        design: PlanDesign<'_>,
    ) -> Result<Option<ConfigurationSetId>, PlanConfigurationError> {
        let catalog = &*self.configuration_sets;
        let of_the_cell = |configuration: &ConfigurationSet| {
            design
                .cell
                .is_none_or(|cell| configuration.root().key().eq_ignore_ascii_case(&cell.key()))
        };
        match design.configuration {
            DesignConfiguration::UsedForRuns => Ok(catalog
                .active()
                .filter(|marked| of_the_cell(marked))
                .map(ConfigurationSet::id)),
            DesignConfiguration::BuiltIn => Ok(None),
            DesignConfiguration::Named(id) => {
                let named = catalog
                    .find(id)
                    .ok_or(PlanConfigurationError::Missing(id))?;
                match design.cell {
                    Some(cell) if !of_the_cell(named) => {
                        Err(PlanConfigurationError::OfAnotherCell {
                            configuration: named.name().to_owned(),
                            root: named.root().cell.clone(),
                            cell: cell.cell.clone(),
                        })
                    }
                    _ => Ok(Some(id)),
                }
            }
        }
    }

    /// The project's configuration catalog with `configuration` marked for
    /// runs in place of its own mark, so everything downstream of the mark
    /// elaborates, netlists and records that one: `None` when that is the
    /// catalog as it stands.
    pub fn configuration_sets_with(
        &self,
        configuration: Option<ConfigurationSetId>,
    ) -> Result<Option<ConfigurationSetCatalog>, PlanConfigurationError> {
        let catalog = &*self.configuration_sets;
        if catalog.active_configuration_id() == configuration {
            return Ok(None);
        }
        let mut candidate = catalog.clone();
        match configuration {
            Some(id) => candidate.activate(id),
            None => candidate.deactivate(),
        }
        .map_err(|error| PlanConfigurationError::Invalid(error.to_string()))?;
        Ok(Some(candidate))
    }

    /// The root a plan naming `design` runs under `configuration_sets`, the
    /// catalog marked with its own configuration: the cell it names, or the
    /// configuration's root, which is the project's top cell under the
    /// built-in default.
    pub fn plan_root_under(
        &self,
        design: PlanDesign<'_>,
        configuration_sets: &ConfigurationSetCatalog,
    ) -> CellViewRef {
        design.cell.map_or_else(
            || self.simulation_root_under(configuration_sets),
            CellViewRef::clone,
        )
    }

    /// Publish an independently mutated catalog and the owning project
    /// revision as one fail-closed transaction. Runtime invalidation uses the
    /// dirty flag while persistent lifecycle hashing authenticates the exact
    /// catalog bytes.
    pub fn replace_configuration_sets(
        &mut self,
        candidate: rspice_design::configuration_set::ConfigurationSetCatalog,
    ) -> Result<ObjectRevision, ProjectConfigurationMutationError> {
        candidate.validate()?;
        for configuration in candidate.configurations() {
            let root = configuration.root();
            if !matches!(
                ViewType::from_name(&root.view),
                ViewType::Schematic | ViewType::Testbench
            ) {
                return Err(ProjectConfigurationMutationError::UnsupportedRootView {
                    configuration: configuration.name().to_owned(),
                    root: root.display_path(),
                });
            }
            if !self
                .schematic_buffers
                .keys()
                .any(|key| key.eq_ignore_ascii_case(&root.key()))
            {
                return Err(ProjectConfigurationMutationError::MissingRootBuffer {
                    configuration: configuration.name().to_owned(),
                    root: root.display_path(),
                });
            }
        }
        if candidate == *self.configuration_sets {
            return Err(ProjectConfigurationMutationError::NoChanges);
        }
        let next_revision = self.project.advance_revision()?;
        *self.configuration_sets = candidate;
        self.project_metadata_dirty = true;
        Ok(next_revision)
    }

    /// Publish a complete design-management candidate and its owning project
    /// revision atomically. Validation happens before any live state changes;
    /// failed candidates therefore cannot partially alter sheet, annotation,
    /// or hierarchy-audit authority.
    pub fn replace_design_management(
        &mut self,
        candidate: rspice_design_model::design_management::DesignManagementCatalog,
    ) -> Result<ObjectRevision, ProjectConfigurationMutationError> {
        candidate.validate().map_err(|source| {
            ProjectConfigurationMutationError::InvalidDesignManagementCatalog {
                message: source.to_string(),
            }
        })?;
        let mut published = self.design_management.clone();
        published
            .publish_reviewed_candidate(self.design_management.revision(), candidate)
            .map_err(|source| {
                ProjectConfigurationMutationError::InvalidDesignManagementCatalog {
                    message: source.to_string(),
                }
            })?;
        let next_revision = self.project.advance_revision()?;
        self.design_management = published;
        self.project_metadata_dirty = true;
        Ok(next_revision)
    }

    /// Take the project's own settings back from `saved`: its name and
    /// description, configurations, rule deck, preferred values, page setups
    /// and drawing-sheet settings. Every drawing keeps what it holds, its
    /// sheets with it.
    pub fn restore_configuration_from(
        &mut self,
        saved: Self,
    ) -> Result<(), ProjectConfigurationMutationError> {
        let mut design_management = (*self.design_management).clone();
        design_management
            .restore_settings_from(&saved.design_management)
            .map_err(invalid_design_management)?;
        // A run names the project revision it was made at, so the project goes on from the latest
        // one given out, not from the saved one.
        let mut project = saved.project;
        project.raise_revision(self.project.revision());
        project.advance_revision()?;
        *self.design_management = design_management;
        self.project = project;
        self.configuration_sets = saved.configuration_sets;
        self.design_rules = saved.design_rules;
        self.standard_value_series = saved.standard_value_series;
        self.hardcopy_setups = saved.hardcopy_setups;
        self.hardcopy_source_sets = saved.hardcopy_source_sets;
        self.publication = saved.publication;
        Ok(())
    }

    /// Keep what is chosen for the published page, for the next version of
    /// it. The project is unsaved when that changes anything.
    pub fn set_publication(&mut self, publication: ProjectPublication) {
        if self.publication != publication {
            self.publication = publication;
            self.project_metadata_dirty = true;
        }
    }

    /// Take out what only this computer and the people at it have: see
    /// [`crate::ProjectFile::leave_this_computer`].
    pub(crate) fn leave_this_computer(&mut self) -> Result<(), ProjectSourceError> {
        self.project.leave_this_computer();
        self.publication = ProjectPublication {
            based_on: self.publication.based_on.take(),
            ..Default::default()
        };
        self.hardcopy_receipts = Default::default();
        self.hardcopy_source_sets.clear();
        for drawing in self.schematic_buffers.values_mut() {
            drawing.forget_waiver_authors();
        }
        self.project_sources.keep_all_as_text()
    }

    /// Take the sheets of the drawing `reference` back from `saved`.
    pub fn restore_sheets_from(
        &mut self,
        reference: &CellViewRef,
        saved: &Self,
    ) -> Result<(), ProjectConfigurationMutationError> {
        let mut design_management = (*self.design_management).clone();
        design_management
            .restore_sheets_from(&reference.key(), &saved.design_management)
            .map_err(invalid_design_management)?;
        *self.design_management = design_management;
        Ok(())
    }

    /// Commit a validated page setup through the project dirty lifecycle.
    /// Re-saving byte-identical settings is a no-op and does not manufacture
    /// an unsaved project change.
    #[cfg(any(test, feature = "test-support"))]
    pub fn save_hardcopy_setup(
        &mut self,
        source: &rspice_hardcopy_contract::ActiveHardcopySource,
        setup: rspice_hardcopy_contract::HardcopySetup,
    ) -> Result<rspice_hardcopy_contract::SetupSaveOutcome, rspice_hardcopy_contract::HardcopyError>
    {
        let outcome = self.hardcopy_setups.save(source, setup)?;
        if outcome.disposition() != rspice_hardcopy_contract::SetupSaveDisposition::Unchanged {
            self.hardcopy_setups_dirty = true;
        }
        Ok(outcome)
    }

    /// Append one sealed publication outcome to the bounded project ledger.
    /// This is the only path from runtime hardcopy execution into durable
    /// project evidence.
    pub fn record_hardcopy_receipt(
        &mut self,
        receipt: rspice_hardcopy_contract::HardcopyReceipt,
    ) -> Result<(), rspice_hardcopy_contract::HardcopyError> {
        self.hardcopy_receipts.append(receipt)?;
        self.hardcopy_receipts_dirty = true;
        Ok(())
    }

    #[must_use]
    pub fn hardcopy_source_sets(&self) -> &[rspice_hardcopy_contract::sources::HardcopySourceSet] {
        &self.hardcopy_source_sets
    }

    #[must_use]
    pub fn hardcopy_source_set(
        &self,
        source_key: &str,
    ) -> Option<&rspice_hardcopy_contract::sources::HardcopySourceSet> {
        self.hardcopy_source_sets
            .iter()
            .find(|source_set| source_set.source_key() == source_key)
    }

    /// Insert or replace one exact source-set definition as a small,
    /// validated transaction. This never clones the rest of the project.
    #[cfg(any(test, feature = "test-support"))]
    pub fn save_hardcopy_source_set(
        &mut self,
        source_set: rspice_hardcopy_contract::sources::HardcopySourceSet,
    ) -> Result<bool, HardcopySourceSetPersistenceError> {
        source_set
            .validate()
            .map_err(|error| HardcopySourceSetPersistenceError::Invalid {
                message: error.to_string(),
            })?;
        let source_key = source_set.source_key();
        if let Some(existing) = self
            .hardcopy_source_sets
            .iter()
            .find(|existing| existing.source_key() == source_key)
            && existing == &source_set
        {
            return Ok(false);
        }
        let mut candidate = self.hardcopy_source_sets.clone();
        if let Some(index) = candidate
            .iter()
            .position(|existing| existing.source_key() == source_key)
        {
            candidate[index] = source_set;
        } else {
            candidate.push(source_set);
        }
        validate_hardcopy_source_set_catalog(&candidate)?;
        self.hardcopy_source_sets = candidate;
        self.hardcopy_source_sets_dirty = true;
        Ok(true)
    }

    /// Remove one retained aggregate by its stable source identity.
    #[cfg(any(test, feature = "test-support"))]
    pub fn remove_hardcopy_source_set(&mut self, source_key: &str) -> bool {
        let before = self.hardcopy_source_sets.len();
        self.hardcopy_source_sets
            .retain(|source_set| source_set.source_key() != source_key);
        let removed = self.hardcopy_source_sets.len() != before;
        self.hardcopy_source_sets_dirty |= removed;
        removed
    }

    pub fn set_decks_dirty(&mut self, dirty: bool) {
        self.decks_dirty = dirty;
    }

    /// Replace exact source bytes and enter the ordinary project dirty
    /// lifecycle. An unchanged write is a no-op and retains validation.
    #[cfg(any(test, feature = "test-support"))]
    pub fn replace_project_source(&mut self, content: String) -> Result<bool, ProjectSourceError> {
        let changed = self.project_sources.replace_content(content)?;
        if changed {
            self.project_sources_dirty = true;
        }
        Ok(changed)
    }

    /// Replace one exact document in a project-owned source closure and enter
    /// the same persisted dirty lifecycle as root-document edits.
    pub fn replace_project_source_bundle_file(
        &mut self,
        bundle_id: rspice_design::project_sources::ProjectSourceId,
        logical_path: &str,
        content: String,
    ) -> Result<bool, ProjectSourceError> {
        let changed =
            self.project_sources
                .replace_bundle_file_content(bundle_id, logical_path, content)?;
        if changed {
            self.project_sources_dirty = true;
        }
        Ok(changed)
    }

    /// Commit a workspace-wide replacement as one persisted source-graph
    /// transaction. Partial replacement is never observable.
    pub fn replace_project_source_bundle_files_transactionally(
        &mut self,
        bundle_id: rspice_design::project_sources::ProjectSourceId,
        replacements: impl IntoIterator<Item = (String, String)>,
    ) -> Result<usize, ProjectSourceError> {
        let changed = self
            .project_sources
            .replace_bundle_files_transactionally(bundle_id, replacements)?;
        if changed > 0 {
            self.project_sources_dirty = true;
        }
        Ok(changed)
    }

    /// Add one project-owned source document and its authenticated dependency
    /// edge as a single dirty-state transaction.
    pub fn add_project_source_bundle_file(
        &mut self,
        bundle_id: rspice_design::project_sources::ProjectSourceId,
        importer_path: &str,
        file: rspice_design::project_sources::ProjectSourceFile,
        line: Option<usize>,
    ) -> Result<bool, ProjectSourceError> {
        let changed = self
            .project_sources
            .add_bundle_file(bundle_id, importer_path, file, line)?;
        if changed {
            self.project_sources_dirty = true;
        }
        Ok(changed)
    }

    /// Persist a source document as the bundle's build profile in one
    /// authenticated source-graph revision.
    pub fn add_project_source_bundle_build_profile_file(
        &mut self,
        bundle_id: rspice_design::project_sources::ProjectSourceId,
        importer_path: &str,
        file: rspice_design::project_sources::ProjectSourceFile,
    ) -> Result<bool, ProjectSourceError> {
        let changed =
            self.project_sources
                .add_bundle_build_profile_file(bundle_id, importer_path, file)?;
        if changed {
            self.project_sources_dirty = true;
        }
        Ok(changed)
    }

    /// Keep one compile attempt with its bundle. The attempt is saved with
    /// the next save and marks nothing unsaved: a compile is not an edit.
    pub fn append_project_source_qualification(
        &mut self,
        bundle_id: rspice_design::project_sources::ProjectSourceId,
        record: rspice_design::project_sources::ProjectSourceQualificationAttempt,
    ) -> Result<u64, ProjectSourceError> {
        self.project_sources
            .append_bundle_qualification(bundle_id, record)
    }

    /// Rename a project-owned source while atomically migrating its roles,
    /// dependency edges, and language-specific include references.
    pub fn rename_project_source_bundle_file(
        &mut self,
        bundle_id: rspice_design::project_sources::ProjectSourceId,
        current_path: &str,
        new_path: &str,
    ) -> Result<bool, ProjectSourceError> {
        let changed = self
            .project_sources
            .rename_bundle_file(bundle_id, current_path, new_path)?;
        if changed {
            self.project_sources_dirty = true;
        }
        Ok(changed)
    }

    /// Remove a non-root project-owned source only after the bundle's role and
    /// dependency invariants accept the transaction.
    pub fn remove_project_source_bundle_file(
        &mut self,
        bundle_id: rspice_design::project_sources::ProjectSourceId,
        logical_path: &str,
    ) -> Result<bool, ProjectSourceError> {
        let changed = self
            .project_sources
            .remove_bundle_file(bundle_id, logical_path)?;
        if changed {
            self.project_sources_dirty = true;
        }
        Ok(changed)
    }

    /// Insert a new project-owned source bundle and participate in the
    /// ordinary project dirty/save/recovery lifecycle.
    pub fn insert_project_source_bundle(
        &mut self,
        bundle: rspice_design::project_sources::ProjectSourceBundle,
    ) -> Result<(), ProjectSourceError> {
        self.project_sources.insert_bundle(bundle)?;
        self.project_sources_dirty = true;
        Ok(())
    }

    /// Put a source graph back in a bundle as a new dirty revision. The
    /// registry owns the complete graph transaction; the workspace owns only
    /// the ordinary persisted dirty lifecycle.
    pub fn restore_project_source_bundle_graph(
        &mut self,
        bundle_id: rspice_design::project_sources::ProjectSourceId,
        expected_current: rspice_vocabulary::product::ObjectRevision,
        graph: rspice_design::project_sources::ProjectSourceGraph,
    ) -> Result<bool, ProjectSourceError> {
        let changed =
            self.project_sources
                .restore_bundle_graph(bundle_id, expected_current, graph)?;
        if changed {
            self.project_sources_dirty = true;
        }
        Ok(changed)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn remove_project_source(&mut self) -> Option<ProjectSourceDocument> {
        let removed = self.project_sources.remove();
        if removed.is_some() {
            self.project_sources_dirty = true;
        }
        removed
    }

    /// Record successful validation for the document's exact current identity.
    /// This evidence is persisted and therefore marks the project dirty only
    /// when it changes.
    #[cfg(any(test, feature = "test-support"))]
    pub fn mark_project_source_validated(
        &mut self,
    ) -> Result<ProjectSourceValidationIdentity, ProjectSourceError> {
        let before = self
            .project_sources
            .get()
            .and_then(ProjectSourceDocument::validated_identity);
        let identity = self.project_sources.mark_validated()?;
        if before != Some(identity) {
            self.project_sources_dirty = true;
        }
        Ok(identity)
    }

    /// Retain validation for an exact source bundle, including every
    /// dependency file in its authenticated closure.
    pub fn mark_project_source_bundle_validated(
        &mut self,
        bundle_id: rspice_design::project_sources::ProjectSourceId,
    ) -> Result<ProjectSourceValidationIdentity, ProjectSourceError> {
        let before = self
            .project_sources
            .get_bundle(bundle_id)
            .and_then(rspice_design::project_sources::ProjectSourceBundle::validated_identity);
        let identity = self.project_sources.mark_bundle_validated(bundle_id)?;
        if before != Some(identity) {
            self.project_sources_dirty = true;
        }
        Ok(identity)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn mark_project_sources_clean(&mut self) {
        self.project_sources_dirty = false;
    }

    pub fn mark_all_clean(&mut self) {
        for view in &mut self.open_views {
            view.dirty = false;
        }
        self.decks_dirty = false;
        self.project_sources_dirty = false;
        self.project_metadata_dirty = false;
        self.visualization_documents_dirty = false;
        self.visualization_documents_modified.clear();
        self.hardcopy_setups_dirty = false;
        self.hardcopy_receipts_dirty = false;
        self.hardcopy_source_sets_dirty = false;
    }

    /// Whether anything the reader saves is marked changed. On the desktop
    /// the result views are not: a run's plots, and the reader's edits of
    /// them, are written as they change, with the results they view.
    pub fn any_dirty(&self) -> bool {
        self.open_views.iter().any(|view| view.dirty)
            || self.decks_dirty
            || self.project_sources_dirty
            || self.project_metadata_dirty
            || (cfg!(target_arch = "wasm32") && self.visualization_documents_dirty)
            || self.hardcopy_setups_dirty
            || self.hardcopy_receipts_dirty
            || self.hardcopy_source_sets_dirty
    }
    /// Work out how binding newly authored schematic objects to the
    /// currently active sheet would change the sheet catalog, without
    /// writing it: `None` when membership is already in step, as it nearly
    /// always is. [`Self::publish_sheet_membership`] writes what it staged.
    ///
    /// A schematic with no sheet catalog is left untouched; once the user
    /// enters multi-sheet authoring, every later object receives durable
    /// membership at the same save/sync boundary as its schematic edit.
    ///
    /// `recorded` is where the caller last saw each object. An object that a
    /// schematic undo has just brought back returns to its own sheet through
    /// it, instead of piling onto whichever sheet happens to be active.
    pub fn stage_unowned_objects_for_active_sheet(
        &self,
        reference: &CellViewRef,
        schematic: &impl AsRef<rspice_design::schematic::document::SchematicDocument>,
        recorded: &BTreeMap<u64, rspice_design_model::design_management::SheetId>,
    ) -> Result<Option<StagedSheetMembership>, ProjectConfigurationMutationError> {
        let key = reference.key();
        let Some(catalog) = self.design_management.sheet_catalog(&key) else {
            return Ok(None);
        };
        let Some(active_sheet_id) = catalog.active_sheet_id() else {
            return Ok(None);
        };
        let live_object_ids = schematic
            .as_ref()
            .components
            .iter()
            .map(|object| object.id)
            .chain(schematic.as_ref().wires.iter().map(|object| object.id))
            .chain(schematic.as_ref().buses.iter().map(|object| object.id))
            .chain(schematic.as_ref().bus_taps.iter().map(|object| object.id))
            .chain(schematic.as_ref().junctions.iter().map(|object| object.id))
            .chain(schematic.as_ref().net_labels.iter().map(|object| object.id))
            .chain(
                schematic
                    .as_ref()
                    .design_notes
                    .iter()
                    .map(|object| object.id),
            )
            .chain(
                schematic
                    .as_ref()
                    .documentation_shapes
                    .iter()
                    .map(|object| object.id),
            )
            .chain(schematic.as_ref().probes.iter().map(|object| object.id))
            .collect::<Vec<_>>();
        // Every synchronization reconciles, and nearly every one finds
        // membership in step. The catalog as it stands works out what the
        // reconciliation leaves, by the same checks, and the design
        // authority is copied only to publish a catalog that changed.
        let (receipt, reconciled) = catalog
            .reconcile_object_assignments_staged(
                catalog.revision(),
                live_object_ids,
                recorded,
                Some(active_sheet_id),
            )
            .map_err(invalid_design_management)?;
        Ok(reconciled.map(|reconciled| StagedSheetMembership {
            key,
            receipt,
            reconciled,
        }))
    }

    /// Make `pages` say of every object on the drawing under `key` which sheet
    /// it is on. A drawing whose sheets the project does not count is left as
    /// it is. Returns how far that moved the revision of its sheets.
    pub fn put_objects_on_sheets(
        &mut self,
        key: &str,
        pages: &BTreeMap<u64, rspice_design_model::design_management::SheetId>,
    ) -> Result<u64, ProjectConfigurationMutationError> {
        let Some(before) = self.design_management.sheet_catalog(key) else {
            return Ok(0);
        };
        let mut catalog = before.clone();
        let revision = before.revision();
        if !catalog
            .put_objects(pages)
            .map_err(invalid_design_management)?
        {
            return Ok(0);
        }
        let moved = catalog.revision() - revision;
        let mut candidate = (*self.design_management).clone();
        *candidate
            .sheet_catalog_mut(key)
            .expect("the cloned catalog retains the validated cell/view key") = catalog;
        self.replace_design_management(candidate)?;
        Ok(moved)
    }

    /// Publish the sheet membership `staged` worked out, returning what it
    /// changed.
    pub fn publish_sheet_membership(
        &mut self,
        staged: StagedSheetMembership,
    ) -> Result<
        rspice_design_model::design_management::SheetReconcileReceipt,
        ProjectConfigurationMutationError,
    > {
        let mut candidate = (*self.design_management).clone();
        *candidate
            .sheet_catalog_mut(&staged.key)
            .expect("the cloned catalog retains the validated cell/view key") = staged.reconciled;
        self.replace_design_management(candidate)?;
        Ok(staged.receipt)
    }
}

/// Sheet membership worked out and not yet written: see
/// [`ProjectWorkspace::stage_unowned_objects_for_active_sheet`].
#[derive(Debug)]
pub struct StagedSheetMembership {
    key: String,
    receipt: rspice_design_model::design_management::SheetReconcileReceipt,
    reconciled: rspice_design_model::design_management::SheetCatalog,
}

fn invalid_design_management(
    source: rspice_design_model::design_management::DesignManagementError,
) -> ProjectConfigurationMutationError {
    ProjectConfigurationMutationError::InvalidDesignManagementCatalog {
        message: source.to_string(),
    }
}
