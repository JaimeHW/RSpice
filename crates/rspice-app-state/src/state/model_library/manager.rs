//! The model library.
//!
//! Owns every model a project can resolve, from every source, and seals the
//! exact set a run executed against. Sealing is by content digest, so a
//! library that changes underneath a completed run is detectable rather
//! than silently assumed identical.

mod catalog_identity;
mod project_models;
mod sealing;
mod source_bundle;

pub use rspice_model_library::model_library_source_digest;
pub use rspice_simulation::model_sources::SealedModelExecutionSources;

use serde::{Deserialize, Serialize};
#[cfg(any(test, not(target_arch = "wasm32")))]
use sha2::{Digest as _, Sha256};
use std::collections::{BTreeMap, HashMap};

use rspice_vocabulary::stamped::Stamped;

#[cfg(test)]
use rspice_model_library::ModelValidationFindingSeverity;
use rspice_model_library::lookup::{DefinitionKind, Lookup, ModelLookup, ModelSource};
use rspice_model_library::{
    ModelFileChoice, ModelValidationFinding, ModelValidationReceipt, ModelValidationReceiptInput,
};

#[cfg(test)]
use super::ModelSourceAuthority;
#[cfg(any(test, feature = "test-support"))]
use super::ProjectModelDefinition;
use super::{DeviceModel, ModelLibrary, ModelType, ProcessCorner, ProjectModelRevisionDefinition};
#[cfg(test)]
use super::{ModelLevel, ModelSourceEdge, ModelSourcePin};
use crate::product::{ContentDigest, ModelSourceId, ObjectRevision};
#[cfg(test)]
use rspice_model_library::CornerModelBinding;

pub use rspice_model_library::ProjectModelCommit;

const fn model_validation_platform() -> &'static str {
    if cfg!(target_arch = "wasm32") {
        "browser-wasm32"
    } else if cfg!(target_os = "windows") {
        "desktop-windows"
    } else if cfg!(target_os = "macos") {
        "desktop-macos"
    } else if cfg!(target_os = "linux") {
        "desktop-linux"
    } else {
        "desktop-unsupported"
    }
}

/// Manager for all model libraries
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ModelLibraryManager {
    /// All libraries. This and the receipt below are what a project
    /// saves of the manager, so each is stamped: a mutable access to it
    /// issues a new stamp, and what is derived from them is reused exactly
    /// until one does.
    #[serde(rename = "libraries")]
    catalog: Stamped<rspice_model_library::ModelCatalog>,
    /// Currently selected library
    pub selected_library: Option<String>,
    /// Search filter
    pub filter_text: String,
    /// Filter by model type
    pub filter_type: Option<ModelType>,
    #[serde(default)]
    validation_receipt: Stamped<Option<ModelValidationReceipt>>,
}

impl ModelLibraryManager {
    #[must_use]
    pub fn model_validation_receipt(&self) -> Option<&ModelValidationReceipt> {
        self.validation_receipt.as_ref()
    }

    /// The stamps of what a project saves of the manager, as they stand:
    /// equal stamps, equal catalog and receipt. See
    /// [`rspice_vocabulary::stamped`].
    pub const fn content_stamp(&self) -> [u64; 2] {
        [self.catalog.stamp(), self.validation_receipt.stamp()]
    }

    pub(crate) fn invalidate_model_validation_receipt(&mut self) {
        *self.validation_receipt = None;
    }

    pub fn restore_model_validation_receipt(
        &mut self,
        receipt: Option<ModelValidationReceipt>,
    ) -> Result<(), String> {
        if let Some(receipt) = receipt.as_ref() {
            receipt.verify()?;
        }
        *self.validation_receipt = receipt;
        Ok(())
    }

