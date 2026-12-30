//! The project's own identity: its descriptor.
//!
//! Remote entitlement receipts remain a provider concern and are never
//! inferred from local state.

use rspice_design::library::ProjectLibraryMutation;
use rspice_design_model::cell_view::{
    CellViewRef, DEFAULT_PROJECT_LIBRARY, DEFAULT_SCHEMATIC_VIEW, DEFAULT_TOP_CELL,
};
use rspice_vocabulary::product::{ObjectRevision, ProjectId, RevisionError};
use serde::{Deserialize, Deserializer, Serialize, de::Error as _};
use std::path::{Path, PathBuf};
use unicode_segmentation::UnicodeSegmentation;

/// Persisted schema for project identity metadata. Version 2 has no project
/// technology.
pub const PROJECT_DESCRIPTOR_SCHEMA_VERSION: u16 = 2;

fn default_project_name() -> String {
    "Untitled Project".to_owned()
}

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

/// What the user owns of a project's descriptor and edits as its
/// properties: its name and description, the top cell runs start from when
/// no configuration is used for runs, and the ordered include search chain.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectProperties {
    pub name: String,
    pub description: String,
    pub root_library: String,
    pub top_cell: String,
    /// The top cell's view runs start from: the one it was chosen with, or
    /// the name a rename of that view gave it.
    pub top_view: String,
    pub include_search_paths: Vec<PathBuf>,
}

impl ProjectProperties {
    /// The library, cell and view runs start from, which change together.
    fn top(&self) -> (&str, &str, &str) {
        (&self.root_library, &self.top_cell, &self.top_view)
    }

    /// Take from `to` each property in which it differs from `from`, and
    /// keep the others as they are.
    pub fn step(&mut self, from: &Self, to: &Self) {
        if from.name != to.name {
            self.name.clone_from(&to.name);
        }
        if from.description != to.description {
            self.description.clone_from(&to.description);
        }
        if from.top() != to.top() {
            self.root_library.clone_from(&to.root_library);
            self.top_cell.clone_from(&to.top_cell);
            self.top_view.clone_from(&to.top_view);
        }
        if from.include_search_paths != to.include_search_paths {
            self.include_search_paths
                .clone_from(&to.include_search_paths);
        }
    }
}

