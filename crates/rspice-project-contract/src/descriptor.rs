//! The project's own identity: its descriptor and its technology binding.
//!
//! A binding pins the model-source closure and, when a PDK is attached,
//! the exact validated package revision and content digests. Remote entitlement
//! receipts remain a provider concern and are never inferred from local state.

use rspice_design::library::ProjectLibraryMutation;
use rspice_design_model::cell_view::{DEFAULT_PROJECT_LIBRARY, DEFAULT_TOP_CELL};
pub use rspice_model_library::{
    PROJECT_PDK_PACKAGE_PIN_SCHEMA_VERSION, PROJECT_TECHNOLOGY_BINDING_SCHEMA_VERSION,
    ProjectPdkPackagePin, ProjectTechnologyBinding, TechnologyBindingError,
};
use rspice_vocabulary::product::{ContentDigest, ObjectRevision, ProjectId, RevisionError};
use serde::{Deserialize, Deserializer, Serialize, de::Error as _};
use std::path::{Path, PathBuf};
use unicode_segmentation::UnicodeSegmentation;

/// Persisted schema for project identity metadata.
pub const PROJECT_DESCRIPTOR_SCHEMA_VERSION: u16 = 1;

fn default_project_name() -> String {
    "Untitled Project".to_owned()
}

pub const PROJECT_CLOUD_PUBLICATION_BINDING_SCHEMA_VERSION: u16 = 1;

/// A library membership change made ready before any live catalog state
/// changes: the project revision it publishes and the library revision the
/// change must reach.
#[derive(Debug)]
pub struct PreparedProjectLibraryMutation {
    from_project_revision: ObjectRevision,
    to_project_revision: ObjectRevision,
    to_library_revision: u64,
}

impl PreparedProjectLibraryMutation {
    #[must_use]
    pub const fn minimum_library_revision(&self) -> u64 {
        self.to_library_revision
    }
}

fn migration_endpoint_matches_project_pin(
    endpoint: &rspice_model_library::pdk::contracts::PdkTechnologyBinding,
    archive_digest: ContentDigest,
    pin: &ProjectPdkPackagePin,
) -> bool {
    endpoint.package_id.eq_ignore_ascii_case(pin.package_id())
        && endpoint.revision == pin.revision()
        && endpoint.manifest_digest == pin.manifest_digest()
        && archive_digest == pin.archive_digest()
}

/// Exact attachment of this project to its RSpice Cloud publication lineage:
/// the circuit whose `/c/` page this project publishes to. Recorded on the
/// first successful publish so every later publish seals a new version of the
/// same page instead of minting a parallel one. Identifiers are the service's
/// own; the binding asserts lineage, never entitlement or reachability.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectCloudPublicationBinding {
    pub(super) schema_version: u16,
    pub(super) workspace_id: String,
    pub(super) circuit_id: String,
}

impl ProjectCloudPublicationBinding {
    pub fn new(workspace_id: String, circuit_id: String) -> Result<Self, ProjectDescriptorError> {
        let binding = Self {
            schema_version: PROJECT_CLOUD_PUBLICATION_BINDING_SCHEMA_VERSION,
            workspace_id,
            circuit_id,
        };
        binding.validate()?;
        Ok(binding)
    }

    pub fn validate(&self) -> Result<(), ProjectDescriptorError> {
        if self.schema_version != PROJECT_CLOUD_PUBLICATION_BINDING_SCHEMA_VERSION {
            return Err(ProjectDescriptorError::UnsupportedCloudPublicationSchema {
                found: self.schema_version,
                supported: PROJECT_CLOUD_PUBLICATION_BINDING_SCHEMA_VERSION,
            });
        }
        for (field, value) in [
            ("workspace_id", &self.workspace_id),
            ("circuit_id", &self.circuit_id),
        ] {
            if value.is_empty()
                || value.len() > 128
                || !value.chars().all(|ch| ch.is_ascii_graphic())
            {
                return Err(ProjectDescriptorError::InvalidCloudPublicationBinding(
                    field,
                ));
            }
        }
        Ok(())
    }

    #[must_use]
    pub fn workspace_id(&self) -> &str {
        &self.workspace_id
    }

    #[must_use]
    pub fn circuit_id(&self) -> &str {
        &self.circuit_id
    }
}

/// What the user owns of a project's descriptor and edits as its
/// properties: its name and description, the top cell runs start from when
/// no configuration is used for runs, and the ordered include search chain.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectProperties {
    pub name: String,
    pub description: String,
    pub root_library: String,
    pub top_cell: String,
    pub include_search_paths: Vec<PathBuf>,
}

