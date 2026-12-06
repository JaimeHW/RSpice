//! Validated project catalogs and persistence invariants.

use super::*;

pub(super) fn validate_hardcopy_source_set_catalog(
    source_sets: &[rspice_hardcopy_contract::sources::HardcopySourceSet],
) -> Result<(), HardcopySourceSetPersistenceError> {
    if source_sets.len() > MAX_PROJECT_HARDCOPY_SOURCE_SETS {
        return Err(HardcopySourceSetPersistenceError::CatalogFull);
    }
    let mut source_keys = std::collections::HashSet::with_capacity(source_sets.len());
    let mut folded_names = std::collections::HashSet::with_capacity(source_sets.len());
    for source_set in source_sets {
        source_set
            .validate()
            .map_err(|error| HardcopySourceSetPersistenceError::Invalid {
                message: error.to_string(),
            })?;
        if !source_keys.insert(source_set.source_key()) {
            return Err(HardcopySourceSetPersistenceError::Invalid {
                message: format!("source identity {} is duplicated", source_set.source_key()),
            });
        }
        if !folded_names.insert(source_set.name().to_lowercase()) {
            return Err(HardcopySourceSetPersistenceError::DuplicateName {
                name: source_set.name().to_owned(),
            });
        }
    }
    Ok(())
}

impl ProjectWorkspace {
    /// Commit a new visualization document into the project authority.
    ///
    /// Validation and every duplicate check run before the vector changes, so
    /// a failed dialog commit cannot leave a partial document or dirty bit.
    pub fn insert_visualization_document(
        &mut self,
        document: rspice_results::visualization_document::VisualizationDocument,
    ) -> Result<ResultDocumentId, VisualizationDocumentPersistenceError> {
        let at = self.visualization_documents.len();
        self.insert_visualization_document_at(document, at)
    }

    /// [`Self::insert_visualization_document`] at place `at` among the
    /// project's documents, or last when `at` is past them: a deleted
    /// document put back where it stood.
    pub fn insert_visualization_document_at(
        &mut self,
        document: rspice_results::visualization_document::VisualizationDocument,
        at: usize,
    ) -> Result<ResultDocumentId, VisualizationDocumentPersistenceError> {
        if self.visualization_documents.len() >= MAX_PROJECT_VISUALIZATION_DOCUMENTS {
            return Err(VisualizationDocumentPersistenceError::CatalogFull);
        }
        document.content_digest().map_err(|error| {
            VisualizationDocumentPersistenceError::Invalid {
                message: error.to_string(),
            }
        })?;
        if self
            .visualization_documents
            .iter()
            .any(|candidate| candidate.id() == document.id())
        {
            return Err(VisualizationDocumentPersistenceError::DuplicateIdentity {
                document_id: document.id(),
            });
        }
        if self
            .visualization_documents
            .iter()
            .any(|candidate| candidate.title().eq_ignore_ascii_case(document.title()))
        {
            return Err(VisualizationDocumentPersistenceError::DuplicateTitle {
                title: document.title().to_owned(),
            });
        }
        let document_id = document.id();
        let at = at.min(self.visualization_documents.len());
        self.visualization_documents.insert(at, document);
        self.visualization_documents_dirty = true;
        self.visualization_documents_modified.insert(document_id);
        self.visualization_documents_unstamped.insert(document_id);
        Ok(document_id)
    }

    /// Give the result document `document_id` the title `title`, which no
    /// other document of the project holds, case aside.
    pub fn rename_visualization_document(
        &mut self,
        document_id: ResultDocumentId,
        title: &str,
    ) -> Result<(), VisualizationDocumentPersistenceError> {
        if self.visualization_documents.iter().any(|candidate| {
            candidate.id() != document_id && candidate.title().eq_ignore_ascii_case(title)
        }) {
            return Err(VisualizationDocumentPersistenceError::DuplicateTitle {
                title: title.to_owned(),
            });
        }
        let document = self
            .visualization_documents
            .iter_mut()
            .find(|document| document.id() == document_id)
            .ok_or(VisualizationDocumentPersistenceError::NotFound { document_id })?;
        document.retitle(title).map_err(|error| {
            VisualizationDocumentPersistenceError::Invalid {
                message: error.to_string(),
            }
        })?;
        self.visualization_documents_dirty = true;
        self.visualization_documents_modified.insert(document_id);
        self.visualization_documents_unstamped.insert(document_id);
        Ok(())
    }

