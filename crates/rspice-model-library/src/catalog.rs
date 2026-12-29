//! Portable model catalog and atomic edits to project-owned definitions.
//!
//! The serialized representation remains the library-name map used by projects.
//! Host discovery, presentation selection, and execution services are separate.

use crate::shipped::{ProjectDevices, RSPICE_LIBRARY};
use crate::{
    ModelLibrary, ModelSourceAuthority, ProjectModelDefinition, ProjectModelRevisionDefinition,
};
use rspice_vocabulary::product::{ContentDigest, ModelSourceId, ObjectRevision};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use std::collections::HashMap;
use std::path::Path;

mod bindings;
pub use bindings::{corners_read, sections_read};
mod external_import;
mod identity;
mod project_models;
#[cfg(test)]
mod tests;

pub use external_import::CapturedHdlSources;
pub use external_import::refuse_unimportable_parse;
#[cfg(any(test, feature = "catalog-test-observation"))]
pub use identity::CATALOG_LIBRARY_SERIALIZATIONS;
pub use identity::model_library_source_digest;
pub(crate) use project_models::validate_project_library_name;
pub use project_models::{ProjectModelCommit, ProjectModelTarget};

#[cfg(any(test, feature = "catalog-test-observation"))]
thread_local! {
    /// How many times this thread sorted every library of a catalog by name.
    /// A surface that sorts on every frame pays for the whole catalog per
    /// repaint, and nothing it paints shows it; counting is how a test states
    /// it.
    pub static CATALOG_SORTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The project's model libraries, in the order the project lists them.
///
/// The order is the lookup order of its model files: a name two files define
/// is read from the earlier one. It is the order libraries were added in
/// until one is moved. The serialized form is the library-name map; a
/// catalogue read from one lists its libraries by name.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(from = "HashMap<String, ModelLibrary>")]
pub struct ModelCatalog {
    libraries: HashMap<String, ModelLibrary>,
    /// Every library's name, once, in the project's order.
    order: Vec<String>,
    /// The RSpice library's named devices, as the project has them. They are
    /// no library of the project's, so the map leaves them out.
    devices: ProjectDevices,
}

impl From<HashMap<String, ModelLibrary>> for ModelCatalog {
    fn from(libraries: HashMap<String, ModelLibrary>) -> Self {
        let mut order = libraries.keys().cloned().collect::<Vec<_>>();
        order.sort();
        Self {
            libraries,
            order,
            devices: ProjectDevices::default(),
        }
    }
}

impl Serialize for ModelCatalog {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.libraries.serialize(serializer)
    }
}

/// What a project calls the model file `file`, where `taken` says which
/// names it has: the file's name without the extension; where that is taken,
/// its whole name; where another file it holds is called the same, as
/// `alike` says, the whole name with the folder the file is in, for a file
/// that stands in one on this computer; and else the whole name with the first
/// free number after it. The name, once given, is the library's own and stays
/// when the file moves or is replaced.
#[must_use]
pub fn model_file_name(file: &Path, alike: bool, taken: impl Fn(&str) -> bool) -> String {
    let text = |part: Option<&std::ffi::OsStr>| {
        part.map(|part| part.to_string_lossy().into_owned())
            .filter(|part| !part.is_empty())
    };
    let whole = text(file.file_name()).unwrap_or_else(|| "unnamed".to_owned());
    let on_disk = file.has_root() && !crate::is_kept_source_path(file);
    let folder = file.parent().filter(|_| on_disk);
    let folder = folder.and_then(|folder| text(folder.file_name()));
    [
        text(file.file_stem()),
        (!alike).then(|| whole.clone()),
        folder.map(|folder| format!("{whole} ({folder})")),
    ]
    .into_iter()
    .flatten()
    .chain((2..).map(|number| format!("{whole}-{number}")))
    .find(|name| !taken(name))
    .unwrap_or(whole)
}

