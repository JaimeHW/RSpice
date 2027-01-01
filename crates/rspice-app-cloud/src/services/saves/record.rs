//! What this computer knows of its projects that are in the cloud.
//!
//! A project file says which project of the cloud it is, and nothing else of
//! the cloud. The rest is true on one computer only and is kept there, in a
//! small file for each project file: which version the file is, what that
//! version holds, and what a Save does. The browser keeps it in its storage.
//!
//! Without a record nothing is lost: the files are compared with those of the
//! newest version instead.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use rspice_cloud_client::contract::{
    ProjectFile, ProjectFilePart, ProjectFileRole, ProjectVersionFiles,
};
use rspice_cloud_live::Uuid;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use crate::product::ContentDigest;

/// What a Save does with a project that is in the cloud.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EachSave {
    #[default]
    WithResults,
    WithoutResults,
    StaysHere,
}

impl EachSave {
    /// Whether a Save goes to the cloud.
    pub fn sends(self) -> bool {
        self != Self::StaysHere
    }
}

/// What becomes of the files that a project reads from other folders.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OtherFiles {
    /// A Save copies them into the project.
    Copy,
    /// They stay on this computer.
    Leave,
}

/// What this computer knows of one project file that is in the cloud.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Record {
    /// The project's id in the cloud.
    pub project: Uuid,
    /// Whose it is.
    pub account: Uuid,
    /// The project file. In the browser, the id under which its storage keeps
    /// the project.
    pub file: PathBuf,
    /// The project's name in the cloud.
    pub name: String,
    pub each_save: EachSave,
    /// `None` until the person was asked. That happens once the project reads
    /// a file from another folder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub other_files: Option<OtherFiles>,
    /// The names of the files in other folders that the last Save went to the
    /// cloud without.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub without: Vec<String>,
    /// The version that was last sent from this file or taken into it. `None`
    /// for a project that is not in the cloud yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<KnownVersion>,
    /// When the person last saved the file, while that Save is not in the
    /// cloud (RFC 3339).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unsent: Option<String>,
    /// The versions that the server was asked to make since `version`, and
    /// whose answer never came. One that is in the cloud is this computer's
    /// own.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unanswered: Vec<Unanswered>,
    /// Files that were read, so that one that did not change since is not
    /// read again.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub read: Vec<ReadFile>,
    /// The files with results that the project names and that were not saved in
    /// the cloud with the version that was taken last. They are on another
    /// computer.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub results_elsewhere: Vec<String>,
}

/// A version of a project in the cloud, as this computer knows it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct KnownVersion {
    /// 0 when it is not known which version the file is.
    pub number: u32,
    /// When it was saved (RFC 3339).
    pub saved_at: String,
    /// All its files with their parts.
    pub files: Vec<ProjectFile>,
    /// What the project file holds apart from its results. RSpice writes the
    /// results by itself, and that alone is no change to the project. `None`
    /// until the project was open once with this version.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub design: Option<ContentDigest>,
}

/// A version that the server may have made or not.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Unanswered {
    /// The parts of its project file. No two versions have the same ones.
    pub project_file: Vec<ProjectFilePart>,
    /// The same as in [`KnownVersion`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub design: Option<ContentDigest>,
}

/// A file on this computer as it was when it was read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadFile {
    pub path: PathBuf,
    pub size: u64,
    /// When the file changed last, in nanoseconds since 1970.
    pub modified: u64,
    pub parts: Vec<ProjectFilePart>,
}

impl Record {
    /// What is known at first of `file` as the project `project` of `account`.
    pub fn new(project: Uuid, account: Uuid, file: PathBuf, name: String) -> Self {
        Self {
            project,
            account,
            file,
            name,
            each_save: EachSave::default(),
            other_files: None,
            without: Vec::new(),
            version: None,
            unsent: None,
            unanswered: Vec::new(),
            read: Vec::new(),
            results_elsewhere: Vec::new(),
        }
    }

    /// The same for a file that says it is in the cloud, when nothing else is
    /// known of it on this computer.
    pub fn of_unknown_version(project: Uuid, account: Uuid, file: PathBuf, name: String) -> Self {
        Self {
            version: Some(KnownVersion {
                number: 0,
                saved_at: String::new(),
                files: Vec::new(),
                design: None,
            }),
            ..Self::new(project, account, file, name)
        }
    }
}