/// A project name as a file and folder name every system takes: the
/// characters Windows refuses folded to `_`, no trailing dot or space, and
/// a reserved device name given a `_` after it.
#[must_use]
pub fn project_file_stem(name: &str) -> String {
    let folded: String = name
        .chars()
        .map(|character| {
            if character.is_control() || "<>:\"/\\|?*".contains(character) {
                '_'
            } else {
                character
            }
        })
        .collect();
    let trimmed = folded.trim_end_matches(['.', ' ']).trim_start();
    if trimmed.is_empty() {
        return "project".to_owned();
    }
    let device = trimmed
        .split('.')
        .next()
        .unwrap_or_default()
        .to_ascii_uppercase();
    let reserved = matches!(device.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || ((device.starts_with("COM") || device.starts_with("LPT"))
            && device.len() == 4
            && device.as_bytes()[3].is_ascii_digit());
    if reserved {
        let (device, rest) = trimmed.split_at(device.len());
        format!("{device}_{rest}")
    } else {
        trimmed.to_owned()
    }
}

/// Whether the file `file_name` goes by the project name `name`.
fn file_goes_by(file_name: &str, name: &str) -> bool {
    let stem = Path::new(file_name)
        .file_stem()
        .and_then(|stem| stem.to_str());
    stem.is_some_and(|stem| stem == name || stem == project_file_stem(name))
}

/// A project as a window's title and the lists of projects name it: by its
/// own name, with its file's after it where the file goes by another.
#[must_use]
pub fn project_title(name: &str, file_name: Option<&str>) -> String {
    match file_name {
        Some(file) if !file_goes_by(file, name) => format!("{name} ({file})"),
        _ => name.to_owned(),
    }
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
    /// The top cell's view runs start from when no configuration is used
    /// for runs.
    pub top_view: String,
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
            top_view: String,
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
            top_view: descriptor.top_view,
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
            top_view: DEFAULT_SCHEMATIC_VIEW.to_string(),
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

    /// The cell view runs start from when no configuration is used for
    /// runs: the top cell's view.
    #[must_use]
    pub fn top_reference(&self) -> CellViewRef {
        CellViewRef::new(&self.root_library, &self.top_cell, &self.top_view)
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

    /// The file the design is kept in: this project's, or `sheet`, the file
    /// its top sheet was opened as, while the project has none. A run reads
    /// the files a test names beside it and writes its own there, under its
    /// name. `None` for a design not saved yet, which has no folder.
    #[must_use]
    pub fn design_file<'a>(
        &'a self,
        sheet: Option<&'a std::path::Path>,
    ) -> Option<&'a std::path::Path> {
        self.path.as_deref().or(sheet)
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

    /// Bring the logical project revision up to `revision` where that is
    /// later: a revision once given out, which a run may name, is never
    /// given to other content.
    pub fn raise_revision(&mut self, revision: ObjectRevision) {
        if revision > self.revision {
            self.revision = revision;
        }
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
        if self.top_view.trim().is_empty() {
            return Err(ProjectDescriptorError::RequiredField("top_view"));
        }
        Self::validate_include_search_paths(&self.include_search_paths)?;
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

    /// Take out the folders of this computer, for a copy another person opens.
    pub fn leave_this_computer(&mut self) {
        self.path = None;
        self.include_search_paths
            .retain(|folder| folder.is_relative() && !folder.starts_with(".."));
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
            top_view: self.top_view.clone(),
            include_search_paths: self.include_search_paths.clone(),
        }
    }

    /// Whether the properties in which `properties` differs from `other`
    /// are the project's now. The ones the two share are not asked for: a
    /// save to another file may have named the project after it since.
    #[must_use]
    pub fn has_what_differs(
        &self,
        properties: &ProjectProperties,
        other: &ProjectProperties,
    ) -> bool {
        (properties.name == other.name || self.name == properties.name)
            && (properties.description == other.description
                || self.description == properties.description)
            && (properties.top() == other.top()
                || (&*self.root_library, &*self.top_cell, &*self.top_view) == properties.top())
            && (properties.include_search_paths == other.include_search_paths
                || self.include_search_paths == properties.include_search_paths)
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
        if properties.top_view.trim().is_empty() {
            return Err(ProjectDescriptorError::RequiredField("top_view"));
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
            top_view,
            include_search_paths,
        } = properties;
        self.name = name;
        self.description = description;
        self.root_library = root_library;
        self.top_cell = top_cell;
        self.top_view = top_view;
        self.include_search_paths = include_search_paths;
        self.revision = next_revision;
        Ok(next_revision)
    }

    /// Read the project from `path`. A default-named project that names no
    /// file takes this one's name; reopening or moving a named project must
    /// not silently rename it or change its logical revision.
    pub fn set_path(&mut self, path: PathBuf) {
        if self.path.is_none()
            && let Some(file_name) = path.file_name().and_then(|name| name.to_str())
        {
            let _ = self.name_after_file(None, file_name);
        }
        self.path = Some(path);
    }

    /// Save the project to `path` from now on, named after it as
    /// [`Self::name_after_file`] says.
    pub fn save_at(&mut self, path: PathBuf) {
        if let Some(file_name) = path.file_name().and_then(|name| name.to_str()) {
            let saved_in = self.path.as_deref().and_then(Path::file_name);
            let saved_in = saved_in.map(|name| name.to_string_lossy().into_owned());
            if saved_in.as_deref() != Some(file_name) {
                let _ = self.name_after_file(saved_in.as_deref(), file_name);
            }
        }
        self.path = Some(path);
    }

    /// Name the project after `file_name`, the file it is being saved to, as
    /// one revision, where it has the default name still or goes by the name
    /// of `saved_in`, the file it was saved in before: two files of one name
    /// cannot be told apart. The browser knows both files only by name.
    /// Returns the name it replaced; a project given a name of its own, or a
    /// stem that is not a valid name, keeps its name and revision.
    pub fn name_after_file(&mut self, saved_in: Option<&str>, file_name: &str) -> Option<String> {
        if self.name != default_project_name()
            && !saved_in.is_some_and(|saved_in| file_goes_by(saved_in, &self.name))
        {
            return None;
        }
        let stem = Path::new(file_name).file_stem()?.to_str()?;
        if stem == self.name {
            return None;
        }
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
    /// a fresh stable identity at the selected location. It goes on from the
    /// source's revision, because the runs copied with it name the revision
    /// they were made at. The receiver is borrowed, so this operation cannot
    /// accidentally rebind or otherwise mutate the source project.
    #[must_use]
    pub fn fork_copy_at(&self, path: PathBuf) -> Self {
        let mut copy = self.fork_copy();
        copy.path = Some(path);
        copy
    }

    /// [`Self::fork_copy_at`] for a copy that no file holds yet.
    #[must_use]
    pub fn fork_copy(&self) -> Self {
        let mut copy = self.clone();
        copy.id = ProjectId::new();
        copy.path = None;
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
    #[error("project properties are identical to the current ones")]
    NoOpPropertiesChange,
    #[error("project library content revision is exhausted")]
    LibraryRevisionExhausted,
    #[error("project library mutation is invalid: {0}")]
    InvalidLibraryMutation(String),
    #[error("project descriptor serialization failed: {0}")]
    Serialization(String),
    #[error(transparent)]
    Revision(#[from] RevisionError),
}

#[cfg(test)]
mod tests;
