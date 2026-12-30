//! A library's parts in the project's stores, as the files of a folder of
//! its own, and back.
//!
//! Nothing is converted: the catalog's records, the drawings with their
//! sheets and the source bundles move between a store and a file in the form
//! each already takes in the project file.

use std::collections::{BTreeMap, BTreeSet};

use rspice_design::library::folder::{
    CellFile, CellViewFile, EncodedFile, LibraryFile, LibraryFileError, LibraryManifest,
    encode_library_file,
};
use rspice_design::project_sources::ProjectSourceOwner;
use rspice_design::schematic::owned::Schematic;
use rspice_design_model::cell_view::CellViewRef;
use rspice_design_model::design_management::SheetCatalog;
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
        self.library_image_of(libraries, name, id, &mut |_, _| true)
            .map(|(image, _)| image)
    }

    /// The parts of `library` as [`Self::library_image`] gives them, those
    /// cells and cellviews alone that `wanted` asks for, and every file the
    /// folder holds. `wanted` is told what a file's content beside the
    /// library's record is known by: the stamp of a cellview's drawing, zero
    /// where it holds none, and nothing for one with sheets or a source, which
    /// have no stamp.
    pub fn library_image_of(
        &self,
        libraries: &ProjectLibraries,
        name: &str,
        id: Uuid,
        wanted: &mut dyn FnMut(&LibraryFile, Option<u64>) -> bool,
    ) -> Option<(LibraryImage, BTreeSet<LibraryFile>)> {
        let library = libraries.get_library(name)?;
        let mut held = BTreeSet::from([LibraryFile::Manifest]);
        let mut cells = BTreeMap::new();
        let mut cellviews = BTreeMap::new();
        // The manifest is small, and an image always has one.
        wanted(&LibraryFile::Manifest, Some(0));
        for cell in library.cells.values() {
            let own = LibraryFile::cell(cell.name.as_str());
            if wanted(&own, Some(0)) {
                cells.insert(cell.name.clone(), CellFile::of_cell(cell, 0));
            }
            held.insert(own);
            for view in cell.views.values() {
                let reference = CellViewRef::new(name, &cell.name, &view.name);
                let key = reference.key();
                let drawing = self.schematic_buffers.get(&key);
                let sheets = self.design_management.sheet_catalog(&key);
                let source = self
                    .project_sources
                    .bundle_for_owner(&ProjectSourceOwner::cell_view(reference));
                let known_by = (sheets.is_none() && source.is_none())
                    .then(|| drawing.map_or(0, Schematic::content_stamp));
                let own = LibraryFile::cell_view(&cell.name, view);
                if wanted(&own, known_by) {
                    let mut file = CellViewFile::of_view(view, 0);
                    file.drawing = drawing.cloned();
                    file.sheets = sheets.cloned();
                    file.source = source.cloned();
                    cellviews.insert(own.clone(), file);
                }
                held.insert(own);
            }
        }
        let image = LibraryImage {
            manifest: LibraryManifest::of_library(library, id, 0),
            cells,
            cellviews,
        };
        Some((image, held))
    }

    /// Take every part of `library` out of the stores: its drawings, their
    /// sheets and its source bundles. What this project's compiles said of
    /// its sources stays until the library is read again or
    /// [`Self::forget_library_compiles`]. The catalog record is the caller's.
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
        let mut design_management = (*self.design_management).clone();
        // A library whose name no sheet catalog can carry has none to take.
        if design_management
            .remove_sheet_catalogs_for_library(name)
            .is_ok_and(|removed| removed.affected_sheet_catalogs > 0)
        {
            *self.design_management = design_management;
        }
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
        let mut sheets = Vec::new();
        for (file, record) in &image.cellviews {
            if let Some(reference) = self.insert_drawing_and_source(&name, file, record)? {
                sheets.push((reference.key(), record.sheets.clone()));
            }
        }
        self.insert_sheets(sheets)?;
        // What is left is of sources its folder holds no more.
        self.forget_library_compiles(&name);
        Ok(())
    }

    /// Put one cellview file's parts into the stores, replacing what they
    /// held for it. The sheet in view stays in view while the drawing has it.
    pub fn insert_cell_view_parts(
        &mut self,
        library: &str,
        file: &LibraryFile,
        record: &CellViewFile,
    ) -> Result<(), String> {
        let Some(reference) = self.insert_drawing_and_source(library, file, record)? else {
            return Ok(());
        };
        let key = reference.key();
        let mut sheets = record.sheets.clone();
        let in_view = self
            .design_management
            .sheet_catalog(&key)
            .and_then(SheetCatalog::active_sheet_id);
        if let (Some(sheets), Some(in_view)) = (&mut sheets, in_view)
            && sheets.find(in_view).is_some()
        {
            sheets
                .set_active(in_view)
                .map_err(|error| format!("The sheets of {key} cannot be read: {error}"))?;
        }
        self.insert_sheets(vec![(key, sheets)])
    }

    /// Give each drawing, by its key, the sheets its file holds: none for one
    /// drawn on a single sheet.
    fn insert_sheets(&mut self, read: Vec<(String, Option<SheetCatalog>)>) -> Result<(), String> {
        let changed = read
            .iter()
            .filter(|(key, sheets)| {
                sheets.is_some() || self.design_management.sheet_catalog(key).is_some()
            })
            .map(|(key, sheets)| (key.as_str(), sheets.as_ref()))
            .collect::<Vec<_>>();
        if changed.is_empty() {
            return Ok(());
        }
        let mut design_management = (*self.design_management).clone();
        design_management
            .restore_sheets(changed)
            .map_err(|error| format!("The library's sheets cannot be read: {error}"))?;
        *self.design_management = design_management;
        Ok(())
    }

    /// Put the drawing and the source of one cellview file into the stores.
    /// Returns the cellview; none for a file that holds none.
    fn insert_drawing_and_source(
        &mut self,
        library: &str,
        file: &LibraryFile,
        record: &CellViewFile,
    ) -> Result<Option<CellViewRef>, String> {
        let (Some(cell), Some(view)) = (file.cell_name(), file.view_name()) else {
            return Ok(None);
        };
        let reference = CellViewRef::new(library, cell, view);
        let compiled = self
            .project_sources
            .bundle_for_owner(&ProjectSourceOwner::cell_view(reference.clone()))
            .and_then(|source| Some((source.id(), source.compiles()?)));
        self.schematic_buffers.remove(&reference.key());
        if !self
            .project_sources
            .remove_cell_view_bundles(library, cell, Some(view))
            .is_empty()
        {
            self.project_sources_dirty = true;
        }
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
        Ok(Some(reference))
    }
}
