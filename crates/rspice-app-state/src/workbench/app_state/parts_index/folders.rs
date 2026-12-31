//! The library folders as a source of parts: the model files directly in
//! each folder of Preferences > Libraries, listed for every project.
//!
//! No run reads a file from here. Its parts stand outside the order a run
//! looks a name up in, and placing one, or choosing it for a component,
//! copies its file into the project first
//! (`Model::copy_folder_part_into_project`).
//!
//! # A folder never holds a frame
//!
//! A folder may be a network share that answers in a minute or not at all,
//! so whatever touches one runs on a worker of that folder's own: listing
//! it, reading its files and working out its rows. What is read so far is
//! published as a snapshot the index takes whole, at most once a second, and
//! each reading asks for a repaint. A folder is read when its place in
//! Preferences is new and when a list of parts opens; a file that stands as
//! it did is not read again.

use std::collections::HashMap;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use rspice_vocabulary::product::{ContentDigest, ModelSections};

use super::search::PartsSearch;
use super::{Catalog, Kept, PartRow, SourceKey, SourceRow, library_parts};
use crate::state::model_library::file_reading::{
    model_files_in, read_model_file_whatever_it_holds,
};
use crate::state::model_library::{ModelLibrary, ModelLibraryManager, ModelSourceAuthority};
use crate::state::part_placement::{PartPlacement, refusal_sentence};
use crate::state::workspace::ImportedInclude;

/// A model file of a library folder that a part is written in, as it was
/// read.
#[derive(Debug)]
pub struct FolderModelFile {
    /// The folder, as Preferences names it.
    pub folder: PathBuf,
    /// Its name in the folder.
    pub name: String,
    /// What the file becomes in the project it is copied into.
    pub library: ModelLibrary,
    /// The bytes of every file it reads, its own first, by their digests.
    content: Vec<ContentDigest>,
}

/// One file of a library folder.
#[derive(Debug)]
pub struct FolderFile {
    pub path: PathBuf,
    /// Its name in the folder.
    pub name: String,
    /// What it holds, or why it was not read.
    pub read: Result<FolderFileRead, String>,
    /// Its path as every file that reads it has it.
    canonical: PathBuf,
    /// How it and every file it reads stood on disk; none when one of them
    /// was not there.
    stamps: Vec<(PathBuf, Stamp)>,
}

/// What one file of a library folder holds.
#[derive(Debug)]
pub enum FolderFileRead {
    Parts(FolderFileParts),
    /// A Verilog-A source, by the modules it declares: they are cells of the
    /// project it is added to, and no parts before that.
    VerilogA(Vec<String>),
}

/// The parts of one file of a library folder.
#[derive(Debug)]
pub struct FolderFileParts {
    file: Arc<FolderModelFile>,
    rows: Vec<PartRow>,
    search: PartsSearch,
    /// Each part's place among them, by its name.
    places: HashMap<String, usize>,
    /// What placing each part puts on the sheet, as its file has it, or why
    /// it cannot be placed.
    placements: Vec<Result<PartPlacement, String>>,
}

/// How a file stood on disk: when it was written, and its length.
type Stamp = (std::time::SystemTime, u64);

/// How `path` stands now, if it is there.
fn stamp(path: &Path) -> Option<Stamp> {
    let held = std::fs::metadata(path).ok()?;
    Some((held.modified().ok()?, held.len()))
}

/// Where the reading of a library folder stands.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum FolderState {
    /// It is being read for the first time.
    #[default]
    Reading,
    Read,
    /// It cannot be listed, and why.
    Unreadable(String),
}

/// One library folder, as it was last read.
#[derive(Debug, Clone)]
pub struct LibraryFolder {
    pub path: PathBuf,
    pub state: FolderState,
    /// Its files, among [`FolderParts::files`].
    files: Range<usize>,
}

/// What the library folders hold, as they were last read: one snapshot,
/// which nothing changes.
#[derive(Debug, Default)]
pub struct FolderParts {
    /// Apart from every other snapshot's; none is 0 but the empty one.
    id: u64,
    folders: Vec<LibraryFolder>,
    /// Every file, folder by folder in Preferences' order, each by name.
    files: Vec<Arc<FolderFile>>,
    /// The place of each file's first part among all the files'.
    starts: Vec<usize>,
    /// The file beside each that reads it, if one does.
    read_by: Vec<Option<String>>,
}