    pub fn issue_model_validation_receipt(
        &mut self,
        project_revision: ObjectRevision,
        plan_digest: ContentDigest,
        pdk_archive_digest: Option<ContentDigest>,
        execution_schema_version: u32,
        findings: Vec<ModelValidationFinding>,
    ) -> Result<ModelValidationReceipt, String> {
        let (source_count, source_closure_digest) = self.model_validation_source_identity();
        let receipt = ModelValidationReceipt::issue(ModelValidationReceiptInput {
            project_revision,
            model_execution_plan_digest: plan_digest,
            execution_catalog_digest: self.execution_catalog_digest(),
            source_count,
            source_closure_digest,
            pdk_archive_digest,
            engine_version: env!("CARGO_PKG_VERSION").to_owned(),
            execution_schema_version,
            platform: model_validation_platform().to_owned(),
            findings,
            validated_at_unix_ms: crate::time_compat::checked_unix_time_ms().map_err(|error| {
                format!("system clock cannot timestamp model validation: {error}")
            })?,
        })?;
        *self.validation_receipt = Some(receipt.clone());
        Ok(receipt)
    }

    pub fn validate_model_validation_receipt(
        &self,
        project_revision: ObjectRevision,
        plan_digest: ContentDigest,
        pdk_archive_digest: Option<ContentDigest>,
        execution_schema_version: u32,
    ) -> Result<&ModelValidationReceipt, String> {
        let receipt = self.validation_receipt.as_ref().ok_or_else(|| {
            "No durable model-validation receipt exists for this project revision.".to_owned()
        })?;
        receipt.verify()?;
        if receipt.project_revision != project_revision {
            return Err(
                "Model-validation receipt is stale after a project revision change.".to_owned(),
            );
        }
        if receipt.model_execution_plan_digest != plan_digest {
            return Err(
                "Model-validation receipt is stale after the execution plan changed.".to_owned(),
            );
        }
        if receipt.execution_catalog_digest != self.execution_catalog_digest() {
            return Err(
                "Model-validation receipt is stale after the model catalog changed.".to_owned(),
            );
        }
        if receipt.pdk_archive_digest != pdk_archive_digest {
            return Err("Model-validation receipt is stale after the PDK changed.".to_owned());
        }
        if receipt.execution_schema_version != execution_schema_version
            || receipt.engine_version != env!("CARGO_PKG_VERSION")
            || receipt.platform != model_validation_platform()
        {
            return Err(
                "Model-validation receipt was produced by a different engine, schema, or platform."
                    .to_owned(),
            );
        }
        let (source_count, source_closure_digest) = self.model_validation_source_identity();
        if receipt.source_count != source_count
            || receipt.source_closure_digest != source_closure_digest
        {
            return Err(
                "Model-validation receipt is stale after source digests changed.".to_owned(),
            );
        }
        Ok(receipt)
    }

    fn model_validation_source_identity(&self) -> (u64, ContentDigest) {
        self.catalog.model_validation_source_identity()
    }

    /// The order a test making `choices` looks a name up in, its run set's
    /// rows reading `rows` of the files they name: the project's own
    /// models, then each model file it reads in the project's order with
    /// the sections it reads, then the RSpice library.
    #[must_use]
    pub fn model_lookup(
        &self,
        choices: &[ModelFileChoice],
        rows: &rspice_vocabulary::product::ModelSections,
    ) -> ModelLookup {
        ModelLookup::for_test(&self.catalog, choices, rows)
    }

    /// Where a test making `choices`, its rows reading `rows`, finds `name`
    /// as a `kind`, for a component that names the source `named`, or none.
    #[must_use]
    pub fn find_definition(
        &self,
        choices: &[ModelFileChoice],
        rows: &rspice_vocabulary::product::ModelSections,
        kind: DefinitionKind,
        name: &str,
        named: Option<&str>,
    ) -> Lookup {
        self.model_lookup(choices, rows).find(kind, name, named)
    }

    /// The library a lookup found its definition in, when it was a library
    /// of this project rather than the RSpice library.
    #[must_use]
    pub fn library_found(&self, lookup: &Lookup) -> Option<&ModelLibrary> {
        match lookup.found.as_ref()? {
            ModelSource::ProjectModels(library) | ModelSource::File(library) => {
                self.get_library(library)
            }
            ModelSource::RSpiceLibrary => None,
        }
    }

    /// Create a new manager
    pub fn new() -> Self {
        Self::default()
    }

    /// Add a library
    pub fn add_library(&mut self, library: ModelLibrary) {
        self.catalog.add_library(library);
    }

    /// Remove a library
    pub fn remove_library(&mut self, name: &str) -> Option<ModelLibrary> {
        self.catalog.remove_library(name)
    }