/// Metadata for the active RSpice project.
#[derive(Debug, Clone, Serialize)]
pub struct ProjectDescriptor {
    /// Stable product identity, retained on every save.
    pub(super) id: ProjectId,
    /// Schema of this object, independent of the outer project container.
    pub(super) schema_version: u16,
    /// Monotonic logical revision. Runtime-only path changes do not alter it.
    #[serde(default)]
    pub(super) revision: ObjectRevision,
    #[serde(default = "default_project_name")]
    pub(super) name: String,
    pub path: Option<PathBuf>,
    pub root_library: String,
    pub top_cell: String,
    /// Legacy display-only attachment retained for schema-1 project and
    /// session compatibility. New commits always pair it with the exact
    /// structured binding below.
    pub technology: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) technology_binding: Option<ProjectTechnologyBinding>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) cloud_publication: Option<ProjectCloudPublicationBinding>,
    /// Ordered directories the include resolver searches after the including
    /// file, the top-level deck and the execution directory, and before the
    /// conventional `lib/` and `models/` fallbacks.
    ///
    /// A relative entry resolves against the project's data root, so a project
    /// folder that is moved or handed to someone else keeps working. An
    /// absolute entry is a host decision and is taken as written.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) include_search_paths: Vec<PathBuf>,
    pub description: String,
}

impl<'de> Deserialize<'de> for ProjectDescriptor {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        #[derive(Deserialize)]
        struct ProjectDescriptorDe {
            id: ProjectId,
            schema_version: u16,
            #[serde(default)]
            revision: ObjectRevision,
            #[serde(default = "default_project_name")]
            name: String,
            path: Option<PathBuf>,
            root_library: String,
            top_cell: String,
            technology: Option<String>,
            #[serde(default)]
            technology_binding: Option<ProjectTechnologyBinding>,
            #[serde(default)]
            cloud_publication: Option<ProjectCloudPublicationBinding>,
            #[serde(default)]
            include_search_paths: Vec<PathBuf>,
            description: String,
        }

        let descriptor = ProjectDescriptorDe::deserialize(deserializer)?;
        if descriptor.schema_version != PROJECT_DESCRIPTOR_SCHEMA_VERSION {
            return Err(D::Error::custom(format!(
                "unsupported project descriptor schema version {}; this build reads version {PROJECT_DESCRIPTOR_SCHEMA_VERSION}",
                descriptor.schema_version
            )));
        }

        Ok(Self {
            id: descriptor.id,
            schema_version: descriptor.schema_version,
            revision: descriptor.revision,
            name: descriptor.name,
            path: descriptor.path,
            root_library: descriptor.root_library,
            top_cell: descriptor.top_cell,
            technology: descriptor.technology,
            technology_binding: descriptor.technology_binding,
            cloud_publication: descriptor.cloud_publication,
            include_search_paths: descriptor.include_search_paths,
            description: descriptor.description,
        })
    }
}

impl Default for ProjectDescriptor {
    fn default() -> Self {
        Self {
            id: ProjectId::new(),
            schema_version: PROJECT_DESCRIPTOR_SCHEMA_VERSION,
            revision: ObjectRevision::INITIAL,
            name: default_project_name(),
            path: None,
            root_library: DEFAULT_PROJECT_LIBRARY.to_string(),
            top_cell: DEFAULT_TOP_CELL.to_string(),
            technology: None,
            technology_binding: None,
            cloud_publication: None,
            include_search_paths: Vec::new(),
            description: String::new(),
        }
    }
}

impl ProjectDescriptor {
    /// Start a fresh descriptor with the requested project and design names.
    /// The caller validates those names before accepting the new project.
    #[must_use]
    pub fn new(name: &str, root_library: &str, top_cell: &str) -> Self {
        Self {
            name: name.to_owned(),
            root_library: root_library.to_owned(),
            top_cell: top_cell.to_owned(),
            ..Self::default()
        }
    }

    #[must_use]
    pub const fn id(&self) -> ProjectId {
        self.id
    }

    /// Folder that project-relative file references resolve against.
    ///
    /// This is the directory holding the `.rspiceproj`, so a design that
    /// references a data file beside it keeps working when the whole folder is
    /// moved or handed to someone else. An unsaved project has no such folder
    /// and therefore no relative references to resolve.
    #[must_use]
    pub fn data_root(&self) -> Option<&std::path::Path> {
        self.path.as_deref().and_then(std::path::Path::parent)
    }