/// Where the parts of a library folder's file are listed, when that is not
/// under the file itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ListedElsewhere {
    /// The project has the same file, as this library.
    Project(String),
    /// Another file of the folder reads it: this one.
    File(String),
}

impl FolderFile {
    /// The file's parts; none for one that was not read or holds none.
    pub fn parts(&self) -> &[PartRow] {
        match &self.read {
            Ok(FolderFileRead::Parts(parts)) => &parts.rows,
            _ => &[],
        }
    }

    fn held(&self) -> Option<&FolderFileParts> {
        match &self.read {
            Ok(FolderFileRead::Parts(parts)) => Some(parts),
            _ => None,
        }
    }

    /// Read `path`, a file of `folder`. Setting `stop` ends the reading.
    fn read(folder: &Path, path: PathBuf, stop: &Arc<AtomicBool>) -> Self {
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        // Stamped before it is read: a file written meanwhile is read again.
        let first = stamp(&path);
        let read = read_model_file_whatever_it_holds(&ModelLibraryManager::new(), &path, stop);
        let mut reads = Vec::new();
        let read = read.map(|read| match read.library {
            Some(library) => {
                reads.extend(library.source_closure.iter().map(|pin| pin.path.clone()));
                FolderFileRead::Parts(FolderFileParts::of(folder, &path, &name, library))
            }
            None => {
                let files = read.veriloga.iter().flat_map(|all| &all.files);
                reads.extend(files.filter_map(|file| match file.include {
                    ImportedInclude::BuiltIn => None,
                    _ => Some(folder.join(&file.path)),
                }));
                FolderFileRead::VerilogA(read.contents.veriloga_modules)
            }
        });
        let stamps = read.is_ok().then(|| {
            let of = |path: PathBuf| Some((path.clone(), stamp(&path)?));
            std::iter::once(first.map(|first| (path.clone(), first)))
                .chain(reads.into_iter().map(of))
                .collect::<Option<Vec<_>>>()
        });
        Self {
            canonical: std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone()),
            path,
            name,
            read,
            stamps: stamps.flatten().unwrap_or_default(),
        }
    }

    /// Whether it, and every file it reads, stand on disk as they did when
    /// it was read. One that was not read whole is read again each time:
    /// what it lacked may be there now.
    fn stands(&self) -> bool {
        !self.stamps.is_empty()
            && (self.stamps.iter()).all(|(path, held)| stamp(path).as_ref() == Some(held))
    }

    /// Whether neither this nor `other`, read later, was read whole, and
    /// they say the same.
    fn lacks_what(&self, other: &Self) -> bool {
        other.stamps.is_empty()
            && match (&self.read, &other.read) {
                (Err(one), Err(other)) => one == other,
                (Ok(FolderFileRead::VerilogA(one)), Ok(FolderFileRead::VerilogA(other))) => {
                    one == other
                }
                _ => false,
            }
    }
}

/// For each of `files`, the one of them that reads it, if one does: its
/// parts are listed there.
fn read_by(files: &[Arc<FolderFile>]) -> Vec<Option<String>> {
    let at = (files.iter().enumerate())
        .map(|(at, file)| (file.canonical.as_path(), at))
        .collect::<HashMap<_, _>>();
    let mut by = vec![None; files.len()];
    for (reader, file) in files.iter().enumerate() {
        let pins = file.held().map(|parts| &parts.file.library.source_closure);
        for pin in pins.into_iter().flatten() {
            if let Some(read) = at.get(pin.path.as_path()).copied()
                && read != reader
            {
                by[read].get_or_insert_with(|| file.name.clone());
            }
        }
    }
    by
}

impl FolderFileParts {
    /// The parts of `library`, which `path` in `folder` was read into.
    fn of(folder: &Path, path: &Path, name: &str, library: ModelLibrary) -> Self {
        let key = SourceKey::Folder(folder.to_path_buf());
        // The sections a run reads of it once it is in the project, until
        // the test chooses others.
        let read = rspice_model_library::sections_read(&library, &[], &ModelSections::chosen());
        let rows = library_parts(&library, &key, name, &read);
        let file = Arc::new(FolderModelFile {
            folder: folder.to_path_buf(),
            name: name.to_owned(),
            content: content_of(&library),
            library,
        });
        // No design uses a part of a folder's file, so its helpers are not
        // rows at all.
        let rows = rows
            .into_iter()
            .filter(|part| !part.helper)
            .map(|part| PartRow {
                key: part_key(path, &part.name),
                library: None,
                in_folder: Some(Arc::clone(&file)),
                ..part
            })
            .collect::<Vec<_>>();
        let project = ModelLibraryManager::new();
        Self {
            search: PartsSearch::of(rows.iter()),
            places: rows
                .iter()
                .enumerate()
                .map(|(at, part)| (part.name.clone(), at))
                .collect(),
            placements: rows
                .iter()
                .filter_map(|part| part.placement(&project))
                .map(|placement| placement.map_err(refusal_sentence))
                .collect(),
            rows,
            file,
        }
    }
}

