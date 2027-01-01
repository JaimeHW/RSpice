//! Project-owned executable source bundles.
//!
//! A source bundle retains the exact UTF-8 bytes and dependency graph used by
//! compilation. Logical paths are portable project identities rather than host
//! filesystem paths, so the same sealed closure is valid on native and WebAssembly
//! targets. The registry also provides a deterministic migration for the original
//! one-document project-wide source representation.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer, de::Error as _};
use sha2::{Digest as _, Sha256};
use unicode_normalization::UnicodeNormalization;
use uuid::Uuid;

use rspice_vocabulary::product::{ContentDigest, ObjectRevision, ProjectId};
use rspice_vocabulary::stamped::Stamped;

use rspice_design_model::cell_view::CellViewRef;

/// Persisted schema for [`ProjectSourceRegistry`].
mod bundle;
pub use bundle::SourceCopy;

pub const PROJECT_SOURCE_REGISTRY_SCHEMA_VERSION: u16 = 2;
/// Maximum exact UTF-8 payload accepted for one retained source file.
pub const MAX_PROJECT_CODE_SOURCE_BYTES: usize = 16 * 1024 * 1024;
/// Maximum exact UTF-8 payload accepted for a complete retained source closure.
pub const MAX_PROJECT_SOURCE_BUNDLE_BYTES: usize = 64 * 1024 * 1024;
/// Maximum number of files, including the root, in one retained closure.
pub const MAX_PROJECT_SOURCE_FILES: usize = 10_000;
/// Maximum authenticated dependency edges in one retained closure.
pub const MAX_PROJECT_SOURCE_DEPENDENCIES: usize = 16_384;
/// Maximum dependency depth accepted before compilation.
pub const MAX_PROJECT_SOURCE_DEPENDENCY_DEPTH: usize = 256;
/// Maximum UTF-8 length of one portable logical path.
pub const MAX_PROJECT_SOURCE_LOGICAL_PATH_BYTES: usize = 1024;
/// Maximum immutable Verilog-A qualification attempts retained per bundle.
/// Compile attempts a bundle keeps. The oldest gives way to the newest, so a
/// compile is never refused for its bookkeeping.
const RETAINED_QUALIFICATION_RECORDS: usize = 1_000;

const PROJECT_SOURCE_DOCUMENT_ID_NAMESPACE: Uuid =
    Uuid::from_u128(0x9f22_95dc_feb3_55a0_99c4_276e_7015_a08f);
const LIBRARY_SOURCE_ID_NAMESPACE: Uuid =
    Uuid::from_u128(0x4c1d_7f30_52e8_5b1f_8e0a_91b6_c3d7_2a64);
const CLOSURE_DIGEST_DOMAIN: &[u8] = b"rspice.project-source-closure/v3";

/// Stable identity of one project-owned source bundle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(transparent)]
pub struct ProjectSourceId(Uuid);

impl ProjectSourceId {
    #[must_use]
    pub fn new() -> Self {
        Self(Uuid::new_v4())
    }

    pub fn try_from_uuid(value: Uuid) -> Result<Self, ProjectSourceIdError> {
        (!value.is_nil())
            .then_some(Self(value))
            .ok_or(ProjectSourceIdError::Nil)
    }

    #[must_use]
    pub const fn as_uuid(self) -> Uuid {
        self.0
    }
}

impl Default for ProjectSourceId {
    fn default() -> Self {
        Self::new()
    }
}

impl<'de> Deserialize<'de> for ProjectSourceId {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let value = Uuid::deserialize(deserializer)?;
        Self::try_from_uuid(value).map_err(D::Error::custom)
    }
}

impl fmt::Display for ProjectSourceId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(formatter)
    }
}

impl FromStr for ProjectSourceId {
    type Err = ProjectSourceIdParseError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Ok(Self::try_from_uuid(Uuid::parse_str(value)?)?)
    }
}

/// Stable identity of one document inside a project source bundle.
///
/// Paths can change while this identity remains stable, allowing diagnostics,
/// breakpoints, editor history, and runtime events to survive a rename without
/// being rebound to a different file by display text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ProjectSourceDocumentId(Uuid);

impl ProjectSourceDocumentId {
    #[must_use]
    pub fn new() -> Self {
        Self(Uuid::new_v4())
    }

    pub fn try_from_uuid(value: Uuid) -> Result<Self, ProjectSourceDocumentIdError> {
        (!value.is_nil())
            .then_some(Self(value))
            .ok_or(ProjectSourceDocumentIdError::Nil)
    }

    #[must_use]
    pub const fn as_uuid(self) -> Uuid {
        self.0
    }

    fn migrated(bundle_id: ProjectSourceId, logical_path: &str) -> Self {
        let mut material = Vec::new();
        append_frame(&mut material, bundle_id.as_uuid().as_bytes());
        append_frame(&mut material, path_key(logical_path).as_bytes());
        Self(Uuid::new_v5(
            &PROJECT_SOURCE_DOCUMENT_ID_NAMESPACE,
            &material,
        ))
    }

    const fn is_missing(self) -> bool {
        self.0.is_nil()
    }
}

impl Default for ProjectSourceDocumentId {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Display for ProjectSourceDocumentId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(formatter)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ProjectSourceDocumentIdError {
    #[error("project source document identity must not be the nil UUID")]
    Nil,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ProjectSourceIdError {
    #[error("project source identity must not be the nil UUID")]
    Nil,
}

#[derive(Debug, thiserror::Error)]
pub enum ProjectSourceIdParseError {
    #[error(transparent)]
    Parse(#[from] uuid::Error),
    #[error(transparent)]
    Invalid(#[from] ProjectSourceIdError),
}

/// Root languages accepted by [`crate::library::ViewType::of_hdl_root`].
const ACCEPTED_ROOT_EXTENSION_TEXT: &str = "'.va', '.vams', '.v' or '.sv'";

/// Product owner of a source bundle. The project-wide owner preserves the
/// singleton editor contract; cell-view owners make hierarchy-bound behavioral
/// sources first-class project artifacts.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
pub enum ProjectSourceOwner {
    ProjectWide,
    CellView { reference: CellViewRef },
}

/// Locale-independent, Unicode-aware identity for one Library/Cell/View owner.
///
/// Display spelling remains untouched everywhere else. This key exists only
/// for identity comparisons, so canonically equivalent spellings and case
/// variants cannot create owners that are visually indistinguishable but
/// operationally different.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CanonicalCellViewOwnerKey {
    library: String,
    cell: String,
    view: String,
}

impl fmt::Display for CanonicalCellViewOwnerKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}/{}/{}", self.library, self.cell, self.view)
    }
}

/// Build the sole canonical identity used for Library/Cell/View ownership.
///
/// Uppercasing before lowercasing provides locale-independent expansion for
/// characters such as German sharp-s. NFC on both sides also makes composed
/// and decomposed accented names identical without changing stored spelling.
pub fn canonical_cell_view_owner_key(
    library: &str,
    cell: &str,
    view: &str,
) -> CanonicalCellViewOwnerKey {
    CanonicalCellViewOwnerKey {
        library: canonical_owner_segment(library),
        cell: canonical_owner_segment(cell),
        view: canonical_owner_segment(view),
    }
}

fn canonical_owner_segment(value: &str) -> String {
    value
        .nfc()
        .flat_map(char::to_uppercase)
        .flat_map(char::to_lowercase)
        .collect::<String>()
        .nfc()
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum CanonicalProjectSourceOwnerKey {
    ProjectWide,
    CellView(CanonicalCellViewOwnerKey),
}

impl fmt::Display for CanonicalProjectSourceOwnerKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ProjectWide => formatter.write_str("project-wide"),
            Self::CellView(reference) => write!(formatter, "cell-view:{reference}"),
        }
    }
}

impl ProjectSourceOwner {
    #[must_use]
    pub fn cell_view(reference: CellViewRef) -> Self {
        Self::CellView { reference }
    }

    fn canonical_key(&self) -> CanonicalProjectSourceOwnerKey {
        match self {
            Self::ProjectWide => CanonicalProjectSourceOwnerKey::ProjectWide,
            Self::CellView { reference } => CanonicalProjectSourceOwnerKey::CellView(
                canonical_cell_view_owner_key(&reference.library, &reference.cell, &reference.view),
            ),
        }
    }

    fn validate(&self) -> Result<(), ProjectSourceError> {
        match self {
            Self::ProjectWide => Ok(()),
            Self::CellView { reference } => reference.validate_name_segments().map_err(|error| {
                ProjectSourceError::InvalidCellViewOwner {
                    reference: reference.display_path(),
                    message: error.to_string(),
                }
            }),
        }
    }
}

/// Identity of validation evidence for exact source bytes. For a document the
/// digest covers that document; for a bundle it covers the complete framed
/// closure returned by [`ProjectSourceBundle::closure_digest`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectSourceValidationIdentity {
    revision: ObjectRevision,
    content_digest: ContentDigest,
}

impl ProjectSourceValidationIdentity {
    #[must_use]
    pub const fn revision(self) -> ObjectRevision {
        self.revision
    }

    #[must_use]
    pub const fn content_digest(self) -> ContentDigest {
        self.content_digest
    }

    #[must_use]
    pub const fn closure_digest(self) -> ContentDigest {
        self.content_digest
    }
}

/// One exact UTF-8 root source retained by a bundle.
///
/// `file_name` is retained as the compatibility accessor name, but its value is
/// a normalized project-relative logical path and may contain `/` separators.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectSourceDocument {
    id: ProjectSourceDocumentId,
    file_name: String,
    content: String,
    revision: ObjectRevision,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    validated_identity: Option<ProjectSourceValidationIdentity>,
}

impl ProjectSourceDocument {
    pub fn try_new(
        file_name: impl Into<String>,
        content: impl Into<String>,
    ) -> Result<Self, ProjectSourceError> {
        Self::try_new_with_id(ProjectSourceDocumentId::new(), file_name, content)
    }

    fn try_new_with_id(
        id: ProjectSourceDocumentId,
        file_name: impl Into<String>,
        content: impl Into<String>,
    ) -> Result<Self, ProjectSourceError> {
        let document = Self {
            id,
            file_name: file_name.into(),
            content: content.into(),
            revision: ObjectRevision::INITIAL,
            validated_identity: None,
        };
        document.validate()?;
        Ok(document)
    }

    #[must_use]
    pub const fn id(&self) -> ProjectSourceDocumentId {
        self.id
    }

    #[must_use]
    pub fn file_name(&self) -> &str {
        &self.file_name
    }

    #[must_use]
    pub fn logical_path(&self) -> &str {
        &self.file_name
    }

    #[must_use]
    pub fn content(&self) -> &str {
        &self.content
    }