    #[must_use]
    pub const fn schema_version(&self) -> u16 {
        self.schema_version
    }

    #[must_use]
    pub const fn revision(&self) -> ObjectRevision {
        self.revision
    }

    /// Preflight the next logical project revision without mutating state.
    /// Multi-owner transactions use this before changing library or document
    /// state so exhausted revision authority fails before any partial commit.
    pub fn next_revision(&self) -> Result<ObjectRevision, ProjectDescriptorError> {
        self.revision.next().map_err(ProjectDescriptorError::from)
    }

    /// Advance only the logical project revision after every other part of a
    /// preflighted project transaction is ready to publish.
    pub fn advance_revision(&mut self) -> Result<ObjectRevision, RevisionError> {
        let revision = self.revision.next()?;
        self.revision = revision;
        Ok(revision)
    }

    #[must_use]
    pub fn name(&self) -> &str {
        self.name.as_str()
    }

    pub fn display_name(&self) -> &str {
        if self.name.trim().is_empty() {
            "Untitled Project"
        } else {
            self.name.as_str()
        }
    }

    /// Validate the persisted identity boundary before saving or accepting a
    /// project file. Remote uniqueness and authority checks remain service
    /// responsibilities because they require the selected project location.
    pub fn validate(&self) -> Result<(), ProjectDescriptorError> {
        if self.schema_version != PROJECT_DESCRIPTOR_SCHEMA_VERSION {
            return Err(ProjectDescriptorError::UnsupportedSchema {
                found: self.schema_version,
                supported: PROJECT_DESCRIPTOR_SCHEMA_VERSION,
            });
        }
        if self.id.as_uuid().is_nil() {
            return Err(ProjectDescriptorError::NilIdentity);
        }
        Self::validate_name(&self.name)?;
        if self.root_library.trim().is_empty() {
            return Err(ProjectDescriptorError::RequiredField("root_library"));
        }
        if self.top_cell.trim().is_empty() {
            return Err(ProjectDescriptorError::RequiredField("top_cell"));
        }
        if let Some(binding) = &self.technology_binding {
            binding.validate()?;
            let expected_label = binding.display_label();
            if self.technology.as_deref() != Some(expected_label.as_str()) {
                return Err(ProjectDescriptorError::TechnologyLabelMismatch);
            }
        }
        Self::validate_include_search_paths(&self.include_search_paths)?;
        if let Some(binding) = &self.cloud_publication {
            binding.validate()?;
        }
        Ok(())
    }

    /// The ordered include search chain this project persists, exactly as it
    /// was authored. Relative entries are resolved against
    /// [`Self::data_root`] by the chain that consumes them.
    #[must_use]
    pub fn include_search_paths(&self) -> &[PathBuf] {
        &self.include_search_paths
    }

    /// Replace the ordered include search chain.
    ///
    /// Order is the setting: the chain is walked front to back, so moving an
    /// entry is what decides which of two files of the same relative name a
    /// deck gets.
    pub fn set_include_search_paths(
        &mut self,
        paths: Vec<PathBuf>,
    ) -> Result<(), ProjectDescriptorError> {
        Self::validate_include_search_paths(&paths)?;
        self.include_search_paths = paths;
        Ok(())
    }

    /// An entry has to name something, and listing one twice would give the
    /// same directory two positions in an ordered chain.
    fn validate_include_search_paths(paths: &[PathBuf]) -> Result<(), ProjectDescriptorError> {
        let mut seen = std::collections::BTreeSet::new();
        for path in paths {
            let text = path.as_os_str().to_string_lossy();
            if text.trim().is_empty() {
                return Err(ProjectDescriptorError::EmptyIncludeSearchPath);
            }
            if !seen.insert(text.clone().into_owned()) {
                return Err(ProjectDescriptorError::DuplicateIncludeSearchPath(
                    text.into_owned(),
                ));
            }
        }
        Ok(())
    }

    /// Validate the complete project metadata and require its recorded technology binding.
    pub fn validated_technology_binding(&self) -> Result<&ProjectTechnologyBinding, String> {
        self.validate()
            .map_err(|error| format!("Project technology metadata is invalid: {error}"))?;
        let binding = self.technology_binding().ok_or_else(|| {
            "Project has no exact authenticated model-source and PDK binding".to_owned()
        })?;
        Ok(binding)
    }