/// Whether two model files are called the same, in whatever letter case and
/// folder.
#[must_use]
pub fn same_file_name(one: &Path, other: &Path) -> bool {
    match (one.file_name(), other.file_name()) {
        (Some(one), Some(other)) => one
            .to_string_lossy()
            .eq_ignore_ascii_case(&other.to_string_lossy()),
        _ => false,
    }
}

impl ModelCatalog {
    /// Add `library`, after every library the catalogue lists, or in the
    /// place of the library of its name.
    pub fn add_library(&mut self, library: ModelLibrary) {
        let name = library.name.clone();
        if self.libraries.insert(name.clone(), library).is_none() {
            self.order.push(name);
        }
    }

    /// Put `library` in the place of the library `name`: under that name,
    /// where that one stands in the order, with the datasheet points the
    /// project keeps for its parts. Every model bound to the name, and every
    /// section a test chose of it, still finds it. A name the project does
    /// not hold goes last.
    pub fn replace_library(&mut self, name: &str, mut library: ModelLibrary) {
        name.clone_into(&mut library.name);
        if let Some(held) = self.libraries.get(name) {
            library.datasheets.clone_from(&held.datasheets);
        }
        self.add_library(library);
    }

    /// The name a library of the model file `file` takes here, as
    /// [`model_file_name`] gives it.
    #[must_use]
    pub fn free_name(&self, file: &Path) -> String {
        model_file_name(file, self.has_file_called(file), |name| self.has_name(name))
    }

    /// Whether a library's file is called what `file` is.
    #[must_use]
    pub fn has_file_called(&self, file: &Path) -> bool {
        let mut roots = self.libraries.values();
        roots.any(|library| {
            let root = library.root_path.as_deref();
            root.is_some_and(|root| same_file_name(root, file))
        })
    }

    /// Whether a library has the name `name`, in whatever letter case: a
    /// lookup reads the two as one.
    #[must_use]
    pub fn has_name(&self, name: &str) -> bool {
        let mut names = self.libraries.keys().map(String::as_str);
        name.eq_ignore_ascii_case(RSPICE_LIBRARY)
            || names.any(|held| held.eq_ignore_ascii_case(name))
    }

    pub fn remove_library(&mut self, name: &str) -> Option<ModelLibrary> {
        let removed = self.libraries.remove(name)?;
        self.order.retain(|listed| listed != name);
        Some(removed)
    }

    /// Put the library `name` at `place` in the project's order, or say why
    /// it cannot go there.
    pub fn move_library(&mut self, name: &str, place: usize) -> Result<(), String> {
        let at = self
            .order
            .iter()
            .position(|listed| listed == name)
            .ok_or_else(|| format!("The project holds no model library named {name}."))?;
        if place >= self.order.len() {
            return Err(format!("{name} cannot move past the end of the list."));
        }
        let moved = self.order.remove(at);
        self.order.insert(place, moved);
        Ok(())
    }

    /// The libraries' names in the project's order.
    #[must_use]
    pub fn library_order(&self) -> &[String] {
        &self.order
    }

    /// The RSpice library's named devices, as the project has them.
    #[must_use]
    pub const fn devices(&self) -> &ProjectDevices {
        &self.devices
    }

    pub fn set_devices(&mut self, devices: ProjectDevices) {
        self.devices = devices;
    }

    pub fn get_library(&self, name: &str) -> Option<&ModelLibrary> {
        self.libraries.get(name)
    }

    pub fn get_library_mut(&mut self, name: &str) -> Option<&mut ModelLibrary> {
        self.libraries.get_mut(name)
    }

    pub fn contains_library(&self, name: &str) -> bool {
        self.libraries.contains_key(name)
    }

    /// Every library, in the project's order.
    pub fn libraries(&self) -> impl Iterator<Item = &ModelLibrary> {
        self.order
            .iter()
            .filter_map(|name| self.libraries.get(name))
    }

