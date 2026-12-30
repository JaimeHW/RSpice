//! Libraries read from folders of their own.
//!
//! The project names each such library by a [`LibraryReference`]; its cells,
//! once read, sit in the catalog beside the embedded libraries', and their
//! drawings and sources in the project's stores, so every page and
//! editor works on them as on any other. What this session read from each
//! file of the folder, what it found there since, and which locks it holds
//! are kept here, at runtime only: opening a project reads the folders again.
//!
//! One status function, [`Model::reference_status`], says where a library
//! stands, and [`Model::library_file_status`] where one of its files does,
//! for the rail, the table, the inspector and the Overview alike. A check
//! reads the folders on open, on a thread of its own when the window regains
//! focus, and on Save. A
//! frame reads one lock at most: that of a cellview just brought to the
//! front, or of one in front someone else holds, every few seconds; and a
//! cellview's first edit takes its lock.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

pub use rspice_design::library::folder::{
    CellViewStatus, FileRevision, LibraryFile, LibraryFileLock, LibraryMode, LibraryPath,
    LibraryPathChoice, Missing, ReferenceStatus, StatusMark,
};
pub use rspice_project::LibraryReference;
pub use rspice_project::library_folder::FileStamp;
use rspice_vocabulary::product::ContentDigest;

mod checking;
mod commands;
mod folders;
mod recovery;
mod saving;
mod watch;

pub use folders::close_views_of_unread_libraries;
#[cfg(test)]
mod tests;

use super::Model;
use super::library_catalog::WorkspacePruned;

/// What this session knows of every library kept in a folder of its own.
#[derive(Debug, Clone, Default)]
pub struct LibraryFileSession {
    libraries: BTreeMap<String, ReferenceSession>,
    /// Unsaved edits a checkpoint or a project file held for a library
    /// whose folder could not be read when they were put back: every save
    /// and every checkpoint carries them until a reading takes them.
    pending: Vec<rspice_project::UnsavedLibraryFile>,
    stamp: u64,
    watch: watch::EditWatch,
    /// The check under way on a thread of its own, if one is.
    checking: Option<checking::Checking>,
}

impl LibraryFileSession {
    pub fn library(&self, name: &str) -> Option<&ReferenceSession> {
        self.libraries.get(name)
    }

    /// Changes whenever anything here does, for caches over the statuses.
    pub const fn stamp(&self) -> u64 {
        self.stamp
    }

    pub(crate) fn library_mut(&mut self, name: &str) -> Option<&mut ReferenceSession> {
        self.stamp = rspice_vocabulary::stamped::issue();
        self.libraries.get_mut(name)
    }

    pub(crate) fn insert(&mut self, name: impl Into<String>, session: ReferenceSession) {
        self.stamp = rspice_vocabulary::stamped::issue();
        self.libraries.insert(name.into(), session);
    }

    pub(crate) fn remove(&mut self, name: &str) -> Option<ReferenceSession> {
        self.stamp = rspice_vocabulary::stamped::issue();
        self.libraries.remove(name)
    }

    pub fn libraries(&self) -> impl Iterator<Item = (&str, &ReferenceSession)> {
        self.libraries
            .iter()
            .map(|(name, session)| (name.as_str(), session))
    }

    /// The unsaved edits held for libraries whose folder could not be read.
    pub fn pending(&self) -> &[rspice_project::UnsavedLibraryFile] {
        &self.pending
    }
}

/// What this session read from one library's folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReferenceSession {
    /// The folder the reference resolves to here, or why it names none.
    pub folder: Result<PathBuf, Missing>,
    pub load: ReferenceLoad,
    pub files: BTreeMap<LibraryFile, FileSession>,
}

/// How reading the folder went, as a whole.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReferenceLoad {
    Loaded,
    /// A browser read a picked folder for this session only, read-only.
    ReadForSession(String),
    /// A browser cannot read files by path.
    NotLoaded,
    NotFound(Missing),
    Unreadable(String),
    /// The folder's manifest names this other library.
    DifferentLibrary(String),
}