/// The files of a version of the cloud, as a request names them. Its preview
/// says nothing of the project and is not among them.
pub fn files_of(version: &ProjectVersionFiles) -> Vec<ProjectFile> {
    (version.files.iter())
        .filter(|file| file.role != ProjectFileRole::Preview)
        .map(|file| ProjectFile {
            role: file.role,
            name: file.name.clone(),
            parts: (file.parts.iter())
                .map(|part| ProjectFilePart {
                    sha256: part.sha256.clone(),
                    size_bytes: part.size_bytes,
                })
                .collect(),
        })
        .collect()
}

/// Whether two versions consist of the same files.
pub fn same_files(one: &[ProjectFile], other: &[ProjectFile]) -> bool {
    one.len() == other.len() && (one.iter()).all(|file| (other.iter()).any(|other| file == other))
}

/// The parts of the project file among `files`.
pub fn project_file(files: &[ProjectFile]) -> &[ProjectFilePart] {
    (files.iter())
        .find(|file| file.role == ProjectFileRole::Project)
        .map_or(&[], |file| &file.parts)
}

/// Where a file of the project in `project_file` belongs. The server and
/// [`ProjectFileRole::allows_name`] have made sure that `name` stays in the
/// folder.
#[cfg(not(target_arch = "wasm32"))]
pub fn path_of(project_file: &Path, role: ProjectFileRole, name: &str) -> PathBuf {
    match role {
        ProjectFileRole::Project => project_file.to_path_buf(),
        // A preview stays in the cloud and has no place here.
        ProjectFileRole::Results | ProjectFileRole::Preview => {
            rspice_formats::project_results::segment_folder(project_file).join(name)
        }
        ProjectFileRole::Linked => {
            let folder = project_file.parent().unwrap_or(Path::new("."));
            name.split('/')
                .fold(folder.to_path_buf(), |path, name| path.join(name))
        }
    }
}

/// The records of this computer. Clones share them.
#[derive(Debug, Clone)]
pub struct Records {
    #[cfg(not(target_arch = "wasm32"))]
    folder: Option<PathBuf>,
    changes: Arc<AtomicU64>,
    /// Held while a record is changed. A Save that is sent does that beside
    /// the window.
    changing: Arc<Mutex<()>>,
}

impl Default for Records {
    /// The records in the user's own folder. A test has a folder of its own.
    fn default() -> Self {
        #[cfg(not(target_arch = "wasm32"))]
        {
            #[cfg(any(test, feature = "test-support"))]
            let folder =
                Some(std::env::temp_dir().join(format!("rspice-saves-{}", Uuid::new_v4())));
            #[cfg(not(any(test, feature = "test-support")))]
            let folder = dirs::config_dir().map(|folder| folder.join("rspice").join("cloud-saves"));
            Self {
                folder,
                changes: Arc::default(),
                changing: Arc::default(),
            }
        }
        #[cfg(target_arch = "wasm32")]
        Self {
            changes: Arc::default(),
            changing: Arc::default(),
        }
    }
}

impl Records {
    /// The records in `folder`.
    #[cfg(all(any(test, feature = "test-support"), not(target_arch = "wasm32")))]
    pub fn in_folder(folder: PathBuf) -> Self {
        Self {
            folder: Some(folder),
            changes: Arc::default(),
            changing: Arc::default(),
        }
    }

    /// Goes up whenever a record is written or removed here, so that whoever
    /// holds one knows when to read it again.
    pub fn changes(&self) -> u64 {
        self.changes.load(Ordering::Relaxed)
    }

    /// What is known of `file` as the project `project` of `account`. A file
    /// that was moved or renamed is found by its project, once its old place
    /// is empty.
    pub fn read(&self, file: &Path, project: Uuid, account: Uuid) -> Option<Record> {
        let is_it = |record: &Record| record.project == project && record.account == account;
        if let Some(record) = self.read_key(&key(file)).filter(is_it) {
            return Some(record);
        }
        let mut moved =
            (self.all().into_iter()).find(|record| is_it(record) && !is_there(&record.file))?;
        let before = std::mem::replace(&mut moved.file, file.to_path_buf());
        moved.read.clear();
        if self.write(&moved).is_ok() {
            self.remove(&before);
        }
        Some(moved)
    }