    #[must_use]
    pub fn exact_bytes(&self) -> &[u8] {
        self.content.as_bytes()
    }

    #[must_use]
    pub const fn revision(&self) -> ObjectRevision {
        self.revision
    }

    /// SHA-256 over the exact UTF-8 content bytes. No newline normalization,
    /// Unicode normalization, trimming, or transcoding is performed.
    #[must_use]
    pub fn content_digest(&self) -> ContentDigest {
        ContentDigest::from_bytes(Sha256::digest(self.content.as_bytes()).into())
    }

    #[must_use]
    pub const fn validated_identity(&self) -> Option<ProjectSourceValidationIdentity> {
        self.validated_identity
    }

    #[must_use]
    pub fn validation_is_current(&self) -> bool {
        self.validated_identity.is_some_and(|identity| {
            identity.revision == self.revision && identity.content_digest == self.content_digest()
        })
    }

    fn replace_content(&mut self, content: String) -> Result<bool, ProjectSourceError> {
        if self.content == content {
            return Ok(false);
        }
        validate_source_content(&self.file_name, &content)?;
        self.revision = next_revision(self.revision, &self.file_name)?;
        self.content = content;
        self.validated_identity = None;
        Ok(true)
    }

    fn replace_imported(
        &mut self,
        file_name: String,
        content: String,
    ) -> Result<bool, ProjectSourceError> {
        if self.file_name == file_name && self.content == content {
            return Ok(false);
        }
        let replacement = Self {
            id: self.id,
            file_name,
            content,
            revision: next_revision(self.revision, &self.file_name)?,
            validated_identity: None,
        };
        replacement.validate()?;
        *self = replacement;
        Ok(true)
    }

    fn mark_validated(&mut self) -> ProjectSourceValidationIdentity {
        let identity = ProjectSourceValidationIdentity {
            revision: self.revision,
            content_digest: self.content_digest(),
        };
        self.validated_identity = Some(identity);
        identity
    }

    fn invalidate_validation(&mut self) {
        self.validated_identity = None;
    }

    fn validate(&self) -> Result<(), ProjectSourceError> {
        if self.id.is_missing() {
            return Err(ProjectSourceError::MissingDocumentIdentity {
                logical_path: self.file_name.clone(),
            });
        }
        validate_project_source_file_name(&self.file_name)?;
        validate_source_content(&self.file_name, &self.content)?;
        if self.validated_identity.is_some() && !self.validation_is_current() {
            return Err(ProjectSourceError::StaleValidationIdentity {
                file_name: self.file_name.clone(),
            });
        }
        Ok(())
    }
}

/// One non-root file retained in a bundle's exact source closure.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectSourceFile {
    id: ProjectSourceDocumentId,
    logical_path: String,
    content: String,
    #[serde(default)]
    revision: ObjectRevision,
}

impl ProjectSourceFile {
    pub fn try_new(
        logical_path: impl Into<String>,
        content: impl Into<String>,
    ) -> Result<Self, ProjectSourceError> {
        Self::try_new_with_id(ProjectSourceDocumentId::new(), logical_path, content)
    }

    fn try_new_with_id(
        id: ProjectSourceDocumentId,
        logical_path: impl Into<String>,
        content: impl Into<String>,
    ) -> Result<Self, ProjectSourceError> {
        let file = Self {
            id,
            logical_path: logical_path.into(),
            content: content.into(),
            revision: ObjectRevision::INITIAL,
        };
        file.validate()?;
        Ok(file)
    }

    #[must_use]
    pub const fn id(&self) -> ProjectSourceDocumentId {
        self.id
    }

    #[must_use]
    pub fn logical_path(&self) -> &str {
        &self.logical_path
    }

    #[must_use]
    pub fn content(&self) -> &str {
        &self.content
    }

    #[must_use]
    pub const fn revision(&self) -> ObjectRevision {
        self.revision
    }

    #[must_use]
    pub fn exact_bytes(&self) -> &[u8] {
        self.content.as_bytes()
    }

    fn validate(&self) -> Result<(), ProjectSourceError> {
        if self.id.is_missing() {
            return Err(ProjectSourceError::MissingDocumentIdentity {
                logical_path: self.logical_path.clone(),
            });
        }
        validate_logical_path(&self.logical_path)?;
        validate_source_content(&self.logical_path, &self.content)
    }
}

/// One authenticated importer-to-imported edge in a source closure.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectSourceDependency {
    importer: String,
    imported: String,
}

impl ProjectSourceDependency {
    pub fn try_new(
        importer: impl Into<String>,
        imported: impl Into<String>,
    ) -> Result<Self, ProjectSourceError> {
        let dependency = Self {
            importer: importer.into(),
            imported: imported.into(),
        };
        validate_logical_path(&dependency.importer)?;
        validate_logical_path(&dependency.imported)?;
        Ok(dependency)
    }

    #[must_use]
    pub fn importer(&self) -> &str {
        &self.importer
    }

    #[must_use]
    pub fn imported(&self) -> &str {
        &self.imported
    }

    fn canonical_key(&self) -> (String, String) {
        (path_key(&self.importer), path_key(&self.imported))
    }
}

/// What is known of the text one file of a source kept in files holds on
/// disk.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ProjectSourceDiskText {
    /// The digest of the text last read from the file or written to it: the
    /// text an unsaved edit of it started from. `None` for a file that has
    /// not been compared with the disk, or is not there yet.
    pub known: Option<ContentDigest>,
    /// The digest of another text the file was found to hold since, under
    /// an unsaved edit: Save writes over it only once the reader has seen it
    /// and chosen to.
    pub changed: Option<ContentDigest>,
}

impl ProjectSourceDiskText {
    /// A file known to hold the text whose digest is `digest`.
    #[must_use]
    pub const fn holding(digest: ContentDigest) -> Self {
        Self {
            known: Some(digest),
            changed: None,
        }
    }

    /// What is known of the file under the unsaved text `held`, now that the
    /// file holds `now`: `None` when there is no file, which Save writes.
    #[must_use]
    pub fn found(self, held: ContentDigest, now: Option<ContentDigest>) -> Self {
        match now {
            Some(now) if now == held => Self::holding(now),
            Some(now) if self.known != Some(now) => Self {
                known: self.known,
                changed: Some(now),
            },
            _ => Self {
                known: self.known,
                changed: None,
            },
        }
    }
}

/// How a project keeps what is known of its source files' texts on disk:
/// the digest of each text last read or written, by the file's logical path.
/// What was found on disk since is this session's, and is never kept.
mod disk_digests {
    use super::{BTreeMap, ContentDigest, ProjectSourceDiskText};
    use serde::{Deserialize as _, Deserializer, Serializer};

    pub(super) fn is_empty(disk: &BTreeMap<String, ProjectSourceDiskText>) -> bool {
        disk.values().all(|text| text.known.is_none())
    }

    pub(super) fn serialize<S: Serializer>(
        disk: &BTreeMap<String, ProjectSourceDiskText>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        serializer.collect_map(
            disk.iter()
                .filter_map(|(path, text)| Some((path, text.known?))),
        )
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<BTreeMap<String, ProjectSourceDiskText>, D::Error> {
        Ok(
            BTreeMap::<String, ContentDigest>::deserialize(deserializer)?
                .into_iter()
                .map(|(path, digest)| (path, ProjectSourceDiskText::holding(digest)))
                .collect(),
        )
    }
}

/// The name an `` `include `` written in `importer` gives `imported`: its
/// path from the importer's folder.
fn include_name(importer: &str, imported: &str) -> String {
    let from: Vec<&str> = importer.split('/').collect();
    let from = &from[..from.len().saturating_sub(1)];
    let to: Vec<&str> = imported.split('/').collect();
    let shared = from
        .iter()
        .zip(&to)
        .take_while(|(one, two)| one.eq_ignore_ascii_case(two))
        .count()
        .min(to.len().saturating_sub(1));
    let mut parts = vec![".."; from.len() - shared];
    parts.extend(&to[shared..]);
    parts.join("/")
}

/// What [`ProjectSourceBundle::authored_content`] holds for the text of a
/// file that is what its disk holds.
const ON_DISK: &str = "\0on disk";

/// The digest a source file's text is compared to the disk by.
#[must_use]
pub fn source_text_digest(text: &str) -> ContentDigest {
    ContentDigest::from_bytes(Sha256::digest(text.as_bytes()).into())
}

/// The logical path of the file at the whole path `path` in a source kept
/// in files: the path itself, `/`-separated, its drive letter or server
/// as the first folder, `.` and `..` resolved. `None` for a path that is
/// not whole.
///
/// Every file of such a source is named this way, so an include resolves
/// between them as it resolves between the files on disk, wherever each is.
#[must_use]
pub fn disk_logical_path(path: &str) -> Option<String> {
    let path = path.replace('\\', "/");
    let path = path.strip_prefix("//?/").unwrap_or(&path);
    let bytes = path.as_bytes();
    let (first, rest) = if bytes.len() >= 2 && bytes[1] == b':' && bytes[0].is_ascii_alphabetic() {
        (Some(path[..1].to_ascii_uppercase()), &path[2..])
    } else if let Some(rest) = path.strip_prefix('/') {
        (None, rest)
    } else {
        return None;
    };
    // A drive letter is the floor `..` never climbs past.
    let floor = usize::from(first.is_some());
    let mut components: Vec<String> = first.into_iter().collect();
    for component in rest.split('/') {
        match component {
            "" | "." => {}
            ".." => {
                if components.len() > floor {
                    components.pop();
                }
            }
            component => components.push(component.to_owned()),
        }
    }
    (!components.is_empty()).then(|| components.join("/"))
}

/// The file on disk that `logical`, a logical path of a source kept in
/// files, names: [`disk_logical_path`] read back.
fn logical_disk_path(logical: &str) -> std::path::PathBuf {
    if !cfg!(windows) {
        return format!("/{logical}").into();
    }
    let path = logical.replace('/', "\\");
    match path.as_bytes() {
        [drive, b'\\', ..] if drive.is_ascii_alphabetic() => {
            format!("{}:{}", &path[..1], &path[1..]).into()
        }
        _ => format!("\\\\{path}").into(),
    }
}

/// The logical folder a build profile's include folder `folder` names for a
/// source whose main file's logical folder is `root_folder`, as
/// [`disk_logical_path`] names a whole path: a relative folder is taken
/// from the main file's folder when the source is kept in files. A source
/// kept in the project has no folder above its own files, so a relative
/// folder that climbs out of them names none.
#[must_use]
pub fn logical_include_folder(root_folder: Option<&str>, folder: &str) -> Option<String> {
    if let Some(whole) = disk_logical_path(folder) {
        return Some(whole);
    }
    match root_folder {
        Some(root) => disk_logical_path(&format!("/{root}/{folder}")),
        None => disk_logical_path(&format!("/{folder}")).filter(|_| {
            !folder
                .replace('\\', "/")
                .split('/')
                .any(|part| part == "..")
        }),
    }
}

/// A complete, portable, exact source closure owned by one product surface.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectSourceBundle {
    id: ProjectSourceId,
    owner: ProjectSourceOwner,
    /// Further Verilog-A cell views that each select a module of this source,
    /// one module per view, beside the owner's. Sharing changes no source
    /// byte, so it is outside the closure digest.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    shared_with: Vec<CellViewRef>,
    root: ProjectSourceDocument,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    files: Vec<ProjectSourceFile>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    dependencies: Vec<ProjectSourceDependency>,
    /// The logical path of the file holding the source's build profile. It
    /// is persisted project configuration, never inferred from a filename at
    /// compile time, and always names a file of the bundle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    build_profile: Option<String>,
    /// The main file on disk, for a source kept in files: by its path from
    /// the project's folder, `/`-separated, when it is under that folder,
    /// else by its whole path. The files are the source; the text the
    /// bundle holds is what was read from them, with any edit not yet
    /// saved. `None` for a source the project keeps as text, as the
    /// browser's are.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    file: Option<std::path::PathBuf>,
    /// What each file of a source kept in files holds on disk, as far as it
    /// is known, by the file's logical path. A held text that is not what
    /// the file is known to hold is an unsaved edit, whichever session made
    /// it, so this is kept with the text.
    #[serde(
        default,
        skip_serializing_if = "disk_digests::is_empty",
        with = "disk_digests"
    )]
    disk: BTreeMap<String, ProjectSourceDiskText>,
    revision: ObjectRevision,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    validated_identity: Option<ProjectSourceValidationIdentity>,
    /// Immutable build/qualification ledger. This evidence intentionally does
    /// not participate in source revision or closure identity.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    qualifications: Vec<ProjectSourceQualificationRecord>,
    /// The identity this source has in the file of its library, where the
    /// project knows it by another because a source of its own has that one.
    #[serde(skip)]
    library_id: Option<ProjectSourceId>,
}