const KEY: &str = "\u{1f}folder\u{1f}";

/// The key of the part `name` of the file `path`.
fn part_key(path: &Path, name: &str) -> String {
    format!("{KEY}{}\u{1f}{name}", path.display())
}

/// The bytes of every file `library` reads, its own first, by their digests:
/// what makes two model files the same file, wherever each is kept.
fn content_of(library: &ModelLibrary) -> Vec<ContentDigest> {
    let root = library.root_path.as_ref();
    let mut content = library
        .source_closure
        .iter()
        .map(|pin| (Some(&pin.path) != root, pin.digest))
        .collect::<Vec<_>>();
    content.sort_unstable();
    content.into_iter().map(|(_, digest)| digest).collect()
}

impl FolderParts {
    pub fn folders(&self) -> &[LibraryFolder] {
        &self.folders
    }

    /// The files of `folder`, each with its place among every folder's.
    pub fn files_of<'a>(
        &'a self,
        folder: &LibraryFolder,
    ) -> impl Iterator<Item = (usize, &'a FolderFile)> + 'a {
        let first = folder.files.start;
        self.files[folder.files.clone()]
            .iter()
            .enumerate()
            .map(move |(at, file)| (first + at, &**file))
    }

    /// The part at `place` among all the files', and its file's.
    fn at(&self, place: usize) -> Option<(&FolderFileParts, usize)> {
        let file = self
            .starts
            .partition_point(|start| *start <= place)
            .checked_sub(1)?;
        let parts = self.files[file].held()?;
        let at = place - self.starts[file];
        (at < parts.rows.len()).then_some((parts, at))
    }
}

/// The library folders in the parts index of one project.
#[derive(Debug, Clone, Default)]
pub(super) struct Folders {
    pub(super) parts: Arc<FolderParts>,
    /// For each file, where its parts are listed instead: each once.
    elsewhere: Vec<Option<ListedElsewhere>>,
    pub(super) sources: Vec<SourceRow>,
}

impl Folders {
    /// The library folders beside the model files of `project`.
    pub(super) fn of(parts: Arc<FolderParts>, project: &ModelLibraryManager) -> Self {
        let mut linked = HashMap::new();
        let mut content = HashMap::new();
        if !parts.files.is_empty() {
            for library in project.lookup_order() {
                if library.source_authority == ModelSourceAuthority::External
                    && let Some(path) = &library.root_path
                {
                    linked.entry(path.as_path()).or_insert(&library.name);
                }
                content.entry(content_of(library)).or_insert(&library.name);
            }
        }
        let elsewhere = parts
            .files
            .iter()
            .zip(&parts.read_by)
            .map(|(file, read_by)| {
                let held = linked.get(file.canonical.as_path()).or_else(|| {
                    let parts = file.held()?;
                    content.get(&parts.file.content)
                });
                held.map(|name| ListedElsewhere::Project((*name).clone()))
                    .or_else(|| read_by.clone().map(ListedElsewhere::File))
            })
            .collect::<Vec<_>>();
        let sources = parts
            .folders
            .iter()
            .map(|folder| SourceRow {
                key: SourceKey::Folder(folder.path.clone()),
                name: named_apart(&folder.path, &parts.folders),
                order: None,
                parts: parts
                    .files_of(folder)
                    .filter(|(at, _)| elsewhere[*at].is_none())
                    .map(|(_, file)| file.parts().len())
                    .sum(),
                kept: Kept::Folder,
                path: Some(folder.path.clone()),
                sections: Vec::new(),
                about: String::new(),
                includes: Vec::new(),
                skipped: Vec::new(),
                used: 0,
            })
            .collect();
        Self {
            parts,
            elsewhere,
            sources,
        }
    }