    /// The file of the project `project` of `account` on this computer.
    pub fn file_of(&self, project: Uuid, account: Uuid) -> Option<PathBuf> {
        (self.of_account(account).into_iter())
            .find(|record| record.project == project)
            .map(|record| record.file)
    }

    /// The projects of `account` whose file is on this computer.
    pub fn of_account(&self, account: Uuid) -> Vec<Record> {
        let mut records = self.all();
        records.retain(|record| record.account == account && is_there(&record.file));
        records
    }

    /// The files with results that a project here names and only another
    /// computer has.
    pub fn results_elsewhere(&self) -> HashSet<String> {
        (self.all().into_iter())
            .flat_map(|record| record.results_elsewhere)
            .collect()
    }

    /// Change what is known of `file` as the project `project` of `account`,
    /// also when it was moved meanwhile. Nothing happens once it is forgotten.
    pub fn change(
        &self,
        file: &Path,
        project: Uuid,
        account: Uuid,
        change: impl FnOnce(&mut Record),
    ) {
        let _held = self.hold();
        let is_it = |record: &Record| record.project == project && record.account == account;
        let known = (self.read_key(&key(file)).filter(is_it))
            .or_else(|| self.of_account(account).into_iter().find(is_it));
        if let Some(mut record) = known {
            change(&mut record);
            let _ = self.put(&record);
        }
    }

    /// Keep `record` in place of what was known of its file. Never half of it.
    pub fn write(&self, record: &Record) -> Result<(), String> {
        let _held = self.hold();
        self.put(record)
    }

    fn hold(&self) -> MutexGuard<'_, ()> {
        self.changing.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn put(&self, record: &Record) -> Result<(), String> {
        let text = serde_json::to_string(record).map_err(|error| error.to_string())?;
        let written = self.write_key(&key(&record.file), &text);
        if let Err(error) = &written {
            log::warn!("what is in the cloud of a project was not kept: {error}");
        }
        self.changes.fetch_add(1, Ordering::Relaxed);
        written
    }

    /// Forget what is known of `file`.
    pub fn remove(&self, file: &Path) {
        self.remove_key(&key(file));
        self.changes.fetch_add(1, Ordering::Relaxed);
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Records {
    fn place(&self, key: &str) -> Result<PathBuf, String> {
        let folder = (self.folder.as_ref()).ok_or("this computer has no folder for settings")?;
        Ok(folder.join(format!("{key}.json")))
    }

    fn read_key(&self, key: &str) -> Option<Record> {
        parsed(&std::fs::read_to_string(self.place(key).ok()?).ok()?)
    }

    fn write_key(&self, key: &str, text: &str) -> Result<(), String> {
        crate::io::durable_file::atomic_write_bytes(&self.place(key)?, text.as_bytes())
            .map_err(|error| error.to_string())
    }

    fn remove_key(&self, key: &str) {
        if let Ok(path) = self.place(key)
            && let Err(error) = std::fs::remove_file(path)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            log::warn!("what was in the cloud of a project was not forgotten: {error}");
        }
    }

    fn all(&self) -> Vec<Record> {
        let Some(entries) = (self.folder.as_ref()).and_then(|folder| folder.read_dir().ok()) else {
            return Vec::new();
        };
        entries
            .filter_map(|entry| Some(entry.ok()?.path()))
            .filter(|path| path.extension().is_some_and(|kind| kind == "json"))
            .filter_map(|path| parsed(&std::fs::read_to_string(path).ok()?))
            .collect()
    }
}

/// What the names of the records in the browser's storage begin with.
#[cfg(target_arch = "wasm32")]
const PREFIX: &str = "rspice-cloud-saves/";

#[cfg(target_arch = "wasm32")]
impl Records {
    fn storage() -> Result<web_sys::Storage, String> {
        (web_sys::window().and_then(|window| window.local_storage().ok().flatten()))
            .ok_or_else(|| "this browser keeps nothing for RSpice".to_owned())
    }

