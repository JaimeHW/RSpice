//! Checking referenced files against disk, and finding what is edited here.
//!
//! The folders may be on a slow share, and turning a large library's drawings
//! into the bytes its files would hold takes as long, so the window that
//! comes back to the front checks on a thread of its own and takes the answer
//! on a later frame. A Save, and a reader who asks, wait for the same check:
//! what it finds is what is written over or listed.
//!
//! A file is hashed only when its size or time moved, and a drawing encoded
//! only when it, or its library's record, changed since it last was.

#[cfg(not(target_arch = "wasm32"))]
use std::collections::BTreeMap;
#[cfg(not(target_arch = "wasm32"))]
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

#[cfg(not(target_arch = "wasm32"))]
use rspice_design::library::folder::Missing;
use rspice_design::library::folder::{FileRevision, LibraryFile, LibraryFileLock};
use rspice_project::LibraryImage;
use rspice_project::library_folder::FileStamp;
use rspice_vocabulary::product::ContentDigest;

#[cfg(not(target_arch = "wasm32"))]
use super::ReferenceLoad;
use super::{Model, OnDisk};

/// What a check does with one library, as it stood when the check began.
struct LibraryToCheck {
    name: String,
    /// The folder its files are read in; none where only the edits here are
    /// looked for.
    #[cfg(not(target_arch = "wasm32"))]
    folder: Option<FolderToCheck>,
    edits: Option<EditsToFind>,
}

#[cfg(not(target_arch = "wasm32"))]
struct FolderToCheck {
    path: PathBuf,
    /// What each of its files is when the folder is gone as a whole.
    gone: Option<Missing>,
    files: BTreeMap<LibraryFile, HeldFile>,
}

/// A file as this session holds it.
#[cfg(not(target_arch = "wasm32"))]
struct HeldFile {
    loaded: Option<FileRevision>,
    stamp: Option<FileStamp>,
    lock: Option<LibraryFileLock>,
    on_disk: OnDisk,
    edited: bool,
}

/// A library's parts whose bytes are to be made, each with what they were
/// taken at.
pub(super) struct EditsToFind {
    image: LibraryImage,
    files: Vec<(LibraryFile, u64, PartStamp)>,
}

/// What a file's content here was when it was last encoded: the stamp of the
/// libraries' records, and of the cellview's drawing where the drawing is all
/// it holds. A cellview with sheets or a source of its own has none, and is
/// always encoded.
pub(super) type PartStamp = Option<(u64, u64)>;

/// What a check found of one library.
#[derive(Debug, Default)]
struct CheckedLibrary {
    name: String,
    /// Each file as its folder holds it, beside the revision this session had
    /// loaded: a file saved or read again since keeps what that found.
    on_disk: Vec<(LibraryFile, Option<FileRevision>, FileOnDisk)>,
    /// What each file's parts here encode to.
    encoded: Vec<(LibraryFile, PartStamp, Option<ContentDigest>)>,
}

#[derive(Debug)]
struct FileOnDisk {
    on_disk: OnDisk,
    stamp: Option<FileStamp>,
    locked_by: Option<LibraryFileLock>,
}

/// A check under way on a thread of its own.
#[derive(Debug, Clone)]
pub(super) struct Checking {
    found: Arc<OnceLock<Vec<CheckedLibrary>>>,
    /// Whether the edits here were looked for again since it began, so what
    /// it finds of them is the older answer.
    edits_found_since: bool,
}

impl Model {
    /// Check every referenced file by size and time, hashing only those that
    /// moved, look for files another writer added, and mark each that differs
    /// from what was loaded; and mark each file edited here. Returns how many
    /// differ. It waits for the folders: for Save, an open and a reader who
    /// asks. [`Self::start_checking_library_files`] does not.
    pub fn check_library_files(&mut self) -> usize {
        self.check_library_files_on_disk();
        self.refresh_library_edits();
        self.hold_library_edit_locks(false);
        self.library_files
            .libraries()
            .flat_map(|(_, session)| session.files.values())
            .filter(|file| matches!(file.on_disk, OnDisk::Changed(_) | OnDisk::New(_)))
            .count()
    }

