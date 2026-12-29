//! A Verilog-A file that takes the place of another in the project folder.
//!
//! A source the project keeps in the file replaced stays that source: its
//! cells read the new text from then on, and a module none of them selects
//! gets a cell of its own. Every other source that includes a file replaced
//! reads it again too. The files, the sources and the cells change in one
//! step, which Undo takes back with what the files held.

use std::path::Path;

use super::Model;
use crate::state::workspace::metadata_value;
use crate::state::{CellViewRef, ProjectSourceBundle, ProjectSourceId};
#[cfg(not(target_arch = "wasm32"))]
use {
    super::{creation_of, place_module_views},
    crate::state::ProjectLibraryMutation,
    crate::state::workspace::{DeclaredModule, ReplacedFile, read_source_file},
};

/// What [`Model::publish_replaced_source`] made of the project's sources.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug, Clone)]
pub struct ReplacedSource {
    /// The source kept in the main file: the one the project had there, else
    /// the new one.
    pub source: ProjectSourceId,
    /// Every source of the project that holds another text now.
    pub changed: Vec<ProjectSourceId>,
}

/// The path the sources hold the file at `path` by, for comparing.
fn file_key(path: &Path) -> Option<String> {
    let logical = rspice_design::project_sources::disk_logical_path(&path.to_string_lossy());
    logical.map(|logical| logical.to_lowercase())
}

impl Model {
    /// The sources the project keeps in the file at `path`, their main file.
    #[must_use]
    pub fn sources_kept_in(&self, path: &Path) -> Vec<ProjectSourceId> {
        let content = &self.workspace.content;
        let folder = content.project.data_root();
        let key = file_key(path);
        content
            .project_sources
            .iter_bundles()
            .filter(|source| {
                let kept = source.file_path(folder);
                key.is_some() && kept.is_some_and(|kept| file_key(&kept) == key)
            })
            .map(ProjectSourceBundle::id)
            .collect()
    }

    /// The cell views `sources` serve, each with the module it selects.
    #[must_use]
    pub fn modules_of_sources(
        &self,
        sources: &[ProjectSourceId],
    ) -> Vec<(CellViewRef, Option<String>)> {
        let held = &self.workspace.content.project_sources;
        let module = |reference: &CellViewRef| {
            let library = self.library_manager.get_library(&reference.library)?;
            let cell = library.get_cell(&reference.cell)?;
            let view = cell.get_view(&reference.view)?;
            metadata_value(
                [&view.metadata, &cell.metadata],
                &["veriloga.module", "netlist.module"],
            )
        };
        sources
            .iter()
            .filter_map(|id| held.get_bundle(*id))
            .flat_map(ProjectSourceBundle::cell_views)
            .map(|reference| (reference.clone(), module(reference)))
            .collect()
    }

    /// The first of the files `paths` that a source of the project holds
    /// with a change not saved yet.
    pub fn unsaved_source_file<'a>(
        &self,
        paths: impl IntoIterator<Item = &'a Path>,
    ) -> Option<&'a Path> {
        let unsaved = self
            .workspace
            .content
            .project_sources
            .iter_bundles()
            .flat_map(ProjectSourceBundle::unsaved_disk_files)
            .map(|(logical, _)| logical.to_lowercase())
            .collect::<std::collections::BTreeSet<_>>();
        paths
            .into_iter()
            .find(|path| file_key(path).is_some_and(|key| unsaved.contains(&key)))
    }

    /// Make the project read `files`, which have just been written over with
    /// what `bundle` holds, in one step of Undo with the cells `plan` gives
    /// its modules: `bundle` becomes a source of the project unless one is
    /// kept in its main file already. When this is refused, the files are the
    /// caller's to write back.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn publish_replaced_source(
        &mut self,
        plan: &[(DeclaredModule, CellViewRef, bool)],
        bundle: ProjectSourceBundle,
        files: Vec<ReplacedFile>,
    ) -> Result<ReplacedSource, String> {
        let content = &self.workspace.content;
        let folder = content.project.data_root().map(Path::to_path_buf);
        let held = bundle
            .file_path(folder.as_deref())
            .and_then(|root| self.sources_kept_in(&root).into_iter().next());
        let mut sources = content.project_sources.clone();
        let written = files
            .iter()
            .filter_map(|file| file_key(file.path()))
            .collect::<Vec<_>>();
        let readers = sources
            .iter_bundles()
            .filter(|source| {
                source
                    .disk_files()
                    .any(|(logical, _)| written.contains(&logical.to_lowercase()))
            })
            .map(|source| (source.id(), source.revision()))
            .collect::<Vec<_>>();
        for (id, _) in &readers {
            read_source_file(&mut sources, *id, folder.as_deref())?;
        }
        let changed = readers
            .into_iter()
            .filter(|(id, revision)| {
                sources
                    .get_bundle(*id)
                    .is_some_and(|source| source.revision() != *revision)
            })
            .map(|(id, _)| id)
            .collect();
        let mut source = match held {
            Some(id) => sources
                .remove_bundle(id)
                .ok_or_else(|| "The source went while it was read.".to_owned())?,
            None => bundle,
        };
        let mut libraries = self.library_manager.clone();
        place_module_views(&mut libraries, &mut source, plan)?;
        let mutation = match (plan.first(), source.cell_views().next()) {
            (Some((_, first, new_cell)), _) => creation_of(first, *new_cell),
            (None, Some(reader)) => {
                // What the cells read changed and no cell did. The catalog's
                // revision moves with the project's all the same.
                let _ = libraries.edit_library(&reader.library);
                ProjectLibraryMutation::EditProperties {
                    library: reader.library.clone(),
                    cell: Some(reader.cell.clone()),
                }
            }
            (None, None) => return Err("The source declares no module.".to_owned()),
        };
        let id = source.id();
        sources
            .insert_bundle(source)
            .map_err(|error| error.to_string())?;
        let mut prepared = self.preflight_project_library_mutation(mutation)?;
        prepared.start.wrote_over(files);
        self.workspace.content.project_sources = sources;
        self.workspace.content.project_sources_dirty = true;
        self.library_manager = libraries;
        self.publish_project_library_mutation(prepared);
        Ok(ReplacedSource {
            source: id,
            changed,
        })
    }
}