/// What the compiles made in one project say of a source: its compile
/// history and the text a compile last passed. A project keeps it for the
/// sources of a library read from a folder of its own, whose files hold the
/// sources alone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectSourceCompiles {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    root_validated: Option<ProjectSourceValidationIdentity>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    validated: Option<ProjectSourceValidationIdentity>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    qualifications: Vec<ProjectSourceQualificationRecord>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ProjectSourceQualificationDisposition {
    Passed,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectSourceQualificationTarget {
    pub name: String,
    pub readiness: String,
    pub maturity: String,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectSourceQualificationCheck {
    pub name: String,
    pub disposition: String,
    pub findings: usize,
    pub detail: String,
}

/// How serious one finding of a compile is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ProjectSourceFindingSeverity {
    Hint,
    Information,
    Warning,
    Error,
}

/// One finding of a compile, kept with the compile in the history: what the
/// compiler said and where, so a reopened project still lists it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectSourceQualificationFinding {
    pub severity: ProjectSourceFindingSeverity,
    /// Who raised it, and its code, as the compiler names them.
    pub producer: String,
    pub code: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub detail: String,
    /// The file of the source it is in, by its path in the bundle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    /// One-based.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<usize>,
    /// One-based.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub column: Option<usize>,
}

/// How long each stage of a compile took: reading the text, checking it,
/// and building what runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectSourceCompileStages {
    pub read_ms: u64,
    pub check_ms: u64,
    pub build_ms: u64,
}

/// What asked for a compile.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ProjectSourceCompileTrigger {
    /// The author pressed Compile, or a command compiled the module for them.
    #[default]
    Compile,
    /// A run compiled the module it was about to simulate.
    Run,
}

/// Qualification evidence submitted for the current source identity.
/// The bundle assigns its history sequence only after identity checks pass.
#[derive(Debug)]
pub struct ProjectSourceQualificationAttempt {
    pub attempt_id: Uuid,
    pub recorded_at_unix_ms: u64,
    pub source_revision: u64,
    pub source_closure_digest: ContentDigest,
    pub profile_digest: ContentDigest,
    pub package_name: String,
    pub package_version: String,
    pub selected_module: String,
    pub compiler_version: String,
    pub disposition: ProjectSourceQualificationDisposition,
    pub report_digest: ContentDigest,
    pub targets: Vec<ProjectSourceQualificationTarget>,
    pub checks: Vec<ProjectSourceQualificationCheck>,
    pub error_count: usize,
    pub warning_count: usize,
    /// How long the compile took, where it was timed.
    pub duration_ms: Option<u64>,
    /// How long each of its stages took, where the compiler timed them.
    pub stages: Option<ProjectSourceCompileStages>,
    pub findings: Vec<ProjectSourceQualificationFinding>,
    pub trigger: ProjectSourceCompileTrigger,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectSourceQualificationRecord {
    sequence: u64,
    pub attempt_id: Uuid,
    pub recorded_at_unix_ms: u64,
    pub source_revision: u64,
    pub source_closure_digest: ContentDigest,
    pub profile_digest: ContentDigest,
    pub package_name: String,
    pub package_version: String,
    pub selected_module: String,
    pub compiler_version: String,
    pub disposition: ProjectSourceQualificationDisposition,
    pub report_digest: ContentDigest,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub targets: Vec<ProjectSourceQualificationTarget>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub checks: Vec<ProjectSourceQualificationCheck>,
    #[serde(default)]
    pub error_count: usize,
    #[serde(default)]
    pub warning_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stages: Option<ProjectSourceCompileStages>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub findings: Vec<ProjectSourceQualificationFinding>,
    #[serde(default, skip_serializing_if = "is_compile_trigger")]
    pub trigger: ProjectSourceCompileTrigger,
}

fn is_compile_trigger(trigger: &ProjectSourceCompileTrigger) -> bool {
    *trigger == ProjectSourceCompileTrigger::Compile
}

impl ProjectSourceQualificationRecord {
    #[must_use]
    pub const fn sequence(&self) -> u64 {
        self.sequence
    }

    /// Whether this compile was of `module`: the module it elaborated, or
    /// any module where the view leaves the choice to the compiler.
    #[must_use]
    pub fn is_of_module(&self, module: Option<&str>) -> bool {
        module.is_none_or(|module| self.selected_module == module)
    }

    fn validate(&self) -> Result<(), ProjectSourceError> {
        if self.sequence == 0
            || self.attempt_id.is_nil()
            || self.recorded_at_unix_ms == 0
            || self.source_revision == 0
            || self.package_name.trim().is_empty()
            || self.package_version.trim().is_empty()
            || self.selected_module.trim().is_empty()
            || self.compiler_version.trim().is_empty()
        {
            return Err(ProjectSourceError::InvalidQualificationRecord);
        }
        for value in [
            &self.package_name,
            &self.package_version,
            &self.selected_module,
            &self.compiler_version,
        ] {
            if value.len() > MAX_PROJECT_SOURCE_LOGICAL_PATH_BYTES
                || value.chars().any(char::is_control)
            {
                return Err(ProjectSourceError::InvalidQualificationRecord);
            }
        }
        if self.targets.iter().any(|target| {
            target.name.trim().is_empty()
                || target.readiness.trim().is_empty()
                || target.maturity.trim().is_empty()
                || target.name.len() > MAX_PROJECT_SOURCE_LOGICAL_PATH_BYTES
                || target.readiness.len() > MAX_PROJECT_SOURCE_LOGICAL_PATH_BYTES
                || target.maturity.len() > MAX_PROJECT_SOURCE_LOGICAL_PATH_BYTES
                || target.detail.len() > MAX_PROJECT_CODE_SOURCE_BYTES
        }) || self.checks.iter().any(|check| {
            check.name.trim().is_empty()
                || check.disposition.trim().is_empty()
                || check.name.len() > MAX_PROJECT_SOURCE_LOGICAL_PATH_BYTES
                || check.disposition.len() > MAX_PROJECT_SOURCE_LOGICAL_PATH_BYTES
                || check.detail.len() > MAX_PROJECT_CODE_SOURCE_BYTES
        }) || self.findings.iter().any(|finding| {
            finding.code.trim().is_empty()
                || finding.producer.len() > MAX_PROJECT_SOURCE_LOGICAL_PATH_BYTES
                || finding.code.len() > MAX_PROJECT_SOURCE_LOGICAL_PATH_BYTES
                || finding.message.len() > MAX_PROJECT_CODE_SOURCE_BYTES
                || finding.detail.len() > MAX_PROJECT_CODE_SOURCE_BYTES
                || finding
                    .file
                    .as_ref()
                    .is_some_and(|file| file.len() > MAX_PROJECT_SOURCE_LOGICAL_PATH_BYTES)
        }) {
            return Err(ProjectSourceError::InvalidQualificationRecord);
        }
        Ok(())
    }
}

/// A bundle's source graph: its files, edges and build profile, without its
/// owner, revision or evidence. An undo step holds one to put the graph back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectSourceGraph {
    root: ProjectSourceDocument,
    files: Vec<ProjectSourceFile>,
    dependencies: Vec<ProjectSourceDependency>,
    build_profile: Option<String>,
}

/// Typed registry for every project-owned source closure.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ProjectSourceRegistry {
    bundles: Stamped<Vec<ProjectSourceBundle>>,
}