    /// Every part listed here, with its place among the folders'.
    pub(super) fn listed(&self) -> impl Iterator<Item = (usize, &PartRow)> {
        self.listed_files().flat_map(|(start, parts)| {
            (parts.rows.iter().enumerate()).map(move |(at, part)| (start + at, part))
        })
    }

    /// The files whose parts are listed here, each with its first part's
    /// place among the folders'.
    pub(super) fn listed_files(&self) -> impl Iterator<Item = (usize, &FolderFileParts)> {
        self.parts
            .files
            .iter()
            .zip(&self.parts.starts)
            .zip(&self.elsewhere)
            .filter(|(_, elsewhere)| elsewhere.is_none())
            .filter_map(|((file, start), _)| Some((*start, file.held()?)))
    }

    pub(super) fn at(&self, place: usize) -> Option<&PartRow> {
        let (parts, at) = self.parts.at(place)?;
        Some(&parts.rows[at])
    }

    /// The place of the part `key` names, if it is one of these.
    pub(super) fn place(&self, key: &str) -> Option<usize> {
        let (path, name) = key.strip_prefix(KEY)?.split_once('\u{1f}')?;
        let path = Path::new(path);
        let file = self.parts.files.iter().position(|file| file.path == path)?;
        let at = *self.parts.files[file].held()?.places.get(name)?;
        (self.elsewhere[file].is_none()).then_some(self.parts.starts[file] + at)
    }
}

impl FolderFileParts {
    /// The parts, and what a search reads of them.
    pub(super) fn searched(&self) -> (&[PartRow], &PartsSearch) {
        (&self.rows, &self.search)
    }
}

/// What a list calls the folder `path`: its own name, or its whole path
/// where another of `folders` has the same.
fn named_apart(path: &Path, folders: &[LibraryFolder]) -> String {
    let alike = |other: &&LibraryFolder| other.path.file_name() == path.file_name();
    match path.file_name() {
        Some(name) if folders.iter().filter(alike).count() < 2 => {
            name.to_string_lossy().into_owned()
        }
        _ => path.display().to_string(),
    }
}

impl Catalog {
    /// The library folders, as they were last read.
    pub fn library_folders(&self) -> &FolderParts {
        &self.folders.parts
    }

    /// What a sentence calls the library folder `folder`: the name the
    /// navigator lists it under, or its whole path where it is not listed.
    pub fn folder_named(&self, folder: &Path) -> String {
        self.source(&SourceKey::Folder(folder.to_owned()))
            .map_or_else(
                || folder.display().to_string(),
                |source| source.name.clone(),
            )
    }

    /// Where the parts of the library folders' file at `file` are listed,
    /// when that is not under the file itself.
    pub fn listed_elsewhere(&self, file: usize) -> Option<&ListedElsewhere> {
        self.folders.elsewhere.get(file)?.as_ref()
    }

    /// The parts of the library folders, each with its place and what
    /// placing it puts on the sheet, as its file has it, or why it cannot
    /// be placed.
    pub fn folder_parts(
        &self,
    ) -> impl Iterator<Item = (usize, &PartRow, &Result<PartPlacement, String>)> {
        let first = self.undefined.len() + self.parts.len();
        self.folders.listed_files().flat_map(move |(start, file)| {
            let parts = file.rows.iter().zip(&file.placements);
            (parts.enumerate())
                .map(move |(at, (part, placement))| (first + start + at, part, placement))
        })
    }

    /// Whether `other` lists the library folders as this does: the same
    /// snapshot, less the same files, beside files that define the same
    /// names.
    pub fn same_folder_parts(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.folders.parts, &other.folders.parts)
            && self.folders.elsewhere == other.folders.elsewhere
            && self.read_first == other.read_first
            && self.undefined.len() + self.parts.len() == other.undefined.len() + other.parts.len()
    }
}

/// The library folders as this session last read them. A copy of the model
/// reads the same ones.
#[derive(Clone, Default)]
pub struct LibraryFolderReading(Arc<Mutex<Reading>>);

#[derive(Default)]
struct Reading {
    folders: Vec<Slot>,
    published: Arc<FolderParts>,
}

/// One folder's reading.
struct Slot {
    path: PathBuf,
    state: FolderState,
    files: Vec<Arc<FolderFile>>,
    /// Set to stop the worker reading it, while one does.
    worker: Option<Arc<AtomicBool>>,
    /// It was asked for again while a worker read it.
    again: bool,
}

