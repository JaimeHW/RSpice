//! What each of the project's linked model files holds on disk: whether it,
//! and every file it includes, can still be read, and whether each still
//! holds what it held when the project read it. The one status a model file
//! has is read from this.
//!
//! # Looking happens on events, off the interface thread
//!
//! Deciding this takes the digest of every byte a linked file reads, which
//! for a foundry's process library is megabytes. So it happens when something
//! could have changed it: a page that lists the files opening, a file being
//! added or read again, a run being checked, a reader asking. The pages and
//! an opening project start it on a thread of its own and show what the last
//! look found until it is done; a run's check looks on its own worker.
//!
//! Every look shares [`READ`]: a file is read in full once, and again only
//! when its size or its time has moved. Refresh reads every file in full,
//! and so does a run, which takes the digest of the bytes it runs on.
//!
//! The result is kept beside the project revision *and* the catalogue it
//! describes, so it cannot outlive either. [`MODEL_FILE_HASHES`] counts the
//! digests a thread takes, and the Models workspace's scale test asserts a
//! painted frame takes none.
//!
//! # What can be looked at
//!
//! A linked file is read from its path, so its bytes on disk are what a run
//! reads. A file kept in the project travels with it: its kept bytes are what
//! a run reads, and nothing on disk can change them.

use std::collections::BTreeMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rspice_project::library_folder::{FileStamp, file_stamp};

use crate::product::ContentDigest;
use crate::state::model_library::{
    ModelLibrary, ModelLibraryManager, ModelSourceAuthority, ModelSourcePin,
    ModelSubcircuitInterface,
};

use super::Model;

/// What became of one file a linked model file reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OnDisk {
    /// It cannot be read where the project says it is.
    Unreadable,
    /// It holds other bytes than when the project read it. A run reads it as
    /// it is now.
    Changed,
}

/// One file a linked model file reads that is not as the project read it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct OnDiskFinding {
    pub path: PathBuf,
    pub on_disk: OnDisk,
    /// What it holds now, by its digest, where it can be read.
    now: Option<ContentDigest>,
}

/// What a look describes: which project, and which catalogue.
///
/// Both halves, because neither alone identifies the thing looked at. The
/// revision moves when a project publishes one, which is what looks again
/// after a file is added or read again. The catalogue key is *content*, which
/// is what makes a look expire when the catalogue is replaced wholesale:
/// opening a project, accepting a recovery comparison, restoring a design
/// history candidate. None of those routes touches this record, and a project
/// file arrives carrying whatever revision it was saved with, so two projects
/// at equal revisions is entirely ordinary. A catalogue cannot present a key
/// it did not earn, however it arrived.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct OnDiskScope {
    pub project_revision: u64,
    pub catalog_key: u64,
}

/// What the project's linked model files held on disk, as of the last look.
#[derive(Debug, Clone, Default)]
pub struct ModelFilesOnDisk {
    looked: Option<OnDiskScope>,
    /// The look under way, if one is.
    looking: Option<Looking>,
    /// Findings by library name. A library with none is absent from the map,
    /// so an empty map is the healthy state and says nothing.
    libraries: BTreeMap<String, Vec<OnDiskFinding>>,
    /// The pins of each subcircuit a changed file lists otherwise than when
    /// the project read it, by library name, then by the key the library
    /// keeps the subcircuit under. A run writes a part's nets in the order
    /// it was placed with, and joins them to these.
    pins_now: BTreeMap<String, BTreeMap<String, Vec<String>>>,
}

impl ModelFilesOnDisk {
    /// A key that moves whenever a look finds something else, or describes
    /// another project or catalogue, read without walking the catalogue. The
    /// record holds only the libraries with findings, so this is as cheap as
    /// the record is short.
    #[must_use]
    pub fn key(&self) -> u64 {
        let mut hasher = DefaultHasher::new();
        self.looked.hash(&mut hasher);
        self.libraries.hash(&mut hasher);
        self.pins_now.hash(&mut hasher);
        hasher.finish()
    }
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    /// How many file contents this thread has hashed to look at model files.
    ///
    /// Counted rather than asserted about the result because the result is
    /// identical either way: a workspace that rehashes every file on every
    /// frame and one that rehashes them when a file is added show the same
    /// status, and only a counter can tell them apart before a user with a
    /// real foundry kit does.
    pub static MODEL_FILE_HASHES: std::cell::Cell<usize> =
        const { std::cell::Cell::new(0) };
}

/// What a look found: the files not as the project read them, by library
/// name, and the pins a changed file lists for each of its subcircuits, by
/// library name, then by the key the library keeps the subcircuit under.
#[derive(Debug, Clone, Default)]
struct Found {
    libraries: BTreeMap<String, Vec<OnDiskFinding>>,
    pins: BTreeMap<String, BTreeMap<String, Vec<String>>>,
}