    /// Put the library `name` at `place` in the project's order.
    pub fn move_library(&mut self, name: &str, place: usize) -> Result<(), String> {
        self.catalog.move_library(name, place)
    }

    /// The project's libraries in lookup order: its own models, then its
    /// model files, each in the project's order.
    #[must_use]
    pub fn lookup_order(&self) -> Vec<&ModelLibrary> {
        self.catalog.lookup_order()
    }

    /// Get a library
    pub fn get_library(&self, name: &str) -> Option<&ModelLibrary> {
        self.catalog.get_library(name)
    }

    /// Get mutable library
    pub fn get_library_mut(&mut self, name: &str) -> Option<&mut ModelLibrary> {
        self.catalog.get_library_mut(name)
    }

    /// Select a library, refusing a name this project no longer holds.
    ///
    /// It used to be a silent no-op, which is the worst of the three possible
    /// behaviours: every Models surface renders from the selection, so a route
    /// that named a library that had since gone left the *previous* one showing
    /// and read as a route that worked. Refusing by name lets the caller say so.
    pub fn select_library(&mut self, name: &str) -> Result<(), String> {
        if !self.catalog.contains_library(name) {
            return Err(format!(
                "Model library '{name}' is not loaded in this project, so the selection was not \
                 changed."
            ));
        }
        self.selected_library = Some(name.to_string());
        Ok(())
    }

    /// Get current library
    pub fn current_library(&self) -> Option<&ModelLibrary> {
        self.selected_library
            .as_ref()
            .and_then(|name| self.catalog.get_library(name))
    }

    pub fn catalog(&self) -> &rspice_model_library::ModelCatalog {
        &self.catalog
    }

    /// Search for models by name
    pub fn search_models(&self, pattern: &str) -> Vec<(&ModelLibrary, &DeviceModel)> {
        let pattern_lower = pattern.to_lowercase();
        let mut results = Vec::new();

        for lib in self.catalog.libraries() {
            for model in lib.models.values() {
                if model.name.to_lowercase().contains(&pattern_lower)
                    || model.description.to_lowercase().contains(&pattern_lower)
                {
                    if let Some(filter_type) = self.filter_type {
                        if model.model_type == filter_type {
                            results.push((lib, model));
                        }
                    } else {
                        results.push((lib, model));
                    }
                }
            }
        }

        results
    }

    /// Get libraries sorted by name
    pub fn libraries_sorted(&self) -> Vec<&ModelLibrary> {
        self.catalog.libraries_sorted()
    }

    /// Stable owned snapshot used by guarded multi-library project
    /// transactions. Presentation filters remain manager state and are
    /// intentionally excluded.
    pub(crate) fn library_snapshot(&self) -> Vec<ModelLibrary> {
        self.catalog.library_snapshot()
    }

    /// Replace the complete loaded-library set while preserving presentation
    /// state owned by this manager.
    pub(crate) fn replace_library_snapshot(
        &mut self,
        libraries: Vec<ModelLibrary>,
    ) -> Result<(), String> {
        self.catalog.replace_library_snapshot(libraries)?;
        if self
            .selected_library
            .as_ref()
            .is_some_and(|name| !self.catalog.contains_library(name))
        {
            self.selected_library = None;
        }
        Ok(())
    }

    /// Total library count
    pub fn library_count(&self) -> usize {
        self.catalog.library_count()
    }

    /// Total model count across all libraries
    pub fn total_model_count(&self) -> usize {
        self.catalog.libraries().map(|l| l.model_count()).sum()
    }

    /// Clear all
    #[cfg(any(test, feature = "test-support"))]
    pub fn clear(&mut self) {
        self.catalog.clear();
        self.selected_library = None;
    }

    /// Load the model file `path` as a library, reading section `section`
    /// when the file has sections.
    pub fn load_library_file(
        &mut self,
        path: impl AsRef<std::path::Path>,
        section: Option<&str>,
    ) -> Result<String, String> {
        let never = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (path, result) = read_model_file_closure(path.as_ref(), &never)?;
        self.import_read_model_file(&path, result, section)
    }

