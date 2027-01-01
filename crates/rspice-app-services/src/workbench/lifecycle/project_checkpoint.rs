//! Full-project recovery checkpoints for governed project mutations.
//!
//! These artifacts are intentionally separate from schematic autosaves. A
//! checkpoint owns the exact validated `ProjectFile` bytes plus a small
//! integrity manifest. The snapshot is durably published before the manifest,
//! so an interrupted commit is never advertised as recoverable. Recovery
//! exports an independent project copy and never overwrites the live project.

#[cfg(not(target_arch = "wasm32"))]
mod results;
#[cfg(not(target_arch = "wasm32"))]
mod writer;

#[cfg(not(target_arch = "wasm32"))]
use std::path::{Path, PathBuf};

#[cfg(not(target_arch = "wasm32"))]
pub use writer::AutosaveWriter;

use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use uuid::Uuid;

use crate::io::ProjectSnapshot;
use crate::product::ContentDigest;
use crate::workbench::lifecycle::durable_records::{DurableRecords, Record, RecordError};
#[cfg(not(target_arch = "wasm32"))]
use crate::workbench::lifecycle::project_lifecycle::LifecycleSourceMut;
use crate::workbench::lifecycle::project_lifecycle::{LifecycleSource, Model};

/// Version 4 names the results files a checkpoint reads.
const MANIFEST_SCHEMA_VERSION: u16 = 4;
/// A saved project's checkpoints are kept in a folder beside its file, named
/// for it: `amp.rspiceproj` keeps them in `amp.rspice-recovery`.
#[cfg(not(target_arch = "wasm32"))]
const CHECKPOINT_DIRECTORY_SUFFIX: &str = ".rspice-recovery";
#[cfg(not(target_arch = "wasm32"))]
const MANIFEST_SUFFIX: &str = ".checkpoint.json";
const SNAPSHOT_SUFFIX: &str = ".rspiceproj";
const BROWSER_KEY_PREFIX: &str = "rspice.project-recovery.v1";
const MIB: u64 = 1024 * 1024;

/// Why a checkpoint was taken: as an autosave of unsaved work, or by RSpice
/// just before the change each other reason names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProjectCheckpointReason {
    #[serde(rename = "before-save")]
    Save,
    #[serde(rename = "before-library-deletion")]
    LibraryDeletion,
    /// The work a window held when its reader opened the version another
    /// writer had saved in its place.
    #[serde(rename = "before-opening-saved")]
    OpeningSaved,
    #[serde(rename = "autosave")]
    Autosave,
}

impl ProjectCheckpointReason {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Save => "Before save",
            Self::LibraryDeletion => "Before library deletion",
            Self::OpeningSaved => "Before opening the saved project",
            Self::Autosave => "Autosave",
        }
    }
}

/// How long retention keeps a checkpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckpointRetention {
    /// An autosave: only the newest of each window is kept, and a save
    /// removes it.
    UntilNextSave,
    /// The browser's autosave a recovery offered: kept through the autosaves
    /// after it, so the work it holds is not replaced, until a save removes
    /// it. The desktop tells the autosaves of a crashed session from this
    /// one's by their writer.
    ForRecovery,
    /// Every other automatic checkpoint: kept inside the disk budget the
    /// Preferences set, oldest dropped first.
    WithinBudget,
}

