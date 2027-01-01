//! Schematic File I/O
//!
//! Save and load schematic files with versioning support.
//! Uses JSON format with schema versioning for forward compatibility.
//!
//! # File Format
//!
//! RSpice schematic files (`.rsch`) are JSON documents containing:
//! - Version information for migration support
//! - All components, wires, junctions, and net labels
//! - Grid settings and other metadata
//!
//! # Features
//!
//! - **Atomic Saves**: Write to temp file, then rename to prevent corruption
//! - **Backup**: Copies the previous file to `.rsch.bak` before overwriting,
//!   unless Preferences turns it off
//! - **Version Migration**: Handles older file format versions gracefully
//! - **Native Dialogs**: Uses rfd for platform-native file pickers

use std::fs::File;
use std::io::BufReader;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::state::SchematicState;
use rspice_design::schematic::removed_parts::{
    removed_parts_message, removed_parts_refusal, removed_placements_in,
};
use rspice_project::persistence::HashingReader;

// =============================================================================
// File Format Version
// =============================================================================

/// Schematic file format version
///
/// Follow semantic versioning:
/// - Major: Breaking changes that require migration
/// - Minor: New features, backward compatible
/// - Patch: Bug fixes
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SchematicVersion {
    /// Major version (breaking changes)
    pub major: u32,
    /// Minor version (new features)
    pub minor: u32,
    /// Patch version (bug fixes)
    pub patch: u32,
}

impl Default for SchematicVersion {
    fn default() -> Self {
        Self::current()
    }
}

impl SchematicVersion {
    /// Current schematic format version
    pub const fn current() -> Self {
        Self {
            major: 1,
            minor: 2,
            patch: 0,
        }
    }

    /// Check if this version is compatible with the current format
    ///
    /// We can read files from the same major version, but not
    /// files from future major versions.
    pub fn is_compatible(&self) -> bool {
        self.major == Self::current().major
    }
}

impl std::fmt::Display for SchematicVersion {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

// =============================================================================
// Schematic File
// =============================================================================

/// Complete schematic file structure
///
/// This is the top-level structure serialized to/from `.rsch` files.
/// Contains version info for migration and the actual schematic data.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SchematicFile {
    /// File format version
    pub version: SchematicVersion,
    /// Schematic data (components, wires, etc.)
    pub schematic: SchematicState,
    /// Optional file metadata
    #[serde(default)]
    pub metadata: SchematicMetadata,
}

/// Optional metadata for schematic files
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SchematicMetadata {
    /// Human-readable title
    pub title: Option<String>,
    /// Description/notes
    pub description: Option<String>,
    /// Author name
    pub author: Option<String>,
    /// Creation timestamp (Unix epoch seconds)
    pub created_at: Option<u64>,
    /// Last modified timestamp
    pub modified_at: Option<u64>,
}

impl SchematicFile {
    /// Create a new schematic file from state
    pub fn new(schematic: SchematicState) -> Self {
        Self {
            version: SchematicVersion::current(),
            schematic,
            metadata: SchematicMetadata::default(),
        }
    }

    /// Validate the file for loading
    pub fn validate(&self) -> Result<(), SchematicIoError> {
        if !self.version.is_compatible() {
            return Err(SchematicIoError::IncompatibleVersion {
                file_version: self.version.to_string(),
                app_version: SchematicVersion::current().to_string(),
            });
        }
        Ok(())
    }
}

// =============================================================================
// Error Types
// =============================================================================

/// Schematic I/O errors
#[derive(Debug, Clone)]
pub enum SchematicIoError {
    /// User cancelled the file dialog
    #[cfg(not(target_arch = "wasm32"))]
    Cancelled,
    /// File not found
    NotFound(PathBuf),
    /// Permission denied
    PermissionDenied(PathBuf),
    /// File format version is incompatible
    IncompatibleVersion {
        file_version: String,
        app_version: String,
    },
    /// JSON parse error
    ParseError(String),
    /// JSON serialization error
    SerializeError(String),
    /// Generic I/O error
    Io(String),
    /// The file places parts this RSpice no longer has: what each was and
    /// what replaces it, the whole message.
    RemovedParts(String),
    /// The file is not the one the schematic was opened from any more:
    /// something else wrote it since, as `found`. Nothing was written.
    #[cfg(not(target_arch = "wasm32"))]
    ChangedOnDisk {
        path: PathBuf,
        found: crate::product::ContentDigest,
    },
}