impl ProjectSourceRegistry {
    /// The stamp of the content as it stands: equal stamps, equal sources.
    /// Clones share the stamp until either registry changes, even across
    /// edits to the same revision.
    pub fn stamp(&self) -> u64 {
        self.bundles.stamp()
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn try_from_documents(
        documents: impl IntoIterator<Item = ProjectSourceDocument>,
    ) -> Result<Self, ProjectSourceError> {
        let mut registry = Self::default();
        for document in documents {
            registry.insert(document)?;
        }
        registry.validate()?;
        Ok(registry)
    }

    pub fn try_from_bundles(
        bundles: impl IntoIterator<Item = ProjectSourceBundle>,
    ) -> Result<Self, ProjectSourceError> {
        let mut registry = Self {
            bundles: Stamped::new(bundles.into_iter().collect()),
        };
        registry.canonicalize();
        registry.validate()?;
        Ok(registry)
    }

    /// Insert the project-wide source, holding `document`'s file.
    pub fn insert(&mut self, document: ProjectSourceDocument) -> Result<(), ProjectSourceError> {
        if self.get().is_some() {
            return Err(ProjectSourceError::DuplicateLanguage);
        }
        self.insert_bundle(ProjectSourceBundle::try_new(
            ProjectSourceOwner::ProjectWide,
            document.file_name(),
            document.content(),
            [],
            [],
        )?)
    }

    pub fn insert_bundle(
        &mut self,
        mut bundle: ProjectSourceBundle,
    ) -> Result<(), ProjectSourceError> {
        bundle.canonicalize();
        bundle.validate()?;
        if self.bundles.iter().any(|current| current.id == bundle.id) {
            return Err(ProjectSourceError::DuplicateIdentity { id: bundle.id });
        }
        if let Some(owner_key) = bundle
            .served_keys()
            .find(|key| self.bundles.iter().any(|current| current.serves(key)))
        {
            if bundle.owner == ProjectSourceOwner::ProjectWide {
                return Err(ProjectSourceError::DuplicateLanguage);
            }
            return Err(ProjectSourceError::DuplicateOwner {
                owner: owner_key.to_string(),
            });
        }
        let id = bundle.id;
        self.bundles.push(bundle);
        self.canonicalize();
        self.join_shared_files(id)
    }

    /// Change the bundle `id` by `change`. A file of it kept on disk is one
    /// text whichever source includes it, so every other source that holds
    /// the file holds the changed text with it.
    fn change_bundle<T>(
        &mut self,
        id: ProjectSourceId,
        change: impl FnOnce(&mut ProjectSourceBundle) -> Result<T, ProjectSourceError>,
    ) -> Result<T, ProjectSourceError> {
        let bundle = self
            .bundles
            .iter_mut()
            .find(|bundle| bundle.id == id)
            .ok_or(ProjectSourceError::MissingIdentity { id })?;
        let changed = change(bundle)?;
        self.share_files(id, true)?;
        Ok(changed)
    }

    /// Give every other source that holds a file of the bundle `id` kept on
    /// disk the text just read of it. One that holds an unsaved edit of its
    /// own keeps it.
    pub fn share_read_files(&mut self, id: ProjectSourceId) -> Result<(), ProjectSourceError> {
        self.share_files(id, false)
    }

    /// Give every other source that holds a file of the bundle `id` kept on
    /// disk the text held there, and what is known of the file: over an
    /// unsaved edit too when `over_edits`, as a later edit of the one text.
    fn share_files(
        &mut self,
        id: ProjectSourceId,
        over_edits: bool,
    ) -> Result<(), ProjectSourceError> {
        let Some(bundle) = self.get_bundle(id) else {
            return Ok(());
        };
        let differs = |other: &ProjectSourceBundle, path: &str, text: &str| {
            other.id != id
                && other.disk_path(path).is_some()
                && other.file_content(path).is_some_and(|held| {
                    held != text || other.disk_text(path) != bundle.disk_text(path)
                })
        };
        let shared = bundle
            .disk_files()
            .filter(|(path, text)| self.bundles.iter().any(|other| differs(other, path, text)))
            .map(|(path, text)| (path.to_owned(), text.to_owned(), bundle.disk_text(path)))
            .collect::<Vec<_>>();
        for (path, text, disk) in shared {
            for other in self.bundles.iter_mut().filter(|other| {
                other.id != id
                    && other.disk_path(&path).is_some()
                    && other.contains_file(&path)
                    && (over_edits || !other.has_unsaved_disk_file(&path))
            }) {
                other.take_disk_text(&path, &text, disk)?;
            }
        }
        Ok(())
    }

    /// Give the bundle `id`, new here, the unsaved text of each file another
    /// source holds already, and the others the unsaved text it brings.
    fn join_shared_files(&mut self, id: ProjectSourceId) -> Result<(), ProjectSourceError> {
        let Some(bundle) = self.get_bundle(id).filter(|bundle| bundle.file().is_some()) else {
            return Ok(());
        };
        let edited = bundle
            .disk_files()
            .filter_map(|(path, _)| {
                let other = self
                    .bundles
                    .iter()
                    .find(|other| other.id != id && other.has_unsaved_disk_file(path))?;
                let text = other.file_content(path)?;
                Some((path.to_owned(), text.to_owned(), other.disk_text(path)))
            })
            .collect::<Vec<_>>();
        let brings_edits = !bundle.unsaved_disk_files().is_empty();
        if let Some(bundle) = self.bundles.iter_mut().find(|bundle| bundle.id == id) {
            for (path, text, disk) in edited {
                bundle.take_disk_text(&path, &text, disk)?;
            }
        }
        if brings_edits {
            self.share_files(id, true)?;
        }
        Ok(())
    }

    #[must_use]
    pub fn get(&self) -> Option<&ProjectSourceDocument> {
        self.project_wide_bundle().map(ProjectSourceBundle::root)
    }

    #[must_use]
    pub fn get_bundle(&self, id: ProjectSourceId) -> Option<&ProjectSourceBundle> {
        self.bundles.iter().find(|bundle| bundle.id == id)
    }

    /// Put `graph` back in the bundle `id`, as a new revision, while it still
    /// stands at `expected_current`.
    pub fn restore_bundle_graph(
        &mut self,
        id: ProjectSourceId,
        expected_current: ObjectRevision,
        graph: ProjectSourceGraph,
    ) -> Result<bool, ProjectSourceError> {
        self.change_bundle(id, |bundle| {
            bundle.restore_source_graph(expected_current, graph)
        })
    }

    /// Have the bundle `id` hold the texts of `other` under its names and in
    /// its files, as a new revision.
    pub fn read_bundle_as(
        &mut self,
        id: ProjectSourceId,
        other: &ProjectSourceBundle,
    ) -> Result<(), ProjectSourceError> {
        self.change_bundle(id, |bundle| bundle.read_as(other))
    }

    /// Hold no text of the files that `left_out` names for a bundle; see
    /// [`ProjectSourceBundle::leave_out_texts`].
    pub fn leave_out_texts(&mut self, left_out: impl Fn(ProjectSourceId) -> Vec<String>) {
        for bundle in self.bundles.iter_mut() {
            let paths = left_out(bundle.id);
            if !paths.is_empty() {
                bundle.leave_out_texts(&paths);
            }
        }
    }

    /// The bundle that serves `owner`: the one it owns, or for a cell view,
    /// the one shared with it.
    #[must_use]
    pub fn bundle_for_owner(&self, owner: &ProjectSourceOwner) -> Option<&ProjectSourceBundle> {
        let owner_key = owner.canonical_key();
        self.bundles.iter().find(|bundle| bundle.serves(&owner_key))
    }

    pub fn iter(&self) -> impl Iterator<Item = &ProjectSourceDocument> {
        self.get().into_iter()
    }

    pub fn iter_bundles(&self) -> impl Iterator<Item = &ProjectSourceBundle> {
        self.bundles.iter()
    }

    /// Put in the bundle `id`, a source kept in files, what was read of its
    /// files from disk. See [`ProjectSourceBundle::replace_from_disk`].
    pub fn replace_bundle_from_disk(
        &mut self,
        id: ProjectSourceId,
        root: (String, String),
        files: Vec<(String, String)>,
        edges: Vec<(String, String)>,
        disk: BTreeMap<String, ProjectSourceDiskText>,
    ) -> Result<bool, ProjectSourceError> {
        self.bundles
            .iter_mut()
            .find(|bundle| bundle.id == id)
            .ok_or(ProjectSourceError::MissingIdentity { id })?
            .replace_from_disk(root, files, edges, disk)
    }

    /// Keep the bundle `id` in the file at `path`, or as text in the
    /// project; see [`ProjectSourceBundle::set_file`].
    pub fn set_bundle_file(
        &mut self,
        id: ProjectSourceId,
        path: Option<&std::path::Path>,
        project_folder: Option<&std::path::Path>,
    ) {
        if let Some(bundle) = self.bundles.iter_mut().find(|bundle| bundle.id == id) {
            bundle.set_file(path, project_folder);
        }
    }

    /// Record that the file at `logical_path` of the bundle `id` holds the
    /// text of `digest` on disk, as a save that wrote it does.
    pub fn record_disk_text(
        &mut self,
        id: ProjectSourceId,
        logical_path: &str,
        digest: ContentDigest,
    ) {
        if let Some(bundle) = self.bundles.iter_mut().find(|bundle| bundle.id == id) {
            bundle.record_disk_text(logical_path, digest);
        }
    }

    /// Note, in each source that holds the file at `logical_path` with an
    /// edit not saved yet, that the file holds the text of `now` on disk, or
    /// that there is no file. Returns whether that is another text than the
    /// edit was made of: a change made outside, which Save does not write
    /// over.
    pub fn note_disk_text(&mut self, logical_path: &str, now: Option<ContentDigest>) -> bool {
        let edited = |bundle: &ProjectSourceBundle| bundle.has_unsaved_disk_file(logical_path);
        // One file, so what one of its holders was made of all of them were.
        let seen = now.is_some()
            && self
                .bundles
                .iter()
                .any(|bundle| edited(bundle) && bundle.disk_text(logical_path).known == now);
        let mut changed = false;
        for bundle in self.bundles.iter_mut().filter(|bundle| edited(bundle)) {
            let disk = match (seen, now) {
                (true, Some(now)) => ProjectSourceDiskText::holding(now),
                _ => {
                    let held = bundle.file_content(logical_path).map(source_text_digest);
                    let known = bundle.disk_text(logical_path);
                    held.map_or(known, |held| known.found(held, now))
                }
            };
            changed |= disk.changed.is_some();
            bundle.set_disk_text(logical_path, disk);
        }
        changed
    }

    /// Keep the unsaved text of the file at `logical_path`, in each source
    /// that holds it, over the change found on disk: Save writes it over the
    /// version of the file last noted, and over no later one.
    pub fn keep_text_over_disk(&mut self, logical_path: &str) {
        for bundle in self.bundles.iter_mut() {
            if let Some(changed) = bundle.disk_text(logical_path).changed {
                bundle.record_disk_text(logical_path, changed);
            }
        }
    }

    /// Give up the unsaved edit of the file at `logical_path`, in each
    /// source that holds it, so the next read takes what the disk holds.
    pub fn give_up_edit(&mut self, logical_path: &str) {
        for bundle in self
            .bundles
            .iter_mut()
            .filter(|bundle| bundle.has_unsaved_disk_file(logical_path))
        {
            if let Some(held) = bundle.file_content(logical_path).map(source_text_digest) {
                bundle.record_disk_text(logical_path, held);
            }
        }
    }

    /// Name the files of the bundle `id` from where its main file is now;
    /// see [`ProjectSourceBundle::follow_moved_project`].
    pub fn follow_moved_project(&mut self, id: ProjectSourceId, root: &std::path::Path) {
        if let Some(bundle) = self.bundles.iter_mut().find(|bundle| bundle.id == id) {
            bundle.follow_moved_project(root);
        }
    }

    /// Make every held text an edit over what the disk holds, whatever it
    /// was when the text was kept; see
    /// [`ProjectSourceBundle::hold_texts_over_disk`].
    pub fn hold_texts_over_disk(&mut self) {
        for bundle in self.bundles.iter_mut() {
            bundle.hold_texts_over_disk();
        }
    }

    /// Keep every source a cell view of `library` uses as text; see
    /// [`ProjectSourceBundle::keep_as_text`]. A library kept in a folder of
    /// its own holds its sources in its own files, which every project that
    /// uses it reads, so none of them is in a file beside one project.
    pub fn keep_library_as_text(&mut self, library: &str) -> Result<(), ProjectSourceError> {
        let library = canonical_owner_segment(library);
        let mut candidate = self.clone();
        for bundle in candidate.bundles.iter_mut() {
            if bundle.file().is_some()
                && bundle
                    .cell_views()
                    .any(|view| canonical_owner_segment(&view.library) == library)
            {
                bundle.keep_as_text()?;
            }
        }
        *self = candidate;
        Ok(())
    }

    /// Keep every source as text, for a project another person opens: the
    /// files stay on this computer.
    pub fn keep_all_as_text(&mut self) -> Result<(), ProjectSourceError> {
        let mut candidate = self.clone();
        for bundle in candidate.bundles.iter_mut() {
            if bundle.file().is_some() {
                bundle.keep_as_text()?;
            }
        }
        *self = candidate;
        Ok(())
    }

    /// Keep each source kept in files where it is when the project moves
    /// from the folder `from` to the folder `to`, as a deck is kept.
    pub fn rebase_files(&mut self, from: Option<&std::path::Path>, to: Option<&std::path::Path>) {
        for bundle in self.bundles.iter_mut() {
            bundle.rebase_file(from, to);
        }
    }

    pub fn remove(&mut self) -> Option<ProjectSourceDocument> {
        let index = self
            .bundles
            .iter()
            .position(|bundle| bundle.owner == ProjectSourceOwner::ProjectWide)?;
        Some(self.bundles.remove(index).root)
    }

    pub fn remove_bundle(&mut self, id: ProjectSourceId) -> Option<ProjectSourceBundle> {
        let index = self.bundles.iter().position(|bundle| bundle.id == id)?;
        Some(self.bundles.remove(index))
    }

    /// Put each source in `restored` back as it holds it, all at once: one
    /// with no bundle is taken out. Every other source stays.
    pub fn restore_bundles(
        &mut self,
        restored: impl IntoIterator<Item = (ProjectSourceId, Option<ProjectSourceBundle>)>,
    ) -> Result<(), ProjectSourceError> {
        let mut candidate = self.clone();
        for (id, bundle) in restored {
            candidate.bundles.retain(|current| current.id != id);
            candidate.bundles.extend(bundle);
        }
        candidate.canonicalize();
        candidate.validate()?;
        *self = candidate;
        Ok(())
    }

    /// Put `source`, read from the file of a library, in the place of what is
    /// held of it, and give it what this project's compiles said of it. A
    /// source of another cell that has its identity, as one of an embedded
    /// copy of the library has, is left alone: the one read takes an identity
    /// of its own, the same each time it is read.
    pub fn insert_library_source(
        &mut self,
        mut source: ProjectSourceBundle,
        compiles: impl FnOnce(ProjectSourceId) -> Option<ProjectSourceCompiles>,
    ) -> Result<(), ProjectSourceError> {
        let taken = |id| {
            self.get_bundle(id)
                .is_some_and(|held| held.owner.canonical_key() != source.owner.canonical_key())
        };
        if taken(source.id) {
            source.take_library_identity();
        }
        let compiled = self
            .remove_bundle(source.id)
            .and_then(|held| held.compiles())
            .or_else(|| compiles(source.id));
        if let Some(compiled) = compiled {
            source.take_compiles(compiled);
        }
        self.insert_bundle(source)
    }

    /// Release every cell view in the exact library/cell scope from the
    /// sources that serve it. Supplying a view narrows the operation to that
    /// one view. A source no view uses any more is removed, and a shared
    /// source whose owner goes passes to its next view. The returned
    /// identities let callers invalidate transient receipts without guessing.
    pub fn remove_cell_view_bundles(
        &mut self,
        library: &str,
        cell: &str,
        view: Option<&str>,
    ) -> Vec<ProjectSourceId> {
        self.release_cell_views(|reference| {
            canonical_cell_view_owner_key(&reference.library, &reference.cell, &reference.view)
                == canonical_cell_view_owner_key(library, cell, view.unwrap_or(&reference.view))
        })
    }

    /// Remove cell-view bundles whose owner no longer exists in the project
    /// library/view catalog. Project-wide sources are independent documents
    /// and are never affected. Returned identities allow callers to invalidate
    /// transient compiler evidence without relying on paths or display names.
    pub fn retain_cell_view_bundles_for(
        &mut self,
        references: impl IntoIterator<Item = CellViewRef>,
    ) -> Vec<ProjectSourceId> {
        let retained = references
            .into_iter()
            .map(|reference| {
                canonical_cell_view_owner_key(&reference.library, &reference.cell, &reference.view)
            })
            .collect::<BTreeSet<_>>();
        self.release_cell_views(|reference| {
            !retained.contains(&canonical_cell_view_owner_key(
                &reference.library,
                &reference.cell,
                &reference.view,
            ))
        })
    }

    /// Stop serving every cell view `matches` names. A source no view uses
    /// any more is removed; a shared source whose owner's view goes passes
    /// to the next view that shares it. Returns the identity of every source
    /// removed or re-owned, whose compiler evidence no longer holds.
    fn release_cell_views(
        &mut self,
        matches: impl Fn(&CellViewRef) -> bool,
    ) -> Vec<ProjectSourceId> {
        let mut released = Vec::new();
        self.bundles.retain_mut(|bundle| {
            let owner = bundle.owner.clone();
            let kept = bundle.release_cell_views(&matches);
            if !kept || bundle.owner != owner {
                released.push(bundle.id());
            }
            kept
        });
        self.canonicalize();
        released
    }

    /// Clone every project-owned source associated with one cell into a new
    /// cell identity. Each clone receives a fresh stable identity and loses
    /// validation evidence because owner identity participates in its sealed
    /// closure digest. The registry changes atomically.
    pub fn clone_cell_view_bundles(
        &mut self,
        source_library: &str,
        source_cell: &str,
        target_library: &str,
        target_cell: &str,
    ) -> Result<Vec<ProjectSourceId>, ProjectSourceError> {
        self.clone_bundles(
            (source_library, source_cell, None),
            (target_library, target_cell),
        )
    }

    /// Clone the project-owned source one view uses onto a copy of that view,
    /// as [`Self::clone_cell_view_bundles`] clones a cell's.
    pub fn clone_view_bundles(
        &mut self,
        source: &CellViewRef,
        target: &CellViewRef,
    ) -> Result<Vec<ProjectSourceId>, ProjectSourceError> {
        self.clone_bundles(
            (
                source.library.as_str(),
                source.cell.as_str(),
                Some((source.view.as_str(), target.view.as_str())),
            ),
            (target.library.as_str(), target.cell.as_str()),
        )
    }

    /// Clone the sources the views of one cell use onto the same views of
    /// the target cell or, with a view and the name of its copy, the one
    /// that view uses onto the copy.
    fn clone_bundles(
        &mut self,
        (source_library, source_cell, view): (&str, &str, Option<(&str, &str)>),
        (target_library, target_cell): (&str, &str),
    ) -> Result<Vec<ProjectSourceId>, ProjectSourceError> {
        // A copy of a cell owns a copy of each source a view of it uses,
        // shared or not: the copy is a cell of its own.
        let originals = self
            .bundles
            .iter()
            .flat_map(|bundle| {
                bundle
                    .cell_views()
                    .filter(|reference| {
                        canonical_cell_view_owner_key(
                            &reference.library,
                            &reference.cell,
                            &reference.view,
                        ) == canonical_cell_view_owner_key(
                            source_library,
                            source_cell,
                            view.map_or(reference.view.as_str(), |(source_view, _)| source_view),
                        )
                    })
                    .map(move |reference| {
                        let copied = view.map_or(reference.view.as_str(), |(_, copy)| copy);
                        (bundle, copied.to_owned())
                    })
            })
            .collect::<Vec<_>>();
        let mut candidate = self.clone();
        let mut inserted = Vec::with_capacity(originals.len());
        for (bundle, view) in originals {
            // A copy is text where its cell is, never the original's file.
            let mut bundle = bundle.clone();
            bundle.drop_files_not_included();
            bundle.keep_as_text()?;
            let cloned_files = bundle
                .files
                .iter()
                .map(|file| {
                    ProjectSourceFile::try_new(file.logical_path.clone(), file.content.clone())
                })
                .collect::<Result<Vec<_>, _>>()?;
            let clone = ProjectSourceBundle::try_new_with_build_profile(
                ProjectSourceOwner::cell_view(CellViewRef::new(target_library, target_cell, view)),
                bundle.root.file_name,
                bundle.root.content,
                cloned_files,
                bundle.dependencies,
                bundle.build_profile,
            )?;
            inserted.push(clone.id());
            candidate.insert_bundle(clone)?;
        }
        candidate.validate()?;
        *self = candidate;
        Ok(inserted)
    }

    /// Move cell-view source ownership after a cell rename. Bundle identities
    /// remain stable, while revision/digest/validation advance atomically so
    /// stale compiled artifacts cannot publish under the renamed owner.
    pub fn rename_cell_view_bundles(
        &mut self,
        library: &str,
        old_cell: &str,
        new_cell: &str,
    ) -> Result<Vec<ProjectSourceId>, ProjectSourceError> {
        self.rename_cell_view_owners(
            |reference| {
                canonical_cell_view_owner_key(&reference.library, &reference.cell, &reference.view)
                    == canonical_cell_view_owner_key(library, old_cell, &reference.view)
            },
            |reference| reference.cell = new_cell.to_owned(),
        )
    }

    /// Move cell-view source ownership after a cell moved to another library,
    /// under its name there. Bundle identities remain stable, as through a
    /// rename.
    pub fn move_cell_view_bundles(
        &mut self,
        (from_library, from_cell): (&str, &str),
        (to_library, to_cell): (&str, &str),
    ) -> Result<Vec<ProjectSourceId>, ProjectSourceError> {
        self.rename_cell_view_owners(
            |reference| {
                canonical_cell_view_owner_key(&reference.library, &reference.cell, &reference.view)
                    == canonical_cell_view_owner_key(from_library, from_cell, &reference.view)
            },
            |reference| {
                to_library.clone_into(&mut reference.library);
                to_cell.clone_into(&mut reference.cell);
            },
        )
    }

    /// Move every cell-view source owned by one renamed library. The cell and
    /// view halves of each owner identity are untouched, so a bundle keeps its
    /// place inside the library that moved.
    pub fn rename_library_bundles(
        &mut self,
        old_library: &str,
        new_library: &str,
    ) -> Result<Vec<ProjectSourceId>, ProjectSourceError> {
        self.rename_cell_view_owners(
            |reference| {
                canonical_cell_view_owner_key(&reference.library, &reference.cell, &reference.view)
                    == canonical_cell_view_owner_key(old_library, &reference.cell, &reference.view)
            },
            |reference| reference.library = new_library.to_owned(),
        )
    }

    /// Move the single cell-view source owned by one renamed view.
    pub fn rename_view_bundles(
        &mut self,
        library: &str,
        cell: &str,
        old_view: &str,
        new_view: &str,
    ) -> Result<Vec<ProjectSourceId>, ProjectSourceError> {
        self.rename_cell_view_owners(
            |reference| {
                canonical_cell_view_owner_key(&reference.library, &reference.cell, &reference.view)
                    == canonical_cell_view_owner_key(library, cell, old_view)
            },
            |reference| reference.view = new_view.to_owned(),
        )
    }

    /// Re-own every matching cell-view bundle in one transaction. Bundle
    /// identities remain stable, while revision/digest/validation advance
    /// atomically so stale compiled artifacts cannot publish under the renamed
    /// owner. Project-wide sources are never cell-view owned and never move.
    fn rename_cell_view_owners(
        &mut self,
        matches: impl Fn(&CellViewRef) -> bool,
        rename: impl Fn(&mut CellViewRef),
    ) -> Result<Vec<ProjectSourceId>, ProjectSourceError> {
        let mut candidate = self.clone();
        let mut changed = Vec::new();
        for bundle in candidate.bundles.iter_mut() {
            // A view the source is shared with is not framed into its
            // digest: renaming it changes no evidence.
            for shared in &mut bundle.shared_with {
                if matches(shared) {
                    rename(shared);
                }
            }
            let matched = match &bundle.owner {
                ProjectSourceOwner::CellView { reference } => matches(reference),
                ProjectSourceOwner::ProjectWide => false,
            };
            if !matched {
                continue;
            }
            let ProjectSourceOwner::CellView { reference } = &mut bundle.owner else {
                unreachable!("cell-view ownership was checked above")
            };
            rename(reference);
            bundle.advance_revision()?;
            bundle.invalidate_validation();
            changed.push(bundle.id());
        }
        candidate.canonicalize();
        candidate.validate()?;
        *self = candidate;
        Ok(changed)
    }

    /// The Verilog-A bundle a project source key was written for.
    ///
    /// The key is [`project_veriloga_bundle_source_key`]'s, read back. It names
    /// its bundle whether or not the bytes have changed since, so this answers
    /// whose source a deck refers to, not whether the reference is current.
    #[must_use]
    pub fn veriloga_bundle_for_source_key(
        &self,
        project_id: ProjectId,
        key: &str,
    ) -> Option<&ProjectSourceBundle> {
        let parts = VerilogASourceKeyParts::parse(project_id, key)?;
        self.get_bundle(parts.bundle_id)
            .filter(|bundle| bundle.root.logical_path() == parts.root)
    }

    /// Synchronize one cell-view-owned bundle from another registry without
    /// touching the project-wide source or sibling cell-view sources.
    pub fn synchronize_cell_view_bundle_from(
        &mut self,
        reference: &CellViewRef,
        source: &Self,
    ) -> Result<bool, ProjectSourceError> {
        let owner = ProjectSourceOwner::cell_view(reference.clone());
        let replacement = source.bundle_for_owner(&owner).cloned();
        let mut candidate = self.clone();
        // A shared source is one document whichever of its views is saved or
        // reverted: the bundle that serves the view goes whole, and so does
        // the one that carries the replacement's identity.
        let current = candidate
            .bundle_for_owner(&owner)
            .map(ProjectSourceBundle::id);
        for id in current
            .into_iter()
            .chain(replacement.as_ref().map(ProjectSourceBundle::id))
        {
            candidate.remove_bundle(id);
        }
        // A file it shares with another source is put back in both: it is one
        // file, saved or given up as one.
        if let Some(bundle) = replacement {
            let id = bundle.id;
            candidate.bundles.push(bundle);
            candidate.canonicalize();
            candidate.share_files(id, true)?;
        }
        candidate.validate()?;
        if candidate == *self {
            return Ok(false);
        }
        *self = candidate;
        Ok(true)
    }

    /// Take the source of `saved` for each one that differs from it in nothing
    /// but the revisions counted since: renaming a cell and back counts two
    /// and edits no text. An edited source stays as it is. Returns the
    /// sources replaced.
    pub fn restore_unedited_from(
        &mut self,
        saved: &Self,
    ) -> Result<Vec<ProjectSourceId>, ProjectSourceError> {
        let unedited = saved
            .bundles
            .iter()
            .filter(|saved| {
                self.get_bundle(saved.id()).is_some_and(|current| {
                    let authored = saved.authored_content();
                    let mut counted = current.authored_content();
                    let differs = counted != authored;
                    counted.revision = authored.revision;
                    differs && counted == authored
                })
            })
            .map(|bundle| (bundle.id(), Some(bundle.clone())))
            .collect::<Vec<_>>();
        let replaced = unedited.iter().map(|(id, _)| *id).collect();
        self.restore_bundles(unedited)?;
        Ok(replaced)
    }

    /// Synchronize only the singleton project-wide source. Cell-view bundles
    /// are separate lifecycle documents and are preserved exactly.
    pub fn synchronize_project_wide_bundles_from(
        &mut self,
        source: &Self,
    ) -> Result<bool, ProjectSourceError> {
        let mut candidate = self.clone();
        candidate
            .bundles
            .retain(|bundle| !matches!(bundle.owner(), ProjectSourceOwner::ProjectWide));
        for bundle in source
            .bundles
            .iter()
            .filter(|bundle| matches!(bundle.owner(), ProjectSourceOwner::ProjectWide))
        {
            candidate.insert_bundle(bundle.clone())?;
        }
        candidate.validate()?;
        if candidate == *self {
            return Ok(false);
        }
        *self = candidate;
        Ok(true)
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.bundles.is_empty()
    }

    pub fn replace_content(&mut self, content: String) -> Result<bool, ProjectSourceError> {
        let bundle = self
            .project_wide_bundle_mut()
            .ok_or(ProjectSourceError::MissingLanguage)?;
        let path = bundle.root.file_name.clone();
        bundle.replace_file_content(&path, content)
    }

    pub fn replace_bundle_file_content(
        &mut self,
        id: ProjectSourceId,
        logical_path: &str,
        content: String,
    ) -> Result<bool, ProjectSourceError> {
        self.change_bundle(id, |bundle| {
            bundle.replace_file_content(logical_path, content)
        })
    }

    /// Replace multiple documents as one source-graph transaction. Every
    /// candidate is validated on a private registry clone; any missing path,
    /// duplicate path, size violation, or revision failure leaves `self`
    /// byte-for-byte unchanged.
    pub fn replace_bundle_files_transactionally(
        &mut self,
        id: ProjectSourceId,
        replacements: impl IntoIterator<Item = (String, String)>,
    ) -> Result<usize, ProjectSourceError> {
        let mut candidate = self.clone();
        let bundle = candidate
            .bundles
            .iter_mut()
            .find(|bundle| bundle.id == id)
            .ok_or(ProjectSourceError::MissingIdentity { id })?;
        let changed = bundle.replace_files_transactionally(replacements)?;
        if changed == 0 {
            return Ok(0);
        }
        candidate.share_files(id, true)?;
        candidate.validate()?;
        *self = candidate;
        Ok(changed)
    }

    pub fn add_bundle_file(
        &mut self,
        id: ProjectSourceId,
        importer: &str,
        file: ProjectSourceFile,
        line: Option<usize>,
    ) -> Result<bool, ProjectSourceError> {
        self.change_bundle(id, |bundle| bundle.add_file(importer, file, line))
    }

    pub fn add_bundle_build_profile_file(
        &mut self,
        id: ProjectSourceId,
        importer: &str,
        file: ProjectSourceFile,
    ) -> Result<bool, ProjectSourceError> {
        self.bundles
            .iter_mut()
            .find(|bundle| bundle.id == id)
            .ok_or(ProjectSourceError::MissingIdentity { id })?
            .add_build_profile_file(importer, file)
    }

    pub fn append_bundle_qualification(
        &mut self,
        id: ProjectSourceId,
        record: ProjectSourceQualificationAttempt,
    ) -> Result<u64, ProjectSourceError> {
        self.bundles
            .iter_mut()
            .find(|bundle| bundle.id == id)
            .ok_or(ProjectSourceError::MissingIdentity { id })?
            .append_qualification(record)
    }

    pub fn rename_bundle_file(
        &mut self,
        id: ProjectSourceId,
        current_path: &str,
        new_path: &str,
    ) -> Result<bool, ProjectSourceError> {
        self.change_bundle(id, |bundle| bundle.rename_file(current_path, new_path))
    }

    pub fn remove_bundle_file(
        &mut self,
        id: ProjectSourceId,
        logical_path: &str,
    ) -> Result<bool, ProjectSourceError> {
        self.change_bundle(id, |bundle| bundle.remove_file(logical_path))
    }

    pub fn replace_imported(
        &mut self,
        file_name: String,
        content: String,
    ) -> Result<bool, ProjectSourceError> {
        match self.project_wide_bundle_mut() {
            Some(bundle) => bundle.replace_root_imported(file_name, content),
            None => {
                self.insert(ProjectSourceDocument::try_new(file_name, content)?)?;
                Ok(true)
            }
        }
    }

    pub fn mark_validated(
        &mut self,
    ) -> Result<ProjectSourceValidationIdentity, ProjectSourceError> {
        let bundle = self
            .project_wide_bundle_mut()
            .ok_or(ProjectSourceError::MissingLanguage)?;
        bundle.mark_validated()?;
        Ok(bundle
            .root
            .validated_identity
            .expect("marking a bundle validates its root"))
    }

    /// Whether `other` holds the same source as its author wrote it, compile
    /// evidence aside. A compile is not an edit: it leaves the document as
    /// clean as it found it, and its evidence is saved with the next save.
    #[must_use]
    pub fn same_authored_content(&self, other: &Self) -> bool {
        self.bundles.len() == other.bundles.len()
            && self
                .bundles
                .iter()
                .zip(other.bundles.iter())
                .all(|(ours, theirs)| ours.authored_content() == theirs.authored_content())
    }

    pub fn mark_bundle_validated(
        &mut self,
        id: ProjectSourceId,
    ) -> Result<ProjectSourceValidationIdentity, ProjectSourceError> {
        self.bundles
            .iter_mut()
            .find(|bundle| bundle.id == id)
            .ok_or(ProjectSourceError::MissingIdentity { id })?
            .mark_validated()
    }

    pub fn validate(&self) -> Result<(), ProjectSourceError> {
        let mut ids = BTreeSet::new();
        let mut owners = BTreeSet::new();
        for bundle in self.bundles.iter() {
            bundle.validate()?;
            if !ids.insert(bundle.id) {
                return Err(ProjectSourceError::DuplicateIdentity { id: bundle.id });
            }
            for owner in bundle.served_keys() {
                if !owners.insert(owner.clone()) {
                    if bundle.owner == ProjectSourceOwner::ProjectWide {
                        return Err(ProjectSourceError::DuplicateLanguage);
                    }
                    return Err(ProjectSourceError::DuplicateOwner {
                        owner: owner.to_string(),
                    });
                }
            }
        }
        Ok(())
    }

    fn project_wide_bundle(&self) -> Option<&ProjectSourceBundle> {
        self.bundles
            .iter()
            .find(|bundle| bundle.owner == ProjectSourceOwner::ProjectWide)
    }

    fn project_wide_bundle_mut(&mut self) -> Option<&mut ProjectSourceBundle> {
        self.bundles
            .iter_mut()
            .find(|bundle| bundle.owner == ProjectSourceOwner::ProjectWide)
    }

    fn canonicalize(&mut self) {
        for bundle in self.bundles.iter_mut() {
            bundle.canonicalize();
        }
        self.bundles.sort_by(|left, right| {
            left.owner
                .canonical_key()
                .cmp(&right.owner.canonical_key())
                .then_with(|| left.id.cmp(&right.id))
        });
    }
}

/// Canonical virtual source key for one selected module in a sealed project
/// Verilog-A bundle. This is the single identity authority shared by hierarchy
/// resolution, generated netlists, prepared execution, and runtime caching.
pub fn project_veriloga_bundle_source_key(
    project_id: ProjectId,
    bundle: &ProjectSourceBundle,
    module_name: &str,
) -> Result<String, ProjectSourceError> {
    validate_veriloga_runtime_selection(bundle, module_name)?;
    Ok(format!(
        "{PROJECT_VERILOGA_KEY_ROOT}{project_id}/{}/{}/{}/{}",
        bundle.id(),
        bundle.closure_digest(),
        selected_module_digest(module_name),
        bundle.root().logical_path()
    ))
}

const PROJECT_VERILOGA_KEY_ROOT: &str = "__rspice_project__/";

/// A [`project_veriloga_bundle_source_key`] read back into the fields that
/// name its bundle and root.
struct VerilogASourceKeyParts<'a> {
    bundle_id: ProjectSourceId,
    root: &'a str,
}