impl CheckpointRetention {
    /// The rule in the words the Recovery page and its inspector use.
    pub const fn label(self) -> &'static str {
        match self {
            Self::UntilNextSave => "Until the next save",
            Self::ForRecovery => "For recovery, until you save",
            Self::WithinBudget => "While it fits the automatic space",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ProjectCheckpointManifest {
    schema_version: u16,
    checkpoint_id: Uuid,
    project_id: String,
    project_name: String,
    project_revision: u64,
    reason: ProjectCheckpointReason,
    created_unix_ms: u64,
    /// A browser autosave a recovery offered, kept from retention until a
    /// save.
    pinned: bool,
    snapshot_digest: ContentDigest,
    snapshot_byte_len: u64,
    snapshot_name: String,
    /// The save of the project a browser autosave was written over: a later
    /// save leaves it behind, and no start offers it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    saved_generation: Option<u64>,
    /// The saved design a desktop autosave was made over: all the project
    /// file held but its results, which are written as they arrive. None for
    /// a project never saved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    saved_design: Option<ContentDigest>,
    /// The window that wrote a desktop autosave, by the lock it holds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    writer: Option<Uuid>,
    /// The results files a desktop checkpoint reads, which its folder keeps
    /// once for all the checkpoints in it.
    #[cfg(not(target_arch = "wasm32"))]
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    results: Vec<results::KeptResults>,
}

impl ProjectCheckpointManifest {
    /// The checkpoint's name and when it was taken, as its row would state
    /// them, for a quarantine of it.
    fn named(&self) -> Option<(String, u64)> {
        Some((self.reason.label().to_owned(), self.created_unix_ms))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ProjectCheckpointLocator {
    #[cfg(not(target_arch = "wasm32"))]
    Native {
        manifest: PathBuf,
        snapshot: PathBuf,
    },
    Browser {
        manifest_key: String,
        snapshot_key: String,
    },
}

impl ProjectCheckpointLocator {
    /// The manifest and snapshot keys of a checkpoint kept in the browser's
    /// storage; none for one kept on disk.
    fn record_keys(&self) -> Option<(&str, &str)> {
        match self {
            Self::Browser {
                manifest_key,
                snapshot_key,
            } => Some((manifest_key, snapshot_key)),
            #[cfg(not(target_arch = "wasm32"))]
            Self::Native { .. } => None,
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl ProjectCheckpointLocator {
    /// The manifest and snapshot files of a checkpoint kept on disk; none for
    /// one kept in the browser's storage.
    fn files(&self) -> Option<(&PathBuf, &PathBuf)> {
        match self {
            Self::Native { manifest, snapshot } => Some((manifest, snapshot)),
            Self::Browser { .. } => None,
        }
    }
}

/// What a desktop file operation says of a checkpoint kept in the browser.
#[cfg(not(target_arch = "wasm32"))]
const KEPT_IN_THE_BROWSER: &str = "the checkpoint is kept in the browser's storage, not on disk";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectCheckpointSummary {
    checkpoint_id: Uuid,
    project_id: String,
    project_name: String,
    project_revision: u64,
    reason: ProjectCheckpointReason,
    created_unix_ms: u64,
    pinned: bool,
    snapshot_digest: ContentDigest,
    snapshot_byte_len: u64,
    saved_generation: Option<u64>,
    saved_design: Option<ContentDigest>,
    writer: Option<Uuid>,
    #[cfg(not(target_arch = "wasm32"))]
    results: Vec<results::KeptResults>,
    locator: ProjectCheckpointLocator,
}

/// What is wrong with a checkpoint RSpice will not restore, as the reader
/// knows a checkpoint: a record of a project and the copy of it it keeps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckpointDamage {
    /// Its record could not be read from the disk at all.
    Unreadable,
    /// Its record is cut short or is not one RSpice wrote.
    Record,
    /// Its copy of the project is there but its record is not: it was cut
    /// off while it was being written.
    MissingRecord,
    /// The copy of the project it records is not there.
    MissingCopy,
    /// The copy of the project it records is not the one it took.
    ChangedCopy,
    /// It is filed under another project, or under a name it was not
    /// written with.
    Misfiled,
}

impl CheckpointDamage {
    /// What is wrong, and what to do about it.
    pub const fn problem(self) -> &'static str {
        match self {
            Self::Unreadable => {
                "Its record could not be read from the disk. If the drive it is on is \
                 disconnected, reconnect it and open History again; otherwise delete it."
            }
            Self::Record => "Its record is damaged, so what it holds is unknown. Delete it.",
            Self::MissingRecord => {
                "It was cut off while it was being written, so it has no record of what it \
                 holds. Delete it."
            }
            Self::MissingCopy => "The copy of the project it keeps is missing. Delete it.",
            Self::ChangedCopy => {
                "The copy of the project it keeps has changed since it was taken, so it \
                 cannot be trusted. Delete it."
            }
            Self::Misfiled => {
                "It is filed under another project, so it cannot be restored here. Delete it."
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectCheckpointQuarantine {
    label: String,
    /// The checkpoint's name and when it was taken, when its record could
    /// be read.
    named: Option<(String, u64)>,
    damage: CheckpointDamage,
    /// The store's own account of it, for the Console.
    detail: String,
    #[cfg(not(target_arch = "wasm32"))]
    artifacts: Vec<PathBuf>,
    #[cfg(target_arch = "wasm32")]
    artifact_keys: Vec<String>,
}

impl ProjectCheckpointQuarantine {
    /// A damaged checkpoint in the browser's records, found under `keys`.
    fn in_records(
        label: String,
        named: Option<(String, u64)>,
        damage: CheckpointDamage,
        detail: String,
        keys: Vec<String>,
    ) -> Self {
        #[cfg(not(target_arch = "wasm32"))]
        let _ = keys;
        Self {
            label,
            named,
            damage,
            detail,
            #[cfg(not(target_arch = "wasm32"))]
            artifacts: Vec::new(),
            #[cfg(target_arch = "wasm32")]
            artifact_keys: keys,
        }
    }

    /// The artifact that failed verification: its checkpoint identity when its
    /// manifest could be read, otherwise the file or key it was found under.
    pub fn label(&self) -> &str {
        &self.label
    }

    /// The checkpoint's name, as its row named it, when its record could be
    /// read.
    pub fn title(&self) -> Option<&str> {
        self.named.as_ref().map(|(title, _)| title.as_str())
    }

    /// When the checkpoint was taken, when its record could be read.
    pub fn created_unix_ms(&self) -> Option<u64> {
        self.named.as_ref().map(|(_, created)| *created)
    }

    /// What is wrong with it.
    pub const fn damage(&self) -> CheckpointDamage {
        self.damage
    }

    /// What is wrong with it and what to do, in the reader's words.
    pub const fn problem(&self) -> &'static str {
        self.damage.problem()
    }

    /// The store's own account of what it found, for the Console.
    pub fn detail(&self) -> &str {
        &self.detail
    }
}

#[derive(Debug, Clone, Default)]
pub struct ProjectCheckpointCatalog {
    pub checkpoints: Vec<ProjectCheckpointSummary>,
    pub quarantined: Vec<ProjectCheckpointQuarantine>,
}

impl ProjectCheckpointSummary {
    pub const fn checkpoint_id(&self) -> Uuid {
        self.checkpoint_id
    }

    /// The key of its manifest in the browser's records; none for a
    /// checkpoint kept on disk.
    pub fn record_key(&self) -> Option<&str> {
        self.locator.record_keys().map(|(manifest, _)| manifest)
    }

    pub fn project_name(&self) -> &str {
        &self.project_name
    }

    pub fn project_id(&self) -> &str {
        &self.project_id
    }

    pub const fn project_revision(&self) -> u64 {
        self.project_revision
    }

    pub const fn reason(&self) -> ProjectCheckpointReason {
        self.reason
    }

    pub const fn snapshot_byte_len(&self) -> u64 {
        self.snapshot_byte_len
    }

    /// The bytes of the results it reads, some of which other checkpoints
    /// may read too.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn results_bytes(&self) -> u64 {
        self.results.iter().map(|results| results.bytes).sum()
    }

    pub const fn created_unix_ms(&self) -> u64 {
        self.created_unix_ms
    }

    pub const fn snapshot_digest(&self) -> ContentDigest {
        self.snapshot_digest
    }

    pub const fn pinned(&self) -> bool {
        self.pinned
    }

    /// The save of the project a browser autosave was written over.
    pub const fn saved_generation(&self) -> Option<u64> {
        self.saved_generation
    }

    /// The saved design a desktop autosave was made over.
    pub const fn saved_design(&self) -> Option<ContentDigest> {
        self.saved_design
    }

    /// Whether the window that wrote this autosave runs and still keeps it.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn writer_is_running(&self) -> bool {
        self.written_in()
            .is_some_and(|(folder, writer)| writer::is_running(folder, writer))
    }

    /// The folder an autosave was written in, and the window that wrote it.
    #[cfg(not(target_arch = "wasm32"))]
    fn written_in(&self) -> Option<(&Path, Uuid)> {
        let (manifest, _) = self.locator.files()?;
        Some((manifest.parent()?, self.writer?))
    }

    /// The checkpoint's name in a list: its reason.
    pub const fn title(&self) -> &str {
        self.reason.label()
    }

    /// Its name and when it was taken, for a quarantine of it.
    fn named(&self) -> Option<(String, u64)> {
        Some((self.title().to_owned(), self.created_unix_ms))
    }

    pub const fn retention(&self) -> CheckpointRetention {
        // A save removes every autosave, so an autosave held from
        // retention is the one a recovery keeps, never one kept for good.
        if self.pinned && matches!(self.reason, ProjectCheckpointReason::Autosave) {
            CheckpointRetention::ForRecovery
        } else if matches!(self.reason, ProjectCheckpointReason::Autosave) {
            CheckpointRetention::UntilNextSave
        } else {
            CheckpointRetention::WithinBudget
        }
    }
}

/// The open project as a checkpoint holds it: each library kept in a folder
/// of its own by its reference, with every edit to its files not yet saved
/// there, and the model being edited with changes not saved.
pub fn checkpoint_snapshot(
    state: &dyn LifecycleSource,
) -> Result<ProjectSnapshot, crate::workbench::lifecycle::project_lifecycle::ProjectLifecycleError>
{
    let mut project = crate::workbench::lifecycle::project_lifecycle::snapshot(state)?;
    let model = state.lifecycle_view().model;
    model.hold_unsaved_library_files(&mut project.file);
    project
        .file
        .unsaved_model_edit
        .clone_from(&model.unsaved_model_edit);
    Ok(project)
}

/// How a document of the open project stands against a checkpoint's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DifferenceKind {
    /// In both, with different content.
    Changed,
    /// Only in the open project: added since the checkpoint.
    Added,
    /// Only in the checkpoint: removed since.
    Removed,
}

impl DifferenceKind {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Changed => "Changed",
            Self::Added => "Added since",
            Self::Removed => "Removed since",
        }
    }
}

/// One document in which the open project and a checkpoint differ.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocumentDifference {
    pub document: crate::workbench::lifecycle::project_lifecycle::ProjectDocumentId,
    pub kind: DifferenceKind,
}

/// The documents in which `current` differs from `other`, by the
/// fingerprints the unsaved-work answer is made of, in document order, then
/// those whose unsaved edits to a library kept in a folder of its own
/// differ, then the model catalog where the model being edited with changes
/// not saved differs.
pub fn differences_between(
    current: &ProjectSnapshot,
    other: &ProjectSnapshot,
) -> Result<Vec<DocumentDifference>, String> {
    let mut edited = library_edit_differences(&current.file, &other.file);
    if current.file.unsaved_model_edit != other.file.unsaved_model_edit {
        edited
            .push(crate::workbench::lifecycle::project_lifecycle::ProjectDocumentId::ModelCatalog);
    }
    let current = rspice_project::registry::document_fingerprints(&current.file)
        .map_err(|error| format!("the open project could not be compared: {error}"))?;
    let other = rspice_project::registry::document_fingerprints(&other.file)
        .map_err(|error| format!("the checkpoint could not be compared: {error}"))?;
    let mut differences = current
        .differing_documents(&other)
        .into_iter()
        .map(|document| {
            let kind = match (current.contains(&document), other.contains(&document)) {
                (true, true) => DifferenceKind::Changed,
                (true, false) => DifferenceKind::Added,
                (false, _) => DifferenceKind::Removed,
            };
            DocumentDifference { document, kind }
        })
        .collect::<Vec<_>>();
    for document in edited {
        if !differences
            .iter()
            .any(|difference| difference.document == document)
        {
            differences.push(DocumentDifference {
                document,
                kind: DifferenceKind::Changed,
            });
        }
    }
    Ok(differences)
}

/// The documents whose unsaved edits to a library kept in a folder of its
/// own differ between two projects as checkpoints hold them: a file edited
/// on one side only, or edited otherwise on each. Its folder holds the
/// other side's, so each is Changed. A cellview is a document of its own; a
/// library's or a cell's own file belongs to the project's configuration.
fn library_edit_differences(
    current: &rspice_project::ProjectFile,
    other: &rspice_project::ProjectFile,
) -> Vec<crate::workbench::lifecycle::project_lifecycle::ProjectDocumentId> {
    use crate::workbench::lifecycle::project_lifecycle::ProjectDocumentId;
    let edits = |file: &rspice_project::ProjectFile| {
        file.unsaved_library_files
            .iter()
            .map(|edit| {
                (
                    (edit.library.clone(), edit.file.clone()),
                    edit.edited_digest(),
                )
            })
            .collect::<std::collections::BTreeMap<_, _>>()
    };
    let (current, other) = (edits(current), edits(other));
    let mut documents = Vec::new();
    for key in current.keys().chain(other.keys()) {
        if current.get(key) == other.get(key) {
            continue;
        }
        let (library, file) = key;
        let document = match (file.cell_name(), file.view_name()) {
            (Some(cell), Some(view)) => {
                ProjectDocumentId::CellView(crate::state::CellViewRef::new(library, cell, view))
            }
            _ => ProjectDocumentId::ProjectConfiguration,
        };
        if !documents.contains(&document) {
            documents.push(document);
        }
    }
    documents
}

#[cfg(any(test, target_arch = "wasm32"))]
fn prepare_checkpoint(
    state: &dyn LifecycleSource,
    reason: ProjectCheckpointReason,
) -> Result<(ProjectCheckpointManifest, String), String> {
    let (project, created_unix_ms) = snapshot_now(state)?;
    seal_checkpoint(&project, reason, created_unix_ms)
}

/// The open project read off the model, and when: a clock that cannot date
/// the checkpoint stops it before anything is read or written.
fn snapshot_now(state: &dyn LifecycleSource) -> Result<(ProjectSnapshot, u64), String> {
    let created_unix_ms = crate::time_compat::checked_unix_time_ms()
        .map_err(|error| format!("Project checkpoint could not be timestamped: {error}"))?;
    let project = checkpoint_snapshot(state)
        .map_err(|error| format!("project checkpoint snapshot failed: {error}"))?;
    Ok((project, created_unix_ms))
}

/// The manifest and exact bytes a checkpoint of `project` is written as.
fn seal_checkpoint(
    project: &ProjectSnapshot,
    reason: ProjectCheckpointReason,
    created_unix_ms: u64,
) -> Result<(ProjectCheckpointManifest, String), String> {
    project
        .file
        .validate()
        .map_err(|error| format!("project checkpoint is invalid: {error}"))?;
    let serialized = crate::io::project_io::serialize_project_file(project)
        .map_err(|error| format!("project checkpoint serialization failed: {error}"))?;
    let bytes = serialized.as_bytes();
    let project_id = project.file.workspace.project.id().to_string();
    let checkpoint_id = Uuid::new_v4();
    let snapshot_name = format!("{created_unix_ms}-{checkpoint_id}{SNAPSHOT_SUFFIX}");
    let manifest = ProjectCheckpointManifest {
        schema_version: MANIFEST_SCHEMA_VERSION,
        checkpoint_id,
        project_id: project_id.clone(),
        project_name: project.file.workspace.project.name().to_owned(),
        project_revision: project.file.workspace.project.revision().get(),
        reason,
        created_unix_ms,
        pinned: false,
        snapshot_digest: digest(bytes),
        snapshot_byte_len: bytes.len().try_into().unwrap_or(u64::MAX),
        snapshot_name,
        saved_generation: None,
        saved_design: None,
        writer: None,
        #[cfg(not(target_arch = "wasm32"))]
        results: Vec::new(),
    };

    validate_manifest(&manifest)?;
    Ok((manifest, serialized))
}

#[cfg(not(target_arch = "wasm32"))]
pub fn create(
    state: &mut dyn LifecycleSourceMut,
    reason: ProjectCheckpointReason,
) -> Result<ProjectCheckpointSummary, String> {
    let state = &mut state.lifecycle_parts();
    let created = capture(state, reason)?.publish()?;
    if let Some(warning) = created.retention_warning {
        state.model.record(
            crate::diagnostics::LogSeverity::Warning,
            crate::diagnostics::LogSource::Studio,
            warning,
        );
    }
    Ok(created.summary)
}

/// A checkpoint of the open project read off the model. Writing it is work
/// for a background thread: nothing here holds the model.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug)]
pub struct CheckpointCapture {
    project: ProjectSnapshot,
    reason: ProjectCheckpointReason,
    created_unix_ms: u64,
    places: CheckpointPlaces,
    budget_bytes: u64,
    autosave: AutosaveOrigin,
}

/// Where an autosave comes from: the saved design it is made over, the window
/// writing it, once it has written one, and that window's older autosaves,
/// which it replaces.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug, Default)]
pub struct AutosaveOrigin {
    pub saved_design: Option<ContentDigest>,
    pub writer: Option<std::sync::Arc<AutosaveWriter>>,
    pub superseded: Vec<ProjectCheckpointSummary>,
}

/// What writing a checkpoint left: the checkpoint, the window that wrote it
/// when it is an autosave, whether the project's file is gone from its place,
/// the project's checkpoints as read back after it, and a retention failure
/// that did not undo it.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug)]
pub struct CheckpointCreated {
    pub summary: ProjectCheckpointSummary,
    pub writer: Option<std::sync::Arc<AutosaveWriter>>,
    pub file_gone: bool,
    pub catalog: Result<ProjectCheckpointCatalog, String>,
    pub retention_warning: Option<String>,
}

#[cfg(not(target_arch = "wasm32"))]
pub fn capture(
    state: &dyn LifecycleSource,
    reason: ProjectCheckpointReason,
) -> Result<CheckpointCapture, String> {
    let (project, created_unix_ms) = snapshot_now(state)?;
    let model = state.lifecycle_view().model;
    Ok(CheckpointCapture {
        project,
        reason,
        created_unix_ms,
        places: checkpoint_places(model),
        budget_bytes: budget_bytes(model),
        autosave: AutosaveOrigin::default(),
    })
}

/// The disk space automatic checkpoints are kept inside, as the Preferences
/// set it.
pub fn budget_bytes(model: &Model) -> u64 {
    u64::from(
        model.preferences.scalar(
            rspice_app_state::workbench::preferences::ScalarPreference::CheckpointBudgetMib,
        ),
    ) * MIB
}

#[cfg(not(target_arch = "wasm32"))]
impl CheckpointCapture {
    /// This checkpoint as an autosave of `origin`.
    #[must_use]
    pub fn from_window(mut self, origin: AutosaveOrigin) -> Self {
        self.autosave = origin;
        self
    }

    /// Write the checkpoint and read it back, then drop what retention no
    /// longer keeps and list what is left.
    pub fn publish(self) -> Result<CheckpointCreated, String> {
        let (mut manifest, serialized) =
            seal_checkpoint(&self.project, self.reason, self.created_unix_ms)?;
        let directory = self.places.to_write()?;
        let mut writer = None;
        if self.reason == ProjectCheckpointReason::Autosave {
            prepare_directory(&directory)?;
            let window = self
                .autosave
                .writer
                .filter(|window| window.writes_in(&directory))
                .unwrap_or_else(|| AutosaveWriter::begin(&directory, self.created_unix_ms).into());
            manifest.saved_design = self.autosave.saved_design;
            manifest.writer = Some(window.id());
            writer = Some(window);
        }
        let summary = write_checkpoint(&directory, manifest, &serialized, &self.project)?;
        let mut failures = Vec::new();
        for older in &self.autosave.superseded {
            remove_listed(older, &mut failures);
        }
        if let Err(error) = joined(failures) {
            log::warn!("an autosave this one replaces was not removed: {error}");
        }
        // Retention runs only after the new manifest is committed and
        // verified. A cleanup failure never invalidates the new checkpoint.
        let retention_warning =
            prune_retention(&directory, &summary.project_id, self.budget_bytes)
                .err()
                .map(|error| {
                    format!(
                        "The project checkpoint was created, but older checkpoints were not all removed: {error}"
                    )
                });
        let catalog = self.places.list(&summary.project_id);
        Ok(CheckpointCreated {
            summary,
            writer,
            file_gone: self
                .places
                .file
                .as_deref()
                .is_some_and(|file| !file.exists()),
            catalog,
            retention_warning,
        })
    }
}

/// Write `manifest`, the checkpoint of `project` encoded as `serialized`, in
/// the recovery folder at `directory`, with the results it reads kept there
/// first: the checkpoint outlives the run's own store.
#[cfg(not(target_arch = "wasm32"))]
fn write_checkpoint(
    directory: &Path,
    mut manifest: ProjectCheckpointManifest,
    serialized: &str,
    project: &ProjectSnapshot,
) -> Result<ProjectCheckpointSummary, String> {
    let segments = project.file.simulation_results.stored_segments();
    let (kept, held) = results::keep(directory, segments)?;
    manifest.results = kept;
    let written = publish_native(directory, &manifest, serialized.as_bytes());
    drop(held);
    written
}

/// Where the open project's checkpoints are listed from, read off the
/// model. Listing them is work for a background thread.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug, Clone)]
pub struct CheckpointListing {
    places: CheckpointPlaces,
    project_id: String,
}

#[cfg(not(target_arch = "wasm32"))]
pub fn listing(model: &Model) -> Result<CheckpointListing, String> {
    Ok(CheckpointListing {
        places: checkpoint_places(model),
        project_id: model.workspace.content.project.id().to_string(),
    })
}

#[cfg(not(target_arch = "wasm32"))]
impl CheckpointListing {
    /// The project's checkpoints, each from its manifest.
    pub fn list(&self) -> Result<ProjectCheckpointCatalog, String> {
        self.places.list(&self.project_id)
    }
}

#[cfg(target_arch = "wasm32")]
pub fn start_create(
    state: &dyn LifecycleSource,
    reason: ProjectCheckpointReason,
    complete: impl FnOnce(Result<ProjectCheckpointSummary, String>) + 'static,
) -> Result<(), String> {
    let (manifest, serialized) = prepare_checkpoint(state, reason)?;
    let budget = budget_bytes(state.lifecycle_view().model);
    let (manifest_key, snapshot_key) = browser_keys(&manifest);
    let prefix = browser_project_prefix(&manifest.project_id);
    let manifest_json = serde_json::to_string(&manifest)
        .map_err(|error| format!("project checkpoint manifest serialization failed: {error}"))?;
    let manifest_for_completion = manifest.clone();
    let manifest_key_for_completion = manifest_key.clone();
    let snapshot_key_for_completion = snapshot_key.clone();
    crate::workbench::lifecycle::project_lifecycle::start_browser_checkpoint_publish(
        prefix,
        manifest_key,
        snapshot_key,
        serialized.into_bytes(),
        manifest_json,
        move |stored| browser_retention_removals(stored, budget, false),
        move |result| {
            complete(result.and_then(|()| {
                summary_from_manifest(
                    manifest_for_completion,
                    ProjectCheckpointLocator::Browser {
                        manifest_key: manifest_key_for_completion,
                        snapshot_key: snapshot_key_for_completion,
                    },
                )
            }));
        },
    );
    Ok(())
}

#[cfg(not(target_arch = "wasm32"))]
pub fn list(model: &Model) -> Result<ProjectCheckpointCatalog, String> {
    listing(model)?.list()
}

#[cfg(not(target_arch = "wasm32"))]
pub fn load(summary: &ProjectCheckpointSummary) -> Result<ProjectSnapshot, String> {
    let (manifest, _) = summary.locator.files().ok_or(KEPT_IN_THE_BROWSER)?;
    if let Some(directory) = manifest.parent() {
        rspice_formats::project_results::keep_segments_in(&results::folder(directory));
    }
    let bytes = read_snapshot_bytes(summary)?;
    validate_snapshot_bytes(summary, &bytes)
}

/// Whether the checkpoint reads back intact, without opening it.
#[cfg(not(target_arch = "wasm32"))]
pub fn verify(summary: &ProjectCheckpointSummary) -> Result<(), String> {
    validate_snapshot_bytes(summary, &read_snapshot_bytes(summary)?).map(drop)
}

/// The name a checkpoint saved as a new project is offered under: the
/// project's, said to be recovered, with the revision it was taken at.
pub fn recovery_copy_file_name(summary: &ProjectCheckpointSummary) -> String {
    let base = summary
        .project_name()
        .chars()
        .map(|character| {
            if character.is_alphanumeric() || matches!(character, '-' | '_') {
                character
            } else {
                '-'
            }
        })
        .collect::<String>();
    format!(
        "{}-recovered-r{}.rspiceproj",
        base.trim_matches('-'),
        summary.project_revision()
    )
}

/// The checkpoint's project as a new project at `destination`. Each library
/// path written relative to the project's folder is rewritten to name the
/// same folder from the copy's, and the unsaved edits to those libraries
/// come along, to be put back when the copy opens. The Verilog-A text it
/// holds is what the reader asked for, so it is held over whatever its files
/// hold now. The published page and the project of the cloud stay with the
/// file the checkpoint was taken of.
#[cfg(not(target_arch = "wasm32"))]
fn recovery_copy(
    summary: &ProjectCheckpointSummary,
    destination: &Path,
) -> Result<ProjectSnapshot, String> {
    let mut project = load(summary)?;
    if let (Some(from), Some(to)) = (checkpoint_project_folder(summary), destination.parent()) {
        project
            .file
            .rebase_library_references(&from, to)
            .map_err(|error| format!("the recovery copy's library paths: {error}"))?;
    }
    project.file.workspace.project = project
        .file
        .workspace
        .project
        .fork_copy_at(destination.to_path_buf());
    project
        .file
        .workspace
        .project_sources
        .hold_texts_over_disk();
    project.file.workspace.leave_file();
    Ok(project)
}

/// The folder of the project file a checkpoint was taken of: the one its
/// recovery folder sits in. None for a project that had no file.
#[cfg(not(target_arch = "wasm32"))]
fn checkpoint_project_folder(summary: &ProjectCheckpointSummary) -> Option<PathBuf> {
    let (_, snapshot) = summary.locator.files()?;
    let recovery = snapshot.parent()?;
    recovery
        .file_name()?
        .to_str()?
        .ends_with(CHECKPOINT_DIRECTORY_SUFFIX)
        .then(|| recovery.parent().map(Path::to_path_buf))
        .flatten()
}

#[cfg(not(target_arch = "wasm32"))]
fn recovery_copy_text(project: &ProjectSnapshot) -> Result<Vec<u8>, String> {
    let serialized = crate::io::project_io::serialize_project_file(project)
        .map_err(|error| format!("recovery copy serialization failed: {error}"))?;
    Ok(serialized.into_bytes())
}

#[cfg(not(target_arch = "wasm32"))]
pub fn publish_recovery_copy(
    summary: &ProjectCheckpointSummary,
    destination: &Path,
) -> Result<(), String> {
    let project = recovery_copy(summary, destination)?;
    let bytes = recovery_copy_text(&project)?;
    let expected = crate::io::durable_file::observe_expected_content(destination)
        .map_err(|error| format!("the chosen file could not be checked: {error}"))?;
    if !matches!(expected, crate::io::durable_file::ExpectedContent::Missing) {
        return Err("a file with that name is already there; choose another name".to_owned());
    }
    // The copy reads its results from beside it, as a saved project does.
    crate::io::result_segments::keep_segments_and_write(
        project.file.simulation_results.stored_segments(),
        destination,
        |error| error,
        || {
            crate::io::durable_file::compare_exchange_bytes(destination, expected, &bytes)
                .map_err(|error| format!("recovery copy publication failed: {error}"))
        },
    )
}

fn validate_snapshot_bytes(
    summary: &ProjectCheckpointSummary,
    bytes: &[u8],
) -> Result<ProjectSnapshot, String> {
    if bytes.len() as u64 != summary.snapshot_byte_len || digest(bytes) != summary.snapshot_digest {
        return Err("project checkpoint bytes do not match their integrity manifest".to_owned());
    }
    let text = std::str::from_utf8(bytes)
        .map_err(|error| format!("project checkpoint is not valid UTF-8: {error}"))?;
    let project = crate::io::project_io::load_project_text(text, None)
        .map_err(|error| format!("project checkpoint cannot be restored: {error}"))?;
    if project.file.workspace.project.id().to_string() != summary.project_id
        || project.file.workspace.project.revision().get() != summary.project_revision
        || project.file.workspace.project.name() != summary.project_name
    {
        return Err("project checkpoint identity does not match its manifest".to_owned());
    }
    Ok(project)
}

fn digest(bytes: &[u8]) -> ContentDigest {
    ContentDigest::from_bytes(Sha256::digest(bytes).into())
}

fn validate_manifest(manifest: &ProjectCheckpointManifest) -> Result<(), String> {
    if manifest.schema_version != MANIFEST_SCHEMA_VERSION {
        return Err(format!(
            "unsupported project checkpoint schema {}",
            manifest.schema_version
        ));
    }
    if manifest.checkpoint_id.is_nil() {
        return Err("project checkpoint identity must not be nil".to_owned());
    }
    if Uuid::parse_str(&manifest.project_id).is_err()
        || Uuid::parse_str(&manifest.project_id).is_ok_and(|identity| identity.is_nil())
    {
        return Err("project checkpoint has an invalid project identity".to_owned());
    }
    crate::state::ProjectDescriptor::validate_name(&manifest.project_name)
        .map_err(|error| format!("project checkpoint has an invalid project name: {error}"))?;
    if manifest.project_revision == 0 {
        return Err("project checkpoint has an invalid zero revision".to_owned());
    }
    if manifest.created_unix_ms == 0 {
        return Err("project checkpoint has an invalid creation time".to_owned());
    }
    if manifest.snapshot_byte_len == 0 {
        return Err("project checkpoint snapshot is empty".to_owned());
    }
    let expected_name = format!(
        "{}-{}{}",
        manifest.created_unix_ms, manifest.checkpoint_id, SNAPSHOT_SUFFIX
    );
    if manifest.snapshot_name != expected_name {
        return Err("project checkpoint snapshot name does not match its manifest".to_owned());
    }
    Ok(())
}

fn summary_from_manifest(
    manifest: ProjectCheckpointManifest,
    locator: ProjectCheckpointLocator,
) -> Result<ProjectCheckpointSummary, String> {
    validate_manifest(&manifest)?;
    Ok(ProjectCheckpointSummary {
        checkpoint_id: manifest.checkpoint_id,
        project_id: manifest.project_id,
        project_name: manifest.project_name,
        project_revision: manifest.project_revision,
        reason: manifest.reason,
        created_unix_ms: manifest.created_unix_ms,
        pinned: manifest.pinned,
        snapshot_digest: manifest.snapshot_digest,
        snapshot_byte_len: manifest.snapshot_byte_len,
        saved_generation: manifest.saved_generation,
        saved_design: manifest.saved_design,
        writer: manifest.writer,
        #[cfg(not(target_arch = "wasm32"))]
        results: manifest.results,
        locator,
    })
}

/// The positions in `checkpoints`, sorted newest first, that retention
/// removes. An autosave a recovery keeps is never among them. Of the
/// autosaves the newest of each window stays, so no window's work replaces
/// another's or what a crash left. The other automatic checkpoints are kept
/// newest first while they fit in `budget_bytes`, the newest of them always,
/// and once one does not fit it goes with everything older. A results file
/// more than one of them reads is counted once.
fn retention_removals(checkpoints: &[ProjectCheckpointSummary], budget_bytes: u64) -> Vec<usize> {
    let mut removals = Vec::new();
    let mut autosaves_kept = std::collections::HashSet::new();
    let mut budget_used = 0_u64;
    let mut budget_kept_any = false;
    let mut budget_full = false;
    #[cfg(not(target_arch = "wasm32"))]
    let mut results_counted = std::collections::HashSet::new();
    for (index, checkpoint) in checkpoints.iter().enumerate() {
        match checkpoint.retention() {
            CheckpointRetention::ForRecovery => {}
            CheckpointRetention::UntilNextSave => {
                if !autosaves_kept.insert(checkpoint.writer) {
                    removals.push(index);
                }
            }
            CheckpointRetention::WithinBudget => {
                let used = budget_used.saturating_add(checkpoint.snapshot_byte_len);
                #[cfg(not(target_arch = "wasm32"))]
                let used = checkpoint
                    .results
                    .iter()
                    .filter(|results| results_counted.insert(results.digest))
                    .fold(used, |used, results| used.saturating_add(results.bytes));
                if budget_full || (budget_kept_any && used > budget_bytes) {
                    budget_full = true;
                    removals.push(index);
                } else {
                    budget_used = used;
                    budget_kept_any = true;
                }
            }
        }
    }
    removals
}

/// The manifest in `stored` pinned, when it is still the one `summary` was
/// listed from.
fn pinned_manifest(
    summary: &ProjectCheckpointSummary,
    stored: &[u8],
) -> Result<ProjectCheckpointManifest, String> {
    let mut manifest = serde_json::from_slice::<ProjectCheckpointManifest>(stored)
        .map_err(|error| format!("checkpoint manifest is invalid: {error}"))?;
    if manifest.checkpoint_id != summary.checkpoint_id
        || manifest.snapshot_digest != summary.snapshot_digest
    {
        return Err("the checkpoint changed on disk after it was listed".to_owned());
    }
    manifest.pinned = true;
    validate_manifest(&manifest)?;
    Ok(manifest)
}

/// Delete a checkpoint: its manifest first, so it is no longer listed, then
/// its snapshot and the results only it kept.
#[cfg(not(target_arch = "wasm32"))]
pub fn delete(summary: &ProjectCheckpointSummary) -> Result<(), String> {
    let (manifest, _) = summary.locator.files().ok_or(KEPT_IN_THE_BROWSER)?;
    let mut failures = Vec::new();
    remove_listed(summary, &mut failures);
    if let Some(directory) = manifest.parent() {
        results::remove_unread(directory);
    }
    joined(failures)
}

/// Remove a listed checkpoint, its manifest first, so it stops being listed,
/// and with an autosave a crash left the lock file of the window that wrote
/// it. The results only it read stay for [`results::remove_unread`].
#[cfg(not(target_arch = "wasm32"))]
fn remove_listed(checkpoint: &ProjectCheckpointSummary, failures: &mut Vec<String>) {
    if let Some((manifest, snapshot)) = checkpoint.locator.files() {
        remove_artifacts([manifest.as_path(), snapshot.as_path()], failures);
    }
    if let Some((folder, writer)) = checkpoint.written_in() {
        writer::forget(folder, writer);
    }
}

/// The autosaves a save leaves nothing in: those written `before` it, but for
/// the ones of another window than `window` that still runs. A save written
/// while the reader goes on working retires only those older than what it
/// wrote: a newer draft can be kept while the file is being written.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug, Clone, Copy)]
pub(super) struct SavedAutosaves {
    pub before: u64,
    pub window: Option<Uuid>,
}

/// Bring the project's checkpoints up to a save that has been written.
///
/// `project_path` is where the project is saved now, `previous_path` where it
/// was saved before (none for a first save) and `replaced` the saved version
/// this save wrote over, when the save changed it. The checkpoints kept for
/// the old place follow the project: moved out of the application's data
/// folder, copied from beside the old file. The replaced version is kept as a
/// "Before save" checkpoint. A save leaves no unsaved work, so the autosaves
/// that held it go, as `saved` names them. Returns what could not be done;
/// the save stands either way.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn after_save(
    project_id: &str,
    project_path: Option<&Path>,
    previous_path: Option<&Path>,
    replaced: Option<&ProjectSnapshot>,
    saved: Option<SavedAutosaves>,
    budget: u64,
) -> Result<(), String> {
    let directory = CheckpointPlaces::of(project_path, project_id).to_write()?;
    let previous = CheckpointPlaces::of(previous_path, project_id);
    let mut failures = Vec::new();
    for (from, ours) in previous.each().filter(|(from, _)| **from != directory) {
        if let Err(error) = carry(from, &directory, project_id, ours) {
            failures.push(format!(
                "its checkpoints were not all brought beside it: {error}"
            ));
        }
    }
    if let Some(replaced) = replaced {
        let kept = crate::time_compat::checked_unix_time_ms()
            .map_err(|error| format!("the time could not be read: {error}"))
            .and_then(|now| seal_checkpoint(replaced, ProjectCheckpointReason::Save, now))
            .and_then(|(manifest, serialized)| {
                write_checkpoint(&directory, manifest, &serialized, replaced)
            });
        if let Err(error) = kept {
            failures.push(format!("the version it replaced was not kept: {error}"));
        }
    }
    if let Some(saved) = saved {
        match list_directory(&directory, project_id) {
            Ok(catalog) => {
                for checkpoint in catalog.checkpoints.iter().filter(|checkpoint| {
                    checkpoint.reason == ProjectCheckpointReason::Autosave
                        && checkpoint.created_unix_ms < saved.before
                        && ((saved.window.is_some() && checkpoint.writer == saved.window)
                            || !checkpoint.writer_is_running())
                }) {
                    remove_listed(checkpoint, &mut failures);
                }
            }
            Err(error) => failures.push(error),
        }
    }
    if let Err(error) = prune_retention(&directory, project_id, budget) {
        failures.push(format!("older checkpoints were not all removed: {error}"));
    }
    joined(failures)
}

/// Keep the project in the file at `path` as a checkpoint, before another
/// version of it takes its place. A sentence says why it was not kept.
#[cfg(not(target_arch = "wasm32"))]
pub fn before_replacing(path: &Path, budget: u64) -> Result<(), String> {
    let kept = super::project_lifecycle::read_native_binding(path)
        .map_err(|error| error.to_string())
        .and_then(|(project, _)| {
            let id = project.file.workspace.project.id().to_string();
            after_save(&id, Some(path), Some(path), Some(&project), None, budget)
        });
    kept.map_err(|error| {
        format!("RSpice could not keep the version that is on this computer: {error}.")
    })
}

/// Keep the saved version of the open project as a checkpoint, before another
/// version of it takes its place. A sentence says why it was not kept.
#[cfg(target_arch = "wasm32")]
pub fn before_replacing(
    model: &Model,
    saved: &ProjectSnapshot,
) -> impl Future<Output = Result<(), String>> + 'static {
    let sealed = sealed_for_browser(saved);
    let project_id = model.workspace.content.project.id().to_string();
    let budget = budget_bytes(model);
    async move {
        let kept = match sealed {
            Ok((manifest, snapshot, manifest_json)) => {
                let (manifest_key, snapshot_key) = browser_keys(&manifest);
                crate::workbench::lifecycle::project_lifecycle::publish_browser_checkpoint(
                    &browser_project_prefix(&project_id),
                    &manifest_key,
                    &snapshot_key,
                    &snapshot,
                    &manifest_json,
                    move |stored| browser_retention_removals(stored, budget, false),
                )
                .await
            }
            Err(error) => Err(error),
        };
        kept.map_err(|error| {
            format!("RSpice could not keep the version that is in this browser: {error}.")
        })
    }
}