    /// Whether a technology binding is present; validation is a separate operation.
    #[must_use]
    pub fn has_technology_binding(&self) -> bool {
        self.technology_binding().is_some()
    }

    #[must_use]
    pub fn technology_binding(&self) -> Option<&ProjectTechnologyBinding> {
        self.technology_binding.as_ref()
    }

    #[must_use]
    pub fn cloud_publication(&self) -> Option<&ProjectCloudPublicationBinding> {
        self.cloud_publication.as_ref()
    }

    /// Record the cloud circuit this project publishes to as one atomic
    /// project metadata revision. Re-recording the identical binding is a
    /// no-op; a different circuit replaces the lineage (the service keeps the
    /// old page's history — this binding only selects future publish targets).
    pub fn bind_cloud_publication(
        &mut self,
        binding: ProjectCloudPublicationBinding,
    ) -> Result<ObjectRevision, ProjectDescriptorError> {
        binding.validate()?;
        if self.cloud_publication.as_ref() == Some(&binding) {
            return Ok(self.revision);
        }
        let next_revision = self.revision.next()?;
        self.cloud_publication = Some(binding);
        self.revision = next_revision;
        Ok(next_revision)
    }

    /// Preflight an exact library membership mutation, and both next
    /// revisions, before any live catalog state changes.
    pub fn prepare_library_mutation(
        &self,
        mutation: &ProjectLibraryMutation,
        library_revision: u64,
    ) -> Result<PreparedProjectLibraryMutation, ProjectDescriptorError> {
        mutation
            .validate()
            .map_err(ProjectDescriptorError::InvalidLibraryMutation)?;
        Ok(PreparedProjectLibraryMutation {
            from_project_revision: self.revision,
            to_project_revision: self.revision.next()?,
            to_library_revision: library_revision
                .checked_add(1)
                .ok_or(ProjectDescriptorError::LibraryRevisionExhausted)?,
        })
    }

    /// Publish the project revision `prepared` reserved, once the catalog
    /// mutation it was made for has run. The caller owns the matching
    /// catalog revision check.
    pub fn publish_library_mutation(
        &mut self,
        prepared: PreparedProjectLibraryMutation,
        observed_library_revision: u64,
    ) -> Result<ObjectRevision, ProjectDescriptorError> {
        assert_eq!(
            self.revision, prepared.from_project_revision,
            "project changed after the library mutation was preflighted"
        );
        if observed_library_revision < prepared.to_library_revision {
            return Err(ProjectDescriptorError::InvalidLibraryMutation(
                "library revision did not advance during the prepared mutation".to_owned(),
            ));
        }
        self.revision = prepared.to_project_revision;
        Ok(self.revision)
    }

    /// Attach an exact, validated technology contract as one atomic project
    /// metadata revision. Reattaching the identical binding is a no-op. A
    /// binding that moves the project to another revision of its PDK needs
    /// the evidence of the migration the reader reviewed.
    pub fn attach_technology(
        &mut self,
        binding: ProjectTechnologyBinding,
        migration_evidence: Option<
            &rspice_model_library::pdk::diff::PdkTechnologyMigrationEvidence,
        >,
    ) -> Result<ObjectRevision, ProjectDescriptorError> {
        binding.validate()?;
        let label = binding.display_label();
        if self.technology_binding.as_ref() == Some(&binding)
            && self.technology.as_deref() == Some(label.as_str())
        {
            return Ok(self.revision);
        }
        let before_pin = self
            .technology_binding
            .as_ref()
            .and_then(ProjectTechnologyBinding::pdk_package);
        let after_pin = binding.pdk_package();
        let pin_revision_changed = before_pin != after_pin;
        match (
            before_pin,
            after_pin,
            pin_revision_changed,
            migration_evidence,
        ) {
            (Some(before), Some(after), true, Some(evidence)) => {
                evidence.validate().map_err(|error| {
                    ProjectDescriptorError::InvalidTechnologyMigrationEvidence(error.to_string())
                })?;
                if !migration_endpoint_matches_project_pin(
                    evidence.baseline(),
                    evidence.baseline_archive_digest(),
                    before,
                ) || !migration_endpoint_matches_project_pin(
                    evidence.candidate(),
                    evidence.candidate_archive_digest(),
                    after,
                ) {
                    return Err(ProjectDescriptorError::InvalidTechnologyMigrationEvidence(
                        "reviewed diff endpoints do not match the exact project transition"
                            .to_owned(),
                    ));
                }
            }
            (Some(_), Some(_), true, None) => {
                return Err(ProjectDescriptorError::MissingTechnologyMigrationEvidence);
            }
            (_, _, false, Some(_)) | (None, _, _, Some(_)) => {
                return Err(ProjectDescriptorError::InvalidTechnologyMigrationEvidence(
                    "migration evidence was supplied for a transition without a prior differing PDK revision"
                        .to_owned(),
                ));
            }
            _ => {}
        }

        let next_revision = self.revision.next()?;
        self.technology = Some(label);
        self.technology_binding = Some(binding);
        self.revision = next_revision;
        Ok(next_revision)
    }

