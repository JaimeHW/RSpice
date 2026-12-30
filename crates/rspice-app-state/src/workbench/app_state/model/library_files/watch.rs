//! What a frame watches of the cellviews of libraries kept in folders of
//! their own. The cellview brought to the front has its lock read, so one
//! another session is editing reads "Being edited by …" and refuses an edit
//! before any is made; and a cellview edited here takes its lock at the
//! first edit, as an edit mode does, not at the next check or Save.

use std::path::Path;

use rspice_design::library::folder::{LibraryFile, LibraryFileLock};

use super::{Model, OnDisk, ReferenceLoad, folders};
use crate::state::CellViewRef;
use crate::time_compat::Instant;
use crate::workbench::app::schematic::edit_authority::ReadOnlyCause;
use rspice_project::library_folder::WriteRefusal;

/// How long a lock found on the cellview in front, or a file found there that
/// may not be written, stands before it is read again, so the view becomes
/// editable soon after its holder lets go.
const READ_LOCK_AGAIN: std::time::Duration = std::time::Duration::from_secs(2);

#[derive(Debug, Clone, Default)]
pub(super) struct EditWatch {
    /// The cellview in front when its lock was last read, and when.
    front: Option<(CellViewRef, Instant)>,
    /// The cellviews with unsaved edits as the last frame found them. None
    /// until a frame has looked since the folders were read: what a restore
    /// put back takes no lock until the user edits that cellview again.
    edited: Option<Vec<CellViewRef>>,
}

impl Model {
    /// Watch the cellviews of editable libraries kept in folders of their
    /// own, once a frame. The one brought to the front has its lock read,
    /// and read again every few seconds while someone else holds it; one
    /// edited here since the last frame takes its lock at once. Nothing else
    /// is read from disk.
    pub fn watch_library_edits(&mut self) {
        self.read_front_lock();
        let edited = self.cellviews_edited_here();
        let Some(before) = self.library_files.watch.edited.replace(edited.clone()) else {
            return;
        };
        for cellview in edited.iter().filter(|cellview| !before.contains(cellview)) {
            if let Some((library, file)) = self.editable_cellview_file(cellview) {
                // A refusal records the holder, which the banner states.
                let _ = self.claim_library_file(&library, &file);
            }
        }
    }

    /// Someone else's lock on the cellview in front, as
    /// [`Self::view_locked_elsewhere`] says.
    pub fn active_view_locked_elsewhere(&self) -> Option<&LibraryFileLock> {
        self.view_locked_elsewhere(&self.workspace.content.active_view)
    }

    /// Someone else's lock on the cellview at `view`, when its library is
    /// kept in a folder of its own and editable here: the view is read-only
    /// while it stands, and its banner and every refused edit name the
    /// holder.
    pub fn view_locked_elsewhere(&self, view: &CellViewRef) -> Option<&LibraryFileLock> {
        let (library, file) = self.editable_cellview_file(view)?;
        let state = self.library_files.library(&library)?.files.get(&file)?;
        if state.lock.is_some() {
            return None;
        }
        state.locked_by.as_ref()
    }

    /// What of its file keeps the cellview at `view` from being edited, when
    /// its library is kept in a folder of its own and editable here: another
    /// version on disk the reader has not answered for, or no right to write
    /// it. A view with edits here stays editable, whatever its file has
    /// become since: the save asks then.
    pub fn view_refused_by_its_file(&self, view: &CellViewRef) -> Option<ReadOnlyCause> {
        let (library, file) = self.editable_cellview_file(view)?;
        let state = self.library_files.library(&library)?.files.get(&file)?;
        if state.edited || self.cellview_edited_here(view) {
            return None;
        }
        // A file that cannot be reached says nothing of what it holds.
        let read = !matches!(state.on_disk, OnDisk::Unreadable { digest: None, .. });
        if state.loaded.is_some() && read && state.other_version().is_some() {
            Some(ReadOnlyCause::ChangedOnDisk)
        } else {
            state.write_refusal.map(|refusal| match refusal {
                WriteRefusal::MarkedReadOnly => ReadOnlyCause::FileMarkedReadOnly,
                WriteRefusal::NoRight => ReadOnlyCause::FileNotWritable,
            })
        }
    }

    /// Whether this RSpice reads the version on disk of the cellview at
    /// `view`, so that a refresh can load it.
    pub fn view_file_reads(&self, view: &CellViewRef) -> bool {
        self.editable_cellview_file(view)
            .and_then(|(library, file)| self.library_files.library(&library)?.files.get(&file))
            .is_some_and(|state| !matches!(state.on_disk, OnDisk::Unreadable { .. }))
    }