/// What this session read from one file and found there since.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FileSession {
    /// The revision and digest this session loaded; none when it could not,
    /// or for a file this session made that no save has written yet.
    pub loaded: Option<FileRevision>,
    /// Edit digest of the loaded content, excluding derived net numbers.
    /// None for a file not loaded.
    pub content: Option<ContentDigest>,
    /// The file's size and modification time when last read or checked: a
    /// check hashes the file only when these moved.
    pub stamp: Option<FileStamp>,
    pub on_disk: OnDisk,
    /// Whether the file has edits here not yet saved.
    pub edited: bool,
    /// What this session's parts of the file encode to, as the last look
    /// found: other than `content` exactly when the file has edits here.
    pub encoded: Option<ContentDigest>,
    /// What those parts were when `encoded` was taken, once it has been: they
    /// are encoded again only when they moved.
    encoded_at: Option<checking::PartStamp>,
    /// `encoded` as the last check found it, once one has: an edit made
    /// since is the user editing the file, which takes its lock.
    pub checked: Option<Option<ContentDigest>>,
    /// The lock this session holds on the file, while it holds one.
    pub lock: Option<LibraryFileLock>,
    /// Someone else's lock on the file, as the last check found it: the
    /// row reads "Being edited by …" and Break lock… names the holder.
    pub locked_by: Option<LibraryFileLock>,
    /// Why the file may not be written, as found while its cellview was in
    /// front.
    write_refusal: Option<rspice_project::library_folder::WriteRefusal>,
    /// The user chose "Keep my version" over what the file was on disk then:
    /// the next save writes over that, and over nothing saved since.
    pub kept_over: Option<OnDisk>,
}

impl ReferenceSession {
    /// The cellviews that changed on disk or were added there, as Refresh
    /// lists them and a status counts them. The file a cell keeps beside its
    /// views is no view: it is read with those of the cell that are listed,
    /// and stands for the cell only where none is, or where it has edits here.
    fn changed_cellviews(&self) -> impl Iterator<Item = (&LibraryFile, &FileSession)> {
        let changed =
            |state: &FileSession| matches!(state.on_disk, OnDisk::Changed(_) | OnDisk::New(_));
        let with_a_view = self
            .files
            .iter()
            .filter(|(file, state)| file.view_name().is_some() && !state.edited && changed(state))
            .filter_map(|(file, _)| file.cell_name())
            .collect::<BTreeSet<_>>();
        self.files
            .iter()
            .filter(move |(_, state)| changed(state))
            .filter(move |(file, state)| {
                state.edited
                    || file.view_name().is_some()
                    || !file
                        .cell_name()
                        .is_some_and(|cell| with_a_view.contains(cell))
            })
    }
}

impl FileSession {
    /// Whether the user chose to write over the file as it is on disk now.
    pub fn keeps_mine(&self) -> bool {
        self.kept_over.as_ref() == Some(&self.on_disk)
    }

    /// What a save of the edits here meets on disk and the user has not
    /// answered for: another version, or a file this RSpice cannot read.
    pub fn unanswered(&self) -> Option<String> {
        self.edited.then(|| self.other_version()).flatten()
    }

    /// The version on disk that is not the one loaded here, unless the user
    /// chose to write over it.
    fn other_version(&self) -> Option<String> {
        if self.keeps_mine() {
            return None;
        }
        match &self.on_disk {
            OnDisk::Changed(_) => {
                Some(rspice_design::library::folder::CHANGED_SINCE_EDITING.to_owned())
            }
            OnDisk::Unreadable { reason, .. } => {
                Some(format!("the file on disk cannot be read here ({reason})"))
            }
            OnDisk::AsLoaded | OnDisk::New(_) | OnDisk::Missing(_) => None,
        }
    }
}

/// What the last read or check found at a file's place.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum OnDisk {
    /// As this session loaded it.
    #[default]
    AsLoaded,
    /// Another writer saved it since: its revision and digest now.
    Changed(FileRevision),
    /// Another writer added it: this session has not loaded it.
    New(FileRevision),
    Missing(Missing),
    /// It is there and cannot be read: why, and the digest of its bytes where
    /// those could be.
    Unreadable {
        reason: String,
        digest: Option<ContentDigest>,
    },
}