/// A checkpoint of `project` as it is before a Save: what describes it, its
/// bytes, and the description as text.
#[cfg(target_arch = "wasm32")]
fn sealed_for_browser(
    project: &ProjectSnapshot,
) -> Result<(ProjectCheckpointManifest, Vec<u8>, String), String> {
    let now = crate::time_compat::checked_unix_time_ms()
        .map_err(|error| format!("the time could not be read: {error}"))?;
    let (manifest, serialized) = seal_checkpoint(project, ProjectCheckpointReason::Save, now)?;
    let manifest_json = serde_json::to_string(&manifest)
        .map_err(|error| format!("project checkpoint manifest serialization failed: {error}"))?;
    Ok((manifest, serialized.into_bytes(), manifest_json))
}

/// Copy the project's checkpoints in `from` into `to`, each snapshot and the
/// results it reads before its manifest so a checkpoint is never listed
/// before what it holds is there, and when `remove` is set delete each from
/// `from` once its copy is in place. A checkpoint whose bytes no longer match
/// its manifest stays where it is.
#[cfg(not(target_arch = "wasm32"))]
fn carry(from: &Path, to: &Path, project_id: &str, remove: bool) -> Result<(), String> {
    let catalog = list_directory(from, project_id)?;
    if catalog.checkpoints.is_empty() {
        return Ok(());
    }
    prepare_directory(to)?;
    let mut failures = Vec::new();
    for checkpoint in &catalog.checkpoints {
        let Some((manifest, snapshot)) = checkpoint.locator.files() else {
            continue;
        };
        let copied = (|| {
            let bytes = read_snapshot_bytes(checkpoint)?;
            if bytes.len() as u64 != checkpoint.snapshot_byte_len
                || digest(&bytes) != checkpoint.snapshot_digest
            {
                return Err("its bytes do not match its integrity manifest".to_owned());
            }
            let manifest_bytes = std::fs::read(manifest)
                .map_err(|error| format!("its manifest could not be read: {error}"))?;
            let (Some(snapshot_name), Some(manifest_name)) =
                (snapshot.file_name(), manifest.file_name())
            else {
                return Err("its files have no names".to_owned());
            };
            let target_manifest = to.join(manifest_name);
            if target_manifest.exists() {
                return Ok(());
            }
            let target_snapshot = to.join(snapshot_name);
            if !target_snapshot.exists() {
                publish_new_private_file(&target_snapshot, &bytes)
                    .map_err(|error| format!("its snapshot could not be copied: {error}"))?;
            }
            let segments = checkpoint
                .results
                .iter()
                .map(|results| results.stored_in(from))
                .collect();
            let (_, held) = results::keep(to, segments)?;
            let written = publish_new_private_file(&target_manifest, &manifest_bytes)
                .map_err(|error| format!("its manifest could not be copied: {error}"));
            drop(held);
            written
        })();
        match copied {
            Ok(()) if remove => remove_listed(checkpoint, &mut failures),
            Ok(()) => {}
            Err(error) => {
                failures.push(format!("checkpoint {}: {error}", checkpoint.checkpoint_id))
            }
        }
    }
    crate::io::durable_file::sync_parent_of(&to.join("checkpoint"))
        .map_err(|error| format!("the checkpoint folder could not be synchronized: {error}"))?;
    if remove {
        // Only an emptied folder goes; anything set aside in it stays.
        results::remove_unread(from);
        writer::remove_if_empty(from);
    }
    joined(failures)
}