impl std::fmt::Display for SchematicIoError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            #[cfg(not(target_arch = "wasm32"))]
            SchematicIoError::Cancelled => write!(f, "Operation cancelled"),
            SchematicIoError::NotFound(p) => write!(f, "File not found: {}", p.display()),
            SchematicIoError::PermissionDenied(p) => {
                write!(f, "Permission denied: {}", p.display())
            }
            SchematicIoError::IncompatibleVersion {
                file_version,
                app_version,
            } => {
                write!(
                    f,
                    "File version {} is not compatible with app version {}",
                    file_version, app_version
                )
            }
            SchematicIoError::ParseError(msg) => write!(f, "Parse error: {}", msg),
            SchematicIoError::SerializeError(msg) => write!(f, "Serialize error: {}", msg),
            SchematicIoError::Io(msg) => write!(f, "I/O error: {}", msg),
            SchematicIoError::RemovedParts(message) => f.write_str(message),
            #[cfg(not(target_arch = "wasm32"))]
            SchematicIoError::ChangedOnDisk { path, .. } => write!(
                f,
                "{} changed on disk after it was opened here",
                path.display()
            ),
        }
    }
}

impl std::error::Error for SchematicIoError {}

impl From<std::io::Error> for SchematicIoError {
    fn from(e: std::io::Error) -> Self {
        match e.kind() {
            std::io::ErrorKind::NotFound => SchematicIoError::NotFound(PathBuf::new()),
            std::io::ErrorKind::PermissionDenied => {
                SchematicIoError::PermissionDenied(PathBuf::new())
            }
            _ => SchematicIoError::Io(e.to_string()),
        }
    }
}

// =============================================================================
// File Filters
// =============================================================================

/// Standard file filter for RSpice schematic files
pub const SCHEMATIC_FILTER: (&str, &[&str]) = ("RSpice Schematic", &["rsch", "json"]);

// =============================================================================
// Native File Dialog Functions
// =============================================================================

/// Show an "Open File" dialog and return the selected path
///
/// Uses the platform's native file picker dialog.
/// Returns `Err(Cancelled)` if user cancels.
#[cfg(not(target_arch = "wasm32"))]
pub fn show_open_dialog() -> Result<PathBuf, SchematicIoError> {
    let handle = crate::io::native_window::FileDialog::new()
        .add_filter(SCHEMATIC_FILTER.0, SCHEMATIC_FILTER.1)
        .add_filter("All Files", &["*"])
        .set_title("Open Schematic")
        .pick_file();

    handle.ok_or(SchematicIoError::Cancelled)
}

/// Show a "Save As" dialog and return the selected path
///
/// Uses the platform's native file picker dialog.
/// Returns `Err(Cancelled)` if user cancels.
#[cfg(not(target_arch = "wasm32"))]
pub fn show_save_dialog(default_name: Option<&str>) -> Result<PathBuf, SchematicIoError> {
    let extensions = &["rsch"];
    crate::io::native_window::FileDialog::new()
        .add_filter(SCHEMATIC_FILTER.0, extensions)
        .set_title("Save Schematic")
        .set_file_name(default_name.unwrap_or("untitled.rsch"))
        .save_file(extensions)
        .ok_or(SchematicIoError::Cancelled)
}

// Web stubs
#[cfg(target_arch = "wasm32")]
pub fn show_save_dialog(default_name: Option<&str>) -> Result<PathBuf, SchematicIoError> {
    Ok(suggested_schematic_save_path(default_name))
}

// =============================================================================
// Save/Load Functions
// =============================================================================

/// Save schematic to file
///
/// Uses atomic write pattern:
/// 1. Create backup of existing file (if any, and if `keep_backup`)
/// 2. Write to temporary file
/// 3. Rename temp file to target (atomic on most filesystems)
///
/// `keep_backup` is Projects and files ▸ Keep a backup when saving: the
/// previous file is first copied to `.rsch.bak`.
///
/// Whatever is at `path` is replaced: the reader picked the file, and
/// answered for what it holds.
pub fn save_schematic(
    schematic: &SchematicState,
    path: &Path,
    keep_backup: bool,
) -> Result<SavedSchematic, SchematicIoError> {
    save_schematic_file(&titled_after(schematic, path), path, None, keep_backup)
}

/// The file `schematic` is saved as at `path`.
fn titled_after(schematic: &SchematicState, path: &Path) -> SchematicFile {
    // Create the file structure
    let mut file = SchematicFile::new(schematic.clone());

    // Update metadata timestamp
    let now = crate::time_compat::unix_epoch().as_secs();
    file.metadata.modified_at = Some(now);

    // Extract title from filename
    if let Some(stem) = path.file_stem() {
        file.metadata.title = Some(stem.to_string_lossy().to_string());
    }

    file
}