/// How long a reading may go on before what it has is shown.
const SHOWN_EVERY: std::time::Duration = std::time::Duration::from_secs(1);

impl Reading {
    /// Take a snapshot of every folder as it is read.
    fn publish(&mut self) {
        static SNAPSHOTS: AtomicU64 = AtomicU64::new(1);
        let mut parts = FolderParts {
            id: SNAPSHOTS.fetch_add(1, Ordering::Relaxed),
            ..FolderParts::default()
        };
        let mut place = 0;
        for slot in &self.folders {
            let first = parts.files.len();
            parts.read_by.extend(read_by(&slot.files));
            for file in &slot.files {
                parts.starts.push(place);
                place += file.parts().len();
                parts.files.push(Arc::clone(file));
            }
            parts.folders.push(LibraryFolder {
                path: slot.path.clone(),
                state: slot.state.clone(),
                files: first..parts.files.len(),
            });
        }
        self.published = Arc::new(parts);
    }
}

impl LibraryFolderReading {
    fn lock(&self) -> MutexGuard<'_, Reading> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// What the folders hold, as they were last read.
    pub(super) fn published(&self) -> Arc<FolderParts> {
        Arc::clone(&self.lock().published)
    }

    /// A key that moves whenever another reading is published.
    pub(super) fn key(parts: &FolderParts) -> u64 {
        parts.id
    }

    /// Read each of `folders` that has not been read, and, with `again`, look
    /// at the rest once more for what changed on disk. `wake` is called from
    /// a worker whenever there is more to show.
    pub fn read(&self, folders: &[PathBuf], again: bool, wake: impl Fn() + Clone + Send + 'static) {
        let mut reading = self.lock();
        let stand = (reading.folders.iter().map(|slot| &slot.path)).eq(folders);
        if stand && !again {
            return;
        }
        if !stand {
            let mut held = std::mem::take(&mut reading.folders);
            reading.folders = folders
                .iter()
                .map(|path| {
                    let known = held.iter().position(|slot| slot.path == *path);
                    known.map_or_else(|| Slot::new(path), |at| held.swap_remove(at))
                })
                .collect();
            for worker in held.iter().filter_map(|slot| slot.worker.as_ref()) {
                worker.store(true, Ordering::Relaxed);
            }
            reading.publish();
        }
        for slot in &mut reading.folders {
            if slot.worker.is_some() {
                slot.again |= again;
            } else if again || slot.state == FolderState::Reading {
                self.start(slot, wake.clone());
            }
        }
    }

    /// Read the folder of `slot` on a worker of its own.
    fn start(&self, slot: &mut Slot, wake: impl Fn() + Send + 'static) {
        let stop = Arc::new(AtomicBool::new(false));
        let worker = FolderWorker {
            reading: self.clone(),
            folder: slot.path.clone(),
            stop: Arc::clone(&stop),
        };
        let started = std::thread::Builder::new()
            .name("library-folder-reader".to_owned())
            .spawn(move || worker.run(&wake));
        match started {
            Ok(_) => slot.worker = Some(stop),
            Err(error) => {
                slot.state =
                    FolderState::Unreadable(format!("The folder cannot be read: {error}."));
            }
        }
    }
}

impl Slot {
    fn new(path: &Path) -> Self {
        Self {
            path: path.to_path_buf(),
            state: FolderState::Reading,
            files: Vec::new(),
            worker: None,
            again: false,
        }
    }
}

/// The worker that reads one folder.
struct FolderWorker {
    reading: LibraryFolderReading,
    folder: PathBuf,
    stop: Arc<AtomicBool>,
}

impl FolderWorker {
    fn run(&self, wake: &impl Fn()) {
        loop {
            let known = self
                .with_slot(|slot| slot.files.clone())
                .unwrap_or_default();
            let (state, files) = self.look(&known, wake);
            let again = self.with_slot(|slot| {
                let moved = slot.state != state
                    || slot.files.len() != files.len()
                    || (slot.files.iter().zip(&files)).any(|(one, other)| !Arc::ptr_eq(one, other));
                slot.state = state;
                slot.files = files;
                let again = std::mem::take(&mut slot.again);
                if !again {
                    slot.worker = None;
                }
                (again, moved)
            });
            // The folder has gone from Preferences: nothing reads it now.
            let Some((again, moved)) = again else {
                return;
            };
            if moved {
                self.reading.lock().publish();
                wake();
            }
            if !again {
                return;
            }
        }
    }