#[cfg(not(target_arch = "wasm32"))]
fn joined(failures: Vec<String>) -> Result<(), String> {
    if failures.is_empty() {
        Ok(())
    } else {
        Err(failures.join("; "))
    }
}

fn sort_newest_first(checkpoints: &mut [ProjectCheckpointSummary]) {
    checkpoints.sort_by(|left, right| {
        right
            .created_unix_ms
            .cmp(&left.created_unix_ms)
            .then_with(|| right.checkpoint_id.cmp(&left.checkpoint_id))
    });
}

#[cfg(not(target_arch = "wasm32"))]
fn checkpoint_places(model: &Model) -> CheckpointPlaces {
    let project = &model.workspace.content.project;
    CheckpointPlaces::of(project.path.as_deref(), &project.id().to_string())
}

/// The folders a project's checkpoints are kept in: beside its file and
/// named for it once it is saved, and under the application's data folder,
/// named for the project, while it has no file or the folder of its file is
/// gone. Every manifest names its project, so a folder shared by mistake
/// never mixes two projects' lists.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug, Clone)]
struct CheckpointPlaces {
    file: Option<PathBuf>,
    beside: Option<PathBuf>,
    ours: Result<PathBuf, String>,
}

#[cfg(not(target_arch = "wasm32"))]
impl CheckpointPlaces {
    fn of(project_path: Option<&Path>, project_id: &str) -> Self {
        Self {
            file: project_path.map(Path::to_path_buf),
            beside: project_path.and_then(beside_file),
            ours: unsaved_root().map(|root| root.join(project_id)),
        }
    }

    /// Where a checkpoint written now goes. The folder of a project moved or
    /// renamed since it was opened is not made again: what was written there
    /// would be found by nobody.
    fn to_write(&self) -> Result<PathBuf, String> {
        match &self.beside {
            Some(beside) if beside.parent().is_some_and(Path::is_dir) => Ok(beside.clone()),
            _ => self.ours.clone(),
        }
    }

    /// Each folder checkpoints may be in, and whether it is the
    /// application's own.
    fn each(&self) -> impl Iterator<Item = (&PathBuf, bool)> {
        let beside = self.beside.iter().map(|folder| (folder, false));
        beside.chain(self.ours.iter().map(|folder| (folder, true)))
    }

    /// The project's checkpoints, wherever they are.
    fn list(&self, project_id: &str) -> Result<ProjectCheckpointCatalog, String> {
        let mut catalog = ProjectCheckpointCatalog::default();
        for (folder, _) in self.each() {
            let found = list_directory(folder, project_id)?;
            catalog.checkpoints.extend(found.checkpoints);
            catalog.quarantined.extend(found.quarantined);
        }
        sort_newest_first(&mut catalog.checkpoints);
        Ok(catalog)
    }
}

/// The recovery folder beside the project file at `path`, named for it.
#[cfg(not(target_arch = "wasm32"))]
fn beside_file(path: &Path) -> Option<PathBuf> {
    let mut name = path.file_stem().filter(|stem| !stem.is_empty())?.to_owned();
    name.push(CHECKPOINT_DIRECTORY_SUFFIX);
    std::path::absolute(path.with_file_name(name)).ok()
}

/// Where the checkpoints of projects with no file in its place are kept.
#[cfg(not(target_arch = "wasm32"))]
pub fn unsaved_root() -> Result<PathBuf, String> {
    // A test never keeps anything among the reader's own recovery files.
    #[cfg(any(test, feature = "test-support"))]
    return Ok(UNSAVED_ROOT.with(|root| {
        root.borrow_mut()
            .get_or_insert_with(|| {
                std::env::temp_dir().join(format!("rspice-test-recovery-{}", Uuid::new_v4()))
            })
            .clone()
    }));
    #[cfg(not(any(test, feature = "test-support")))]
    dirs::data_local_dir()
        .map(|path| path.join("RSpice").join("recovery"))
        .ok_or_else(|| "no durable local recovery directory is available".to_owned())
}

#[cfg(all(any(test, feature = "test-support"), not(target_arch = "wasm32")))]
thread_local! {
    static UNSAVED_ROOT: std::cell::RefCell<Option<PathBuf>> =
        const { std::cell::RefCell::new(None) };
}

/// Keep this thread's unsaved projects' checkpoints under `root` rather than
/// the machine's application data folder, until the guard is dropped.
#[cfg(all(any(test, feature = "test-support"), not(target_arch = "wasm32")))]
#[must_use]
pub fn keep_unsaved_checkpoints_in(root: PathBuf) -> UnsavedCheckpointRoot {
    UnsavedCheckpointRoot(UNSAVED_ROOT.with(|slot| slot.replace(Some(root))))
}

/// Restores where unsaved projects' checkpoints are kept when dropped.
#[cfg(all(any(test, feature = "test-support"), not(target_arch = "wasm32")))]
pub struct UnsavedCheckpointRoot(Option<PathBuf>);