/// What a save of a schematic file did.
#[derive(Debug, Clone, Default)]
pub struct SavedSchematic {
    /// The digest of the file as written; none for a browser download.
    pub digest: Option<crate::product::ContentDigest>,
    /// Why the previous file has no backup, when it was to be kept.
    pub backup_error: Option<String>,
}

/// Save a complete schematic file structure over the version `opened`, or
/// over whatever is at `path` where that is `None`.
fn save_schematic_file(
    file: &SchematicFile,
    path: &Path,
    opened: Option<crate::product::ContentDigest>,
    keep_backup: bool,
) -> Result<SavedSchematic, SchematicIoError> {
    #[cfg(target_arch = "wasm32")]
    {
        // A download has no predecessor on disk to keep.
        let _ = (keep_backup, opened);
        let contents = serialize_schematic_file(file)?;
        crate::workbench::browser::download::download_text_file(path, &contents)
            .map_err(SchematicIoError::Io)?;
        Ok(SavedSchematic::default())
    }

    #[cfg(not(target_arch = "wasm32"))]
    {
        use crate::io::durable_file::{self, CompareExchangeError, ExpectedContent};
        use crate::product::ContentDigest;

        let changed = |found: [u8; 32]| SchematicIoError::ChangedOnDisk {
            path: path.to_path_buf(),
            found: ContentDigest::from_bytes(found),
        };
        let failed = |error: CompareExchangeError| match error {
            CompareExchangeError::Conflict {
                actual: Some(found),
                ..
            } => changed(found),
            error => SchematicIoError::Io(error.to_string()),
        };
        // Compared before the backup is made, so a refused save leaves the
        // backup of this window's own last version. A file deleted since
        // holds nothing a save could lose, and is written again.
        let expected = durable_file::observe_expected_content(path).map_err(failed)?;
        if let (Some(opened), ExpectedContent::Digest(found)) = (opened, expected)
            && *opened.as_bytes() != found
        {
            return Err(changed(found));
        }
        // Publish the predecessor backup transactionally as well. A failed
        // backup never truncates an earlier backup or the primary file, and
        // does not keep the schematic from being saved.
        let backup_error = (keep_backup && expected != ExpectedContent::Missing)
            .then(|| durable_file::atomic_copy(path, &path.with_extension("rsch.bak")).err())
            .flatten()
            .map(|error| error.to_string());
        let digest = durable_file::compare_exchange_with(path, expected, |writer| {
            serde_json::to_writer_pretty(writer, file).map_err(std::io::Error::from)
        })
        .map_err(failed)?;

        log::info!("Saved schematic to: {}", path.display());
        Ok(SavedSchematic {
            digest: Some(ContentDigest::from_bytes(digest)),
            backup_error,
        })
    }
}

#[cfg(any(test, target_arch = "wasm32"))]
pub(crate) fn suggested_schematic_save_path(default_name: Option<&str>) -> PathBuf {
    let mut path = PathBuf::from(
        default_name
            .filter(|name| !name.trim().is_empty())
            .unwrap_or("untitled.rsch"),
    );
    crate::io::file_exchange::ensure_file_extension(&mut path, "rsch");
    path
}

#[cfg(any(test, target_arch = "wasm32"))]
pub(crate) fn serialize_schematic_file(file: &SchematicFile) -> Result<String, SchematicIoError> {
    let mut contents = serde_json::to_string_pretty(file)
        .map_err(|e| SchematicIoError::SerializeError(e.to_string()))?;
    contents.push('\n');
    Ok(contents)
}

/// One drawing as a schematic file on one line, for a live session to send.
/// [`load_schematic_text`] reads it.
pub fn serialize_schematic_compact(
    schematic: &rspice_design::schematic::owned::Schematic,
) -> Result<Vec<u8>, SchematicIoError> {
    #[derive(Serialize)]
    struct WireFile<'a> {
        version: SchematicVersion,
        schematic: &'a rspice_design::schematic::owned::Schematic,
    }
    serde_json::to_vec(&WireFile {
        version: SchematicVersion::current(),
        schematic,
    })
    .map_err(|e| SchematicIoError::SerializeError(e.to_string()))
}

/// Load schematic from file
///
/// Validates version compatibility and recalculates runtime state.
pub fn load_schematic(path: &Path) -> Result<SchematicState, SchematicIoError> {
    let (file, digest) = load_schematic_file(path)?;
    let mut schematic = prepare_loaded_schematic(file, Some(path))?;
    schematic.session.file_digest = Some(digest);

    log::info!("Loaded schematic from: {}", path.display());
    Ok(schematic)
}