    pub(super) fn check_library_files_on_disk(&mut self) {
        // A check still under way on its thread began before this one.
        self.library_files.checking = None;
        let checked = check(self.libraries_to_check(true, false));
        self.hold_checked_libraries(&checked, true);
    }

    /// Mark each file of each editable library read here whose parts encode
    /// to other bytes than it loaded as edited, and each part this session
    /// made as a file to write. Never on a frame.
    pub fn refresh_library_edits(&mut self) {
        if let Some(checking) = &mut self.library_files.checking {
            checking.edits_found_since = true;
        }
        let checked = check(self.libraries_to_check(false, true));
        self.hold_checked_libraries(&checked, true);
    }

    /// Check the referenced files as [`Self::check_library_files`] does, on a
    /// thread of its own: what the last check found stands until
    /// [`Self::follow_library_files_check`] takes what this one does.
    pub fn start_checking_library_files(&mut self) {
        let libraries = self.libraries_to_check(true, true);
        if libraries.is_empty() {
            return;
        }
        let found = Arc::new(OnceLock::new());
        let on = Arc::clone(&found);
        self.library_files.checking = Some(Checking {
            found,
            edits_found_since: false,
        });
        let work = move || {
            // A check that fails has found nothing, which ends the wait for it.
            let check = std::panic::AssertUnwindSafe(|| check(libraries));
            let _ = on.set(std::panic::catch_unwind(check).unwrap_or_default());
        };
        #[cfg(not(target_arch = "wasm32"))]
        if let Err(error) = std::thread::Builder::new()
            .name("library-file-check".to_owned())
            .spawn(work)
        {
            log::warn!("the library folders were not checked: {error}");
            self.library_files.checking = None;
        }
        #[cfg(target_arch = "wasm32")]
        work();
    }

    /// Take what the check under way found, once it is done, and say whether
    /// one is still under way.
    pub fn follow_library_files_check(&mut self) -> bool {
        let Some(checking) = &self.library_files.checking else {
            return false;
        };
        let checking = checking.clone();
        let Some(found) = checking.found.get() else {
            return true;
        };
        self.library_files.checking = None;
        self.hold_checked_libraries(found, !checking.edits_found_since);
        self.hold_library_edit_locks(false);
        false
    }