#[cfg(all(any(test, feature = "test-support"), not(target_arch = "wasm32")))]
impl Drop for UnsavedCheckpointRoot {
    fn drop(&mut self) {
        let previous = self.0.take();
        UNSAVED_ROOT.with(|slot| *slot.borrow_mut() = previous);
    }
}

/// Create the checkpoint folder, private to its owner.
#[cfg(not(target_arch = "wasm32"))]
fn prepare_directory(directory: &Path) -> Result<(), String> {
    std::fs::create_dir_all(directory).map_err(|error| {
        format!(
            "project checkpoint directory '{}' could not be created: {error}",
            directory.display()
        )
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(directory, std::fs::Permissions::from_mode(0o700)).map_err(
            |error| {
                format!(
                    "project checkpoint directory '{}' could not be made private: {error}",
                    directory.display()
                )
            },
        )?;
    }
    Ok(())
}

#[cfg(not(target_arch = "wasm32"))]
fn publish_native(
    directory: &Path,
    manifest: &ProjectCheckpointManifest,
    bytes: &[u8],
) -> Result<ProjectCheckpointSummary, String> {
    super::recovery::disk_observation::checkpoint_written();
    prepare_directory(directory)?;
    let snapshot = directory.join(&manifest.snapshot_name);
    let manifest_path = directory.join(format!("{}{}", manifest.checkpoint_id, MANIFEST_SUFFIX));
    if snapshot.exists() || manifest_path.exists() {
        return Err("project checkpoint identity collision; no state was changed".to_owned());
    }

    publish_new_private_file(&snapshot, bytes)
        .map_err(|error| format!("project checkpoint snapshot publication failed: {error}"))?;
    let observed = std::fs::read(&snapshot)
        .map_err(|error| format!("project checkpoint snapshot verification failed: {error}"))?;
    if observed.len() as u64 != manifest.snapshot_byte_len
        || digest(&observed) != manifest.snapshot_digest
    {
        return Err("the written project checkpoint did not match when read back".to_owned());
    }
    let mut manifest_bytes = serde_json::to_vec_pretty(manifest)
        .map_err(|error| format!("project checkpoint manifest serialization failed: {error}"))?;
    manifest_bytes.push(b'\n');
    publish_new_private_file(&manifest_path, &manifest_bytes)
        .map_err(|error| format!("project checkpoint manifest publication failed: {error}"))?;
    crate::io::durable_file::sync_parent_of(&manifest_path)
        .map_err(|error| format!("project checkpoint directory sync failed: {error}"))?;

    summary_from_manifest(
        manifest.clone(),
        ProjectCheckpointLocator::Native {
            manifest: manifest_path,
            snapshot,
        },
    )
}

/// Publish `bytes` as a new file at `path`, readable by its owner only. A
/// checkpoint's files have unique names, so nothing else is written there and
/// nothing but the file is left in the folder.
#[cfg(not(target_arch = "wasm32"))]
fn publish_new_private_file(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        crate::io::durable_file::publish_new_bytes_owner_only(path, bytes)
    }
    #[cfg(not(unix))]
    {
        crate::io::durable_file::publish_new_bytes(path, bytes)
    }
}

/// The checkpoints in `directory` that belong to the project, each from its
/// manifest. A snapshot is only looked at, for being there at the length its
/// manifest records; its bytes are verified when it is used.
#[cfg(not(target_arch = "wasm32"))]
fn list_directory(directory: &Path, project_id: &str) -> Result<ProjectCheckpointCatalog, String> {
    list_directory_for(directory, Some(project_id))
}

/// The newest autosave of each project in the application's recovery folder
/// at `root` that a window which has ended left there, newest first.
#[cfg(not(target_arch = "wasm32"))]
pub fn left_without_a_file(root: &Path) -> Vec<ProjectCheckpointSummary> {
    let mut left = Vec::new();
    for entry in std::fs::read_dir(root).into_iter().flatten().flatten() {
        let name = entry.file_name();
        let Some(id) = name.to_str().filter(|name| Uuid::parse_str(name).is_ok()) else {
            continue;
        };
        match list_directory(&entry.path(), id) {
            Ok(catalog) => left.extend(catalog.checkpoints.into_iter().find(|checkpoint| {
                checkpoint.reason == ProjectCheckpointReason::Autosave
                    && !checkpoint.writer_is_running()
            })),
            Err(error) => log::warn!("{error}"),
        }
    }
    sort_newest_first(&mut left);
    left
}

/// The checkpoints kept beside the project file at `path`, whatever project
/// each names: what can be recovered of a file that will not open, which
/// cannot say who it is.
#[cfg(not(target_arch = "wasm32"))]
pub fn list_beside(path: &Path) -> Result<ProjectCheckpointCatalog, String> {
    beside_file(path).map_or_else(
        || Ok(ProjectCheckpointCatalog::default()),
        |directory| list_directory_for(&directory, None),
    )
}

/// The checkpoints in `directory`, of the project `project_id` names, or of
/// any when it names none.
#[cfg(not(target_arch = "wasm32"))]
fn list_directory_for(
    directory: &Path,
    project_id: Option<&str>,
) -> Result<ProjectCheckpointCatalog, String> {
    super::recovery::disk_observation::checkpoint_directory();
    let entries = match std::fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(ProjectCheckpointCatalog::default());
        }
        Err(error) => {
            return Err(format!(
                "project recovery directory '{}' could not be read: {error}",
                directory.display()
            ));
        }
    };
    let mut checkpoints = Vec::new();
    let mut quarantined = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.ends_with(MANIFEST_SUFFIX))
        {
            continue;
        }
        // A manifest that cannot be read is quarantined, as the browser store
        // does, so the recovery page states it rather than the checkpoint
        // silently not being there.
        let unreadable = |damage: CheckpointDamage, detail: String| ProjectCheckpointQuarantine {
            label: path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| "checkpoint manifest".to_owned()),
            named: None,
            damage,
            detail,
            artifacts: vec![path.clone()],
        };
        let bytes = match std::fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) => {
                quarantined.push(unreadable(
                    CheckpointDamage::Unreadable,
                    format!("checkpoint manifest could not be read: {error}"),
                ));
                continue;
            }
        };
        let manifest = match serde_json::from_slice::<ProjectCheckpointManifest>(&bytes) {
            Ok(manifest) if project_id.is_none_or(|id| manifest.project_id == id) => manifest,
            Ok(_) => continue,
            Err(error) => {
                quarantined.push(unreadable(
                    CheckpointDamage::Record,
                    format!("checkpoint manifest is invalid: {error}"),
                ));
                continue;
            }
        };
        let snapshot = directory.join(&manifest.snapshot_name);
        match summary_from_manifest(
            manifest,
            ProjectCheckpointLocator::Native {
                manifest: path.clone(),
                snapshot,
            },
        ) {
            Ok(summary) => match snapshot_present(&summary) {
                Ok(()) => checkpoints.push(summary),
                Err((damage, detail)) => {
                    quarantined.push(ProjectCheckpointQuarantine {
                        label: summary.checkpoint_id.to_string(),
                        named: summary.named(),
                        damage,
                        detail,
                        artifacts: summary
                            .locator
                            .files()
                            .map(|(manifest, snapshot)| vec![manifest.clone(), snapshot.clone()])
                            .unwrap_or_default(),
                    });
                }
            },
            Err(error) => quarantined.push(ProjectCheckpointQuarantine {
                label: path
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "checkpoint manifest".to_owned()),
                named: None,
                damage: CheckpointDamage::Record,
                detail: error,
                artifacts: vec![path],
            }),
        }
    }
    sort_newest_first(&mut checkpoints);
    quarantined.sort_by(|left, right| right.label.cmp(&left.label));
    Ok(ProjectCheckpointCatalog {
        checkpoints,
        quarantined,
    })
}

/// Whether a listed checkpoint's snapshot is there at the length its
/// manifest records: what a listing can know without reading it.
#[cfg(not(target_arch = "wasm32"))]
fn snapshot_present(summary: &ProjectCheckpointSummary) -> Result<(), (CheckpointDamage, String)> {
    let (_, snapshot) = summary.locator.files().ok_or((
        CheckpointDamage::MissingCopy,
        KEPT_IN_THE_BROWSER.to_owned(),
    ))?;
    super::recovery::disk_observation::file_stat();
    let metadata = std::fs::metadata(snapshot).map_err(|error| {
        (
            CheckpointDamage::MissingCopy,
            format!(
                "project checkpoint snapshot '{}' could not be found: {error}",
                snapshot.display()
            ),
        )
    })?;
    if metadata.len() != summary.snapshot_byte_len {
        return Err((
            CheckpointDamage::ChangedCopy,
            "project checkpoint bytes do not match their integrity manifest".to_owned(),
        ));
    }
    Ok(())
}

#[cfg(not(target_arch = "wasm32"))]
fn read_snapshot_bytes(summary: &ProjectCheckpointSummary) -> Result<Vec<u8>, String> {
    let (_, snapshot) = summary.locator.files().ok_or(KEPT_IN_THE_BROWSER)?;
    super::recovery::disk_observation::project_file();
    std::fs::read(snapshot).map_err(|error| {
        format!(
            "project checkpoint snapshot '{}' could not be read: {error}",
            snapshot.display()
        )
    })
}

/// Remove what retention no longer keeps of the project's checkpoints in
/// `directory`. Artifacts that failed verification are left for the reader:
/// the page lists them and nothing restores from them.
#[cfg(not(target_arch = "wasm32"))]
fn prune_retention(directory: &Path, project_id: &str, budget_bytes: u64) -> Result<(), String> {
    let catalog = list_directory(directory, project_id)?;
    let mut failures = Vec::new();
    for index in retention_removals(&catalog.checkpoints, budget_bytes) {
        remove_listed(&catalog.checkpoints[index], &mut failures);
    }
    results::remove_unread(directory);
    joined(failures)
}

/// Remove each file, the manifest first so a checkpoint stops being listed
/// before its snapshot goes, with the lease an edit of it left; a file
/// already gone is not a failure.
#[cfg(not(target_arch = "wasm32"))]
fn remove_artifacts<'a>(paths: impl IntoIterator<Item = &'a Path>, failures: &mut Vec<String>) {
    for path in paths {
        if let Err(error) = crate::io::durable_file::remove_published(path) {
            failures.push(format!("'{}': {error}", path.display()));
        }
    }
}

/// The manifest keys among `stored`, the project's manifests by key, whose
/// checkpoints retention removes, every autosave first when `drop_autosaves`
/// is set. A manifest that cannot be read is left where it is: the page lists
/// it as set aside.
fn browser_retention_removals(
    stored: Vec<(String, Option<String>)>,
    budget: u64,
    drop_autosaves: bool,
) -> Vec<String> {
    let manifest_key = |checkpoint: &ProjectCheckpointSummary| {
        checkpoint
            .locator
            .record_keys()
            .map_or_else(String::new, |(manifest_key, _)| manifest_key.to_owned())
    };
    let mut checkpoints = stored
        .into_iter()
        .filter_map(|(manifest_key, text)| {
            let manifest = serde_json::from_str::<ProjectCheckpointManifest>(&text?).ok()?;
            let snapshot_key = manifest_key
                .strip_suffix(".manifest")
                .map(|stem| format!("{stem}.snapshot"))?;
            summary_from_manifest(
                manifest,
                ProjectCheckpointLocator::Browser {
                    manifest_key,
                    snapshot_key,
                },
            )
            .ok()
        })
        .collect::<Vec<_>>();
    sort_newest_first(&mut checkpoints);
    let mut removals = Vec::new();
    if drop_autosaves {
        checkpoints.retain(|checkpoint| {
            let autosave = checkpoint.reason == ProjectCheckpointReason::Autosave;
            if autosave {
                removals.push(manifest_key(checkpoint));
            }
            !autosave
        });
    }
    removals.extend(
        retention_removals(&checkpoints, budget)
            .into_iter()
            .map(|index| manifest_key(&checkpoints[index])),
    );
    removals
}

fn browser_keys(manifest: &ProjectCheckpointManifest) -> (String, String) {
    let stem = format!(
        "{}.{:020}.{}",
        browser_project_prefix(&manifest.project_id),
        manifest.created_unix_ms,
        manifest.checkpoint_id
    );
    (format!("{stem}.manifest"), format!("{stem}.snapshot"))
}

fn browser_project_prefix(project_id: &str) -> String {
    format!("{BROWSER_KEY_PREFIX}.{project_id}")
}

/// The project a checkpoint record of the browser's records belongs to, by its key; `None` for a
/// key that names no checkpoint record.
pub fn browser_record_project(key: &str) -> Option<&str> {
    let rest = key.strip_prefix(BROWSER_KEY_PREFIX)?.strip_prefix('.')?;
    let (project, record) = rest.split_once('.')?;
    (!project.is_empty() && !record.is_empty()).then_some(project)
}

