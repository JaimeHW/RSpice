//! A library's parts in the project's stores, as the files of a folder of
//! its own, and back.
//!
//! Nothing is converted: the catalog's records, the drawings and the
//! source bundles move between a store and a file in the form each
//! already takes in the project file. Sheet catalogs stay in the project
//! with the rest of Design Management, whose annotation names their sheets.

use std::collections::BTreeMap;

use rspice_design::library::folder::{
    CellFile, CellViewFile, EncodedFile, LibraryFile, LibraryFileError, LibraryManifest,
    encode_library_file,
};
use rspice_design::project_sources::ProjectSourceOwner;
use rspice_design_model::cell_view::CellViewRef;
use rspice_project_contract::ProjectLibraries;
use uuid::Uuid;

use super::{LibrarySourceCompiles, ProjectWorkspace};

/// Everything a library folder holds, as its files' contents. Each file's
/// revision is stamped when it is encoded.
#[derive(Debug, Clone)]
pub struct LibraryImage {
    pub manifest: LibraryManifest,
    pub cells: BTreeMap<String, CellFile>,
    pub cellviews: BTreeMap<LibraryFile, CellViewFile>,
}

impl LibraryImage {
    /// Every file the folder holds: the manifest, then each cell's own file
    /// and its cellviews.
    pub fn files(&self) -> Vec<LibraryFile> {
        std::iter::once(LibraryFile::Manifest)
            .chain(self.cells.keys().map(LibraryFile::cell))
            .chain(self.cellviews.keys().cloned())
            .collect()
    }

    pub fn name(&self) -> &str {
        &self.manifest.name
    }

    /// The exact bytes of `file` at `revision`; none for a file the folder
    /// does not hold.
    pub fn encode(
        &self,
        file: &LibraryFile,
        revision: u64,
    ) -> Option<Result<EncodedFile, LibraryFileError>> {
        Some(match file {
            LibraryFile::Manifest => {
                let mut manifest = self.manifest.clone();
                manifest.revision = revision;
                encode_library_file(&manifest)
            }
            LibraryFile::Cell { cell } => {
                let mut record = self.cells.get(cell)?.clone();
                record.revision = revision;
                encode_library_file(&record)
            }
            LibraryFile::CellView { .. } => {
                let mut record = self.cellviews.get(file)?.clone();
                record.revision = revision;
                encode_library_file(&record)
            }
        })
    }

    /// The revision each file was read at, as its own record states it.
    pub fn revision(&self, file: &LibraryFile) -> Option<u64> {
        match file {
            LibraryFile::Manifest => Some(self.manifest.revision),
            LibraryFile::Cell { cell } => self.cells.get(cell).map(|record| record.revision),
            LibraryFile::CellView { .. } => self.cellviews.get(file).map(|record| record.revision),
        }
    }
}

impl ProjectWorkspace {
    /// The parts of `library` as the files of its folder, from the catalog
    /// and the stores as they stand. Every revision is zero.
    pub fn library_image(
        &self,
        libraries: &ProjectLibraries,
        name: &str,
        id: Uuid,
    ) -> Option<LibraryImage> {
        let library = libraries.get_library(name)?;
        let mut cells = BTreeMap::new();
        let mut cellviews = BTreeMap::new();
        for cell in library.cells.values() {
            cells.insert(cell.name.clone(), CellFile::of_cell(cell, 0));
            for view in cell.views.values() {
                let reference = CellViewRef::new(name, &cell.name, &view.name);
                let mut file = CellViewFile::of_view(view, 0);
                file.drawing = self.schematic_buffers.get(&reference.key()).cloned();
                file.source = self
                    .project_sources
                    .bundle_for_owner(&ProjectSourceOwner::cell_view(reference))
                    .cloned();
                cellviews.insert(LibraryFile::cell_view(&cell.name, view), file);
            }
        }
        Some(LibraryImage {
            manifest: LibraryManifest::of_library(library, id, 0),
            cells,
            cellviews,
        })
    }