    /// The folder's slot, while this worker is the one reading it.
    fn with_slot<R>(&self, act: impl FnOnce(&mut Slot) -> R) -> Option<R> {
        let mut reading = self.reading.lock();
        let slot = reading.folders.iter_mut().find(|slot| {
            slot.worker
                .as_ref()
                .is_some_and(|worker| Arc::ptr_eq(worker, &self.stop))
        })?;
        Some(act(slot))
    }

    /// The folder as it stands now, with each file of `known` that stands as
    /// it did.
    fn look(
        &self,
        known: &[Arc<FolderFile>],
        wake: &impl Fn(),
    ) -> (FolderState, Vec<Arc<FolderFile>>) {
        let paths = match model_files_in(&self.folder) {
            Ok(paths) => paths,
            Err(reason) => return (FolderState::Unreadable(reason), Vec::new()),
        };
        let known = known
            .iter()
            .map(|file| (file.path.as_path(), file))
            .collect::<HashMap<_, _>>();
        let mut files = Vec::with_capacity(paths.len());
        let mut shown = std::time::Instant::now();
        for path in paths {
            if self.stop.load(Ordering::Relaxed) {
                break;
            }
            let held = known.get(path.as_path()).copied();
            files.push(match held {
                Some(held) if held.stands() => Arc::clone(held),
                _ => {
                    let read = FolderFile::read(&self.folder, path, &self.stop);
                    match held {
                        Some(held) if held.lacks_what(&read) => Arc::clone(held),
                        _ => Arc::new(read),
                    }
                }
            });
            if known.is_empty() && shown.elapsed() >= SHOWN_EVERY {
                let first = self.with_slot(|slot| slot.files.clone_from(&files));
                if first.is_some() {
                    self.reading.lock().publish();
                    wake();
                }
                shown = std::time::Instant::now();
            }
        }
        (FolderState::Read, files)
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use crate::workbench::app_state::model::Model;
    use crate::workbench::app_state::parts_index::PartQuery;
    use crate::workbench::preferences::FolderListPreference;

    /// A folder of model files, removed when the test ends.
    struct Folder(PathBuf);

    impl Folder {
        fn of(files: &[(&str, &str)]) -> Self {
            static MADE: AtomicU64 = AtomicU64::new(0);
            let folder = std::env::temp_dir().join(format!(
                "rspice-library-folder-parts-{}-{}",
                std::process::id(),
                MADE.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir_all(&folder).unwrap();
            let folder = Self(folder);
            for (name, text) in files {
                folder.write(name, text);
            }
            folder
        }

        fn write(&self, name: &str, text: &str) {
            std::fs::write(self.0.join(name), text).unwrap();
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// A project that has seen none of `folders`, which Preferences lists,
    /// once they are read.
    fn project(folders: &[&Path]) -> Model {
        let mut model = Model::session_start();
        model.model_library_manager.clear();
        model
            .preferences
            .set_folders(
                FolderListPreference::LibraryFolders,
                folders.iter().map(|folder| folder.to_path_buf()).collect(),
            )
            .unwrap();
        look(&model);
        model
    }

    /// Look at the folders, and wait until every worker has finished.
    fn look(model: &Model) {
        model.read_library_folders(true, || {});
        for _ in 0..6000 {
            let reading = model.library_folder_reading.lock();
            if reading.folders.iter().all(|slot| slot.worker.is_none()) {
                return;
            }
            drop(reading);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        panic!("a library folder was never read");
    }

    /// The parts of the library folders that `typed` finds, by name.
    fn found(index: &Catalog, typed: &str) -> Vec<String> {
        index
            .find(&SourceKey::All, &PartQuery::new(typed), |part| {
                part.in_folder.is_some()
            })
            .into_iter()
            .filter_map(|found| Some(index.at(found.place)?.name.clone()))
            .collect()
    }

    const DIODES: &str = ".model 1N4151 D(Is=2.52n Bv=75)\n.model 1N4007 D(Is=7n Bv=1000)\n";

    /// A library folder's parts are found from a project that has never seen
    /// them, and stand in no order a run looks a name up in; copied in, the
    /// file is the project's, and its parts are listed there and once.
    #[test]
    fn a_folders_parts_are_listed_apart_until_their_file_is_copied_in() {
        let folder = Folder::of(&[("diodes.lib", DIODES), ("notes.pdf", "nothing")]);
        let mut model = project(&[&folder.0]);
        let index = model.parts_index();
        assert_eq!(found(&index, "1N4151"), ["1N4151"]);
        assert_eq!(found(&index, "diode 75V"), ["1N4151"]);
        assert!(!index.has_files(), "a run looks nothing up there");
        assert!(index.parts.iter().all(|part| part.name != "1N4151"));
        let [source] = index.folder_sources() else {
            panic!("one folder: {:?}", index.folder_sources());
        };
        assert_eq!((source.parts, source.order), (2, None));
        let place = index.find(&source.key, &PartQuery::new("1N4151"), |_| true)[0].place;
        let part = index.at(place).expect("the part found");
        assert_eq!(index.place(&part.key), Some(place));

        let copied = model.copy_folder_part_into_project(part).unwrap().part;
        let index = model.parts_index();
        assert_eq!(copied.library.as_deref(), Some("diodes"));
        assert_eq!(copied.source, SourceKey::File("diodes".to_owned()));
        assert!(found(&index, "1N4151").is_empty());
        assert_eq!(index.folder_sources()[0].parts, 0);
    }

    /// Two folders' files of one name are two files of the project.
    #[test]
    fn a_copied_file_takes_a_name_the_project_does_not_have() {
        let one = Folder::of(&[("diodes.lib", DIODES)]);
        let other = Folder::of(&[("diodes.lib", ".model 1N5819 D(Is=1u)\n")]);
        let mut model = project(&[&one.0, &other.0]);
        let folder = other.0.file_name().unwrap().to_string_lossy();
        let second = format!("diodes.lib ({folder})");
        for (name, library) in [("1N4007", "diodes"), ("1N5819", second.as_str())] {
            let index = model.parts_index();
            // The folder's 1N5819 shares its number with a shipped device.
            let place = index.find(&SourceKey::All, &PartQuery::new(name), |part| {
                part.in_folder.is_some()
            })[0]
                .place;
            let part = index.at(place).expect("the part found");
            let copied = model.copy_folder_part_into_project(part).unwrap().part;
            assert_eq!(copied.name, name);
            assert_eq!(copied.library.as_deref(), Some(library));
        }
    }

    /// A part is listed once, under the file that reads the rest. (A
    /// subcircuit the file's own subcircuits call is their helper, which no
    /// list shows, so OPA does not call STAGE here.)
    #[test]
    fn a_file_another_reads_is_listed_with_it() {
        let folder = Folder::of(&[
            (
                "opa.lib",
                ".include stage.inc\n.subckt OPA INP INN OUT\nR1 INP OUT 1k\n.ends\n",
            ),
            ("stage.inc", ".subckt STAGE A B\nR1 A B 1k\n.ends\n"),
        ]);
        let index = project(&[&folder.0]).parts_index();
        assert_eq!(found(&index, "stage"), ["STAGE"]);
        assert_eq!(
            index.listed_elsewhere(1),
            Some(&ListedElsewhere::File("opa.lib".to_owned()))
        );
    }

    /// Only a file that changed is read again, and a folder that is not
    /// there says so beside the ones that are.
    #[test]
    fn a_folder_is_looked_at_again_and_one_that_is_missing_says_so() {
        let folder = Folder::of(&[("a.lib", ".model DA D\n"), ("b.lib", ".model DB D\n")]);
        let missing = folder.0.join("gone");
        let model = project(&[&missing, &folder.0]);
        let files = || model.parts_index().library_folders().files.clone();
        let before = files();
        assert_eq!(
            model.parts_index().library_folders().folders()[0].state,
            FolderState::Unreadable("The folder is not there.".to_owned())
        );
        folder.write("b.lib", ".model DB2 D(Is=1n)\n");
        look(&model);
        let after = files();
        assert!(Arc::ptr_eq(&before[0], &after[0]), "a.lib stood");
        assert_eq!(found(&model.parts_index(), "DB2"), ["DB2"]);
        look(&model);
        assert!(
            files()
                .iter()
                .zip(&after)
                .all(|(one, other)| Arc::ptr_eq(one, other)),
            "nothing changed, so nothing is read"
        );
    }
}