/// A checkpoint of the open project read off the model, for the browser's
/// records. Encoding and writing it is work for a browser task: nothing here
/// encodes the project.
#[derive(Debug)]
pub struct RecordsCapture {
    project: ProjectSnapshot,
    reason: ProjectCheckpointReason,
    created_unix_ms: u64,
    budget_bytes: u64,
    saved_generation: Option<u64>,
    superseded: Vec<ProjectCheckpointSummary>,
}

/// Read the open project off the model for a checkpoint kept in the
/// browser's records, written over the save `saved_generation` names.
pub fn capture_for_records(
    state: &dyn LifecycleSource,
    reason: ProjectCheckpointReason,
    saved_generation: Option<u64>,
) -> Result<RecordsCapture, String> {
    let (project, created_unix_ms) = snapshot_now(state)?;
    Ok(RecordsCapture {
        project,
        reason,
        created_unix_ms,
        budget_bytes: budget_bytes(state.lifecycle_view().model),
        saved_generation,
        superseded: Vec::new(),
    })
}

/// What writing a checkpoint to the browser's records left.
#[derive(Debug)]
pub struct RecordsCheckpointWritten {
    pub summary: ProjectCheckpointSummary,
    /// The store was full, and what is kept for less than the project gave
    /// way to it.
    pub gave_way: bool,
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    /// The checkpoints encoded on this thread.
    pub static CHECKPOINT_ENCODINGS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

impl RecordsCapture {
    /// The checkpoints this one replaces: retention drops them once it is
    /// written, and when the browser's storage is full they make room for it
    /// first.
    #[must_use]
    pub fn superseding(mut self, superseded: Vec<ProjectCheckpointSummary>) -> Self {
        self.superseded = superseded;
        self
    }