    /// Remove the project's technology as one project revision.
    pub fn detach_technology(&mut self) -> Result<ObjectRevision, ProjectDescriptorError> {
        if self.technology_binding.is_none() {
            return Err(ProjectDescriptorError::NoOpTechnologyChange);
        }
        let next_revision = self.revision.next()?;
        self.technology = None;
        self.technology_binding = None;
        self.revision = next_revision;
        Ok(next_revision)
    }

    /// Validate the local portion of `project.name` from the frozen field
    /// contract. The exact Unicode scalar sequence is retained; no case or
    /// normalization folding is performed.
    pub fn validate_name(value: &str) -> Result<(), ProjectDescriptorError> {
        if value != value.trim() {
            return Err(ProjectDescriptorError::SurroundingWhitespace);
        }
        let grapheme_count = value.graphemes(true).count();
        if grapheme_count == 0 {
            return Err(ProjectDescriptorError::EmptyName);
        }
        if grapheme_count > 120 {
            return Err(ProjectDescriptorError::NameTooLong { grapheme_count });
        }
        if let Some(character) = value.chars().find(|character| character.is_control()) {
            return Err(ProjectDescriptorError::ControlCharacter(character));
        }
        if let Some(separator) = value
            .chars()
            .find(|character| matches!(character, '/' | '\\'))
        {
            return Err(ProjectDescriptorError::PathSeparator(separator));
        }
        Ok(())
    }

    /// Rename as one fail-closed logical transaction. A rejected name leaves
    /// both the value and revision unchanged.
    pub fn rename(
        &mut self,
        name: impl Into<String>,
    ) -> Result<ObjectRevision, ProjectDescriptorError> {
        let name = name.into();
        Self::validate_name(&name)?;
        if self.name == name {
            return Ok(self.revision);
        }
        let next_revision = self.revision.next()?;
        self.name = name;
        self.revision = next_revision;
        Ok(next_revision)
    }

    /// The fields the user owns and edits as the project's properties.
    #[must_use]
    pub fn properties(&self) -> ProjectProperties {
        ProjectProperties {
            name: self.name.clone(),
            description: self.description.clone(),
            root_library: self.root_library.clone(),
            top_cell: self.top_cell.clone(),
            include_search_paths: self.include_search_paths.clone(),
        }
    }

    /// Whether the project's properties are `properties`, asked without
    /// copying them: the Edit menu asks it of the step on top of Undo on
    /// every frame.
    #[must_use]
    pub fn has_properties(&self, properties: &ProjectProperties) -> bool {
        self.name == properties.name
            && self.description == properties.description
            && self.root_library == properties.root_library
            && self.top_cell == properties.top_cell
            && self.include_search_paths == properties.include_search_paths
    }

    /// Replace the project's properties as one fail-closed logical
    /// transaction: every field is checked before any is written, and the
    /// revision advances once. Properties equal to the current ones are
    /// refused, so a transaction always has a revision of its own.
    ///
    /// Whether the top cell exists is the catalog's to say; the descriptor
    /// only holds that one is named.
    pub fn replace_properties(
        &mut self,
        properties: ProjectProperties,
    ) -> Result<ObjectRevision, ProjectDescriptorError> {
        Self::validate_name(&properties.name)?;
        if properties.root_library.trim().is_empty() {
            return Err(ProjectDescriptorError::RequiredField("root_library"));
        }
        if properties.top_cell.trim().is_empty() {
            return Err(ProjectDescriptorError::RequiredField("top_cell"));
        }
        Self::validate_include_search_paths(&properties.include_search_paths)?;
        if properties == self.properties() {
            return Err(ProjectDescriptorError::NoOpPropertiesChange);
        }
        let next_revision = self.revision.next()?;
        let ProjectProperties {
            name,
            description,
            root_library,
            top_cell,
            include_search_paths,
        } = properties;
        self.name = name;
        self.description = description;
        self.root_library = root_library;
        self.top_cell = top_cell;
        self.include_search_paths = include_search_paths;
        self.revision = next_revision;
        Ok(next_revision)
    }

