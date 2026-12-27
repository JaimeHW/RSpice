//! Library records and their governed content revision.

use std::collections::HashMap;

use super::{Library, LibraryEdit};

/// Library membership and content, independent of browser selection and filters.
///
/// The revision is the governed count a project persists and publications
/// check against; a catalog loaded from disk resumes it, so two catalogs of
/// one project can carry the same revision and different content. The stamp
/// is what a memo keys on: unique for the life of the process, as
/// [`crate::stamped`] issues it, kept by a clone and reissued by every
/// content change. Runtime dirty markers are presentation and issue none.
#[derive(Debug, Clone)]
pub struct LibraryCatalog {
    libraries: HashMap<String, Library>,
    revision: u64,
    stamp: u64,
}

impl Default for LibraryCatalog {
    fn default() -> Self {
        Self::from_persisted(HashMap::new(), 0)
    }
}

impl LibraryCatalog {
    /// Restore a persisted catalog candidate. The project loader validates its
    /// aggregate identities before publishing it as live state.
    pub fn from_persisted(libraries: HashMap<String, Library>, revision: u64) -> Self {
        Self {
            libraries,
            revision,
            stamp: crate::stamped::issue(),
        }
    }

    /// The stamp of the content as it stands: equal stamps, equal libraries.
    pub const fn stamp(&self) -> u64 {
        self.stamp
    }

    /// A content change: the governed revision advances and a new stamp is
    /// issued.
    fn advance(&mut self) {
        self.revision = self.revision.wrapping_add(1);
        self.stamp = crate::stamped::issue();
    }

    /// Borrow the stored map for persistence without exposing mutable content.
    pub fn libraries(&self) -> &HashMap<String, Library> {
        &self.libraries
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn add_library(&mut self, library: Library) {
        self.libraries.insert(library.name.clone(), library);
        self.advance();
    }

    pub fn remove_library(&mut self, name: &str) -> Option<Library> {
        self.advance();
        self.libraries.remove(name)
    }

    pub fn get_library(&self, name: &str) -> Option<&Library> {
        self.libraries.get(name)
    }

    pub fn libraries_by_key(&self) -> impl Iterator<Item = (&str, &Library)> {
        self.libraries
            .iter()
            .map(|(key, library)| (key.as_str(), library))
    }

    /// Pessimistically advances revision, including a missing-key lookup.
    pub fn edit_library(&mut self, name: &str) -> Option<LibraryEdit<'_>> {
        self.library_for_edit(name).map(LibraryEdit::new)
    }

    fn library_for_edit(&mut self, name: &str) -> Option<&mut Library> {
        self.advance();
        self.libraries.get_mut(name)
    }

    #[cfg(any(test, feature = "schematic-test-fixtures"))]
    pub fn library_mut_for_test(&mut self, name: &str) -> Option<&mut Library> {
        self.library_for_edit(name)
    }

    pub fn libraries_sorted(&self) -> Vec<&Library> {
        #[cfg(feature = "work-observation")]
        rspice_design_model::work_tally::record(|work| work.catalog_sorts += 1);
        let mut libs: Vec<_> = self.libraries.values().collect();
        libs.sort_by(|a, b| a.name.cmp(&b.name));
        libs
    }

    pub fn library_count(&self) -> usize {
        self.libraries.len()
    }

    pub fn total_cell_count(&self) -> usize {
        self.libraries.values().map(|l| l.cell_count()).sum()
    }

    pub fn total_view_count(&self) -> usize {
        self.libraries.values().map(|l| l.total_view_count()).sum()
    }

    pub fn clear(&mut self) {
        self.libraries.clear();
        self.advance();
    }

    /// Replace a publication candidate with a checked increment of this catalog
    /// revision. The caller retains project permission and publication checks.
    pub fn replace_catalog_from_snapshot(&mut self, snapshot: &Self) -> Result<u64, String> {
        let revision = self
            .revision
            .checked_add(1)
            .ok_or_else(|| "project library content revision is exhausted".to_owned())?;
        self.libraries = snapshot.libraries.clone();
        self.revision = revision;
        self.stamp = crate::stamped::issue();
        Ok(revision)
    }

    pub fn mark_all_views_clean_runtime(&mut self) {
        self.set_all_views_modified_runtime(false);
    }

    /// Project runtime dirty state without changing content revision.
    pub fn set_all_views_modified_runtime(&mut self, modified: bool) {
        for library in self.libraries.values_mut() {
            for cell in library.cells.values_mut() {
                for view in cell.views.values_mut() {
                    view.modified = modified;
                }
            }
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn mark_view_clean_runtime(&mut self, library: &str, cell: &str, view: &str) -> bool {
        self.set_view_modified_runtime(library, cell, view, false)
    }

    /// Project one document dirty bit without claiming a catalog edit.
    pub fn set_view_modified_runtime(
        &mut self,
        library: &str,
        cell: &str,
        view: &str,
        modified: bool,
    ) -> bool {
        let Some(view) = self
            .libraries
            .get_mut(library)
            .and_then(|library| library.cells.get_mut(cell))
            .and_then(|cell| cell.views.get_mut(view))
        else {
            return false;
        };
        view.modified = modified;
        true
    }

    /// Record that a save wrote a change to one view, at `at` milliseconds
    /// since the epoch, without claiming a catalog edit.
    pub fn record_view_saved_runtime(
        &mut self,
        library: &str,
        cell: &str,
        view: &str,
        at: u64,
    ) -> bool {
        let Some(view) = self
            .libraries
            .get_mut(library)
            .and_then(|library| library.cells.get_mut(cell))
            .and_then(|cell| cell.views.get_mut(view))
        else {
            return false;
        };
        view.saved_at = Some(at);
        true
    }

    /// Record that a save wrote every view of every writable library, as a
    /// project's first save does.
    pub fn record_writable_views_saved_runtime(&mut self, at: u64) {
        for library in self
            .libraries
            .values_mut()
            .filter(|library| !library.read_only)
        {
            for cell in library.cells.values_mut() {
                for view in cell.views.values_mut() {
                    view.saved_at = Some(at);
                }
            }
        }
    }

    /// Sanitize a persistence clone while retaining its observed revision.
    pub fn sanitize_views_for_persistence(&mut self) {
        self.stamp = crate::stamped::issue();
        self.mark_all_views_clean_runtime();
        for library in self.libraries.values_mut() {
            for cell in library.cells.values_mut() {
                for view in cell.views.values_mut() {
                    view.file_path = None;
                }
            }
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    /// A memo over a catalog keys on its stamp, so the stamp must name one
    /// content: a clone keeps it, a change reissues it, and a catalog loaded
    /// at a revision an earlier one carried still gets a stamp of its own.
    #[test]
    fn the_stamp_names_one_content() {
        let mut live = LibraryCatalog::default();
        live.add_library(Library::new("work"));
        let clone = live.clone();
        assert_eq!(clone.stamp(), live.stamp());

        let before = live.stamp();
        live.set_all_views_modified_runtime(true);
        assert_eq!(live.stamp(), before, "a dirty marker is not content");
        let _ = live.edit_library("work");
        assert_ne!(live.stamp(), before);

        let reloaded = LibraryCatalog::from_persisted(clone.libraries().clone(), clone.revision());
        assert_eq!(reloaded.revision(), clone.revision());
        assert_ne!(reloaded.stamp(), clone.stamp());
        assert_ne!(
            LibraryCatalog::default().stamp(),
            LibraryCatalog::default().stamp()
        );
    }
}
