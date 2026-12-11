//! What each of the project's linked model files holds on disk: whether it,
//! and every file it includes, can still be read, and whether each still
//! holds what it held when the project read it. The one status a model file
//! has is read from this.
//!
//! # Looking happens on events, never on a frame
//!
//! Deciding this reads and hashes every byte a linked file reads, which for
//! a foundry's process library is megabytes. So it happens when something
//! could have changed it: a page that lists the files opening, a file being
//! added or read again, a run being checked, a reader asking. The result is
//! kept beside the project revision *and* the catalogue it describes, so it
//! cannot outlive either. [`MODEL_FILE_HASHES`] counts every hash this module
//! performs, and the Models workspace's scale test asserts a painted frame
//! performs none: the cost is invisible in the result, which is exactly how a
//! hash on every frame would survive review.
//!
//! # What can be looked at
//!
//! A linked file is read from its path, so its bytes on disk are what a run
//! reads. A file kept in the project travels with it: its kept bytes are what
//! a run reads, and nothing on disk can change them.

use std::collections::BTreeMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};

use crate::state::model_library::{ModelLibrary, ModelSourceAuthority};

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
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ModelFilesOnDisk {
    looked: Option<OnDiskScope>,
    /// Findings by library name. A library with none is absent from the map,
    /// so an empty map is the healthy state and says nothing.
    libraries: BTreeMap<String, Vec<OnDiskFinding>>,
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

impl Model {
    /// Whether the last look at the model files on disk still describes the
    /// project and catalogue in front of us.
    pub fn model_files_need_looking_at(&self) -> bool {
        self.model_files_on_disk.looked != Some(on_disk_scope(self))
    }

    /// Read every linked model file again and record what is no longer as
    /// the project read it.
    pub fn look_at_model_files(&mut self) {
        let libraries = self
            .model_library_manager
            .libraries_sorted()
            .into_iter()
            .filter_map(|library| {
                let findings = library_findings(library);
                (!findings.is_empty()).then(|| (library.name.clone(), findings))
            })
            .collect();
        self.model_files_on_disk = ModelFilesOnDisk {
            looked: Some(on_disk_scope(self)),
            libraries,
        };
    }

    /// Look at the model files on disk when the last look no longer
    /// describes the project and catalogue in front of us.
    pub fn keep_model_files_looked_at(&mut self) {
        if self.model_files_need_looking_at() {
            self.look_at_model_files();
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
        // Cheap by construction: it hashes digests, paths and byte
        // *lengths*, and reads no file byte, so asking it every frame costs
        // nothing the paint-path hash gate would notice.
        catalog_key: model.model_library_manager.design_inspection_catalog_key(),
    }
}

/// Every file a linked library reads that is no longer as the project read
/// it. A file kept in the project has nothing on disk to look at.
fn library_findings(library: &ModelLibrary) -> Vec<OnDiskFinding> {
    if !matches!(library.source_authority, ModelSourceAuthority::External) {
        return Vec::new();
    }
    library
        .source_closure
        .iter()
        .filter_map(|read| {
            let on_disk = match read_file(&read.path) {
                None => OnDisk::Unreadable,
                Some(bytes) if digest_of(&bytes) != read.digest => OnDisk::Changed,
                Some(_) => return None,
            };
            Some(OnDiskFinding {
                path: read.path.clone(),
                on_disk,
            })
        })
        .collect()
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