/// A look under way on a thread of its own.
#[derive(Debug, Clone)]
struct Looking {
    scope: OnDiskScope,
    found: Arc<OnceLock<Found>>,
    /// Whether it was started to say what an opened project cannot find.
    says_missing: bool,
}

/// How a look reads a file whose size and time are those it had when it was
/// last read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelFilesLook {
    /// It holds what it held then.
    WhatMoved,
    /// In full all the same, as Refresh is asked to: a program can write a
    /// file and leave it its size and time.
    EveryByte,
}

/// A linked model file as a look reads it.
struct Linked {
    name: String,
    root: Option<PathBuf>,
    reads: Vec<ModelSourcePin>,
}

/// What each file held when it was last read in full, with the size and time
/// it had then: the one record every look reads and writes.
static READ: Mutex<BTreeMap<PathBuf, (FileStamp, ContentDigest)>> = Mutex::new(BTreeMap::new());

/// How long after a file was written a second write could still leave it the
/// same time: a file read sooner is read again by the next look.
const CLOCK_STEP: Duration = Duration::from_secs(2);

impl Model {
    /// Whether the last look at the model files on disk still describes the
    /// project and catalogue in front of us.
    pub fn model_files_need_looking_at(&self) -> bool {
        self.model_files_on_disk.looked != Some(on_disk_scope(self))
    }

    /// Look at every linked model file and wait for what it finds: for a
    /// worker, and for a check the reader asks for, which decides from it.
    pub fn look_at_model_files(&mut self) {
        let scope = on_disk_scope(self);
        let found = look(
            &linked_files(self),
            ModelFilesLook::WhatMoved,
            &self.pins_known(scope),
        );
        self.hold_what_a_look_found(scope, found);
    }

    /// Start looking at every linked model file, reading each as `how` says:
    /// what the last look found stands until
    /// [`Self::follow_model_files_look`] takes what this one does.
    pub fn start_looking_at_model_files(&mut self, how: ModelFilesLook) {
        self.start_look(how, false);
    }

    pub(super) fn start_look(&mut self, how: ModelFilesLook, says_missing: bool) {
        let scope = on_disk_scope(self);
        let files = linked_files(self);
        let known = self.pins_known(scope);
        let found = Arc::new(OnceLock::new());
        let on = Arc::clone(&found);
        let says_missing = says_missing
            || (self.model_files_on_disk.looking.as_ref())
                .is_some_and(|looking| looking.says_missing);
        self.model_files_on_disk.looking = Some(Looking {
            scope,
            found,
            says_missing,
        });
        let work = move || {
            let _ = on.set(look(&files, how, &known));
        };
        #[cfg(not(target_arch = "wasm32"))]
        {
            let work = Arc::new(Mutex::new(Some(work)));
            let on_thread = Arc::clone(&work);
            let started = std::thread::Builder::new()
                .name("model-file-look".to_owned())
                .spawn(move || run_once(&on_thread));
            if started.is_err() {
                run_once(&work);
            }
        }
        #[cfg(target_arch = "wasm32")]
        work();
    }

    /// Take what the look under way found, once it is done, and say whether
    /// one is still under way. One the project has moved on from is started
    /// again.
    pub fn follow_model_files_look(&mut self) -> bool {
        let Some(looking) = &self.model_files_on_disk.looking else {
            return false;
        };
        let Some(found) = looking.found.get().cloned() else {
            return true;
        };
        let (scope, says_missing) = (looking.scope, looking.says_missing);
        if scope != on_disk_scope(self) {
            self.start_look(ModelFilesLook::WhatMoved, says_missing);
            return true;
        }
        self.hold_what_a_look_found(scope, found);
        if says_missing {
            self.say_missing_model_files();
        }
        false
    }

    /// The pins the last look read in the files that changed, with what each
    /// held, where it looked at the same catalogue: a file that still holds
    /// it is not read into a library again.
    fn pins_known(&self, scope: OnDiskScope) -> Found {
        let last = &self.model_files_on_disk;
        if (last.looked).is_none_or(|looked| looked.catalog_key != scope.catalog_key) {
            return Found::default();
        }
        Found {
            libraries: last.libraries.clone(),
            pins: last.pins_now.clone(),
        }
    }

    fn hold_what_a_look_found(&mut self, scope: OnDiskScope, found: Found) {
        let mut pins_now = found.pins;
        for (name, pins) in &mut pins_now {
            let library = self.model_library_manager.get_library(name);
            pins.retain(|key, ports| {
                library
                    .and_then(|library| library.subcircuits.get(key))
                    .is_some_and(|held| held.ports != *ports)
            });
        }
        self.model_files_on_disk = ModelFilesOnDisk {
            looked: Some(scope),
            looking: None,
            libraries: found.libraries,
            pins_now,
        };
    }