    fn read_key(&self, key: &str) -> Option<Record> {
        let text = Self::storage().ok()?.get_item(&format!("{PREFIX}{key}"));
        parsed(&text.ok()??)
    }

    fn write_key(&self, key: &str, text: &str) -> Result<(), String> {
        Self::storage()?
            .set_item(&format!("{PREFIX}{key}"), text)
            .map_err(|_| "the browser's storage is full".to_owned())
    }

    fn remove_key(&self, key: &str) {
        if let Ok(storage) = Self::storage() {
            let _ = storage.remove_item(&format!("{PREFIX}{key}"));
        }
    }

    fn all(&self) -> Vec<Record> {
        let Ok(storage) = Self::storage() else {
            return Vec::new();
        };
        (0..storage.length().unwrap_or(0))
            .filter_map(|index| storage.key(index).ok()?)
            .filter(|key| key.starts_with(PREFIX))
            .filter_map(|key| parsed(&storage.get_item(&key).ok()??))
            .collect()
    }
}

/// A record that cannot be read counts as none.
fn parsed(text: &str) -> Option<Record> {
    serde_json::from_str(text)
        .inspect_err(|error| log::warn!("a record of a project in the cloud is damaged: {error}"))
        .ok()
}

/// What the record of `file` is called.
fn key(file: &Path) -> String {
    let name = file.to_string_lossy();
    // Windows takes the same name in any case for the same file.
    let name = if cfg!(windows) {
        name.to_lowercase()
    } else {
        name.into_owned()
    };
    hexadecimal(&Sha256::digest(name.as_bytes()))[..32].to_owned()
}

/// Whether the project file is still at its place. The browser says that only
/// when it opens one.
fn is_there(file: &Path) -> bool {
    cfg!(target_arch = "wasm32") || file.is_file()
}

/// A digest as the server writes it.
pub fn hexadecimal(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes
        .iter()
        .fold(String::with_capacity(2 * bytes.len()), |mut text, byte| {
            let _ = write!(text, "{byte:02x}");
            text
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(file: &Path, project: u128) -> Record {
        Record {
            each_save: EachSave::WithoutResults,
            version: Some(KnownVersion {
                number: 3,
                saved_at: "2026-12-30T14:02:00Z".to_owned(),
                files: vec![ProjectFile {
                    role: ProjectFileRole::Project,
                    name: "buck.rspiceproj".to_owned(),
                    parts: vec![ProjectFilePart {
                        sha256: "a".repeat(64),
                        size_bytes: 5,
                    }],
                }],
                design: None,
            }),
            ..Record::new(
                Uuid::from_u128(project),
                Uuid::from_u128(7),
                file.to_path_buf(),
                "Buck converter".to_owned(),
            )
        }
    }

    /// The record follows its file to another place, and never to a copy of
    /// it: a copy that took it would count as the version of the first.
    #[test]
    fn a_record_follows_a_moved_file_and_no_copy() {
        let folder = std::env::temp_dir().join(format!("rspice-records-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&folder).unwrap();
        let records = Records::in_folder(folder.join("records"));
        let (first, second) = (folder.join("a.rspiceproj"), folder.join("b.rspiceproj"));
        std::fs::write(&first, "x").unwrap();
        let (project, account) = (Uuid::from_u128(1), Uuid::from_u128(7));
        let known = record(&first, 1);
        records.write(&known).unwrap();
        assert_eq!(records.read(&first, project, account), Some(known.clone()));
        assert_eq!(records.file_of(project, account), Some(first.clone()));
        // Another project, and the same one for somebody else.
        assert_eq!(records.read(&first, Uuid::from_u128(2), account), None);
        assert_eq!(records.read(&first, project, Uuid::from_u128(8)), None);

        std::fs::copy(&first, &second).unwrap();
        assert_eq!(records.read(&second, project, account), None);
        std::fs::remove_file(&first).unwrap();
        assert_eq!(records.file_of(project, account), None);
        let moved = records.read(&second, project, account).unwrap();
        assert_eq!((&moved.file, &moved.version), (&second, &known.version));
        assert_eq!(records.file_of(project, account), Some(second.clone()));

        records.remove(&second);
        assert_eq!(records.read(&second, project, account), None);
        let _ = std::fs::remove_dir_all(&folder);
    }
}