    pub fn set_path(&mut self, path: PathBuf) {
        // The first save may supply a useful name for an otherwise untitled
        // project. Reopening or moving a named project must not silently
        // rename it or change its logical revision.
        if self.path.is_none()
            && let Some(file_name) = path.file_name().and_then(|name| name.to_str())
        {
            let _ = self.name_after_file(file_name);
        }
        self.path = Some(path);
    }

    /// Name a default-named project after the file its first save writes,
    /// `file_name`'s stem, as one revision: the browser's first save knows
    /// its file only by the name the reader picked. Returns the name it
    /// replaced; a project already named, or a stem that is not a valid
    /// name, keeps its name and revision.
    pub fn name_after_file(&mut self, file_name: &str) -> Option<String> {
        if self.name != default_project_name() {
            return None;
        }
        let stem = Path::new(file_name).file_stem()?.to_str()?;
        Self::validate_name(stem).ok()?;
        // Validation above and an available next revision make this
        // infallible for every practical project lifetime. If the revision
        // space is exhausted, retaining the old name is safer.
        let before = self.name.clone();
        self.rename(stem.to_owned()).ok()?;
        Some(before)
    }

    /// Create the descriptor for an independent project copy.
    ///
    /// A project copy is not a rename or move of the source project: it owns
    /// a fresh stable identity and starts a new revision history at the
    /// selected location.  The receiver is borrowed, so this operation cannot
    /// accidentally rebind or otherwise mutate the source project.
    #[must_use]
    pub fn fork_copy_at(&self, path: PathBuf) -> Self {
        let mut copy = self.clone();
        copy.id = ProjectId::new();
        copy.revision = ObjectRevision::INITIAL;
        copy.path = Some(path);
        copy
    }

    pub fn directory(&self) -> Option<&Path> {
        self.path.as_deref().and_then(Path::parent)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ProjectDescriptorError {
    #[error("project schema version {found} is unsupported; this build supports {supported}")]
    UnsupportedSchema { found: u16, supported: u16 },
    #[error("project identity must not be the nil UUID")]
    NilIdentity,
    #[error("project name must contain at least one grapheme cluster")]
    EmptyName,
    #[error("project name contains {grapheme_count} grapheme clusters; the maximum is 120")]
    NameTooLong { grapheme_count: usize },
    #[error("project name must not begin or end with whitespace")]
    SurroundingWhitespace,
    #[error("project name contains control character {0:?}")]
    ControlCharacter(char),
    #[error("project name contains path separator {0:?}")]
    PathSeparator(char),
    #[error("project field {0} is required")]
    RequiredField(&'static str),
    #[error("an include search path must not be empty")]
    EmptyIncludeSearchPath,
    #[error("include search path {0} is listed more than once")]
    DuplicateIncludeSearchPath(String),
    #[error("legacy technology label does not match the exact project technology binding")]
    TechnologyLabelMismatch,
    #[error(
        "cloud publication binding schema {found} is unsupported; this build supports {supported}"
    )]
    UnsupportedCloudPublicationSchema { found: u16, supported: u16 },
    #[error("cloud publication binding field {0} is not a valid service identifier")]
    InvalidCloudPublicationBinding(&'static str),
    #[error(
        "technology change conflicts with physical layout {owner}; migrate or remove that layout before changing its exact PDK pin"
    )]
    TechnologyConflictsWithPhysicalLayout { owner: String },
    #[error("technology change is identical to the current project binding")]
    NoOpTechnologyChange,
    #[error("project properties are identical to the current ones")]
    NoOpPropertiesChange,
    #[error("replacing a PDK revision requires exact reviewed migration evidence")]
    MissingTechnologyMigrationEvidence,
    #[error("technology migration evidence is invalid: {0}")]
    InvalidTechnologyMigrationEvidence(String),
    #[error("project library content revision is exhausted")]
    LibraryRevisionExhausted,
    #[error("project library mutation is invalid: {0}")]
    InvalidLibraryMutation(String),
    #[error("project descriptor serialization failed: {0}")]
    Serialization(String),
    #[error(transparent)]
    Technology(#[from] TechnologyBindingError),
    #[error(transparent)]
    Revision(#[from] RevisionError),
}

#[cfg(test)]
mod tests;