    /// Stamp every result document changed since the last stamp as
    /// changed at `unix_ms`, and forget the times of the documents the
    /// project no longer holds.
    pub fn stamp_visualization_document_changes(&mut self, unix_ms: u64) {
        for document_id in self.visualization_documents_unstamped.drain() {
            self.visualization_documents_changed_at
                .insert(document_id.as_uuid(), unix_ms);
        }
        let held = self
            .visualization_documents
            .iter()
            .map(|document| document.id().as_uuid())
            .collect::<HashSet<_>>();
        self.visualization_documents_changed_at
            .retain(|document_id, _| held.contains(document_id));
    }

    /// Give the result document `document_id` the time it last changed as
    /// `changed_at` has it, in place of a stamp of the next frame's: a
    /// deleted document put back keeps the time it had, or none if it had
    /// none.
    pub fn restore_visualization_document_changed_at(
        &mut self,
        document_id: ResultDocumentId,
        changed_at: Option<u64>,
    ) {
        self.visualization_documents_unstamped.remove(&document_id);
        match changed_at {
            Some(unix_ms) => {
                self.visualization_documents_changed_at
                    .insert(document_id.as_uuid(), unix_ms);
            }
            None => {
                self.visualization_documents_changed_at
                    .remove(&document_id.as_uuid());
            }
        }
    }

    /// When the result document `document_id` last changed, in milliseconds
    /// since the Unix epoch, if its change was stamped.
    #[must_use]
    pub fn visualization_document_changed_at(&self, document_id: ResultDocumentId) -> Option<u64> {
        self.visualization_documents_changed_at
            .get(&document_id.as_uuid())
            .copied()
    }

    #[must_use]
    pub fn visualization_document(
        &self,
        document_id: ResultDocumentId,
    ) -> Option<&rspice_results::visualization_document::VisualizationDocument> {
        self.visualization_documents
            .iter()
            .find(|document| document.id() == document_id)
    }

    /// Apply a revision-checked transaction to one project-owned result
    /// document and mark the result-document catalog dirty only after the
    /// document commits successfully.
    pub fn transact_visualization_document(
        &mut self,
        document_id: ResultDocumentId,
        expected_revision: rspice_vocabulary::product::ObjectRevision,
        edits: Vec<rspice_results::visualization_document::DocumentEdit>,
    ) -> Result<
        rspice_results::visualization_document::VisualizationTransactionReceipt,
        VisualizationDocumentPersistenceError,
    > {
        let document = self
            .visualization_documents
            .iter_mut()
            .find(|document| document.id() == document_id)
            .ok_or(VisualizationDocumentPersistenceError::NotFound { document_id })?;
        let receipt = document
            .transact(expected_revision, edits)
            .map_err(|error| VisualizationDocumentPersistenceError::Transaction {
                document_id,
                message: error.to_string(),
            })?;
        self.visualization_documents_dirty = true;
        self.visualization_documents_modified.insert(document_id);
        self.visualization_documents_unstamped.insert(document_id);
        Ok(receipt)
    }

    /// [`Self::transact_visualization_document`], returning with the receipt
    /// the step that undoes the transaction.
    pub fn transact_visualization_document_with_undo(
        &mut self,
        document_id: ResultDocumentId,
        expected_revision: rspice_vocabulary::product::ObjectRevision,
        edits: Vec<rspice_results::visualization_document::DocumentEdit>,
    ) -> Result<
        (
            rspice_results::visualization_document::VisualizationTransactionReceipt,
            rspice_results::visualization_document::ViewStep,
        ),
        VisualizationDocumentPersistenceError,
    > {
        let document = self
            .visualization_documents
            .iter_mut()
            .find(|document| document.id() == document_id)
            .ok_or(VisualizationDocumentPersistenceError::NotFound { document_id })?;
        let committed = document
            .transact_with_undo(expected_revision, edits)
            .map_err(|error| VisualizationDocumentPersistenceError::Transaction {
                document_id,
                message: error.to_string(),
            })?;
        self.visualization_documents_dirty = true;
        self.visualization_documents_modified.insert(document_id);
        self.visualization_documents_unstamped.insert(document_id);
        Ok(committed)
    }

    /// Drop one result document from the project: a run's working view once
    /// nothing can draw it again. Whether there was one to drop.
    pub fn remove_visualization_document(&mut self, document_id: ResultDocumentId) -> bool {
        let before = self.visualization_documents.len();
        self.visualization_documents
            .retain(|document| document.id() != document_id);
        let removed = self.visualization_documents.len() != before;
        if removed {
            self.visualization_documents_dirty = true;
            self.visualization_documents_modified.remove(&document_id);
        }
        removed
    }