    /// Hold what a run's check found of the model files on its worker, where
    /// the project is still the one it looked at.
    pub fn hold_model_files_looked_at(&mut self, looked: ModelFilesOnDisk) {
        if looked.looked == Some(on_disk_scope(self)) {
            self.model_files_on_disk = looked;
        }
    }

    /// The pins `subcircuit` of `library` takes in a run: those the last
    /// look read in a linked file that changed, else the library's.
    pub(super) fn pins_run<'a>(
        &'a self,
        library: &ModelLibrary,
        subcircuit: &'a ModelSubcircuitInterface,
    ) -> &'a [String] {
        self.model_files_on_disk
            .pins_now
            .get(&library.name)
            .and_then(|pins| pins.get(&interface_key(subcircuit)))
            .unwrap_or(&subcircuit.ports)
    }

    /// Look at the model files for a page that lists them, off its thread:
    /// when it `opened`, and when the last look no longer describes the
    /// project and catalogue in front of us. Every frame may ask.
    pub fn keep_model_files_looked_at(&mut self, opened: bool) {
        let looking = self.follow_model_files_look();
        if !looking && (opened || self.model_files_need_looking_at()) {
            self.start_looking_at_model_files(ModelFilesLook::WhatMoved);
        }
    }

    /// What the last look found of the files `library` reads, or nothing.
    pub(super) fn model_files_on_disk_findings(&self, library: &str) -> &[OnDiskFinding] {
        self.model_files_on_disk
            .libraries
            .get(library)
            .map_or(&[], Vec::as_slice)
    }
}

/// Hashes one file's contents, and counts that it did.
///
/// Every byte hashed to look at a model file goes through here. That is the
/// whole point: one counted door means the paint-path assertion is a fact
/// about the module rather than a fact about the call sites someone
/// remembered.
fn digest_of(bytes: &[u8]) -> crate::product::ContentDigest {
    #[cfg(any(test, feature = "test-support"))]
    MODEL_FILE_HASHES.with(|count| count.set(count.get() + 1));
    use sha2::{Digest as _, Sha256};
    crate::product::ContentDigest::from_bytes(Sha256::digest(bytes).into())
}

/// What a look now would describe: this project, and this catalogue.
fn on_disk_scope(model: &Model) -> OnDiskScope {
    OnDiskScope {
        project_revision: model.workspace.content.project.revision().get(),
        // It reads no file byte, and walks the catalogue only when the
        // catalogue has changed, so a page can ask it every frame.
        catalog_key: model.model_library_manager.design_inspection_catalog_key(),
    }
}

/// The project's linked model files, as a look reads them. A file kept in the
/// project has nothing on disk to look at.
fn linked_files(model: &Model) -> Vec<Linked> {
    model
        .model_library_manager
        .catalog()
        .libraries()
        .filter(|library| matches!(library.source_authority, ModelSourceAuthority::External))
        .map(|library| Linked {
            name: library.name.clone(),
            root: library.root_path.clone(),
            reads: library.source_closure.clone(),
        })
        .collect()
}

/// What `files` hold now. Only a file that changed is read into a library
/// again, for the pins its subcircuits list now, and not where `known` read
/// them from what it still holds.
fn look(files: &[Linked], how: ModelFilesLook, known: &Found) -> Found {
    let mut found = Found::default();
    for file in files {
        let findings = findings_of(file, how);
        if findings.is_empty() {
            continue;
        }
        if findings
            .iter()
            .all(|finding| finding.on_disk == OnDisk::Changed)
        {
            let pins = match known.pins.get(&file.name) {
                Some(pins) if known.libraries.get(&file.name) == Some(&findings) => pins.clone(),
                _ => pins_listed_now(file),
            };
            found.pins.insert(file.name.clone(), pins);
        }
        found.libraries.insert(file.name.clone(), findings);
    }
    found
}

/// Every file `linked` reads that is no longer as the project read it.
fn findings_of(linked: &Linked, how: ModelFilesLook) -> Vec<OnDiskFinding> {
    linked
        .reads
        .iter()
        .filter_map(|read| {
            let now = digest_now(&read.path, how);
            let on_disk = match now {
                None => OnDisk::Unreadable,
                Some(now) if now != read.digest => OnDisk::Changed,
                Some(_) => return None,
            };
            Some(OnDiskFinding {
                path: read.path.clone(),
                on_disk,
                now,
            })
        })
        .collect()
}