    /// Encode the checkpoint and write it to `records`, its project before
    /// its manifest, then drop what retention no longer keeps. When the
    /// store is full, room is made and the write tried again: first by the
    /// checkpoints it supersedes, which hold older work and go once it is
    /// written anyway, then by the record `gives_way` names, kept for less
    /// than the project is.
    pub async fn publish(
        self,
        records: &dyn DurableRecords,
        gives_way: Option<(&dyn DurableRecords, &str)>,
    ) -> Result<RecordsCheckpointWritten, String> {
        #[cfg(any(test, feature = "test-support"))]
        CHECKPOINT_ENCODINGS.with(|count| count.set(count.get() + 1));
        let (mut manifest, serialized) =
            seal_checkpoint(&self.project, self.reason, self.created_unix_ms)?;
        manifest.saved_generation = self.saved_generation;
        let (manifest_key, snapshot_key) = browser_keys(&manifest);
        let manifest_text = serde_json::to_string(&manifest).map_err(|error| {
            format!("project checkpoint manifest serialization failed: {error}")
        })?;
        let snapshot = serialized.into_bytes();
        let mut superseded = self.superseded;
        let mut gives_way = gives_way;
        let mut gave_way = false;
        loop {
            match write_checkpoint_records(
                records,
                &manifest_key,
                &snapshot_key,
                &snapshot,
                &manifest_text,
            )
            .await
            {
                Ok(()) => break,
                Err(RecordError::Full) if !superseded.is_empty() => {
                    for older in std::mem::take(&mut superseded) {
                        delete_records(records, &older).await?;
                    }
                }
                Err(RecordError::Full) => {
                    let Some((store, key)) = gives_way.take() else {
                        return Err(RecordError::Full.into());
                    };
                    if store.get(key).await?.is_none() {
                        return Err(RecordError::Full.into());
                    }
                    store.delete(key).await?;
                    gave_way = true;
                }
                Err(error) => return Err(error.into()),
            }
        }
        if let Err(error) = prune_records(records, &manifest.project_id, self.budget_bytes).await {
            log::warn!("the browser's older checkpoints were not all removed: {error}");
        }
        let summary = summary_from_manifest(
            manifest,
            ProjectCheckpointLocator::Browser {
                manifest_key,
                snapshot_key,
            },
        )?;
        Ok(RecordsCheckpointWritten { summary, gave_way })
    }
}

/// Write a checkpoint's project, then its manifest, which makes it listed;
/// a manifest refused takes its project with it.
async fn write_checkpoint_records(
    records: &dyn DurableRecords,
    manifest_key: &str,
    snapshot_key: &str,
    snapshot: &[u8],
    manifest: &str,
) -> Result<(), RecordError> {
    let _writing = CheckpointInFlight::new(snapshot_key);
    records
        .put(snapshot_key, Record::Bytes(snapshot.to_vec()))
        .await?;
    if let Err(error) = records
        .put(manifest_key, Record::Text(manifest.to_owned()))
        .await
    {
        let _ = records.delete(snapshot_key).await;
        return Err(error);
    }
    Ok(())
}

/// Remove the project's checkpoints retention no longer keeps.
async fn prune_records(
    records: &dyn DurableRecords,
    project_id: &str,
    budget: u64,
) -> Result<(), RecordError> {
    let prefix = browser_project_prefix(project_id);
    let mut stored = Vec::new();
    for key in records.keys().await? {
        if key.starts_with(&prefix) && key.ends_with(".manifest") {
            let text = records.get(&key).await?.and_then(Record::into_text);
            stored.push((key, text));
        }
    }
    for manifest_key in browser_retention_removals(stored, budget, false) {
        let _removing = CheckpointInFlight::new(&manifest_key);
        records.delete(&manifest_key).await?;
        if let Some(stem) = manifest_key.strip_suffix(".manifest") {
            records.delete(&format!("{stem}.snapshot")).await?;
        }
    }
    Ok(())
}

/// The project's checkpoints in the browser's records, newest first, each
/// from its manifest. A manifest that does not read, or is not the one its
/// key names, is left out.
pub async fn list_records(
    records: &dyn DurableRecords,
    project_id: &str,
) -> Result<Vec<ProjectCheckpointSummary>, String> {
    let prefix = browser_project_prefix(project_id);
    let mut checkpoints = Vec::new();
    for manifest_key in records.keys().await? {
        if !manifest_key.starts_with(&prefix) || !manifest_key.ends_with(".manifest") {
            continue;
        }
        let Some(text) = records
            .get(&manifest_key)
            .await?
            .and_then(Record::into_text)
        else {
            continue;
        };
        let Ok(manifest) = serde_json::from_str::<ProjectCheckpointManifest>(&text) else {
            continue;
        };
        let (expected_key, snapshot_key) = browser_keys(&manifest);
        if manifest.project_id != project_id || expected_key != manifest_key {
            continue;
        }
        if let Ok(summary) = summary_from_manifest(
            manifest,
            ProjectCheckpointLocator::Browser {
                manifest_key,
                snapshot_key,
            },
        ) {
            checkpoints.push(summary);
        }
    }
    sort_newest_first(&mut checkpoints);
    Ok(checkpoints)
}

/// Every results store segment the project's checkpoints in the browser's
/// records read, by digest: a save keeps them in the project's store beside
/// the ones its file reads, so a checkpoint restored later reads its runs.
/// Refused when a checkpoint cannot be read, so nothing a checkpoint may
/// read is let go of.
pub async fn segments_checkpoints_read(
    records: &dyn DurableRecords,
    project_id: &str,
) -> Result<std::collections::HashSet<[u8; 32]>, String> {
    let mut snapshots = Vec::new();
    for checkpoint in list_records(records, project_id).await? {
        let (_, snapshot_key) = checkpoint
            .locator
            .record_keys()
            .ok_or("a checkpoint of the project is kept on disk")?;
        let bytes = records
            .get(snapshot_key)
            .await?
            .and_then(Record::into_bytes)
            .ok_or("a checkpoint's project is missing from the browser's storage")?;
        snapshots.push(bytes);
    }
    Ok(
        rspice_app_state::state::run_store::named::segments_of_project(
            project_id,
            snapshots.iter().map(Vec::as_slice),
        ),
    )
}

/// A checkpoint's project, read back from the browser's records and
/// verified against its manifest.
pub async fn load_record(
    records: &dyn DurableRecords,
    summary: &ProjectCheckpointSummary,
) -> Result<ProjectSnapshot, String> {
    let (_, snapshot_key) = summary
        .locator
        .record_keys()
        .ok_or("the checkpoint is kept on disk, not in the browser's storage")?;
    let bytes = records
        .get(snapshot_key)
        .await?
        .and_then(Record::into_bytes)
        .ok_or("the checkpoint's project is missing from the browser's storage")?;
    validate_snapshot_bytes(summary, &bytes)
}

/// The checkpoint whose manifest `manifest_key` names in the browser's
/// records, its project read back and verified; `None` when it is no longer
/// there.
pub async fn load_named_record(
    records: &dyn DurableRecords,
    manifest_key: &str,
) -> Result<Option<(ProjectCheckpointSummary, ProjectSnapshot)>, String> {
    let Some(text) = records.get(manifest_key).await?.and_then(Record::into_text) else {
        return Ok(None);
    };
    let manifest = serde_json::from_str::<ProjectCheckpointManifest>(&text)
        .map_err(|error| format!("the checkpoint's manifest does not read: {error}"))?;
    let (expected_key, snapshot_key) = browser_keys(&manifest);
    if expected_key != manifest_key {
        return Err("the checkpoint's manifest is not the one its key names".to_owned());
    }
    let summary = summary_from_manifest(
        manifest,
        ProjectCheckpointLocator::Browser {
            manifest_key: manifest_key.to_owned(),
            snapshot_key,
        },
    )?;
    let snapshot = load_record(records, &summary).await?;
    Ok(Some((summary, snapshot)))
}

/// Delete a checkpoint from the browser's records, its manifest first, so it
/// is no longer listed.
pub async fn delete_records(
    records: &dyn DurableRecords,
    summary: &ProjectCheckpointSummary,
) -> Result<(), String> {
    let (manifest_key, snapshot_key) = summary
        .locator
        .record_keys()
        .ok_or("the checkpoint is kept on disk, not in the browser's storage")?;
    let _removing = CheckpointInFlight::new(snapshot_key);
    records.delete(manifest_key).await?;
    records.delete(snapshot_key).await?;
    Ok(())
}

/// [`pin`] in the browser's records.
pub async fn pin_records(
    records: &dyn DurableRecords,
    summary: &ProjectCheckpointSummary,
) -> Result<(), String> {
    let (manifest_key, _) = summary
        .locator
        .record_keys()
        .ok_or("the checkpoint is kept on disk, not in the browser's storage")?;
    let stored = records
        .get(manifest_key)
        .await?
        .and_then(Record::into_text)
        .ok_or("the checkpoint's manifest is missing from the browser's storage")?;
    let manifest = pinned_manifest(summary, stored.as_bytes())?;
    let text = serde_json::to_string(&manifest)
        .map_err(|error| format!("project checkpoint manifest serialization failed: {error}"))?;
    records.put(manifest_key, Record::Text(text)).await?;
    Ok(())
}

thread_local! {
    /// The snapshot keys of the checkpoints this session is writing or
    /// removing in the browser's records.
    static CHECKPOINTS_IN_FLIGHT: std::cell::RefCell<Vec<String>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// A checkpoint this session is writing or removing in the browser's
/// records, its snapshot and manifest each a write of its own, until this
/// drops: a listing that meets it half written or half removed leaves it
/// out instead of calling it damaged.
pub(crate) struct CheckpointInFlight(String);

impl CheckpointInFlight {
    /// The checkpoint whose snapshot or manifest is stored under `key`.
    pub(crate) fn new(key: &str) -> Self {
        let snapshot_key = key
            .strip_suffix(".manifest")
            .map_or_else(|| key.to_owned(), |stem| format!("{stem}.snapshot"));
        CHECKPOINTS_IN_FLIGHT.with(|keys| keys.borrow_mut().push(snapshot_key.clone()));
        Self(snapshot_key)
    }

    fn holds(snapshot_key: &str) -> bool {
        CHECKPOINTS_IN_FLIGHT.with(|keys| keys.borrow().iter().any(|key| key == snapshot_key))
    }
}

impl Drop for CheckpointInFlight {
    fn drop(&mut self) {
        CHECKPOINTS_IN_FLIGHT.with(|keys| {
            let mut keys = keys.borrow_mut();
            if let Some(index) = keys.iter().position(|key| *key == self.0) {
                keys.swap_remove(index);
            }
        });
    }
}

/// The project's checkpoints in the browser's records, newest first, and
/// those that are damaged: a manifest that does not read or is misfiled, a
/// snapshot missing or changed, a snapshot with no manifest. The keys are
/// read once, so a checkpoint is judged as one moment holds it; one this
/// session is writing or removing is left out while it is half done.
pub async fn catalog_records(
    records: &dyn DurableRecords,
    project_id: &str,
) -> Result<ProjectCheckpointCatalog, String> {
    let prefix = browser_project_prefix(project_id);
    let keys = records
        .keys()
        .await?
        .into_iter()
        .filter(|key| key.starts_with(&prefix))
        .collect::<Vec<_>>();
    let mut accumulator = BrowserCheckpointAccumulator {
        project_id: project_id.to_owned(),
        checkpoints: Vec::new(),
        quarantined: Vec::new(),
    };
    let mut paired = std::collections::HashSet::new();
    for manifest_key in &keys {
        let Some(stem) = manifest_key.strip_suffix(".manifest") else {
            continue;
        };
        let snapshot_key = format!("{stem}.snapshot");
        paired.insert(snapshot_key.clone());
        let manifest = records.get(manifest_key).await?.and_then(Record::into_text);
        let snapshot = records
            .get(&snapshot_key)
            .await?
            .and_then(Record::into_bytes);
        let damaged = accumulator.quarantined.len();
        visit_browser_checkpoint_record(
            &mut accumulator,
            manifest_key.clone(),
            manifest,
            snapshot_key.clone(),
            snapshot,
        );
        if CheckpointInFlight::holds(&snapshot_key) {
            accumulator.quarantined.truncate(damaged);
        }
    }
    for snapshot_key in keys {
        if !snapshot_key.ends_with(".snapshot")
            || paired.contains(&snapshot_key)
            || CheckpointInFlight::holds(&snapshot_key)
        {
            continue;
        }
        accumulator
            .quarantined
            .push(ProjectCheckpointQuarantine::in_records(
                snapshot_key.clone(),
                None,
                CheckpointDamage::MissingRecord,
                "checkpoint snapshot has no committed manifest".to_owned(),
                vec![snapshot_key],
            ));
    }
    sort_newest_first(&mut accumulator.checkpoints);
    accumulator
        .quarantined
        .sort_by(|left, right| right.label.cmp(&left.label));
    Ok(ProjectCheckpointCatalog {
        checkpoints: accumulator.checkpoints,
        quarantined: accumulator.quarantined,
    })
}

struct BrowserCheckpointAccumulator {
    project_id: String,
    checkpoints: Vec<ProjectCheckpointSummary>,
    quarantined: Vec<ProjectCheckpointQuarantine>,
}

fn visit_browser_checkpoint_record(
    accumulator: &mut BrowserCheckpointAccumulator,
    manifest_key: String,
    value: Option<String>,
    snapshot_key: String,
    snapshot: Option<Vec<u8>>,
) {
    let Some(value) = value else {
        accumulator
            .quarantined
            .push(ProjectCheckpointQuarantine::in_records(
                manifest_key.clone(),
                None,
                CheckpointDamage::Record,
                "checkpoint manifest is not a JSON string".to_owned(),
                vec![manifest_key, snapshot_key],
            ));
        return;
    };
    let manifest = match serde_json::from_str::<ProjectCheckpointManifest>(&value) {
        Ok(manifest) => manifest,
        Err(error) => {
            accumulator
                .quarantined
                .push(ProjectCheckpointQuarantine::in_records(
                    manifest_key.clone(),
                    None,
                    CheckpointDamage::Record,
                    format!("checkpoint manifest is invalid: {error}"),
                    vec![manifest_key, snapshot_key],
                ));
            return;
        }
    };
    if manifest.project_id != accumulator.project_id {
        accumulator
            .quarantined
            .push(ProjectCheckpointQuarantine::in_records(
                manifest_key.clone(),
                manifest.named(),
                CheckpointDamage::Misfiled,
                "checkpoint key ownership and manifest project identity disagree".to_owned(),
                vec![manifest_key, snapshot_key],
            ));
        return;
    }
    let (expected_manifest_key, expected_snapshot_key) = browser_keys(&manifest);
    if manifest_key != expected_manifest_key || snapshot_key != expected_snapshot_key {
        accumulator
            .quarantined
            .push(ProjectCheckpointQuarantine::in_records(
                manifest.checkpoint_id.to_string(),
                manifest.named(),
                CheckpointDamage::Misfiled,
                "checkpoint manifest is stored under the wrong browser storage keys".to_owned(),
                vec![manifest_key, snapshot_key],
            ));
        return;
    }
    let Some(snapshot) = snapshot else {
        accumulator
            .quarantined
            .push(ProjectCheckpointQuarantine::in_records(
                manifest.checkpoint_id.to_string(),
                manifest.named(),
                CheckpointDamage::MissingCopy,
                "checkpoint snapshot is missing".to_owned(),
                vec![manifest_key, snapshot_key],
            ));
        return;
    };
    let summary = match summary_from_manifest(
        manifest,
        ProjectCheckpointLocator::Browser {
            manifest_key: manifest_key.clone(),
            snapshot_key: snapshot_key.clone(),
        },
    ) {
        Ok(summary) => summary,
        Err(error) => {
            accumulator
                .quarantined
                .push(ProjectCheckpointQuarantine::in_records(
                    manifest_key.clone(),
                    None,
                    CheckpointDamage::Record,
                    error,
                    vec![manifest_key, snapshot_key],
                ));
            return;
        }
    };
    match validate_snapshot_bytes(&summary, &snapshot) {
        Ok(_) => accumulator.checkpoints.push(summary),
        Err(error) => accumulator
            .quarantined
            .push(ProjectCheckpointQuarantine::in_records(
                summary.checkpoint_id.to_string(),
                summary.named(),
                CheckpointDamage::ChangedCopy,
                error,
                vec![manifest_key, snapshot_key],
            )),
    }
}

#[cfg(target_arch = "wasm32")]
thread_local! {
    /// The browser store's changes that finish after the frame that started
    /// them, with no page waiting on them: how many have finished, and what
    /// each that failed could not do.
    static BROWSER_STORE_CHANGES: std::cell::RefCell<(u64, Vec<String>)> =
        const { std::cell::RefCell::new((0, Vec::new())) };
}

#[cfg(target_arch = "wasm32")]
fn note_browser_store_change(failure: Option<String>) {
    BROWSER_STORE_CHANGES.with(|changes| {
        let mut changes = changes.borrow_mut();
        changes.0 = changes.0.wrapping_add(1);
        changes.1.extend(failure);
    });
}

/// What the browser store's own changes could not do, once.
#[cfg(target_arch = "wasm32")]
pub fn take_browser_store_failures() -> Vec<String> {
    BROWSER_STORE_CHANGES.with(|changes| std::mem::take(&mut changes.borrow_mut().1))
}

/// Bring the browser store up to a save that has been written: the version
/// it replaced, when it changed one, is kept as a "Before save" checkpoint;
/// the autosave it leaves nothing for goes; retention runs. The store
/// finishes after this returns, and what it could not do is taken with
/// [`take_browser_store_failures`].
#[cfg(target_arch = "wasm32")]
pub fn start_after_save(model: &Model, replaced: Option<&ProjectSnapshot>) {
    let project_id = model.workspace.content.project.id().to_string();
    let budget = budget_bytes(model);
    let prefix = browser_project_prefix(&project_id);
    let removals = move |stored| browser_retention_removals(stored, budget, true);
    match replaced.map(sealed_for_browser) {
        Some(Ok((manifest, snapshot, manifest_json))) => {
            let (manifest_key, snapshot_key) = browser_keys(&manifest);
            crate::workbench::lifecycle::project_lifecycle::start_browser_checkpoint_publish(
                prefix,
                manifest_key,
                snapshot_key,
                snapshot,
                manifest_json,
                removals,
                |result| {
                    note_browser_store_change(
                        result
                            .err()
                            .map(|error| format!("the version it replaced was not kept: {error}")),
                    );
                },
            );
        }
        sealed => {
            if let Some(Err(error)) = sealed {
                note_browser_store_change(Some(format!(
                    "the version it replaced was not kept: {error}"
                )));
            }
            crate::workbench::lifecycle::project_lifecycle::start_browser_checkpoint_prune(
                prefix,
                removals,
                |result| {
                    note_browser_store_change(
                        result.err().map(|error| {
                            format!("older checkpoints were not all removed: {error}")
                        }),
                    );
                },
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workbench::lifecycle::project_lifecycle::test_host::ServicesHost;

    #[test]
    fn checkpoint_clock_failure_precedes_publication() {
        let state = ServicesHost::default();
        for reason in [
            ProjectCheckpointReason::Save,
            ProjectCheckpointReason::LibraryDeletion,
        ] {
            for epoch in [
                Err("clock unavailable"),
                Ok(std::time::Duration::ZERO),
                Ok(std::time::Duration::MAX),
            ] {
                crate::time_compat::with_unix_epoch(epoch, || {
                    let error = prepare_checkpoint(&state, reason).unwrap_err();
                    assert!(error.contains("timestamped"), "{error}");
                });
            }
        }
    }

    #[test]
    fn manifest_rejects_noncanonical_snapshot_identity() {
        let manifest = ProjectCheckpointManifest {
            schema_version: MANIFEST_SCHEMA_VERSION,
            checkpoint_id: Uuid::nil(),
            project_id: Uuid::new_v4().to_string(),
            project_name: "Precision reference".to_owned(),
            project_revision: 7,
            reason: ProjectCheckpointReason::LibraryDeletion,
            created_unix_ms: 42,
            pinned: false,
            snapshot_digest: ContentDigest::from_bytes([0x51; 32]),
            snapshot_byte_len: 128,
            snapshot_name: "wrong.rspiceproj".to_owned(),
            saved_generation: None,
            saved_design: None,
            writer: None,
            #[cfg(not(target_arch = "wasm32"))]
            results: Vec::new(),
        };
        assert!(validate_manifest(&manifest).is_err());
    }

    /// The browser's records name the project each checkpoint record belongs to, so a sweep of
    /// the results stores keeps the stores of projects that have checkpoints.
    #[test]
    fn a_browser_checkpoint_record_names_its_project() {
        let project = Uuid::new_v4().to_string();
        let manifest = ProjectCheckpointManifest {
            schema_version: MANIFEST_SCHEMA_VERSION,
            checkpoint_id: Uuid::new_v4(),
            project_id: project.clone(),
            project_name: "Precision reference".to_owned(),
            project_revision: 7,
            reason: ProjectCheckpointReason::Autosave,
            created_unix_ms: 42,
            pinned: false,
            snapshot_digest: ContentDigest::from_bytes([0x51; 32]),
            snapshot_byte_len: 128,
            snapshot_name: "wrong.rspiceproj".to_owned(),
            saved_generation: None,
            saved_design: None,
            writer: None,
            #[cfg(not(target_arch = "wasm32"))]
            results: Vec::new(),
        };
        let (manifest_key, snapshot_key) = browser_keys(&manifest);
        assert_eq!(
            browser_record_project(&manifest_key),
            Some(project.as_str())
        );
        assert_eq!(
            browser_record_project(&snapshot_key),
            Some(project.as_str())
        );
        for other in [
            Uuid::new_v4().to_string(),
            BROWSER_KEY_PREFIX.to_owned(),
            format!("{BROWSER_KEY_PREFIX}.{project}"),
            format!("{BROWSER_KEY_PREFIX}x.{project}.1.manifest"),
        ] {
            assert_eq!(browser_record_project(&other), None, "{other}");
        }
    }

    #[test]
    fn snapshot_integrity_rejects_any_byte_change() {
        let state = ServicesHost::default();
        let project =
            crate::workbench::lifecycle::project_lifecycle::snapshot(&state).expect("snapshot");
        let bytes = crate::io::project_io::serialize_project_file(&project)
            .expect("serialize")
            .into_bytes();
        let summary = ProjectCheckpointSummary {
            checkpoint_id: Uuid::new_v4(),
            project_id: project.file.workspace.project.id().to_string(),
            project_name: project.file.workspace.project.name().to_owned(),
            project_revision: project.file.workspace.project.revision().get(),
            reason: ProjectCheckpointReason::LibraryDeletion,
            created_unix_ms: 1,
            pinned: false,
            snapshot_digest: digest(&bytes),
            snapshot_byte_len: bytes.len() as u64,
            saved_generation: None,
            saved_design: None,
            writer: None,
            #[cfg(not(target_arch = "wasm32"))]
            results: Vec::new(),
            #[cfg(not(target_arch = "wasm32"))]
            locator: ProjectCheckpointLocator::Native {
                manifest: PathBuf::from("manifest"),
                snapshot: PathBuf::from("snapshot"),
            },
            #[cfg(target_arch = "wasm32")]
            locator: ProjectCheckpointLocator::Browser {
                manifest_key: "manifest".to_owned(),
                snapshot_key: "snapshot".to_owned(),
            },
        };
        validate_snapshot_bytes(&summary, &bytes).expect("exact bytes restore");
        let mut wrong_name = summary.clone();
        wrong_name.project_name = "Different project".to_owned();
        assert!(validate_snapshot_bytes(&wrong_name, &bytes).is_err());
        let mut changed = bytes;
        changed.push(b' ');
        assert!(validate_snapshot_bytes(&summary, &changed).is_err());
    }

    #[test]
    fn checkpoint_closes_over_deck_entries_and_veriloga_sources() {
        use crate::state::{
            ProjectSourceBundle, ProjectSourceDependency, ProjectSourceFile, ProjectSourceOwner,
            ProjectSourceRegistry,
        };

        fn file(path: &str, content: &str) -> ProjectSourceFile {
            ProjectSourceFile::try_new(path, content).expect("source file fixture is valid")
        }

        fn dependency(importer: &str, imported: &str) -> ProjectSourceDependency {
            ProjectSourceDependency::try_new(importer, imported)
                .expect("source dependency fixture is valid")
        }

        let veriloga_root =
            "`include \"physics/thermal_constants.vams\"\nmodule sensor_core; endmodule\n";
        let veriloga_dependency = "`define ROOM_TEMPERATURE 300.15\n";
        let build_profile = "[compiler]\nwarnings = \"error\"\n";

        let veriloga = ProjectSourceBundle::try_new_with_build_profile(
            ProjectSourceOwner::ProjectWide,
            "devices/sensor_core.va",
            veriloga_root,
            [
                file("physics/thermal_constants.vams", veriloga_dependency),
                file("build/release.profile", build_profile),
            ],
            [
                dependency("devices/sensor_core.va", "physics/thermal_constants.vams"),
                dependency("devices/sensor_core.va", "build/release.profile"),
            ],
            Some("build/release.profile".to_owned()),
        )
        .expect("Verilog-A source closure is valid");
        let veriloga_id = veriloga.id();

        let mut state = ServicesHost::default();
        let deck = crate::state::ProjectDeck::for_file(std::path::Path::new("decks/amp.cir"), None);
        state.model.workspace.content.decks = vec![deck.clone()];
        state.model.workspace.content.decks_dirty = true;
        state.model.workspace.content.project_sources =
            ProjectSourceRegistry::try_from_bundles([veriloga]).expect("source registry is valid");
        state.model.workspace.content.project_sources_dirty = true;

        let (manifest, serialized) =
            prepare_checkpoint(&state, ProjectCheckpointReason::LibraryDeletion)
                .expect("a checkpoint with the project-wide source prepares");
        assert_eq!(manifest.snapshot_digest, digest(serialized.as_bytes()));
        assert_eq!(manifest.snapshot_byte_len, serialized.len() as u64);

        let restored = crate::io::project_io::load_project_text(&serialized, None)
            .expect("checkpoint project restores");
        assert_eq!(restored.file.workspace.decks, vec![deck]);

        let restored_veriloga = restored
            .file
            .workspace
            .project_sources
            .get_bundle(veriloga_id)
            .expect("Verilog-A closure restores by stable identity");
        assert_eq!(
            restored_veriloga.root().logical_path(),
            "devices/sensor_core.va"
        );
        assert_eq!(restored_veriloga.root().content(), veriloga_root);
        assert_eq!(
            restored_veriloga.file_content("physics/thermal_constants.vams"),
            Some(veriloga_dependency)
        );

        assert_eq!(
            restored_veriloga.file_content("build/release.profile"),
            Some(build_profile)
        );
        assert_eq!(
            restored_veriloga.build_profile_path(),
            Some("build/release.profile")
        );

        state.model.workspace.content.decks = vec![crate::state::ProjectDeck::for_file(
            std::path::Path::new("decks/other.cir"),
            None,
        )];
        assert_ne!(
            crate::workbench::lifecycle::project_lifecycle::snapshot(&state)
                .expect("changed project snapshots")
                .file
                .workspace
                .decks,
            restored.file.workspace.decks
        );
        assert_eq!(manifest.snapshot_digest, digest(serialized.as_bytes()));
    }

    #[test]
    #[cfg(not(target_arch = "wasm32"))]
    fn native_checkpoint_roundtrip_and_recovery_copy_are_non_destructive() {
        let directory =
            std::env::temp_dir().join(format!("rspice-project-checkpoint-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&directory).expect("create fixture directory");
        let mut state = ServicesHost::default();
        state
            .model
            .workspace
            .content
            .project
            .set_path(directory.join("source.rspiceproj"));
        let source_id = state.model.workspace.content.project.id();
        let source_revision = state.model.workspace.content.project.revision();

        let checkpoint = create(&mut state, ProjectCheckpointReason::LibraryDeletion)
            .expect("checkpoint publishes");
        assert_eq!(checkpoint.project_revision(), source_revision.get());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let (manifest, snapshot) = checkpoint.locator.files().expect("kept on disk");
            assert_eq!(
                std::fs::metadata(manifest)
                    .expect("manifest metadata")
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );
            assert_eq!(
                std::fs::metadata(snapshot)
                    .expect("snapshot metadata")
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );
        }
        let listed = list(&state.model).expect("checkpoint catalog reads");
        assert_eq!(listed.checkpoints.len(), 1);
        assert!(listed.quarantined.is_empty());
        assert_eq!(
            listed.checkpoints[0].checkpoint_id(),
            checkpoint.checkpoint_id()
        );
        let restored = load(&listed.checkpoints[0]).expect("checkpoint bytes restore");
        assert_eq!(restored.file.workspace.project.id(), source_id);

        let destination = directory.join("recovered.rspiceproj");
        publish_recovery_copy(&listed.checkpoints[0], &destination).expect("copy publishes");
        let copy = crate::io::load_project_file(&destination).expect("copy loads");
        assert_ne!(copy.file.workspace.project.id(), source_id);
        assert_eq!(copy.file.workspace.project.revision(), source_revision);

        std::fs::write(&destination, b"external bytes").expect("replace fixture copy");
        assert!(publish_recovery_copy(&listed.checkpoints[0], &destination).is_err());
        assert_eq!(
            std::fs::read(&destination).expect("destination remains readable"),
            b"external bytes"
        );
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    #[cfg(not(target_arch = "wasm32"))]
    fn owned_corrupt_checkpoint_is_exposed_as_quarantine() {
        let directory =
            std::env::temp_dir().join(format!("rspice-project-quarantine-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&directory).expect("create fixture directory");
        let mut state = ServicesHost::default();
        state
            .model
            .workspace
            .content
            .project
            .set_path(directory.join("source.rspiceproj"));
        let checkpoint = create(&mut state, ProjectCheckpointReason::LibraryDeletion)
            .expect("checkpoint publishes");
        let (_, snapshot) = checkpoint.locator.files().expect("kept on disk");
        std::fs::write(snapshot, b"corrupt checkpoint").expect("corrupt owned snapshot");

        let catalog = list(&state.model).expect("catalog returns quarantine diagnostics");
        assert!(catalog.checkpoints.is_empty());
        assert_eq!(catalog.quarantined.len(), 1);
        assert_eq!(
            catalog.quarantined[0].damage(),
            CheckpointDamage::ChangedCopy
        );
        assert!(
            catalog.quarantined[0]
                .detail()
                .contains("integrity manifest")
        );
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    #[cfg(not(target_arch = "wasm32"))]
    fn a_checkpoint_listed_from_its_manifest_is_verified_when_restored() {
        let directory =
            std::env::temp_dir().join(format!("rspice-project-verify-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&directory).expect("create fixture directory");
        let mut state = ServicesHost::default();
        state
            .model
            .workspace
            .content
            .project
            .set_path(directory.join("source.rspiceproj"));
        let checkpoint = create(&mut state, ProjectCheckpointReason::LibraryDeletion)
            .expect("checkpoint publishes");
        let (_, snapshot) = checkpoint.locator.files().expect("kept on disk");
        let mut bytes = std::fs::read(snapshot).expect("snapshot reads");
        let last = bytes.len() - 1;
        bytes[last] ^= 0x01;
        std::fs::write(snapshot, &bytes).expect("corrupt owned snapshot in place");

        let catalog = list(&state.model).expect("catalog reads");
        assert_eq!(catalog.checkpoints.len(), 1);
        assert!(catalog.quarantined.is_empty());
        let refused = load(&catalog.checkpoints[0]).expect_err("restore verifies the bytes");
        assert!(refused.contains("integrity manifest"), "{refused}");
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn fixture_directory(label: &str) -> (ServicesHost, PathBuf) {
        let directory = std::env::temp_dir().join(format!("rspice-{label}-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&directory).expect("create fixture directory");
        let mut state = ServicesHost::default();
        state
            .model
            .workspace
            .content
            .project
            .set_path(directory.join("source.rspiceproj"));
        (state, directory)
    }

    /// Seven checkpoints, oldest first, under a budget that holds two
    /// snapshots and the results they all read, counted once: retention keeps
    /// the newest autosave of each window and the two newest of the others,
    /// and removes the rest from disk.
    #[test]
    #[cfg(not(target_arch = "wasm32"))]
    fn retention_keeps_each_windows_newest_autosave_and_drops_the_oldest_automatic_ones() {
        use ProjectCheckpointReason as Reason;
        let (state, directory) = fixture_directory("checkpoint-retention");
        let recovery = checkpoint_places(&state.model)
            .to_write()
            .expect("directory");
        let project =
            crate::workbench::lifecycle::project_lifecycle::snapshot(&state).expect("snapshot");
        let (this, other) = (Some(Uuid::new_v4()), Some(Uuid::new_v4()));
        let plan = [
            (Reason::LibraryDeletion, None),
            (Reason::Autosave, other),
            (Reason::Autosave, this),
            (Reason::LibraryDeletion, None),
            (Reason::Autosave, this),
            (Reason::Save, None),
            (Reason::LibraryDeletion, None),
        ];
        let mut published = Vec::new();
        for (index, (reason, writer)) in plan.into_iter().enumerate() {
            // Written without retention, so all seven are there to prune.
            let (mut manifest, serialized) =
                seal_checkpoint(&project, reason, 1_000 + index as u64).expect("seals");
            manifest.writer = writer;
            manifest.results = vec![results::KeptResults {
                digest: ContentDigest::from_bytes([7; 32]),
                bytes: 1 << 20,
            }];
            published.push(
                publish_native(&recovery, &manifest, serialized.as_bytes()).expect("publishes"),
            );
        }
        assert_eq!(list(&state.model).expect("lists").checkpoints.len(), 7);

        let snapshot = published[0].snapshot_byte_len();
        prune_retention(
            &recovery,
            &published[0].project_id,
            2 * snapshot + (1 << 20),
        )
        .expect("prunes");

        let kept = list(&state.model).expect("lists");
        assert!(kept.quarantined.is_empty());
        let kept = kept
            .checkpoints
            .iter()
            .map(|checkpoint| (checkpoint.created_unix_ms(), checkpoint.title().to_owned()))
            .collect::<Vec<_>>();
        assert_eq!(
            kept,
            [
                (1_006, "Before library deletion".to_owned()),
                (1_005, "Before save".to_owned()),
                (1_004, "Autosave".to_owned()),
                (1_001, "Autosave".to_owned()),
            ]
        );
        for removed in [0, 2, 3] {
            let (manifest, snapshot) = published[removed].locator.files().expect("kept on disk");
            assert!(
                !manifest.exists() && !snapshot.exists(),
                "{removed} is on disk"
            );
        }
        let _ = std::fs::remove_dir_all(&directory);
    }

    /// A saved project's checkpoints are kept beside its file in a folder
    /// named for it, so two projects in one folder never share one; those of
    /// a project never saved, or whose folder was moved away, are kept in a
    /// folder named for the project, and the folder is not made again.
    #[test]
    #[cfg(not(target_arch = "wasm32"))]
    fn each_project_keeps_its_checkpoints_in_a_folder_of_its_own() {
        let root = std::env::temp_dir().join(format!("rspice-checkpoint-dirs-{}", Uuid::new_v4()));
        let id = Uuid::new_v4().to_string();
        let _root = keep_unsaved_checkpoints_in(root.join("unsaved"));
        let home = root.join("home");
        std::fs::create_dir_all(&home).expect("the project folder");
        let written = |path: Option<&Path>| {
            CheckpointPlaces::of(path, &id)
                .to_write()
                .expect("a folder to write in")
        };
        let (amp, bias) = (home.join("amp.rspiceproj"), home.join("bias.rspiceproj"));
        assert_eq!(written(Some(&amp)), home.join("amp.rspice-recovery"));
        assert_eq!(written(Some(&bias)), home.join("bias.rspice-recovery"));
        assert_eq!(written(None), root.join("unsaved").join(&id));
        std::fs::rename(&home, root.join("moved")).expect("the folder moves");
        assert_eq!(written(Some(&amp)), root.join("unsaved").join(&id));
        assert!(!home.exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The automatic budget is the Preferences' figure, 512 MiB as shipped.
    #[test]
    fn the_automatic_budget_is_read_from_the_preferences() {
        let mut state = ServicesHost::default();
        assert_eq!(budget_bytes(&state.model), 512 * MIB);
        state
            .model
            .preferences
            .set_scalar(
                rspice_app_state::workbench::preferences::ScalarPreference::CheckpointBudgetMib,
                64,
            )
            .expect("in range");
        assert_eq!(budget_bytes(&state.model), 64 * MIB);
    }
}