    /// Take every part of `library` out of the stores: its drawings and
    /// source bundles. What this project's compiles said of its sources stays
    /// until the library is read again or [`Self::forget_library_compiles`].
    /// The catalog record is the caller's.
    pub fn remove_library_parts(&mut self, libraries: &ProjectLibraries, name: &str) {
        let Some(library) = libraries.get_library(name) else {
            return;
        };
        self.library_compiles
            .extend(self.project_sources.iter_bundles().filter_map(|source| {
                source
                    .cell_views()
                    .any(|view| view.library == name)
                    .then(|| source.compiles())
                    .flatten()
                    .map(|compiles| {
                        let library = name.to_owned();
                        (source.id(), LibrarySourceCompiles { library, compiles })
                    })
            }));
        let cells = library.cells.keys().cloned().collect::<Vec<_>>();
        let prefix = format!("{name}/");
        self.schematic_buffers
            .retain(|key, _| !key.starts_with(&prefix));
        let mut released = false;
        for cell in &cells {
            released |= !self
                .project_sources
                .remove_cell_view_bundles(name, cell, None)
                .is_empty();
        }
        if released {
            self.project_sources_dirty = true;
        }
    }

    /// Forget what the compiles of this project said of the sources of
    /// `library`, which it no longer reads from a folder.
    pub fn forget_library_compiles(&mut self, library: &str) {
        self.library_compiles
            .retain(|_, kept| kept.library != library);
    }

    /// Take one cellview's parts out of the stores.
    pub fn remove_cell_view_parts(&mut self, reference: &CellViewRef) {
        self.schematic_buffers.remove(&reference.key());
        if !self
            .project_sources
            .remove_cell_view_bundles(&reference.library, &reference.cell, Some(&reference.view))
            .is_empty()
        {
            self.project_sources_dirty = true;
        }
    }

    /// Put a library's files into the catalog and the stores.
    pub fn insert_library_image(
        &mut self,
        libraries: &mut ProjectLibraries,
        image: &LibraryImage,
        read_only: bool,
    ) -> Result<(), String> {
        let name = image.name().to_owned();
        let mut library = image.manifest.library(read_only);
        for record in image.cells.values() {
            library.add_cell(record.cell());
        }
        for (file, record) in &image.cellviews {
            let Some(cell) = file.cell_name() else {
                continue;
            };
            library
                .cells
                .entry(cell.to_owned())
                .or_insert_with(|| rspice_design::library::Cell::new(cell))
                .add_view(record.view.view());
        }
        if libraries.get_library(&name).is_some() {
            self.remove_library_parts(libraries, &name);
            libraries.remove_library(&name);
        }
        libraries.add_library(library);
        for (file, record) in &image.cellviews {
            self.insert_cell_view_parts(&name, file, record)?;
        }
        // What is left is of sources its folder holds no more.
        self.forget_library_compiles(&name);
        Ok(())
    }

    /// Put one cellview file's parts into the stores, replacing what they
    /// held for it.
    pub fn insert_cell_view_parts(
        &mut self,
        library: &str,
        file: &LibraryFile,
        record: &CellViewFile,
    ) -> Result<(), String> {
        let (Some(cell), Some(view)) = (file.cell_name(), file.view_name()) else {
            return Ok(());
        };
        let reference = CellViewRef::new(library, cell, view);
        let compiled = self
            .project_sources
            .bundle_for_owner(&ProjectSourceOwner::cell_view(reference.clone()))
            .and_then(|source| Some((source.id(), source.compiles()?)));
        self.remove_cell_view_parts(&reference);
        if let Some(drawing) = &record.drawing {
            self.schematic_buffers
                .insert(reference.key(), drawing.clone());
        }
        if let Some(source) = &record.source {
            let kept = &mut self.library_compiles;
            self.project_sources
                .insert_library_source(source.clone(), |id| {
                    compiled
                        .filter(|(held, _)| *held == id)
                        .map(|(_, compiles)| compiles)
                        .or_else(|| kept.remove(&id).map(|kept| kept.compiles))
                })
                .map_err(|error| {
                    format!("The source of {} cannot be read: {error}", reference.key())
                })?;
            self.project_sources_dirty = true;
        }
        Ok(())
    }
}