/// The digest of what `path` holds now; none where it cannot be read.
fn digest_now(path: &Path, how: ModelFilesLook) -> Option<ContentDigest> {
    let stamp = file_stamp(path)?;
    if how == ModelFilesLook::WhatMoved
        && let Some((read, digest)) = read_files().get(path)
        && *read == stamp
    {
        return Some(*digest);
    }
    let digest = digest_of(&read_file(path)?);
    let settled = stamp.modified_unix_ns.is_some_and(|modified| {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .is_ok_and(|now| now.as_nanos() > modified + CLOCK_STEP.as_nanos())
    });
    if settled {
        read_files().insert(path.to_path_buf(), (stamp, digest));
    } else {
        read_files().remove(path);
    }
    Some(digest)
}

fn read_files() -> MutexGuard<'static, BTreeMap<PathBuf, (FileStamp, ContentDigest)>> {
    READ.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Do the work `held` holds, unless it is done.
#[cfg(not(target_arch = "wasm32"))]
fn run_once(held: &Mutex<Option<impl FnOnce()>>) {
    let work = held.lock().unwrap_or_else(PoisonError::into_inner).take();
    if let Some(work) = work {
        work();
    }
}

/// The pins of each subcircuit `linked` lists now, by the key a library keeps
/// it under. Nothing for a file that cannot be read as a model file now,
/// which the run says itself.
fn pins_listed_now(linked: &Linked) -> BTreeMap<String, Vec<String>> {
    let Some(path) = linked.root.as_deref() else {
        return BTreeMap::new();
    };
    // A reader that stops on what the file holds leaves the look standing.
    std::panic::catch_unwind(|| ModelLibraryManager::library_read_again(None, &linked.name, path))
        .ok()
        .and_then(Result::ok)
        .map(|now| {
            now.subcircuits
                .values()
                .map(|subcircuit| (interface_key(subcircuit), subcircuit.ports.clone()))
                .collect()
        })
        .unwrap_or_default()
}

/// The key a library keeps `subcircuit` under.
fn interface_key(subcircuit: &ModelSubcircuitInterface) -> String {
    rspice_model_library::subcircuit_interface_key(subcircuit.section.as_deref(), &subcircuit.name)
}

/// The bytes at one path, when this platform can read a path at all.
fn read_file(path: &Path) -> Option<Vec<u8>> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        std::fs::read(path).ok()
    }
    #[cfg(target_arch = "wasm32")]
    {
        // A browser session has no file system to read again, so a linked
        // file there is reported as unreadable rather than as unchanged.
        let _ = path;
        None
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;

    /// A look reads a linked file in full once, and again only where its
    /// size or its time has moved; Refresh reads every file. Neither takes a
    /// digest on the thread that asks for it.
    #[test]
    fn a_linked_file_is_read_again_only_where_its_size_or_time_moved() {
        let name = format!("rspice-model-look-{}", crate::product::ProjectId::new());
        let folder = std::env::temp_dir().join(name);
        std::fs::create_dir_all(&folder).expect("the folder is made");
        let path = folder.join("kit.lib");
        let hour = Duration::from_secs(3600);
        let written = |value: &str, ago: Duration| {
            std::fs::write(&path, format!(".model d1 D(IS={value})\n")).expect("it is written");
            let file = std::fs::File::options().write(true).open(&path);
            let at = SystemTime::now() - ago;
            file.and_then(|file| file.set_modified(at))
                .expect("its time is set");
            at
        };
        let first = written("1n", hour);
        let mut model = Model::session_start();
        let manager = &mut model.model_library_manager;
        manager.clear();
        let kit = manager
            .load_library_file(&path, None)
            .expect("the file is linked");

        let digests = || MODEL_FILE_HASHES.with(std::cell::Cell::take);
        let changed = |model: &Model| model.model_files_on_disk.libraries.contains_key(&kit);
        digests();
        model.look_at_model_files();
        assert_eq!((digests(), changed(&model)), (1, false));
        model.look_at_model_files();
        assert_eq!((digests(), changed(&model)), (0, false));

        // Written again at the size and time it had: only Refresh sees it.
        written("2n", hour);
        let file = std::fs::File::options().write(true).open(&path);
        file.and_then(|file| file.set_modified(first))
            .expect("its time is set back");
        model.look_at_model_files();
        assert_eq!((digests(), changed(&model)), (0, false));
        model.start_looking_at_model_files(ModelFilesLook::EveryByte);
        let started = std::time::Instant::now();
        while model.follow_model_files_look() {
            assert!(started.elapsed() < Duration::from_secs(60), "the look ends");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!((digests(), changed(&model)), (0, true));

        // As it was, at another time: it is read again.
        written("1n", 2 * hour);
        model.look_at_model_files();
        assert_eq!((digests(), changed(&model)), (1, false));
        std::fs::remove_dir_all(&folder).ok();
    }
}