impl<'a> VerilogASourceKeyParts<'a> {
    /// The fields of `key` when it is a key of `project_id`: its closure and
    /// module digests stand between the bundle and the root. The root is the
    /// remainder, so a root with directories in it is read whole.
    fn parse(project_id: ProjectId, key: &'a str) -> Option<Self> {
        let mut fields = key.strip_prefix(PROJECT_VERILOGA_KEY_ROOT)?.splitn(5, '/');
        if fields.next()? != project_id.to_string() {
            return None;
        }
        let bundle_id = fields.next()?.parse().ok()?;
        let _closure_digest = fields.next()?;
        let _module_digest = fields.next()?;
        Some(Self {
            bundle_id,
            root: fields.next().filter(|root| !root.is_empty())?,
        })
    }
}

/// Portable SPICE identifier for one selected module in a project Verilog-A
/// bundle: the module's own name, so the deck reads the way the design does,
/// then a short tag of the bundle and the module that keeps two cells'
/// same-named modules apart. Every emitted byte is `[A-Za-z0-9_]`, and the
/// prepared runtime set refuses a deck in which two aliases still collide.
pub fn project_veriloga_bundle_alias(
    bundle: &ProjectSourceBundle,
    module_name: &str,
) -> Result<String, ProjectSourceError> {
    validate_veriloga_runtime_selection(bundle, module_name)?;
    let readable = module_name.replace('$', "_");
    let lead = if readable.starts_with('_') { "va" } else { "" };
    let mut hasher = Sha256::new();
    hash_frame(&mut hasher, b"rspice.project-veriloga-netlist-alias/v2");
    hash_frame(&mut hasher, bundle.id().to_string().as_bytes());
    hash_frame(&mut hasher, module_name.as_bytes());
    let tag = ContentDigest::from_bytes(hasher.finalize().into()).to_string();
    Ok(format!("{lead}{readable}_{}", &tag[..8]))
}