    /// Load the model file `path` as a library, as [`Self::load_library_file`]
    /// does with no section chosen, and say what the file holds. Setting
    /// `cancel` stops the reading.
    pub fn read_library_file(
        &mut self,
        path: &std::path::Path,
        cancel: &std::sync::Arc<std::sync::atomic::AtomicBool>,
    ) -> Result<(String, super::file_reading::ModelFileContents), String> {
        let (path, result) = read_model_file_closure(path, cancel)?;
        let contents = super::file_reading::ModelFileContents::of(&path, &result);
        let name = self.import_read_model_file(&path, result, None)?;
        Ok((name, contents))
    }

    /// Read the model file `path` as the library `name`, whatever the file
    /// is called, in the place `name` has in the project's order (at the
    /// end when the project has no library of that name). Every model a
    /// component binds to `name`, and every section a test chose of it,
    /// still finds it. The library is linked to the file; on an error the
    /// project is left as it was.
    ///
    /// Reading the file a library already reads keeps what the library
    /// holds beyond the file, as reading it under the file's own name does;
    /// a library pointed at another file starts again from that file.
    pub fn read_library_file_as(
        &mut self,
        name: &str,
        path: &std::path::Path,
        section: Option<&str>,
    ) -> Result<(), String> {
        let stem = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or("unnamed")
            .to_owned();
        let mut scratch = Self::new();
        if let Some(held) = self
            .get_library(name)
            .filter(|held| held.root_path.as_deref() == Some(path))
        {
            let mut held = held.clone();
            held.name.clone_from(&stem);
            scratch.add_library(held);
        }
        let read = scratch.load_library_file(path, section)?;
        let mut library = scratch
            .remove_library(&read)
            .ok_or_else(|| format!("its library {read} did not load"))?;
        name.clone_into(&mut library.name);
        let place = self
            .catalog
            .library_order()
            .iter()
            .position(|listed| listed == name);
        self.catalog.remove_library(name);
        self.catalog.add_library(library);
        match place {
            Some(place) => self.catalog.move_library(name, place),
            None => Ok(()),
        }
    }

    /// Keep the linked library `name` in the project: the bytes of every
    /// file it read, under their paths from the folder that holds them all.
    /// A run reads the copy wherever the files go later. The library keeps
    /// its name; on an error it is left linked.
    pub fn copy_library_into_project(&mut self, name: &str) -> Result<(), String> {
        let library = self
            .get_library(name)
            .cloned()
            .ok_or_else(|| format!("There is no model library '{name}'."))?;
        if library.source_authority != super::ModelSourceAuthority::External {
            return Err(format!(
                "Model library '{name}' is already kept in the project."
            ));
        }
        let root = library
            .root_path
            .clone()
            .ok_or_else(|| format!("Model library '{name}' names no file."))?;
        let (root_member, files) = copied_members(&root, &library.source_contents)?;
        self.catalog.remove_library(name);
        match self.load_library_bundle_from_root(&root_member, &root_member, files, None) {
            Ok(copied) if copied == name => Ok(()),
            Ok(copied) => {
                self.catalog.remove_library(&copied);
                self.catalog.add_library(library);
                Err(format!(
                    "Model library '{name}' would be kept as '{copied}', so it was left linked."
                ))
            }
            Err(error) => {
                self.catalog.add_library(library);
                Err(error)
            }
        }
    }

    fn import_read_model_file(
        &mut self,
        path: &std::path::Path,
        result: rspice_core::library::LibParseResult,
        section: Option<&str>,
    ) -> Result<String, String> {
        self.catalog.import_external_library(
            path,
            result,
            section,
            source_bundle::limits(),
            source_bundle::capture_external_hdl_sources,
        )
    }

    /// Import one self-contained model source from authenticated bytes.
    #[cfg(any(test, feature = "test-support", target_arch = "wasm32"))]
    pub fn load_library_bytes(
        &mut self,
        file_name: &str,
        bytes: Vec<u8>,
        section: Option<&str>,
    ) -> Result<String, String> {
        self.load_library_bundle(file_name, vec![(file_name.to_owned(), bytes)], section)
    }

    /// Import a browser-selected source tree with one unambiguous executable
    /// root. Every reachable `.include`, external `.lib`, and Verilog-A edge is
    /// resolved relative to its owner; unreachable uploads are ignored. If a
    /// tree has multiple possible roots, callers must use
    /// [`Self::load_library_bundle_from_root`] to make the choice explicit.
    #[cfg(any(test, feature = "test-support", target_arch = "wasm32"))]
    pub fn load_library_bundle(
        &mut self,
        display_name: &str,
        files: Vec<(String, Vec<u8>)>,
        section: Option<&str>,
    ) -> Result<String, String> {
        self.load_library_bundle_with_root(display_name, None, files, section)
    }