/// One row of the Refresh list: a file that changed on disk since this
/// session loaded it, or was added there; or one with edits here that cannot
/// be read there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefreshRow {
    pub library: String,
    pub file: LibraryFile,
    pub loaded: Option<u64>,
    pub on_disk: Option<u64>,
    /// It has edits here too: it is never overwritten, and reads "Changed
    /// on disk since you started editing" until the user chooses.
    pub edited: bool,
}

/// What Relink did, or what it needs to be asked first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RelinkOutcome {
    Relinked(ReboundViews),
    /// The picked folder holds the same library under another identity:
    /// ask before relinking to it.
    AsksFirst {
        recorded: uuid::Uuid,
        found: uuid::Uuid,
    },
}

/// What reading a library from another folder did to its open views: each
/// one the new reading holds shows it at once, and each it does not hold
/// is closed, as Virtuoso rebinds the windows of a remapped library.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReboundViews {
    /// The open views the new reading does not hold, closed.
    pub closed: Vec<String>,
    /// The editor's reload of the view in front.
    pub pruned: WorkspacePruned,
}

impl ReboundViews {
    /// What the notice adds about the views it closed, if any.
    pub fn closed_sentence(&self) -> String {
        match self.closed.as_slice() {
            [] => String::new(),
            [one] => format!(" Closed {one}: the folder does not hold it."),
            many => format!(
                " Closed {}: the folder does not hold them.",
                many.join(", ")
            ),
        }
    }
}

impl ReferenceLoad {
    /// Whether the library's folder was read, so its cells are in the
    /// catalog.
    pub const fn is_read(&self) -> bool {
        matches!(self, Self::Loaded | Self::ReadForSession(_))
    }

    /// What stands in the way of a library this session could not read;
    /// none for one it read.
    fn unread(&self, library: &str) -> Option<UnreadLibrary> {
        let (short, state) = match self {
            Self::Loaded | Self::ReadForSession(_) => return None,
            Self::NotLoaded => ("library not read", "is not read in this browser".to_owned()),
            Self::NotFound(_) => ("library not found", "is not found".to_owned()),
            Self::Unreadable(_) => ("library unreadable", "cannot be read".to_owned()),
            Self::DifferentLibrary(holds) => (
                "library not found",
                format!("is not in its folder, which holds '{holds}'"),
            ),
        };
        Some(UnreadLibrary {
            short,
            sentence: format!("Library '{library}' {state}. See Project \u{b7} Dependencies."),
        })
    }
}

/// What a library folder holds, as Attach library names it before it acts:
/// the library, how many cells, and the technology it was drawn for (empty
/// when it names none).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderPreview {
    pub library: String,
    pub cells: usize,
    pub technology: String,
}

/// What every place that finds a cell of a library this session could not
/// read says in place of a missing view: that the library is what is
/// missing, and where it is repaired.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnreadLibrary {
    /// The few words a table cell holds.
    pub short: &'static str,
    /// The sentence a status line or a hint holds.
    pub sentence: String,
}

impl Model {
    /// The referenced libraries this session could not read, each with what
    /// stands in the way.
    pub fn unread_libraries(&self) -> BTreeMap<String, UnreadLibrary> {
        self.library_files
            .libraries()
            .filter_map(|(name, session)| {
                session
                    .load
                    .unread(name)
                    .map(|unread| (name.to_owned(), unread))
            })
            .collect()
    }