    /// Take one undo or redo step of a result document's view, as a
    /// revision-checked step like [`Self::transact_visualization_document`],
    /// returning the step that reverses it.
    pub fn take_visualization_document_step(
        &mut self,
        document_id: ResultDocumentId,
        expected_revision: rspice_vocabulary::product::ObjectRevision,
        step: rspice_results::visualization_document::ViewStep,
    ) -> Result<
        (
            rspice_results::visualization_document::VisualizationTransactionReceipt,
            rspice_results::visualization_document::ViewStep,
        ),
        VisualizationDocumentPersistenceError,
    > {
        let document = self
            .visualization_documents
            .iter_mut()
            .find(|document| document.id() == document_id)
            .ok_or(VisualizationDocumentPersistenceError::NotFound { document_id })?;
        let taken = document
            .take_step(expected_revision, step)
            .map_err(|error| VisualizationDocumentPersistenceError::Transaction {
                document_id,
                message: error.to_string(),
            })?;
        self.visualization_documents_dirty = true;
        self.visualization_documents_modified.insert(document_id);
        self.visualization_documents_unstamped.insert(document_id);
        Ok(taken)
    }

    /// Validate the persisted simulation configuration without requiring any
    /// runtime editor state. Cross-document targets are validated by project
    /// I/O once the library tree and simulation plan are available.
    pub fn validate_simulation_configuration(&self) -> Result<(), SimulationConfigurationError> {
        self.configuration_sets.validate().map_err(|error| {
            SimulationConfigurationError::InvalidConfigurationSetCatalog {
                message: error.to_string(),
            }
        })?;
        self.design_management.validate().map_err(|error| {
            SimulationConfigurationError::InvalidDesignManagementCatalog {
                message: error.to_string(),
            }
        })?;
        validate_hardcopy_source_set_catalog(&self.hardcopy_source_sets).map_err(|error| {
            SimulationConfigurationError::InvalidHardcopySourceSetCatalog {
                message: error.to_string(),
            }
        })?;
        self.hardcopy_receipts.validate().map_err(|error| {
            SimulationConfigurationError::InvalidHardcopyReceiptLedger {
                message: error.to_string(),
            }
        })?;
        let mut visualization_document_ids = std::collections::HashSet::new();
        let mut visualization_document_titles = std::collections::HashMap::<String, usize>::new();
        for (index, document) in self.visualization_documents.iter().enumerate() {
            document.content_digest().map_err(|error| {
                SimulationConfigurationError::InvalidVisualizationDocument {
                    index,
                    message: error.to_string(),
                }
            })?;
            if !visualization_document_ids.insert(document.id()) {
                return Err(
                    SimulationConfigurationError::DuplicateVisualizationDocumentIdentity {
                        document_id: document.id(),
                    },
                );
            }
            let folded_title = document.title().to_lowercase();
            if let Some(first_index) = visualization_document_titles.insert(folded_title, index) {
                return Err(
                    SimulationConfigurationError::DuplicateVisualizationDocumentTitle {
                        title: document.title().to_owned(),
                        first_index,
                        index,
                    },
                );
            }
        }
        self.project_sources.validate().map_err(|error| {
            SimulationConfigurationError::InvalidProjectSourceRegistry {
                message: error.to_string(),
            }
        })?;
        let mut deck_ids = HashSet::new();
        if self.decks.iter().any(|deck| !deck_ids.insert(deck.id)) {
            return Err(
                SimulationConfigurationError::InvalidNetlistDocumentProjection {
                    message: "two decks share one identity".to_owned(),
                },
            );
        }

        let mut plan_ids = HashMap::<SimulationPlanId, usize>::new();
        let mut variable_ids = HashMap::<DesignVariableId, SimulationPlanId>::new();
        let mut output_ids = HashMap::<SavedOutputId, SimulationPlanId>::new();
        let mut specification_ids = HashMap::<SpecificationId, SimulationPlanId>::new();
        for (record_index, record) in self.simulation_plan_payloads.iter().enumerate() {
            let plan_id = record.plan_id;
            if plan_ids.insert(plan_id, record_index).is_some() {
                return Err(SimulationConfigurationError::DuplicatePlanPayload { plan_id });
            }

            let mut variable_names = HashMap::<String, usize>::new();
            for (index, variable) in record.payload.design_variables.iter().enumerate() {
                variable.validate().map_err(|message| {
                    SimulationConfigurationError::InvalidDesignVariable {
                        plan_id,
                        index,
                        message,
                    }
                })?;
                if let Some(first_plan_id) = variable_ids.insert(variable.id, plan_id) {
                    return Err(
                        SimulationConfigurationError::DuplicateDesignVariableIdentity {
                            id: variable.id,
                            first_plan_id,
                            plan_id,
                        },
                    );
                }
                let canonical = variable.name.to_ascii_lowercase();
                if let Some(first_index) = variable_names.insert(canonical, index) {
                    return Err(SimulationConfigurationError::DuplicateDesignVariableName {
                        plan_id,
                        index,
                        first_index,
                    });
                }
            }

            let mut output_names = HashMap::<String, usize>::new();
            for (index, output) in record.payload.saved_outputs.iter().enumerate() {
                output.validate().map_err(|message| {
                    SimulationConfigurationError::InvalidSavedOutput {
                        plan_id,
                        index,
                        message,
                    }
                })?;
                if let Some(first_plan_id) = output_ids.insert(output.id, plan_id) {
                    return Err(SimulationConfigurationError::DuplicateSavedOutputIdentity {
                        id: output.id,
                        first_plan_id,
                        plan_id,
                    });
                }
                let canonical = output.name.to_lowercase();
                if let Some(first_index) = output_names.insert(canonical, index) {
                    return Err(SimulationConfigurationError::DuplicateSavedOutputName {
                        plan_id,
                        index,
                        first_index,
                    });
                }
            }

            let mut specification_names = HashMap::<String, usize>::new();
            for (index, specification) in record.payload.specs.iter().enumerate() {
                specification.validate().map_err(|message| {
                    SimulationConfigurationError::InvalidSpecification {
                        plan_id,
                        index,
                        message,
                    }
                })?;
                let canonical = specification.measurement.to_ascii_lowercase();
                if let Some(first_index) = specification_names.insert(canonical, index) {
                    return Err(SimulationConfigurationError::DuplicateSpecification {
                        plan_id,
                        index,
                        first_index,
                    });
                }
            }

            record
                .payload
                .specification_policy
                .validate()
                .map_err(
                    |message| SimulationConfigurationError::InvalidSpecificationPolicy {
                        plan_id,
                        message,
                    },
                )?;
            if !record.payload.specification_definitions.is_empty() {
                if record.payload.specification_definitions.len() != record.payload.specs.len() {
                    return Err(
                        SimulationConfigurationError::InvalidSpecificationDefinition {
                            plan_id,
                            index: record.payload.specification_definitions.len(),
                            message: format!(
                                "governed definition count {} does not match scalar projection count {}",
                                record.payload.specification_definitions.len(),
                                record.payload.specs.len()
                            ),
                        },
                    );
                }
                let mut requirement_keys = HashMap::<String, usize>::new();
                let mut governed_measurements = HashMap::<String, usize>::new();
                for (index, definition) in
                    record.payload.specification_definitions.iter().enumerate()
                {
                    definition.validate().map_err(|message| {
                        SimulationConfigurationError::InvalidSpecificationDefinition {
                            plan_id,
                            index,
                            message,
                        }
                    })?;
                    if let Some(first_plan_id) = specification_ids.insert(definition.id, plan_id) {
                        return Err(
                            SimulationConfigurationError::DuplicateSpecificationIdentity {
                                id: definition.id,
                                first_plan_id,
                                plan_id,
                            },
                        );
                    }
                    let requirement_key = definition.requirement_key.to_ascii_lowercase();
                    if let Some(first_index) = requirement_keys.insert(requirement_key, index) {
                        return Err(
                            SimulationConfigurationError::DuplicateSpecificationRequirementKey {
                                plan_id,
                                index,
                                first_index,
                            },
                        );
                    }
                    let measurement = definition.measurement.to_ascii_lowercase();
                    if let Some(first_index) = governed_measurements.insert(measurement, index) {
                        return Err(SimulationConfigurationError::DuplicateSpecification {
                            plan_id,
                            index,
                            first_index,
                        });
                    }
                    if definition.projected_entry() != record.payload.specs[index] {
                        return Err(
                            SimulationConfigurationError::InvalidSpecificationDefinition {
                                plan_id,
                                index,
                                message: "governed definition disagrees with its scalar execution projection"
                                    .to_owned(),
                            },
                        );
                    }
                }
            }

            let mut regression_targets = Vec::<&RegressionTargetSelector>::new();
            for (index, tolerance) in record.payload.regression_tolerances.iter().enumerate() {
                tolerance.validate().map_err(|message| {
                    SimulationConfigurationError::InvalidRegressionTolerance {
                        plan_id,
                        index,
                        message,
                    }
                })?;
                if let Some(first_index) = regression_targets
                    .iter()
                    .position(|target| **target == tolerance.target)
                {
                    return Err(SimulationConfigurationError::DuplicateRegressionTolerance {
                        plan_id,
                        index,
                        first_index,
                    });
                }
                regression_targets.push(&tolerance.target);
            }
        }
        Ok(())
    }
}