    /// The library and file of `cellview`, when its library is kept in a
    /// folder of its own, read from it and editable here.
    pub fn editable_cellview_file(&self, cellview: &CellViewRef) -> Option<(String, LibraryFile)> {
        let library = &cellview.library;
        let editable = self
            .library_manager
            .reference(library)
            .is_some_and(|reference| reference.mode.is_editable());
        let loaded = self
            .library_files
            .library(library)
            .is_some_and(|session| matches!(session.load, ReferenceLoad::Loaded));
        if !(editable && loaded) {
            return None;
        }
        let view = self
            .library_manager
            .get_library(library)?
            .get_cell(&cellview.cell)?
            .views
            .get(&cellview.view)?;
        Some((
            library.clone(),
            LibraryFile::cell_view(cellview.cell.clone(), view),
        ))
    }

    /// Whether the drawing of `cellview` has edits here not yet saved.
    fn drawing_edited_here(&self, cellview: &CellViewRef) -> bool {
        if *cellview == self.workspace.content.active_view {
            self.schematic.session.is_dirty
        } else {
            self.workspace
                .session
                .schematic_sessions
                .get(&cellview.key())
                .is_some_and(|session| session.is_dirty)
        }
    }

    /// Whether `cellview` has edits here not yet saved.
    fn cellview_edited_here(&self, cellview: &CellViewRef) -> bool {
        self.drawing_edited_here(cellview)
            || self
                .workspace
                .content
                .open_views
                .iter()
                .any(|open| open.dirty && open.reference == *cellview)
    }

    /// Each open cellview of a library kept in a folder of its own with
    /// edits here not yet saved.
    pub(super) fn cellviews_edited_here(&self) -> Vec<CellViewRef> {
        let content = &self.workspace.content;
        let mut edited = content
            .open_views
            .iter()
            .filter(|open| open.dirty || self.drawing_edited_here(&open.reference))
            .map(|open| open.reference.clone())
            .collect::<Vec<_>>();
        if self.drawing_edited_here(&content.active_view) && !edited.contains(&content.active_view)
        {
            edited.push(content.active_view.clone());
        }
        edited.retain(|cellview| self.library_manager.is_referenced(&cellview.library));
        edited
    }

    /// Read the lock of the cellview in front, and whether its file may be
    /// written, when it has just come there, and again while either keeps it
    /// from being edited.
    fn read_front_lock(&mut self) {
        let front = &self.workspace.content.active_view;
        let due = self
            .library_files
            .watch
            .front
            .as_ref()
            .is_none_or(|(seen, read)| {
                seen != front
                    || (read.elapsed() >= READ_LOCK_AGAIN
                        && (self.active_view_locked_elsewhere().is_some()
                            || matches!(
                                self.view_refused_by_its_file(front),
                                Some(
                                    ReadOnlyCause::FileMarkedReadOnly
                                        | ReadOnlyCause::FileNotWritable
                                )
                            )))
            });
        if !due {
            return;
        }
        let front = front.clone();
        self.read_lock(&front);
        self.library_files.watch.front = Some((front, Instant::now()));
    }

    /// Read from disk who holds the lock of the cellview at `view`, and
    /// whether its file may be written, as the one in front has them read:
    /// for an edit of a cellview that is not in front.
    pub(in crate::workbench::app_state) fn read_lock(&mut self, view: &CellViewRef) {
        let Some((library, file)) = self.editable_cellview_file(view) else {
            return;
        };
        let Some(folder) = self.library_folder(&library).map(Path::to_path_buf) else {
            return;
        };
        let own = self
            .library_files
            .library(&library)
            .and_then(|session| session.files.get(&file))
            .and_then(|state| state.lock.clone());
        let found = folders::lock_elsewhere(&folder, &file, own.as_ref());
        let write_refusal =
            rspice_project::library_folder::library_file_write_refusal(&folder, &file);
        let known = self
            .library_files
            .library(&library)
            .and_then(|session| session.files.get(&file))
            .map_or((None, None), |state| {
                (state.locked_by.as_ref(), state.write_refusal)
            });
        if known != (found.as_ref(), write_refusal)
            && let Some(session) = self.library_files.library_mut(&library)
        {
            let state = session.files.entry(file).or_default();
            state.locked_by = found;
            state.write_refusal = write_refusal;
        }
    }
}
