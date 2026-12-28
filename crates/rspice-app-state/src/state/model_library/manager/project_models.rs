//! Application entry points for portable project-model catalog transactions.

use super::*;
use rspice_model_library::ProjectModelTarget;

impl ModelLibraryManager {
    pub fn create_project_model_revision(
        &mut self,
        library_name: &str,
        definition: &ProjectModelRevisionDefinition,
    ) -> Result<ProjectModelCommit, String> {
        self.catalog
            .create_project_model_revision(library_name, definition)
    }

    pub fn create_project_size_bins(
        &mut self,
        library_name: &str,
        model_name: &str,
        definitions: &[ProjectModelRevisionDefinition],
    ) -> Result<ProjectModelCommit, String> {
        self.catalog
            .create_project_size_bins(library_name, model_name, definitions)
    }

    pub fn replace_project_model_revision_in_library(
        &mut self,
        library_name: &str,
        expected_source_id: ModelSourceId,
        expected_library_revision: ObjectRevision,
        expected_model_revision: ObjectRevision,
        expected_model_name: &str,
        expected_model_digest: ContentDigest,
        definition: &ProjectModelRevisionDefinition,
    ) -> Result<ProjectModelCommit, String> {
        self.catalog.replace_project_model_revision_in_library(
            ProjectModelTarget {
                library_name,
                source_id: expected_source_id,
                library_revision: expected_library_revision,
                model_revision: expected_model_revision,
                model_name: expected_model_name,
                model_digest: expected_model_digest,
            },
            definition,
        )
    }
}

#[cfg(any(test, feature = "test-support"))]
impl ModelLibraryManager {
    /// Seed a sectionless test model through the production revision transaction.
    pub fn create_project_model(
        &mut self,
        library_name: &str,
        definition: &ProjectModelDefinition,
    ) -> Result<ProjectModelCommit, String> {
        let metadata = definition.reconcile_metadata(None)?;
        self.create_project_model_revision(
            library_name,
            &ProjectModelRevisionDefinition::new(definition.clone(), metadata),
        )
    }
}