fn validate_veriloga_runtime_selection(
    bundle: &ProjectSourceBundle,
    module_name: &str,
) -> Result<(), ProjectSourceError> {
    bundle.validate()?;
    let mut characters = module_name.chars();
    let valid = characters
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic() || first == '_')
        && characters
            .all(|character| character.is_ascii_alphanumeric() || matches!(character, '_' | '$'));
    if !valid {
        return Err(ProjectSourceError::InvalidModuleName {
            module_name: module_name.to_owned(),
        });
    }
    Ok(())
}

fn selected_module_digest(module_name: &str) -> ContentDigest {
    let mut hasher = Sha256::new();
    hash_frame(&mut hasher, b"rspice.project-veriloga-selected-module/v1");
    hash_frame(&mut hasher, module_name.as_bytes());
    ContentDigest::from_bytes(hasher.finalize().into())
}

#[derive(Serialize)]
#[serde(deny_unknown_fields)]
struct ProjectSourceRegistryRef<'a> {
    schema_version: u16,
    bundles: &'a [ProjectSourceBundle],
}

impl Serialize for ProjectSourceRegistry {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        ProjectSourceRegistryRef {
            schema_version: PROJECT_SOURCE_REGISTRY_SCHEMA_VERSION,
            bundles: &self.bundles,
        }
        .serialize(serializer)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProjectSourceRegistryWire {
    schema_version: u16,
    bundles: Vec<ProjectSourceBundle>,
}

impl<'de> Deserialize<'de> for ProjectSourceRegistry {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let persisted = ProjectSourceRegistryWire::deserialize(deserializer)?;
        if persisted.schema_version != PROJECT_SOURCE_REGISTRY_SCHEMA_VERSION {
            return Err(D::Error::custom(
                ProjectSourceError::UnsupportedSchemaVersion {
                    found: persisted.schema_version,
                    supported: PROJECT_SOURCE_REGISTRY_SCHEMA_VERSION,
                },
            ));
        }
        let mut registry = Self {
            bundles: Stamped::new(persisted.bundles),
        };
        registry.canonicalize();
        registry.validate().map_err(D::Error::custom)?;
        Ok(registry)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ProjectSourceError {
    #[error("source document '{logical_path}' has no stable identity")]
    MissingDocumentIdentity { logical_path: String },
    #[error("source document identity {id} is duplicated by '{logical_path}'")]
    DuplicateDocumentIdentity {
        id: ProjectSourceDocumentId,
        logical_path: String,
    },
    #[error("Verilog-A source file name is empty or not trimmed")]
    InvalidFileNameWhitespace,
    #[error("Verilog-A source logical path is absolute, traversing, or not normalized")]
    InvalidFileNamePath,
    #[error("Verilog-A source file name contains a reserved or non-portable character")]
    InvalidFileNameCharacters,
    #[error("Verilog-A source file name is reserved by a supported desktop platform")]
    ReservedFileName,
    #[error("Verilog-A source file name must end in {accepted}")]
    InvalidFileNameExtension { accepted: &'static str },
    #[error("logical source path '{logical_path}' is absolute, traversing, or not normalized")]
    InvalidLogicalPath { logical_path: String },
    #[error("logical source path '{logical_path}' contains a non-portable character")]
    InvalidLogicalPathCharacter { logical_path: String },
    #[error("logical source path '{logical_path}' contains a reserved platform name")]
    ReservedLogicalPath { logical_path: String },
    #[error("logical source path is {bytes} bytes; the supported limit is {limit} bytes")]
    LogicalPathTooLong { bytes: usize, limit: usize },
    #[error("source file '{file_name}' contains a NUL byte")]
    NulInContent { file_name: String },
    #[error("source file '{file_name}' is {bytes} bytes; the supported limit is {limit} bytes")]
    SourceTooLarge {
        file_name: String,
        bytes: usize,
        limit: usize,
    },
    #[error("source bundle is {bytes} bytes; the supported limit is {limit} bytes")]
    BundleTooLarge { bytes: usize, limit: usize },
    #[error("source bundle has {files} files; the supported limit is {limit}")]
    TooManyFiles { files: usize, limit: usize },
    #[error("source bundle has {dependencies} dependency edges; the supported limit is {limit}")]
    TooManyDependencies { dependencies: usize, limit: usize },
    #[error("source bundle repeats logical path '{logical_path}' case-insensitively")]
    DuplicateLogicalPath { logical_path: String },
    #[error("source bundle files must be strictly sorted by portable logical path")]
    UnsortedFiles,
    #[error("source dependency references missing logical path '{logical_path}'")]
    MissingDependencyEndpoint { logical_path: String },
    #[error("source dependency '{importer}' -> '{imported}' is duplicated case-insensitively")]
    DuplicateDependency { importer: String, imported: String },
    #[error("source dependencies must be strictly sorted and unique")]
    UnsortedDependencies,
    #[error("source dependency graph contains a cycle at '{logical_path}'")]
    DependencyCycle { logical_path: String },
    #[error("source dependency graph exceeds depth {limit} at '{logical_path}'")]
    DependencyDepthExceeded { logical_path: String, limit: usize },
    #[error("source file '{logical_path}' is not reachable from the bundle root")]
    UnreachableFile { logical_path: String },
    #[error("source bundle has no file named '{logical_path}'")]
    MissingFile { logical_path: String },
    #[error("source bundle root '{logical_path}' cannot be deleted; rename or replace it instead")]
    CannotRemoveBundleRoot { logical_path: String },
    #[error(
        "source file '{logical_path}' still imports '{dependency}'; remove its dependencies first"
    )]
    FileHasDependencies {
        logical_path: String,
        dependency: String,
    },
    #[error("the build profile references missing source file '{logical_path}'")]
    MissingRoleEndpoint { logical_path: String },
    #[error("the build profile is already '{first}' and cannot also be '{second}'")]
    DuplicateSingletonRole { first: String, second: String },
    #[error("source file '{logical_path}' is the build profile; unbind it before deletion")]
    RoleBoundFile { logical_path: String },
    #[error("source file '{file_name}' has stale validation evidence")]
    StaleValidationIdentity { file_name: String },
    #[error("source bundle {id} has stale validation evidence")]
    StaleBundleValidationIdentity { id: ProjectSourceId },
    #[error(
        "source revision restore expected current revision {expected}, but found revision {found}"
    )]
    StaleRevisionRestore { expected: u64, found: u64 },
    #[error("project source qualification record is malformed or out of order")]
    InvalidQualificationRecord,
    #[error("project source qualification evidence does not match the current source identity")]
    QualificationIdentityMismatch,
    #[error("source file '{file_name}' exhausted its revision space")]
    RevisionExhausted { file_name: String },
    #[error("the project already has a project-wide Verilog-A source")]
    DuplicateLanguage,
    #[error("the project has no project-wide Verilog-A source")]
    MissingLanguage,
    #[error("project source identity {id} is duplicated")]
    DuplicateIdentity { id: ProjectSourceId },
    #[error("the project has no source bundle with identity {id}")]
    MissingIdentity { id: ProjectSourceId },
    #[error("project source owner '{owner}' is duplicated")]
    DuplicateOwner { owner: String },
    #[error("cell-view source owner '{reference}' is invalid: {message}")]
    InvalidCellViewOwner { reference: String, message: String },
    #[error("Verilog-A selected module {module_name:?} is not a valid ASCII module identifier")]
    InvalidModuleName { module_name: String },
    #[error("project source registry schema {found} is unsupported; expected {supported}")]
    UnsupportedSchemaVersion { found: u16, supported: u16 },
}