    /// Where the design library `library` stands: In project when the
    /// project file holds it, its folder's status when it is referenced,
    /// and none when the project has no such library.
    pub fn reference_status(&self, library: &str) -> Option<ReferenceStatus> {
        let Some(reference) = self.library_manager.reference(library) else {
            return self
                .library_manager
                .get_library(library)
                .map(|_| ReferenceStatus::InProject);
        };
        let Some(session) = self.library_files.library(library) else {
            return Some(ReferenceStatus::NotLoaded);
        };
        let read_for_session = match &session.load {
            ReferenceLoad::Loaded => None,
            ReferenceLoad::ReadForSession(folder) => Some(folder.clone()),
            ReferenceLoad::NotLoaded => return Some(ReferenceStatus::NotLoaded),
            ReferenceLoad::NotFound(missing) => {
                return Some(ReferenceStatus::NotFound(missing.clone()));
            }
            ReferenceLoad::Unreadable(reason) => {
                return Some(ReferenceStatus::Unreadable(reason.clone()));
            }
            ReferenceLoad::DifferentLibrary(holds) => {
                return Some(ReferenceStatus::DifferentLibrary {
                    holds: holds.clone(),
                });
            }
        };
        let changed = |edited: bool| {
            session
                .changed_cellviews()
                .filter(|(_, file)| file.edited == edited)
                .count()
        };
        let editing = changed(true);
        if editing > 0 {
            return Some(ReferenceStatus::ChangedSinceEditing { cellviews: editing });
        }
        for file in session.files.values() {
            match &file.on_disk {
                OnDisk::Missing(missing) => {
                    return Some(ReferenceStatus::NotFound(missing.clone()));
                }
                OnDisk::Unreadable { reason, .. } => {
                    return Some(ReferenceStatus::Unreadable(reason.clone()));
                }
                _ => {}
            }
        }
        let changed = changed(false);
        if changed > 0 {
            return Some(ReferenceStatus::Changed { cellviews: changed });
        }
        let moved_on = session
            .files
            .iter()
            .filter(|(file, session)| saved_with(reference, file, session).is_some())
            .count();
        Some(ReferenceStatus::Found {
            mode: reference.mode,
            moved_on,
            read_for_session,
        })
    }

    /// Where one file of a referenced library stands, for its row on the
    /// Library page and the inspector; none when the library is embedded or
    /// the file is not one this session knows.
    pub fn library_file_status(&self, library: &str, file: &LibraryFile) -> Option<CellViewStatus> {
        let reference = self.library_manager.reference(library)?;
        let session = self.library_files.library(library)?.files.get(file)?;
        let loaded = session.loaded.map_or(0, |loaded| loaded.revision);
        Some(match &session.on_disk {
            OnDisk::AsLoaded => CellViewStatus::Found {
                revision: loaded,
                saved_with: saved_with(reference, file, session),
            },
            OnDisk::Changed(on_disk) if session.edited => CellViewStatus::ChangedSinceEditing {
                loaded,
                on_disk: on_disk.revision,
            },
            OnDisk::Changed(on_disk) | OnDisk::New(on_disk) => CellViewStatus::Changed {
                loaded,
                on_disk: on_disk.revision,
            },
            OnDisk::Missing(missing) => CellViewStatus::NotFound(missing.clone()),
            OnDisk::Unreadable { reason, .. } => CellViewStatus::Unreadable(reason.clone()),
        })
    }

    /// The folder a referenced library resolves to here.
    pub fn library_folder(&self, library: &str) -> Option<&Path> {
        self.library_files
            .library(library)?
            .folder
            .as_ref()
            .ok()
            .map(PathBuf::as_path)
    }

    /// The lock this session holds on one file of a referenced library.
    pub fn held_library_lock(&self, library: &str, file: &LibraryFile) -> Option<&LibraryFileLock> {
        self.library_files
            .library(library)?
            .files
            .get(file)?
            .lock
            .as_ref()
    }

    /// Someone else's lock on one file of a referenced library, as the last
    /// check found it.
    pub fn library_lock_elsewhere(
        &self,
        library: &str,
        file: &LibraryFile,
    ) -> Option<&LibraryFileLock> {
        self.library_files
            .library(library)?
            .files
            .get(file)?
            .locked_by
            .as_ref()
    }

    /// Each file of a referenced library that has unsaved edits here and
    /// changed on disk too: Save refuses each until the user chooses Keep
    /// my version or Take the file's version.
    pub fn library_files_changed_since_editing(&self) -> Vec<RefreshRow> {
        self.refresh_rows()
            .into_iter()
            .filter(|row| row.edited)
            .collect()
    }

    /// Every file of a referenced library with edits not yet saved, by
    /// library: each counts as one unsaved document, and the close review
    /// lists them.
    pub fn unsaved_library_files(&self) -> Vec<(String, LibraryFile)> {
        self.library_files
            .libraries()
            .flat_map(|(library, session)| {
                session
                    .files
                    .iter()
                    .filter(|(_, file)| file.edited)
                    .map(move |(file, _)| (library.to_owned(), file.clone()))
            })
            .collect()
    }