    /// Every library with its name, in the project's order.
    pub fn iter(&self) -> impl Iterator<Item = (&String, &ModelLibrary)> {
        self.order
            .iter()
            .filter_map(|name| self.libraries.get_key_value(name))
    }

    pub fn library_count(&self) -> usize {
        self.libraries.len()
    }

    pub fn clear(&mut self) {
        self.libraries.clear();
        self.order.clear();
        self.devices = ProjectDevices::default();
    }

    pub fn libraries_sorted(&self) -> Vec<&ModelLibrary> {
        #[cfg(any(test, feature = "catalog-test-observation"))]
        CATALOG_SORTS.with(|sorts| sorts.set(sorts.get() + 1));
        let mut libs: Vec<_> = self.libraries.values().collect();
        libs.sort_by(|a, b| a.name.cmp(&b.name));
        libs
    }

    /// Every library, in the project's order.
    pub fn library_snapshot(&self) -> Vec<ModelLibrary> {
        self.libraries().cloned().collect()
    }

    pub fn project_model_definition_identities(
        &self,
    ) -> Result<Vec<(ModelSourceId, String, ObjectRevision, ContentDigest)>, String> {
        let mut identities = Vec::new();
        for library in self
            .libraries
            .values()
            .filter(|library| library.source_authority.is_project_owned())
        {
            let ModelSourceAuthority::ProjectOwned {
                source_id,
                revision: library_revision,
                ..
            } = library.source_authority
            else {
                continue;
            };
            for (model_name, model) in &library.models {
                let metadata = library
                    .model_definition_metadata
                    .get(model_name)
                    .cloned()
                    .ok_or_else(|| {
                        format!(
                            "The project keeps no details of model '{1}' of '{0}', so a run cannot read it",
                            library.name, model_name
                        )
                    })?;
                let definition = ProjectModelRevisionDefinition::new(
                    ProjectModelDefinition::from_device_model(model),
                    metadata,
                );
                let canonical = definition.canonical_source().map_err(|error| {
                    format!(
                        "Model '{1}' of the project's '{0}' cannot be read for a run: {error}",
                        library.name, model_name
                    )
                })?;
                let definition_identity =
                    definition.project_source_identity().map_err(|error| {
                        format!(
                            "Model '{1}' of the project's '{0}' cannot be matched to its saved text: {error}",
                            library.name, model_name
                        )
                    })?;
                let revision = definition_identity
                    .as_ref()
                    .map_or(library_revision, |identity| identity.revision);
                let digest = ContentDigest::from_bytes(Sha256::digest(canonical.as_bytes()).into());
                if let Some(identity) = definition_identity
                    && (identity.source_id != source_id || identity.content_digest != digest)
                {
                    return Err(format!(
                        "Model '{1}' of the project's '{0}' differs from its saved text; save the model again",
                        library.name, model_name
                    ));
                }
                identities.push((source_id, model_name.clone(), revision, digest));
            }
        }
        identities.sort_by(|left, right| {
            left.0
                .as_uuid()
                .cmp(&right.0.as_uuid())
                .then_with(|| {
                    left.1
                        .to_ascii_lowercase()
                        .cmp(&right.1.to_ascii_lowercase())
                })
                .then_with(|| left.2.cmp(&right.2))
                .then_with(|| left.3.cmp(&right.3))
        });
        identities.dedup();
        Ok(identities)
    }

    /// Replace every library with `libraries`, listed in their order.
    pub fn replace_library_snapshot(&mut self, libraries: Vec<ModelLibrary>) -> Result<(), String> {
        let mut replacement = HashMap::with_capacity(libraries.len());
        let mut order = Vec::with_capacity(libraries.len());
        for library in libraries {
            if replacement.contains_key(&library.name) {
                return Err(format!(
                    "Model-library snapshot repeats library '{}'",
                    library.name
                ));
            }
            order.push(library.name.clone());
            replacement.insert(library.name.clone(), library);
        }
        self.libraries = replacement;
        self.order = order;
        Ok(())
    }
}
