//! The model library.
//!
//! Owns every model a project can resolve, from every source, and seals the
//! exact set a run executed against. Sealing is by content digest, so a
//! library that changes underneath a completed run is detectable rather
//! than silently assumed identical.

use crate::diagnostics::display_source_path;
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

use rspice_model_library::ModelFileChoice;
use rspice_model_library::lookup::{Lookup, ModelLookup, ModelSource};
use rspice_model_library::shipped::{ProjectDevices, RSPICE_LIBRARY};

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

/// Manager for all model libraries
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ModelLibraryManager {
    /// All libraries: what a project saves of the manager, so it is
    /// stamped: a mutable access to it issues a new stamp, and what is
    /// derived from it is reused exactly until one does.
    #[serde(rename = "libraries")]
    catalog: Stamped<rspice_model_library::ModelCatalog>,
    /// Currently selected library
    pub selected_library: Option<String>,
    /// Search filter
    pub filter_text: String,
    /// Filter by model type
    pub filter_type: Option<ModelType>,
}

impl ModelLibraryManager {
    /// The stamp of what a project saves of the manager, as it stands:
    /// equal stamps, equal catalog. See [`rspice_vocabulary::stamped`].
    pub const fn content_stamp(&self) -> u64 {
        self.catalog.stamp()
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

    /// The RSpice library's named devices, as the project has them.
    #[must_use]
    pub fn devices(&self) -> &ProjectDevices {
        self.catalog.devices()
    }

    pub fn set_devices(&mut self, devices: ProjectDevices) {
        self.catalog.set_devices(devices);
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

    /// The files of [`Self::lookup_order`] a run reads cards from: all but
    /// the Touchstone files, which an S-parameter block reads by name.
    #[must_use]
    pub fn card_files(&self) -> Vec<&ModelLibrary> {
        let mut listed = self.lookup_order();
        listed.retain(|library| !library.is_touchstone());
        listed
    }

    /// The project's library `name`, or the RSpice library's named devices.
    pub fn get_library(&self, name: &str) -> Option<&ModelLibrary> {
        self.catalog
            .get_library(name)
            .or_else(|| (name == RSPICE_LIBRARY).then(|| self.devices().library()))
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
                "The project has no model file '{name}', so the selection was not \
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
        // The datasheet points are the project's, so they stay with the
        // library wherever its file is now.
        if let Some(held) = self.get_library(name) {
            library.datasheets.clone_from(&held.datasheets);
        }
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

    /// The library `name`, which the project holds as `held`, read again
    /// from its file `path`, as [`Self::read_library_file_as`] reads it. A
    /// reader off the interface thread is handed the one library, never a
    /// copy of every model file of the project.
    pub fn library_read_again(
        held: Option<ModelLibrary>,
        name: &str,
        path: &std::path::Path,
    ) -> Result<ModelLibrary, String> {
        let mut scratch = Self::new();
        if let Some(held) = held {
            scratch.add_library(held);
        }
        scratch.read_library_file_as(name, path, None)?;
        scratch
            .remove_library(name)
            .ok_or_else(|| format!("its library {name} did not load"))
    }

    /// Keep the linked library `name` in the project: the bytes of every
    /// file it read, under their paths from the folder that holds them all.
    /// A run reads the copy wherever the files go later. The library keeps
    /// its name and its place in the order; on an error it is left linked.
    pub fn copy_library_into_project(&mut self, name: &str) -> Result<(), String> {
        let library = self
            .get_library(name)
            .cloned()
            .ok_or_else(|| format!("The project has no model file '{name}'."))?;
        if library.source_authority != super::ModelSourceAuthority::External {
            return Err(format!(
                "The model file '{name}' is already copied into the project."
            ));
        }
        let root = library.root_path.clone().ok_or_else(|| {
            format!("The model file '{name}' does not say where it is read from.")
        })?;
        let (root_member, files) = copied_members(&root, &library.source_contents)?;
        let place = self
            .catalog
            .library_order()
            .iter()
            .position(|listed| listed == name);
        self.catalog.remove_library(name);
        let result = match self.load_library_bundle_from_root(
            &root_member,
            &root_member,
            files,
            None,
        ) {
            Ok(copied) if copied == name => {
                if let Some(copy) = self.catalog.get_library_mut(name) {
                    copy.datasheets = library.datasheets;
                }
                Ok(())
            }
            Ok(copied) => {
                self.catalog.remove_library(&copied);
                self.catalog.add_library(library);
                Err(format!(
                    "The copy of the model file '{name}' would be named '{copied}', so it was left linked."
                ))
            }
            Err(error) => {
                self.catalog.add_library(library);
                Err(error)
            }
        };
        // A run looks a name up in the same order as before.
        if let Some(place) = place {
            self.catalog.move_library(name, place)?;
        }
        result
    }

    /// Copy `library`, read from disk and no file of the project yet, into
    /// the project: the bytes of every file it reads, under their paths from
    /// the folder that holds them all. It goes last in the order, named for
    /// its file, with a number after it where the project has another file of
    /// that name. Returns the name.
    pub fn add_copy_of(&mut self, library: &ModelLibrary) -> Result<String, String> {
        let root = library.root_path.as_deref().ok_or_else(|| {
            format!(
                "The model file '{}' does not say where it is read from.",
                library.name
            )
        })?;
        let (root_member, files) = copied_members(root, &library.source_contents)?;
        let (name, mut copy) = source_bundle::build(&root_member, Some(&root_member), files, None)?;
        copy.name = std::iter::once(name.clone())
            .chain((2..).map(|number| format!("{name}-{number}")))
            .find(|name| !self.catalog.contains_library(name))
            .unwrap_or(name);
        let name = copy.name.clone();
        self.catalog.add_library(copy);
        Ok(name)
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
                "The project already has a model file named '{lib_name}'; remove it before adding another"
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
        .ok_or_else(|| {
            format!(
                "'{}' cannot be copied into the project.",
                display_source_path(root)
            )
        })?;
    let files = contents
        .iter()
        .map(|content| {
            member(&content.path)
                .filter(|member| !member.is_empty())
                .map(|member| (member, content.bytes.clone()))
                .ok_or_else(|| {
                    format!(
                        "'{}' cannot be copied into the project.",
                        display_source_path(&content.path)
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
            "The model file '{}' was not found: {error}",
            display_source_path(path)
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
                    "The model file '{}' could not be read: {error}",
                    display_source_path(&path)
                )
            }
        })?;
    Ok((path, result))
}

#[cfg(test)]
mod tests;