    /// Each cellview of a library kept in a folder of its own with edits
    /// here not yet saved, by library: those open with unsaved changes,
    /// those the last check found edited, a restore's among them, and those
    /// a restore holds for a library that could not be read. The project
    /// file does not hold
    /// them, so its comparison never counts them; each is one unsaved
    /// document all the same, which the Overview counts and the close
    /// review names.
    pub fn unsaved_library_cellviews(&self) -> Vec<crate::state::CellViewRef> {
        let mut found = self
            .workspace
            .content
            .open_views
            .iter()
            .filter(|document| {
                document.dirty
                    && self
                        .library_manager
                        .is_referenced(&document.reference.library)
            })
            .map(|document| document.reference.clone())
            .collect::<Vec<_>>();
        for (library, file) in self.unsaved_library_files() {
            if let LibraryFile::CellView { cell, view, .. } = file {
                let reference = crate::state::CellViewRef::new(&library, &cell, &view);
                if !found.contains(&reference) {
                    found.push(reference);
                }
            }
        }
        for edit in self.library_files.pending() {
            if let (Some(cell), Some(view)) = (edit.file.cell_name(), edit.file.view_name()) {
                found.push(crate::state::CellViewRef::new(&edit.library, cell, view));
            }
        }
        found.sort_by_key(crate::state::CellViewRef::key);
        found.dedup();
        found
    }

    /// The cellviews that changed on disk since this session loaded them, for
    /// the Refresh list.
    pub fn refresh_rows(&self) -> Vec<RefreshRow> {
        let mut rows = Vec::new();
        for (library, session) in self.library_files.libraries() {
            let unreadable = session.files.iter().filter(|(_, state)| {
                state.edited && matches!(state.on_disk, OnDisk::Unreadable { .. })
            });
            let mut listed = session
                .changed_cellviews()
                .chain(unreadable)
                .collect::<Vec<_>>();
            listed.sort_by_key(|(file, _)| *file);
            rows.extend(listed.into_iter().map(|(file, state)| RefreshRow {
                library: library.to_owned(),
                file: file.clone(),
                loaded: state.loaded.map(|loaded| loaded.revision),
                on_disk: match &state.on_disk {
                    OnDisk::Changed(on_disk) | OnDisk::New(on_disk) => Some(on_disk.revision),
                    _ => None,
                },
                edited: state.edited,
            }));
        }
        rows
    }
}

impl Model {
    /// The path Attach would store for `folder`, and the other forms that
    /// name the same folder, for the dialog to show before it attaches.
    pub fn library_path_choice(&self, folder: &Path) -> Result<LibraryPathChoice, String> {
        let roots = self.library_roots();
        rspice_design::library::folder::choose_library_path(
            folder,
            self.project_folder().as_deref(),
            &roots.defined(),
            rspice_design::library::folder::HostPlatform::current(),
        )
        .map_err(|error| error.to_string())
    }

    /// The path-variable table: Preferences values, then the environment.
    pub(crate) fn library_roots(&self) -> LibraryRoots {
        LibraryRoots(self.preferences.path_variables().clone())
    }

    /// The folder the project file is in, which relative paths start from.
    pub(crate) fn project_folder(&self) -> Option<PathBuf> {
        self.workspace
            .content
            .project
            .path
            .as_deref()
            .and_then(Path::parent)
            .map(Path::to_path_buf)
    }
}

/// The path variables as Preferences states them; the environment answers
/// a name Preferences leaves unset.
pub(crate) struct LibraryRoots(BTreeMap<String, String>);

impl LibraryRoots {
    pub(crate) fn table(&self) -> rspice_design::library::folder::RootTable<'_> {
        rspice_design::library::folder::RootTable {
            preferences: &self.0,
            environment: &environment_variable,
        }
    }

    fn defined(&self) -> Vec<(String, String)> {
        self.table().defined()
    }
}

fn environment_variable(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

/// The revision the project last saved `file` with, when the file loaded
/// here has moved on from it.
fn saved_with(
    reference: &LibraryReference,
    file: &LibraryFile,
    session: &FileSession,
) -> Option<u64> {
    let saved = reference.saved_revision(file)?;
    let loaded = session.loaded?;
    (saved.digest != loaded.digest).then_some(saved.revision)
}