    /// Import a browser-selected source tree from one explicit executable
    /// entry. Unreachable members are neither decoded nor retained.
    pub fn load_library_bundle_from_root(
        &mut self,
        display_name: &str,
        root_member: &str,
        files: Vec<(String, Vec<u8>)>,
        section: Option<&str>,
    ) -> Result<String, String> {
        self.load_library_bundle_with_root(display_name, Some(root_member), files, section)
    }

    fn load_library_bundle_with_root(
        &mut self,
        display_name: &str,
        root_member: Option<&str>,
        files: Vec<(String, Vec<u8>)>,
        section: Option<&str>,
    ) -> Result<String, String> {
        let (lib_name, library) = source_bundle::build(display_name, root_member, files, section)?;
        if self.catalog.contains_library(&lib_name) {
            return Err(format!(
                "Model library '{lib_name}' already exists; remove it before importing replacement bytes"
            ));
        }
        self.catalog.add_library(library);
        Ok(lib_name)
    }

    /// Every executable library's cards at its chosen section.
    #[cfg(test)]
    pub fn reference_model_cards(&self) -> Result<Vec<String>, String> {
        self.seal_execution_sources()?.reference_model_cards()
    }

    /// Resolve every source the points reading each of `section_sets`
    /// read, every file no set names at its chosen section.
    #[cfg(test)]
    pub fn corner_model_bindings(
        &self,
        section_sets: &[crate::product::ModelSections],
    ) -> Result<Vec<CornerModelBinding>, String> {
        self.seal_execution_sources()?
            .corner_model_bindings(section_sets)
    }
}

/// The path of a copied library's own file among its files, and each file
/// under its path from the folder that holds them all, with its bytes.
type CopiedMembers = (String, Vec<(String, Vec<u8>)>);

/// The files `contents` holds, each under its path from the folder that
/// holds them all, and the path of `root` among them.
fn copied_members(
    root: &std::path::Path,
    contents: &[rspice_model_library::ModelSourceContent],
) -> Result<CopiedMembers, String> {
    let mut base = root
        .parent()
        .unwrap_or(std::path::Path::new(""))
        .to_path_buf();
    for content in contents {
        while !content.path.starts_with(&base) {
            if !base.pop() {
                break;
            }
        }
    }
    let member = |path: &std::path::Path| {
        path.strip_prefix(&base).ok().map(|relative| {
            relative
                .components()
                .map(|part| part.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/")
        })
    };
    let root_member = member(root)
        .filter(|member| !member.is_empty())
        .ok_or_else(|| format!("'{}' cannot be copied into the project.", root.display()))?;
    let files = contents
        .iter()
        .map(|content| {
            member(&content.path)
                .filter(|member| !member.is_empty())
                .map(|member| (member, content.bytes.clone()))
                .ok_or_else(|| {
                    format!(
                        "'{}' cannot be copied into the project.",
                        content.path.display()
                    )
                })
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok((root_member, files))
}

/// Read the model file `path` and every file it reads, as a run reads them:
/// its canonical path and what it holds. Setting `cancel` stops the reading.
fn read_model_file_closure(
    path: &std::path::Path,
    cancel: &std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> Result<(std::path::PathBuf, rspice_core::library::LibParseResult), String> {
    let path = std::fs::canonicalize(path).map_err(|error| {
        format!(
            "Failed to resolve model library '{}': {error}",
            path.display()
        )
    })?;
    let base_dir = path.parent().unwrap_or(std::path::Path::new("."));
    let result = rspice_core::library::LibParser::new(base_dir)
        .parse_file_with_abort(&path, cancel)
        .map_err(|error| {
            if error.kind() == std::io::ErrorKind::Interrupted {
                "The reading was cancelled.".to_owned()
            } else {
                format!(
                    "Failed to parse model library '{}': {error}",
                    path.display()
                )
            }
        })?;
    Ok((path, result))
}

#[cfg(test)]
mod tests;