fn next_revision(
    revision: ObjectRevision,
    file_name: &str,
) -> Result<ObjectRevision, ProjectSourceError> {
    revision
        .next()
        .map_err(|_| ProjectSourceError::RevisionExhausted {
            file_name: file_name.to_owned(),
        })
}

fn validate_source_content(file_name: &str, content: &str) -> Result<(), ProjectSourceError> {
    if content.contains('\0') {
        return Err(ProjectSourceError::NulInContent {
            file_name: file_name.to_owned(),
        });
    }
    // The desktop reads a source of any size the machine holds; the
    // browser's memory is the one fixed bound.
    if cfg!(target_arch = "wasm32") && content.len() > MAX_PROJECT_CODE_SOURCE_BYTES {
        return Err(ProjectSourceError::SourceTooLarge {
            file_name: file_name.to_owned(),
            bytes: content.len(),
            limit: MAX_PROJECT_CODE_SOURCE_BYTES,
        });
    }
    Ok(())
}

fn validate_project_source_file_name(file_name: &str) -> Result<(), ProjectSourceError> {
    if file_name.is_empty()
        || file_name != file_name.trim()
        || file_name.chars().any(char::is_control)
    {
        return Err(ProjectSourceError::InvalidFileNameWhitespace);
    }
    validate_logical_path(file_name).map_err(|error| match error {
        ProjectSourceError::InvalidLogicalPath { .. }
        | ProjectSourceError::LogicalPathTooLong { .. } => ProjectSourceError::InvalidFileNamePath,
        ProjectSourceError::InvalidLogicalPathCharacter { .. } => {
            ProjectSourceError::InvalidFileNameCharacters
        }
        ProjectSourceError::ReservedLogicalPath { .. } => ProjectSourceError::ReservedFileName,
        other => other,
    })?;
    let leaf = file_name.rsplit('/').next().unwrap_or_default();
    if crate::library::ViewType::of_hdl_root(leaf).is_none() {
        return Err(ProjectSourceError::InvalidFileNameExtension {
            accepted: ACCEPTED_ROOT_EXTENSION_TEXT,
        });
    }
    Ok(())
}