pub fn load_schematic_text(
    contents: &str,
    source_path: Option<&Path>,
) -> Result<SchematicState, SchematicIoError> {
    let file: SchematicFile = serde_json::from_str(contents).map_err(|error| {
        removed_parts_refusal(contents).map_or_else(
            || SchematicIoError::ParseError(error.to_string()),
            SchematicIoError::RemovedParts,
        )
    })?;
    prepare_loaded_schematic(file, source_path)
}

fn prepare_loaded_schematic(
    file: SchematicFile,
    source_path: Option<&Path>,
) -> Result<SchematicState, SchematicIoError> {
    file.validate()?;
    // A file that reads can still bind catalog cells this build no longer
    // has; it is refused as one holding a removed kind is, and left as it is.
    let removed = removed_placements_in([file.schematic.document()]);
    if !removed.is_empty() {
        return Err(SchematicIoError::RemovedParts(removed_parts_message(
            &removed,
        )));
    }

    for note in &file.schematic.document().design_notes {
        // A line the netlist cannot take is kept: the check of the drawing reports it.
        if note.text.trim().is_empty() {
            let error = rspice_design::schematic::design_note::DesignNoteError::EmptyText;
            return Err(SchematicIoError::ParseError(format!(
                "invalid design note object {}: {error}",
                note.id
            )));
        }
    }
    for shape in &file.schematic.document().documentation_shapes {
        shape.validate().map_err(|error| {
            SchematicIoError::ParseError(format!(
                "invalid documentation shape object {}: {error}",
                shape.id
            ))
        })?;
    }
    for probe in &file.schematic.document().probes {
        probe.validate().map_err(|error| {
            SchematicIoError::ParseError(format!(
                "invalid schematic probe object {}: {error}",
                probe.id
            ))
        })?;
    }

    let mut schematic = file.schematic;

    // Recalculate runtime state (IDs, counters, etc.)
    schematic.recalculate_runtime_state();

    // Set the file path for subsequent saves.
    schematic.session.current_file = source_path.map(Path::to_path_buf);

    // Mark for fit-to-view and history reset.
    schematic.session.editor.needs_fit = true;
    schematic.session.needs_history_reset = true;

    // Clear dirty flag since we just loaded.
    schematic.session.is_dirty = false;

    Ok(schematic)
}

/// The digest of the file at `path` as it is now; none when it cannot be
/// read.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn digest_on_disk(path: &Path) -> Option<crate::product::ContentDigest> {
    let mut file = HashingReader::new(File::open(path).ok()?);
    std::io::copy(&mut file, &mut std::io::sink()).ok()?;
    Some(file.digest())
}

/// Load a complete schematic file structure
///
/// This is the low-level load function used by `load_schematic`.
fn load_schematic_file(
    path: &Path,
) -> Result<(SchematicFile, crate::product::ContentDigest), SchematicIoError> {
    if !path.exists() {
        return Err(SchematicIoError::NotFound(path.to_path_buf()));
    }

    // Parsed as it is read: the file is never held whole.
    let mut stream = BufReader::new(HashingReader::new(File::open(path)?));
    // The parser reads to the end of the file, so all of it is digested.
    let parsed = serde_json::from_reader(&mut stream).map_err(|error| {
        if error.is_io() {
            SchematicIoError::Io(error.to_string())
        } else {
            // The file is read again, as text, only to say which removed
            // parts kept it from reading.
            std::fs::read_to_string(path)
                .ok()
                .and_then(|contents| removed_parts_refusal(&contents))
                .map_or_else(
                    || SchematicIoError::ParseError(error.to_string()),
                    SchematicIoError::RemovedParts,
                )
        }
    })?;
    Ok((parsed, stream.into_inner().digest()))
}

// =============================================================================
// Workflow I/O Port
// =============================================================================

/// IO abstraction for schematic file workflows.
///
/// This allows open/save behavior to be fully unit tested without invoking
/// native dialogs.
pub trait FileWorkflowIo {
    #[cfg(not(target_arch = "wasm32"))]
    fn show_open_dialog(&self) -> Result<PathBuf, SchematicIoError>;
    fn show_save_dialog(&self, default_name: Option<&str>) -> Result<PathBuf, SchematicIoError>;
    fn load_schematic(&self, path: &Path) -> Result<SchematicState, SchematicIoError>;
    /// Write `schematic` to `path`, first copying the previous file to a
    /// backup when `keep_backup` asks.
    fn save_schematic(
        &self,
        schematic: &SchematicState,
        path: &Path,
        keep_backup: bool,
    ) -> Result<SavedSchematic, SchematicIoError>;
    /// The same over the version `opened` alone: a file written by anything
    /// else since is left as it is, with [`SchematicIoError::ChangedOnDisk`].
    fn save_schematic_over(
        &self,
        schematic: &SchematicState,
        path: &Path,
        opened: crate::product::ContentDigest,
        keep_backup: bool,
    ) -> Result<SavedSchematic, SchematicIoError> {
        let _ = opened;
        self.save_schematic(schematic, path, keep_backup)
    }
    fn saved_paths_are_reopenable(&self) -> bool {
        true
    }
}