    fn libraries_to_check(&self, on_disk: bool, edits: bool) -> Vec<LibraryToCheck> {
        self.library_files
            .libraries()
            .filter(|(_, session)| session.load.is_read())
            .filter_map(|(name, session)| {
                let edits = edits.then(|| self.edits_to_find(name, session)).flatten();
                #[cfg(not(target_arch = "wasm32"))]
                let folder = (on_disk && matches!(session.load, ReferenceLoad::Loaded))
                    .then(|| self.folder_to_check(name, session))
                    .flatten();
                #[cfg(not(target_arch = "wasm32"))]
                let nothing = folder.is_none() && edits.is_none();
                #[cfg(target_arch = "wasm32")]
                let nothing = {
                    let _ = on_disk;
                    edits.is_none()
                };
                (!nothing).then(|| LibraryToCheck {
                    name: name.to_owned(),
                    #[cfg(not(target_arch = "wasm32"))]
                    folder,
                    edits,
                })
            })
            .collect()
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn folder_to_check(
        &self,
        name: &str,
        session: &super::ReferenceSession,
    ) -> Option<FolderToCheck> {
        Some(FolderToCheck {
            path: session.folder.as_ref().ok()?.clone(),
            gone: self
                .library_manager
                .reference(name)
                .map(super::folders::no_folder),
            files: session
                .files
                .iter()
                .map(|(file, state)| {
                    let held = HeldFile {
                        loaded: state.loaded,
                        stamp: state.stamp,
                        lock: state.lock.clone(),
                        on_disk: state.on_disk.clone(),
                        edited: state.edited,
                    };
                    (file.clone(), held)
                })
                .collect(),
        })
    }

    /// The parts of the library `name` that changed since they were last
    /// encoded. A read-only library has no edits to find.
    pub(super) fn edits_to_find(
        &self,
        name: &str,
        session: &super::ReferenceSession,
    ) -> Option<EditsToFind> {
        let reference = self
            .library_manager
            .reference(name)
            .filter(|reference| reference.mode.is_editable())?;
        let records = self.library_manager.content_stamp();
        let mut files = Vec::new();
        let mut wanted = |file: &LibraryFile, drawing: Option<u64>| {
            let taken_at: PartStamp = drawing.map(|drawing| (records, drawing));
            let state = session.files.get(file);
            let wanted =
                taken_at.is_none() || state.is_none_or(|state| state.encoded_at != Some(taken_at));
            if wanted {
                let revision = state
                    .and_then(|state| state.loaded)
                    .map_or(0, |loaded| loaded.revision);
                files.push((file.clone(), revision, taken_at));
            }
            wanted
        };
        let (image, held) = self.workspace.content.library_image_of(
            &self.library_manager,
            name,
            reference.id,
            &mut wanted,
        )?;
        // A file whose cell or view is gone here encodes to nothing.
        let gone = Some((records, 0));
        for (file, state) in &session.files {
            if !held.contains(file) && state.encoded_at != Some(gone) {
                files.push((file.clone(), 0, gone));
            }
        }
        (!files.is_empty()).then_some(EditsToFind { image, files })
    }

    /// Hold what a check found of the files on disk and, with `edits`, of the
    /// edits here.
    fn hold_checked_libraries(&mut self, checked: &[CheckedLibrary], edits: bool) {
        for library in checked {
            let Some(session) = self.library_files.library_mut(&library.name) else {
                continue;
            };
            for (file, loaded, found) in &library.on_disk {
                let state = session.files.entry(file.clone()).or_default();
                if state.loaded != *loaded {
                    continue;
                }
                state.on_disk = found.on_disk.clone();
                state.stamp = found.stamp;
                if state.lock.is_none() {
                    state.locked_by.clone_from(&found.locked_by);
                }
            }
            for (file, taken_at, encoded) in library.encoded.iter().filter(|_| edits) {
                let state = session.files.entry(file.clone()).or_default();
                state.encoded = *encoded;
                state.encoded_at = Some(*taken_at);
                state.edited = *encoded != state.content;
            }
        }
    }
}

fn check(libraries: Vec<LibraryToCheck>) -> Vec<CheckedLibrary> {
    libraries
        .into_iter()
        .map(|library| {
            let encoded = library.edits.map_or_else(Vec::new, |edits| {
                edits
                    .files
                    .into_iter()
                    .map(|(file, revision, taken_at)| {
                        let encoded = edits
                            .image
                            .encode(&file, revision)
                            .and_then(Result::ok)
                            .map(|encoded| encoded.edit_digest);
                        (file, taken_at, encoded)
                    })
                    .collect()
            });
            CheckedLibrary {
                name: library.name,
                #[cfg(not(target_arch = "wasm32"))]
                on_disk: library.folder.map(check_folder).unwrap_or_default(),
                #[cfg(target_arch = "wasm32")]
                on_disk: Vec::new(),
                encoded,
            }
        })
        .collect()
}

/// Every file of a folder as it is on disk now: those this session holds, and
/// those another writer added.
#[cfg(not(target_arch = "wasm32"))]
fn check_folder(folder: FolderToCheck) -> Vec<(LibraryFile, Option<FileRevision>, FileOnDisk)> {
    // A folder gone as a whole reads as the open says it: the folder is not
    // there, not the first file looked for in it.
    if !folder.path.is_dir() {
        let Some(gone) = folder.gone else {
            return Vec::new();
        };
        return folder
            .files
            .into_iter()
            .filter(|(_, held)| held.loaded.is_some())
            .map(|(file, held)| {
                let found = FileOnDisk {
                    on_disk: OnDisk::Missing(gone.clone()),
                    stamp: held.stamp,
                    locked_by: None,
                };
                (file, held.loaded, found)
            })
            .collect();
    }
    let mut files = folder.files;
    for file in rspice_project::library_folder::list_library_files(&folder.path) {
        files.entry(file).or_insert(HeldFile {
            loaded: None,
            stamp: None,
            lock: None,
            on_disk: OnDisk::AsLoaded,
            edited: false,
        });
    }
    files
        .into_iter()
        .map(|(file, held)| {
            let found = check_file(&folder.path, &file, &held);
            (file, held.loaded, found)
        })
        .collect()
}

#[cfg(not(target_arch = "wasm32"))]
fn check_file(folder: &Path, file: &LibraryFile, held: &HeldFile) -> FileOnDisk {
    use rspice_project::library_folder::{FileProblem, library_file_stamp, read_library_file};
    // Who else is editing the file is read on every check: a lock comes and
    // goes without the file itself moving.
    let locked_by = super::folders::lock_elsewhere(folder, file, held.lock.as_ref());
    let as_it_was = |on_disk: OnDisk| FileOnDisk {
        on_disk,
        stamp: held.stamp,
        locked_by: locked_by.clone(),
    };
    let stamp = library_file_stamp(folder, file);
    if stamp.is_some() && stamp == held.stamp {
        // Back as it was read, after it was found gone.
        return as_it_was(match &held.on_disk {
            OnDisk::Missing(_) if held.loaded.is_some() => OnDisk::AsLoaded,
            on_disk => on_disk.clone(),
        });
    }
    match read_library_file(folder, file) {
        // A part this session made and has not saved has no file yet.
        Err(FileProblem::Missing) if held.loaded.is_none() => as_it_was(OnDisk::AsLoaded),
        Err(FileProblem::Missing) => {
            as_it_was(OnDisk::Missing(Missing::NoFile(file.relative_path())))
        }
        Err(FileProblem::Unreadable(reason)) => as_it_was(OnDisk::Unreadable {
            reason,
            digest: None,
        }),
        Ok((bytes, stamp)) => {
            let digest = rspice_design::library::folder::digest_file_bytes(&bytes);
            if held.loaded.is_some_and(|loaded| loaded.digest == digest) {
                return FileOnDisk {
                    on_disk: OnDisk::AsLoaded,
                    stamp,
                    locked_by,
                };
            }
            as_it_was(match file_revision(file, &bytes) {
                Ok(revision) => {
                    let revision = FileRevision { revision, digest };
                    // A part made here and in the folder since is one file
                    // with two contents.
                    if held.loaded.is_none() && !held.edited {
                        OnDisk::New(revision)
                    } else {
                        OnDisk::Changed(revision)
                    }
                }
                Err(reason) => OnDisk::Unreadable {
                    reason,
                    digest: Some(digest),
                },
            })
        }
    }
}

/// The revision a file's own record states.
#[cfg(not(target_arch = "wasm32"))]
fn file_revision(file: &LibraryFile, bytes: &[u8]) -> Result<u64, String> {
    use rspice_design::library::folder::{CellFile, CellViewFile, LibraryManifest};
    match file {
        LibraryFile::Manifest => LibraryManifest::decode(bytes).map(|record| record.revision),
        LibraryFile::Cell { .. } => CellFile::decode(bytes).map(|record| record.revision),
        LibraryFile::CellView { .. } => CellViewFile::decode(bytes).map(|record| record.revision),
    }
    .map_err(|error| error.to_string())
}