/// Check a path used to name a document in a portable project bundle.
pub fn validate_logical_path(logical_path: &str) -> Result<(), ProjectSourceError> {
    if logical_path.is_empty()
        || logical_path != logical_path.trim()
        || logical_path.starts_with('/')
        || logical_path.starts_with('\\')
        || logical_path.contains('\\')
        || logical_path.chars().nth(1) == Some(':')
        || logical_path.len() > MAX_PROJECT_SOURCE_LOGICAL_PATH_BYTES
    {
        if logical_path.len() > MAX_PROJECT_SOURCE_LOGICAL_PATH_BYTES {
            return Err(ProjectSourceError::LogicalPathTooLong {
                bytes: logical_path.len(),
                limit: MAX_PROJECT_SOURCE_LOGICAL_PATH_BYTES,
            });
        }
        return Err(ProjectSourceError::InvalidLogicalPath {
            logical_path: logical_path.to_owned(),
        });
    }
    for component in logical_path.split('/') {
        if component.is_empty()
            || matches!(component, "." | "..")
            || component != component.trim()
            || component.ends_with('.')
        {
            return Err(ProjectSourceError::InvalidLogicalPath {
                logical_path: logical_path.to_owned(),
            });
        }
        if component.chars().any(|character| {
            character.is_control() || matches!(character, '"' | ':' | '*' | '?' | '<' | '>' | '|')
        }) {
            return Err(ProjectSourceError::InvalidLogicalPathCharacter {
                logical_path: logical_path.to_owned(),
            });
        }
        if is_reserved_platform_component(component) {
            return Err(ProjectSourceError::ReservedLogicalPath {
                logical_path: logical_path.to_owned(),
            });
        }
    }
    Ok(())
}

fn is_reserved_platform_component(component: &str) -> bool {
    let portable_stem = component
        .split('.')
        .next()
        .unwrap_or_default()
        .to_ascii_uppercase();
    matches!(portable_stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || portable_stem
            .strip_prefix("COM")
            .and_then(|suffix| suffix.parse::<u8>().ok())
            .is_some_and(|number| (1..=9).contains(&number))
        || portable_stem
            .strip_prefix("LPT")
            .and_then(|suffix| suffix.parse::<u8>().ok())
            .is_some_and(|number| (1..=9).contains(&number))
}

fn path_key(path: &str) -> String {
    path.to_lowercase()
}

pub fn project_source_path_key(path: &str) -> String {
    path_key(path)
}

pub fn project_source_paths_equal(first: &str, second: &str) -> bool {
    path_key(first) == path_key(second)
}

fn logical_parent(path: &str) -> Option<&str> {
    path.rsplit_once('/').map(|(parent, _)| parent)
}

fn include_resolves_to(importer: &str, requested: &str, imported: &str) -> bool {
    if requested.eq_ignore_ascii_case(imported) {
        return true;
    }
    logical_parent(importer).is_some_and(|parent| {
        disk_logical_path(&format!("/{parent}/{requested}"))
            .is_some_and(|beside| beside.eq_ignore_ascii_case(imported))
    })
}

fn rewrite_matching_include_lines(
    source: &str,
    importer: &str,
    imported: &str,
    replacement: Option<&str>,
) -> String {
    let mut output = String::with_capacity(source.len());
    for segment in source.split_inclusive('\n') {
        let (line, ending) = segment
            .strip_suffix("\r\n")
            .map(|line| (line, "\r\n"))
            .or_else(|| segment.strip_suffix('\n').map(|line| (line, "\n")))
            .unwrap_or((segment, ""));
        let trimmed = line.trim_start();
        let Some(rest) = trimmed.strip_prefix("`include") else {
            output.push_str(segment);
            continue;
        };
        let rest = rest.trim_start();
        let Some(quote) = rest
            .chars()
            .next()
            .filter(|quote| matches!(quote, '\'' | '"'))
        else {
            output.push_str(segment);
            continue;
        };
        let rest = &rest[quote.len_utf8()..];
        let Some(end) = rest.find(quote) else {
            output.push_str(segment);
            continue;
        };
        let requested = &rest[..end];
        if !include_resolves_to(importer, requested, imported) {
            output.push_str(segment);
            continue;
        }
        if let Some(replacement) = replacement {
            let leading = &line[..line.len() - trimmed.len()];
            output.push_str(leading);
            output.push_str("`include \"");
            output.push_str(replacement);
            output.push('"');
            output.push_str(&rest[end + quote.len_utf8()..]);
            output.push_str(ending);
        }
    }
    output
}

/// The files `root` reaches through `graph`, itself included.
fn reached_files(root: &str, graph: &BTreeMap<String, Vec<String>>) -> BTreeSet<String> {
    let mut reached = BTreeSet::new();
    let mut pending = vec![root.to_owned()];
    while let Some(node) = pending.pop() {
        if !reached.insert(node.clone()) {
            continue;
        }
        if let Some(children) = graph.get(&node) {
            pending.extend(children.iter().cloned());
        }
    }
    reached
}

fn validate_dependency_graph(
    root: &str,
    graph: &BTreeMap<String, Vec<String>>,
    every_file_reached: bool,
) -> Result<(), ProjectSourceError> {
    fn visit(
        node: &str,
        depth: usize,
        graph: &BTreeMap<String, Vec<String>>,
        colors: &mut BTreeMap<String, u8>,
    ) -> Result<(), ProjectSourceError> {
        if depth > MAX_PROJECT_SOURCE_DEPENDENCY_DEPTH {
            return Err(ProjectSourceError::DependencyDepthExceeded {
                logical_path: node.to_owned(),
                limit: MAX_PROJECT_SOURCE_DEPENDENCY_DEPTH,
            });
        }
        match colors.get(node).copied().unwrap_or_default() {
            1 => {
                return Err(ProjectSourceError::DependencyCycle {
                    logical_path: node.to_owned(),
                });
            }
            2 => return Ok(()),
            _ => {}
        }
        colors.insert(node.to_owned(), 1);
        if let Some(children) = graph.get(node) {
            for child in children {
                visit(child, depth + 1, graph, colors)?;
            }
        }
        colors.insert(node.to_owned(), 2);
        Ok(())
    }

    let mut colors = BTreeMap::new();
    for node in graph.keys() {
        visit(node, 0, graph, &mut colors)?;
    }

    if !every_file_reached {
        return Ok(());
    }
    let reachable = reached_files(root, graph);
    if let Some(unreachable) = graph.keys().find(|path| !reachable.contains(*path)) {
        return Err(ProjectSourceError::UnreachableFile {
            logical_path: unreachable.clone(),
        });
    }
    Ok(())
}

fn append_frame(target: &mut Vec<u8>, bytes: &[u8]) {
    target.extend_from_slice(&(bytes.len() as u64).to_be_bytes());
    target.extend_from_slice(bytes);
}

fn hash_frame(hasher: &mut Sha256, bytes: &[u8]) {
    hasher.update((bytes.len() as u64).to_be_bytes());
    hasher.update(bytes);
}

fn hash_u64(hasher: &mut Sha256, value: u64) {
    hasher.update(value.to_be_bytes());
}

#[cfg(test)]
mod tests;