/// Production IO backend using native dialogs and filesystem operations.
#[derive(Debug, Clone, Copy, Default)]
pub struct NativeFileWorkflowIo;

impl FileWorkflowIo for NativeFileWorkflowIo {
    #[cfg(not(target_arch = "wasm32"))]
    fn show_open_dialog(&self) -> Result<PathBuf, SchematicIoError> {
        crate::io::show_open_dialog()
    }

    fn show_save_dialog(&self, default_name: Option<&str>) -> Result<PathBuf, SchematicIoError> {
        crate::io::show_save_dialog(default_name)
    }

    fn load_schematic(&self, path: &Path) -> Result<SchematicState, SchematicIoError> {
        crate::io::load_schematic(path)
    }

    fn save_schematic(
        &self,
        schematic: &SchematicState,
        path: &Path,
        keep_backup: bool,
    ) -> Result<SavedSchematic, SchematicIoError> {
        crate::io::save_schematic(schematic, path, keep_backup)
    }

    fn save_schematic_over(
        &self,
        schematic: &SchematicState,
        path: &Path,
        opened: crate::product::ContentDigest,
        keep_backup: bool,
    ) -> Result<SavedSchematic, SchematicIoError> {
        let file = titled_after(schematic, path);
        save_schematic_file(&file, path, Some(opened), keep_backup)
    }

    fn saved_paths_are_reopenable(&self) -> bool {
        !cfg!(target_arch = "wasm32")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn documentation_shape_fixture() -> Vec<crate::state::DocumentationShape> {
        use crate::state::{DocumentationShape, DocumentationShapeGeometry, Point};

        [
            DocumentationShapeGeometry::Rectangle {
                first: Point::new(-80, -40),
                opposite: Point::new(20, 30),
            },
            DocumentationShapeGeometry::Line {
                start: Point::new(-25, 70),
                end: Point::new(65, 105),
            },
            DocumentationShapeGeometry::Polygon {
                points: vec![
                    Point::new(100, -20),
                    Point::new(170, 10),
                    Point::new(145, 85),
                    Point::new(80, 45),
                ],
            },
            DocumentationShapeGeometry::Arc {
                start: Point::new(-100, 160),
                through: Point::new(-50, 110),
                end: Point::new(0, 160),
            },
        ]
        .into_iter()
        .enumerate()
        .map(|(index, geometry)| {
            DocumentationShape::new(10_000 + index as u64, geometry)
                .expect("documentation shape fixture is valid")
        })
        .collect()
    }

    #[test]
    fn documentation_shapes_round_trip_and_legacy_documents_default_empty() {
        let shapes = documentation_shape_fixture();
        let mut schematic = SchematicState::default();
        schematic.document_mut_for_test().documentation_shapes = shapes.clone();

        let json = serialize_schematic_file(&SchematicFile::new(schematic)).unwrap();
        let loaded = load_schematic_text(&json, None).unwrap();
        assert_eq!(loaded.document().documentation_shapes, shapes);

        let mut legacy: serde_json::Value = serde_json::from_str(&json).unwrap();
        legacy["version"]["minor"] = serde_json::json!(1);
        legacy["schematic"]
            .as_object_mut()
            .unwrap()
            .remove("documentation_shapes");
        let loaded = load_schematic_text(&legacy.to_string(), None).unwrap();
        assert!(loaded.document().documentation_shapes.is_empty());
    }

    /// A shape's stroke, dash and fill are saved with it and come back as
    /// they were; a plain shape writes no style at all.
    #[test]
    fn a_shapes_stroke_dash_and_fill_survive_a_save_and_a_reopen() {
        use rspice_design::schematic::documentation_shape::{
            SymbolDash, SymbolFill, SymbolStroke, SymbolStyle,
        };
        let mut shapes = documentation_shape_fixture();
        shapes[0] = shapes[0].clone().with_style(SymbolStyle {
            stroke: SymbolStroke::Heavy,
            dash: SymbolDash::Dashed,
            fill: SymbolFill::Background,
        });
        shapes[2] = shapes[2].clone().with_style(SymbolStyle {
            stroke: SymbolStroke::Thin,
            dash: SymbolDash::Dotted,
            fill: SymbolFill::Solid,
        });
        let mut schematic = SchematicState::default();
        schematic.document_mut_for_test().documentation_shapes = shapes.clone();

        let json = serialize_schematic_file(&SchematicFile::new(schematic)).unwrap();
        let loaded = load_schematic_text(&json, None).unwrap();
        assert_eq!(loaded.document().documentation_shapes, shapes);

        let written: serde_json::Value = serde_json::from_str(&json).unwrap();
        let saved = &written["schematic"]["documentation_shapes"];
        assert_eq!(saved[0]["style"]["stroke"], "heavy");
        assert_eq!(saved[0]["style"]["dash"], "dashed");
        assert_eq!(saved[2]["style"]["fill"], "solid");
        assert!(saved[1].get("style").is_none(), "{}", saved[1]);
    }

    #[test]
    fn probe_flags_round_trip_and_legacy_documents_default_empty() {
        let mut schematic = SchematicState::default();
        schematic.document_mut_for_test().probes.push(
            crate::state::SchematicProbe::new(
                44,
                crate::state::Point::new(30, 20),
                "V(out)",
                Some("V(out)".to_owned()),
            )
            .unwrap(),
        );

        let json = serialize_schematic_file(&SchematicFile::new(schematic)).unwrap();
        let loaded = load_schematic_text(&json, None).unwrap();
        assert_eq!(loaded.document().probes.len(), 1);
        assert_eq!(
            loaded.document().probes[0].source_expression.as_deref(),
            Some("V(out)")
        );

        let mut legacy: serde_json::Value = serde_json::from_str(&json).unwrap();
        legacy["schematic"]
            .as_object_mut()
            .unwrap()
            .remove("probes");
        let loaded = load_schematic_text(&legacy.to_string(), None).unwrap();
        assert!(loaded.document().probes.is_empty());
    }

    #[test]
    fn standalone_files_exclude_and_ignore_transient_editor_state() {
        use crate::state::{ComponentType, Point, Rotation};

        let mut schematic = SchematicState::default();
        let component_id = schematic.add_component(ComponentType::Resistor, Point::new(10, 20));
        schematic
            .session
            .editor
            .selection
            .select_only_component(component_id);
        let copied = schematic.copy_selection();
        schematic
            .session
            .editor
            .wire_drawing
            .start(Point::new(30, 40));
        schematic
            .session
            .editor
            .wire_drawing
            .update_preview(Point::new(50, 60));
        schematic.session.editor.preview_rotation = Rotation::R90;
        schematic.session.editor.preview_mirror_h = true;

        let selection = serde_json::to_value(&schematic.session.editor.selection).unwrap();
        let wire_drawing = serde_json::to_value(&schematic.session.editor.wire_drawing).unwrap();
        // Older builds kept the clipboard in the editor session and could
        // write it into the file.
        let clipboard = serde_json::to_value(&copied).unwrap();
        let preview_rotation =
            serde_json::to_value(schematic.session.editor.preview_rotation).unwrap();
        let json = serialize_schematic_file(&SchematicFile::new(schematic)).unwrap();
        let serialized: serde_json::Value = serde_json::from_str(&json).unwrap();
        let document = serialized["schematic"]
            .as_object()
            .expect("schematic is a JSON object");
        for runtime_key in [
            "selection",
            "wire_drawing",
            "clipboard",
            "preview_rotation",
            "preview_mirror_h",
        ] {
            assert!(
                !document.contains_key(runtime_key),
                "{runtime_key} must not be persisted in a design document"
            );
        }

        // Older files may contain these fields. They remain readable, but the
        // runtime-only values are deliberately discarded on import.
        let mut legacy = serialized;
        let document = legacy["schematic"]
            .as_object_mut()
            .expect("schematic is a JSON object");
        document.insert("selection".to_owned(), selection);
        document.insert("wire_drawing".to_owned(), wire_drawing);
        document.insert("clipboard".to_owned(), clipboard);
        document.insert("preview_rotation".to_owned(), preview_rotation);
        document.insert("preview_mirror_h".to_owned(), serde_json::Value::Bool(true));

        let loaded = load_schematic_text(&legacy.to_string(), None).unwrap();
        assert!(loaded.session.editor.selection.is_empty());
        assert!(!loaded.session.editor.wire_drawing.active);
        assert!(loaded.session.editor.wire_drawing.points.is_empty());
        assert_eq!(loaded.session.editor.wire_drawing.preview_pos, None);
        assert_eq!(loaded.session.editor.preview_rotation, Rotation::R0);
        assert!(!loaded.session.editor.preview_mirror_h);
    }

    #[test]
    fn malformed_serialized_live_documentation_shapes_fail_closed() {
        let shapes = documentation_shape_fixture();
        let mut schematic = SchematicState::default();
        schematic
            .document_mut_for_test()
            .documentation_shapes
            .push(shapes[0].clone());
        let json = serialize_schematic_file(&SchematicFile::new(schematic)).unwrap();

        let mut malformed_live: serde_json::Value = serde_json::from_str(&json).unwrap();
        malformed_live["schematic"]["documentation_shapes"][0]["geometry"] = serde_json::json!({
            "kind": "rectangle",
            "first": { "x": 10, "y": 20 },
            "opposite": { "x": 10, "y": 80 }
        });
        assert!(matches!(
            load_schematic_text(&malformed_live.to_string(), None),
            Err(SchematicIoError::ParseError(message))
                if message.contains("invalid documentation shape object")
        ));
    }

    #[test]
    fn design_notes_round_trip_and_legacy_documents_default_empty() {
        let mut schematic = SchematicState::default();
        let notes = vec![
            crate::state::DesignNote::new(
                91,
                crate::state::Point::new(-20, 30),
                crate::state::DesignNoteKind::PlainText,
                "Bias network\nKeep clear",
            )
            .unwrap(),
            crate::state::DesignNote::new(
                92,
                crate::state::Point::new(-10, 30),
                crate::state::DesignNoteKind::PropertyDisplay,
                "${PART_COUNT} parts",
            )
            .unwrap(),
            crate::state::DesignNote::new(
                93,
                crate::state::Point::new(0, 30),
                crate::state::DesignNoteKind::SpiceDirective,
                ".param rload=1k",
            )
            .unwrap(),
        ];
        schematic.document_mut_for_test().design_notes = notes.clone();
        schematic
            .session
            .editor
            .selection
            .select_only_design_note(93);
        assert_eq!(schematic.copy_selection().design_notes.len(), 1);
        let json = serialize_schematic_file(&SchematicFile::new(schematic)).unwrap();
        let loaded = load_schematic_text(&json, None).unwrap();
        assert_eq!(loaded.document().design_notes, notes);

        let mut legacy: serde_json::Value = serde_json::from_str(&json).unwrap();
        legacy["schematic"]
            .as_object_mut()
            .unwrap()
            .remove("design_notes");
        let loaded = load_schematic_text(&legacy.to_string(), None).unwrap();
        assert!(loaded.document().design_notes.is_empty());
    }

    #[test]
    fn malformed_serialized_design_note_fails_closed() {
        let mut schematic = SchematicState::default();
        schematic.document_mut_for_test().design_notes.push(
            crate::state::DesignNote::new(
                3,
                crate::state::Point::origin(),
                crate::state::DesignNoteKind::PlainText,
                "valid",
            )
            .unwrap(),
        );
        let json = serialize_schematic_file(&SchematicFile::new(schematic)).unwrap();
        let mut value: serde_json::Value = serde_json::from_str(&json).unwrap();
        value["schematic"]["design_notes"][0]["text"] = serde_json::json!("   ");

        assert!(matches!(
            load_schematic_text(&value.to_string(), None),
            Err(SchematicIoError::ParseError(message)) if message.contains("invalid design note")
        ));
    }

    #[test]
    fn schematic_version_requires_current_major() {
        assert!(SchematicVersion::current().is_compatible());
        assert!(
            !SchematicVersion {
                major: 0,
                minor: 9,
                patch: 0,
            }
            .is_compatible()
        );
        assert!(
            !SchematicVersion {
                major: 2,
                minor: 0,
                patch: 0,
            }
            .is_compatible()
        );
    }

    #[test]
    fn suggested_schematic_save_path_defaults_and_enforces_extension() {
        assert_eq!(
            suggested_schematic_save_path(None),
            PathBuf::from("untitled.rsch")
        );
        assert_eq!(
            suggested_schematic_save_path(Some("filter")),
            PathBuf::from("filter.rsch")
        );
        assert_eq!(
            suggested_schematic_save_path(Some("filter.rsch")),
            PathBuf::from("filter.rsch")
        );
    }

    #[test]
    fn schematic_file_serializes_to_versioned_json() {
        let file = SchematicFile::new(SchematicState::default());

        let json = serialize_schematic_file(&file).expect("schematic serializes");

        assert!(json.contains("\"version\""));
        assert!(json.contains("\"schematic\""));
        assert!(json.ends_with('\n'));
    }

    #[test]
    fn schematic_text_load_validates_and_prepares_runtime_state() {
        let mut original = SchematicState::default();
        original.session.current_file = Some(PathBuf::from("stale-native-path.rsch"));
        original.session.is_dirty = true;
        original.session.editor.needs_fit = false;
        original.session.needs_history_reset = false;
        let file = SchematicFile::new(original);
        let json = serialize_schematic_file(&file).expect("schematic serializes");

        let loaded = load_schematic_text(&json, Some(Path::new("browser-filter.rsch")))
            .expect("schematic text loads");

        assert_eq!(
            loaded.session.current_file.as_deref(),
            Some(Path::new("browser-filter.rsch"))
        );
        assert!(loaded.session.editor.needs_fit);
        assert!(loaded.session.needs_history_reset);
        assert!(!loaded.session.is_dirty);
    }

    #[test]
    fn schematic_text_load_without_source_path_clears_stale_file_identity() {
        let mut original = SchematicState::default();
        original.session.current_file = Some(PathBuf::from("stale-native-path.rsch"));
        let file = SchematicFile::new(original);
        let json = serialize_schematic_file(&file).expect("schematic serializes");

        let loaded = load_schematic_text(&json, None).expect("schematic text loads");

        assert!(loaded.session.current_file.is_none());
        assert!(!loaded.session.is_dirty);
    }

    #[test]
    fn schematic_text_load_reports_parse_errors_without_filesystem() {
        let err = load_schematic_text("{not valid json", Some(Path::new("bad.rsch")))
            .expect_err("invalid schematic text fails");

        assert!(matches!(err, SchematicIoError::ParseError(_)));
    }

    #[test]
    fn schematic_text_load_removes_malformed_wires_and_resets_runtime_state() {
        use crate::state::{ComponentType, Point, Wire};

        let mut original = SchematicState::default();
        let live_component_id = original.add_component(ComponentType::Resistor, Point::new(0, 0));
        original
            .document_mut_for_test()
            .wires
            .push(Wire::new(98, Vec::new()));
        original
            .document_mut_for_test()
            .wires
            .push(Wire::new(99, vec![Point::new(5, 5)]));
        original
            .document_mut_for_test()
            .wires
            .push(Wire::new(100, vec![Point::new(0, 0), Point::new(20, 0)]));

        original
            .session
            .editor
            .selection
            .select_component(live_component_id);
        original.session.editor.selection.select_component(404);
        original.session.editor.selection.select_wire(98);
        original.session.editor.selection.select_wire(100);
        original.session.editor.selection.select_wire_segment(99, 0);
        original
            .session
            .editor
            .selection
            .select_wire_segment(100, 0);
        original.session.editor.selection.select_wire_vertex(99, 0);
        original.session.editor.selection.select_wire_vertex(100, 1);

        let json =
            serialize_schematic_file(&SchematicFile::new(original)).expect("schematic serializes");

        let loaded = load_schematic_text(&json, Some(Path::new("corrupt-import.rsch")))
            .expect("repairable schematic loads");

        assert_eq!(loaded.document().wires.len(), 1);
        assert_eq!(loaded.document().wires[0].id, 100);
        assert!(loaded.session.editor.selection.is_empty());
        assert!(
            loaded
                .document()
                .components
                .iter()
                .any(|component| component.id == live_component_id),
            "durable component content still loads"
        );
        assert!(
            loaded
                .document()
                .wires
                .iter()
                .all(|wire| !wire.points.contains(&Point::new(5, 5)))
        );
    }

    #[test]
    fn schematic_text_load_repairs_duplicate_wire_ids() {
        use crate::state::{Point, Wire};
        use std::collections::HashSet;

        let mut original = SchematicState::default();
        original.document_mut_for_test().wires.push(Wire::segment(
            40,
            Point::new(0, 0),
            Point::new(20, 0),
        ));
        original.document_mut_for_test().wires.push(Wire::segment(
            40,
            Point::new(0, 10),
            Point::new(20, 10),
        ));
        original.session.editor.selection.select_wire(40);

        let json =
            serialize_schematic_file(&SchematicFile::new(original)).expect("schematic serializes");

        let mut loaded = load_schematic_text(&json, Some(Path::new("duplicate-wires.rsch")))
            .expect("repairable schematic loads");

        let mut wire_ids: HashSet<u64> =
            loaded.document().wires.iter().map(|wire| wire.id).collect();
        assert_eq!(wire_ids.len(), loaded.document().wires.len());
        assert_eq!(
            loaded
                .document()
                .wires
                .iter()
                .filter(|wire| wire.id == 40)
                .count(),
            1,
            "the original duplicate id must stay with exactly one wire"
        );
        assert!(
            loaded.session.editor.selection.is_empty(),
            "selection is session-local and never reopens with the document"
        );

        let fresh_id = loaded.add_wire(vec![Point::new(0, 20), Point::new(20, 20)]);
        assert!(
            fresh_id.is_some_and(|id| wire_ids.insert(id)),
            "new wires must not reuse repaired ids"
        );
    }
}

// =============================================================================
// Tests
// =============================================================================
