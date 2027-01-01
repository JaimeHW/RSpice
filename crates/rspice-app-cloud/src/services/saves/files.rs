//! What of a project goes to the cloud: its file as it is stored here, the
//! results kept beside it, and the files it reads that lie in its folder. What
//! it reads from anywhere else stays on this computer and is named. The
//! project file goes without what it holds of such a file.

#[cfg(not(target_arch = "wasm32"))]
use std::collections::BTreeMap;
#[cfg(not(target_arch = "wasm32"))]
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;

#[cfg(not(target_arch = "wasm32"))]
use rspice_app_state::simulation::files_copied::copy_files;
use rspice_app_state::simulation::files_named::CopiedFiles;
#[cfg(not(target_arch = "wasm32"))]
use rspice_app_state::simulation::files_read::{Beside, OwnFolders, files_beside, path_in_folder};
use rspice_cloud_client::contract::{
    MAX_ARTIFACT_BYTES, PREVIEW_NAME, ProjectFile, ProjectFilePart, ProjectFileRole,
};
use sha2::{Digest as _, Sha256};

use super::record::{ReadFile, hexadecimal};
#[cfg(target_arch = "wasm32")]
use crate::workbench::lifecycle::project_lifecycle::PersistenceBinding;

/// How much of a file is read at once.
const BLOCK: usize = if cfg!(target_arch = "wasm32") {
    8 << 20
} else {
    1 << 20
};

/// A project file on this computer or in the browser's storage.
#[derive(Debug, Clone)]
pub struct Source {
    /// The file. In the browser, the id under which its storage keeps the
    /// project.
    pub file: PathBuf,
    /// The folders that Preferences adds on this computer.
    #[cfg(not(target_arch = "wasm32"))]
    pub folders: OwnFolders,
    /// How the browser reads the file.
    #[cfg(target_arch = "wasm32")]
    pub binding: PersistenceBinding,
}

/// A project as it is stored on this computer.
#[derive(Debug, Clone, Default)]
pub struct Contents {
    /// The project file first.
    pub files: Vec<Found>,
    /// What it reads from other folders. Nothing of it is sent.
    pub elsewhere: Vec<Elsewhere>,
}

/// A file in another folder, or a library in a folder of its own there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Elsewhere {
    pub name: String,
    /// About how much larger the project is with a copy of it.
    pub size: u64,
}

/// A file of the project.
#[derive(Debug, Clone)]
pub struct Found {
    pub role: ProjectFileRole,
    /// Its name in the cloud.
    pub name: String,
    pub size: u64,
    place: Place,
}

/// Where the bytes of a file are.
#[derive(Debug, Clone)]
enum Place {
    /// They were read when the project was looked at. A Save that replaces the
    /// file does not change what is sent.
    Memory(Arc<Vec<u8>>),
    /// The file, and when it changed last.
    #[cfg(not(target_arch = "wasm32"))]
    Disk(PathBuf, u64),
    /// The browser's store of results.
    #[cfg(target_arch = "wasm32")]
    Results([u8; 32]),
    /// The cloud, and nothing of it is on this computer.
    #[cfg(target_arch = "wasm32")]
    Cloud(Vec<ProjectFilePart>),
}

/// Why a file of the project is not sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Trouble {
    /// It changed or disappeared since the project was looked at: its name.
    Changed(String),
    /// Anything else, as a sentence.
    Unreadable(String),
}

impl Contents {
    /// How large the whole is, with the results and without them.
    pub fn sizes(&self) -> (u64, u64) {
        let of = |results: bool| {
            (self.files.iter())
                .filter(|file| results || file.role != ProjectFileRole::Results)
                .map(|file| file.size)
                .sum()
        };
        (of(true), of(false))
    }

    /// How much has to be sent when the cloud has the files of `version`, with
    /// the results and without them. It can be less, because no large file is
    /// read for it.
    #[cfg_attr(target_arch = "wasm32", allow(unused_variables))]
    pub fn new_since(&self, version: &[ProjectFile], known: &[ReadFile]) -> (u64, u64) {
        let is_new = |file: &&Found| {
            let same = (version.iter())
                .find(|other| other.role == file.role && other.name == file.name)
                .filter(|other| {
                    other.parts.iter().map(|part| part.size_bytes).sum::<u64>() == file.size
                });
            match (same, &file.place) {
                (None, _) => true,
                (Some(same), Place::Memory(bytes)) => same.parts != parts_of(bytes),
                // The name of a kept result says what it holds.
                #[cfg(not(target_arch = "wasm32"))]
                (Some(same), Place::Disk(path, modified)) => {
                    file.role != ProjectFileRole::Results
                        && read_before(known, path, file.size, *modified) != Some(&same.parts)
                }
                #[cfg(target_arch = "wasm32")]
                (Some(_), Place::Results(_) | Place::Cloud(_)) => false,
            }
        };
        let of = |results: bool| {
            (self.files.iter())
                .filter(|file| results || file.role != ProjectFileRole::Results)
                .filter(is_new)
                .map(|file| file.size)
                .sum()
        };
        (of(true), of(false))
    }

    /// Read what is not known yet, and say what each file consists of.
    #[cfg_attr(target_arch = "wasm32", allow(unused_variables))]
    pub async fn read(self, known: &[ReadFile]) -> Result<Ready, Trouble> {
        let mut files = Vec::with_capacity(self.files.len());
        // What was read stays known as long as it is there: a version without
        // results does not have them read again by the next one with them.
        #[cfg(not(target_arch = "wasm32"))]
        let mut read: Vec<ReadFile> = (known.iter())
            .filter(|known| !(self.files.iter()).any(|file| file.is_at(&known.path)))
            .filter(|known| known.path.is_file())
            .cloned()
            .collect();
        #[cfg(target_arch = "wasm32")]
        let read = Vec::new();
        for file in self.files {
            let parts = file.parts(known).await?;
            #[cfg(not(target_arch = "wasm32"))]
            if let Place::Disk(path, modified) = &file.place {
                read.push(ReadFile {
                    path: path.clone(),
                    size: file.size,
                    modified: *modified,
                    parts: parts.clone(),
                });
            }
            files.push((file, parts));
        }
        Ok(Ready { files, read })
    }

    /// Whether the project file is the one of `version`.
    pub async fn has_project_file(&self, version: &[ProjectFile]) -> Result<bool, Trouble> {
        let parts = super::record::project_file(version);
        match (self.files.iter()).find(|file| file.role == ProjectFileRole::Project) {
            Some(file) => file.holds(parts, &[]).await,
            None => Ok(false),
        }
    }

    /// Whether these are the files of `version`. A version without results is
    /// the same whatever results are here.
    pub async fn is(&self, version: &[ProjectFile], known: &[ReadFile]) -> Result<bool, Trouble> {
        let has_results = (version.iter()).any(|file| file.role == ProjectFileRole::Results);
        Ok(self.has_project_file(version).await?
            && (!has_results || self.has(ProjectFileRole::Results, version, known).await?)
            && self.has(ProjectFileRole::Linked, version, known).await?)
    }

    /// Whether the files of one kind are those of `version`.
    pub async fn has(
        &self,
        role: ProjectFileRole,
        version: &[ProjectFile],
        known: &[ReadFile],
    ) -> Result<bool, Trouble> {
        let theirs: Vec<&ProjectFile> = version.iter().filter(|file| file.role == role).collect();
        let ours: Vec<&Found> = self.files.iter().filter(|file| file.role == role).collect();
        if theirs.len() != ours.len() {
            return Ok(false);
        }
        for file in ours {
            let size = |other: &ProjectFile| -> u64 {
                other.parts.iter().map(|part| part.size_bytes).sum()
            };
            let other =
                (theirs.iter()).find(|other| other.name == file.name && file.size == size(other));
            let Some(other) = other else {
                return Ok(false);
            };
            // The name of a kept result says what it holds.
            if role != ProjectFileRole::Results && !file.holds(&other.parts, known).await? {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

/// A project whose files are all known by what they hold.
#[derive(Debug, Clone, Default)]
pub struct Ready {
    files: Vec<(Found, Vec<ProjectFilePart>)>,
    /// What was read, for the next time.
    pub read: Vec<ReadFile>,
}

impl Ready {
    /// The files as the server is told of them.
    pub fn list(&self) -> Vec<ProjectFile> {
        (self.files.iter())
            .map(|(file, parts)| ProjectFile {
                role: file.role,
                name: file.name.clone(),
                parts: parts.clone(),
            })
            .collect()
    }

    pub fn size(&self) -> u64 {
        self.files.iter().map(|(file, _)| file.size).sum()
    }

    /// The project file as it is sent.
    pub fn project_file(&self) -> Option<&[u8]> {
        self.files.iter().find_map(|(file, _)| match &file.place {
            Place::Memory(bytes) if file.role == ProjectFileRole::Project => Some(&bytes[..]),
            _ => None,
        })
    }

    pub fn has(&self, role: ProjectFileRole, name: &str) -> bool {
        (self.files.iter()).any(|(file, _)| file.role == role && file.name == name)
    }

    /// The bytes of a file as it is sent, when it is one part.
    #[cfg(not(target_arch = "wasm32"))]
    pub async fn small_file(&self, role: ProjectFileRole, name: &str) -> Option<Arc<Vec<u8>>> {
        let is_it = |file: &Found| file.role == role && file.name == name;
        let (file, parts) = self.files.iter().find(|(file, _)| is_it(file))?;
        match parts.as_slice() {
            [part] => file.part(0, part).await.ok(),
            _ => None,
        }
    }

    /// Send `bytes` too, as the preview of the version.
    pub fn add_preview(&mut self, bytes: Vec<u8>) {
        let parts = parts_of(&bytes);
        let file = Found {
            role: ProjectFileRole::Preview,
            name: PREVIEW_NAME.to_owned(),
            size: bytes.len() as u64,
            place: Place::Memory(Arc::new(bytes)),
        };
        self.files.push((file, parts));
    }

    /// How large the part `sha256` is.
    pub fn size_of(&self, sha256: &str) -> Option<u64> {
        (self.files.iter())
            .flat_map(|(_, parts)| parts)
            .find(|part| part.sha256 == sha256)
            .map(|part| part.size_bytes)
    }

    /// The bytes of the part `sha256`, read from where they are and checked.
    pub async fn bytes(&self, sha256: &str) -> Result<Arc<Vec<u8>>, Trouble> {
        let mut trouble = Trouble::Unreadable(
            "The server asked for a file that is not part of this project.".to_owned(),
        );
        for (file, parts) in &self.files {
            let mut start = 0;
            for part in parts {
                if part.sha256 == sha256 {
                    match file.part(start, part).await {
                        Ok(bytes) => return Ok(bytes),
                        // Another file can hold the same.
                        Err(why) => trouble = why,
                    }
                }
                start += part.size_bytes;
            }
        }
        Err(trouble)
    }
}

impl Found {
    /// What the file consists of, without reading it when it did not change
    /// since.
    #[cfg_attr(target_arch = "wasm32", allow(unused_variables))]
    async fn parts(&self, known: &[ReadFile]) -> Result<Vec<ProjectFilePart>, Trouble> {
        match &self.place {
            Place::Memory(bytes) => Ok(parts_of(bytes)),
            #[cfg(not(target_arch = "wasm32"))]
            Place::Disk(path, modified) => match read_before(known, path, self.size, *modified) {
                Some(parts) => Ok(parts.clone()),
                None => parts_on_disk(path, self).await,
            },
            #[cfg(target_arch = "wasm32")]
            Place::Results(digest) => parts_of_results(*digest, self).await,
            #[cfg(target_arch = "wasm32")]
            Place::Cloud(parts) => Ok(parts.clone()),
        }
    }

    /// Whether the file is the one that was cut into `parts`. Whoever saved
    /// it may have cut it in other places than this computer does.
    async fn holds(&self, parts: &[ProjectFilePart], known: &[ReadFile]) -> Result<bool, Trouble> {
        let sizes = |parts: &[ProjectFilePart]| -> Vec<u64> {
            parts.iter().map(|part| part.size_bytes).collect()
        };
        if sizes(parts).iter().sum::<u64>() != self.size {
            return Ok(false);
        }
        let ours = self.parts(known).await?;
        if sizes(&ours) == sizes(parts) {
            return Ok(ours == parts);
        }
        let mut start = 0;
        for part in parts {
            match self.part(start, part).await {
                Ok(_) => start += part.size_bytes,
                Err(Trouble::Changed(_)) => return Ok(false),
                Err(why) => return Err(why),
            }
        }
        Ok(true)
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn is_at(&self, path: &Path) -> bool {
        matches!(&self.place, Place::Disk(place, _) if place == path)
    }

    async fn part(&self, start: u64, part: &ProjectFilePart) -> Result<Arc<Vec<u8>>, Trouble> {
        let size = part.size_bytes as usize;
        let bytes = match &self.place {
            Place::Memory(whole) => {
                if whole.len() == size {
                    return Ok(Arc::clone(whole));
                }
                let start = start as usize;
                return Ok(Arc::new(whole[start..start + size].to_vec()));
            }
            #[cfg(not(target_arch = "wasm32"))]
            Place::Disk(path, _) => {
                use std::io::{Read as _, Seek as _, SeekFrom};
                let read = || {
                    let mut file = std::fs::File::open(path)?;
                    file.seek(SeekFrom::Start(start))?;
                    let mut bytes = Vec::with_capacity(size);
                    file.take(part.size_bytes).read_to_end(&mut bytes)?;
                    Ok(bytes)
                };
                read().map_err(|error: std::io::Error| self.trouble(&error))?
            }
            #[cfg(target_arch = "wasm32")]
            Place::Results(digest) => results(*digest, start, part.size_bytes, self).await?,
            #[cfg(target_arch = "wasm32")]
            Place::Cloud(_) => return Err(Trouble::Changed(self.name.clone())),
        };
        if hexadecimal(&Sha256::digest(&bytes)) != part.sha256 {
            return Err(Trouble::Changed(self.name.clone()));
        }
        Ok(Arc::new(bytes))
    }

    /// What `error` means for the sending of this file.
    #[cfg(not(target_arch = "wasm32"))]
    fn trouble(&self, error: &std::io::Error) -> Trouble {
        if error.kind() == std::io::ErrorKind::NotFound {
            return Trouble::Changed(self.name.clone());
        }
        Trouble::Unreadable(format!("“{}” could not be read: {error}.", self.name))
    }
}

/// The parts of a file that is `bytes`.
fn parts_of(bytes: &[u8]) -> Vec<ProjectFilePart> {
    (bytes.chunks(MAX_ARTIFACT_BYTES as usize))
        .map(|part| ProjectFilePart {
            sha256: hexadecimal(&Sha256::digest(part)),
            size_bytes: part.len() as u64,
        })
        .collect()
}

/// Puts a file together from its blocks and says of which parts it consists.
#[derive(Default)]
struct Parts {
    done: Vec<ProjectFilePart>,
    hash: Sha256,
    size: u64,
}

impl Parts {
    fn add(&mut self, mut block: &[u8]) {
        while !block.is_empty() {
            let room = (MAX_ARTIFACT_BYTES - self.size) as usize;
            let (now, later) = block.split_at(block.len().min(room));
            self.hash.update(now);
            self.size += now.len() as u64;
            if self.size == MAX_ARTIFACT_BYTES {
                self.close();
            }
            block = later;
        }
    }

    fn close(&mut self) {
        if self.size > 0 {
            self.done.push(ProjectFilePart {
                sha256: hexadecimal(&std::mem::take(&mut self.hash).finalize()),
                size_bytes: std::mem::take(&mut self.size),
            });
        }
    }

    fn all(mut self) -> Vec<ProjectFilePart> {
        self.close();
        self.done
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn read_before<'a>(
    known: &'a [ReadFile],
    path: &Path,
    size: u64,
    modified: u64,
) -> Option<&'a Vec<ProjectFilePart>> {
    (known.iter())
        .find(|file| file.path == path && file.size == size && file.modified == modified)
        .map(|file| &file.parts)
}

#[cfg(not(target_arch = "wasm32"))]
async fn parts_on_disk(path: &Path, file: &Found) -> Result<Vec<ProjectFilePart>, Trouble> {
    use std::io::Read as _;
    let mut reader = std::fs::File::open(path).map_err(|error| file.trouble(&error))?;
    let mut block = vec![0; BLOCK];
    let mut parts = Parts::default();
    loop {
        match reader.read(&mut block) {
            Ok(0) => break,
            Ok(read) => parts.add(&block[..read]),
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error) => return Err(file.trouble(&error)),
        }
        // A sending that was given up ends here.
        tokio::task::yield_now().await;
    }
    let parts = parts.all();
    match parts.iter().map(|part| part.size_bytes).sum::<u64>() == file.size {
        true => Ok(parts),
        false => Err(Trouble::Changed(file.name.clone())),
    }
}

impl Source {
    /// When the project file was written last (RFC 3339), where that is known.
    pub fn written_at(&self) -> Option<String> {
        #[cfg(target_arch = "wasm32")]
        return None;
        #[cfg(not(target_arch = "wasm32"))]
        {
            let time = self.file.metadata().ok()?.modified().ok()?;
            rfc3339(time.duration_since(std::time::UNIX_EPOCH).ok()?)
        }
    }
}

/// A time since 1970 as the server writes it.
pub fn rfc3339(since_1970: std::time::Duration) -> Option<String> {
    (time::OffsetDateTime::UNIX_EPOCH + since_1970)
        .format(&time::format_description::well_known::Rfc3339)
        .ok()
}

#[cfg(not(target_arch = "wasm32"))]
impl Source {
    /// What the project is made of.
    pub async fn look(
        &self,
        _version: &[ProjectFile],
        with_results: bool,
    ) -> Result<Contents, String> {
        look(&self.file, &self.folders, with_results)
    }

    /// Copy what the project reads from other folders into its own. `None`
    /// when there is nothing like that.
    pub fn copy_from_elsewhere(&self) -> Result<Option<CopiedFiles>, String> {
        let (_, project) = read_project(&self.file, &self.folders)?;
        let may_be_named = |name: &str| ProjectFileRole::Linked.allows_name(name);
        copy_files(&project, &self.file, &self.folders, &may_be_named)
    }
}

/// The bytes of a project file, and the project without its results.
#[cfg(not(target_arch = "wasm32"))]
fn read_project(
    file: &Path,
    folders: &OwnFolders,
) -> Result<(Vec<u8>, rspice_project::ProjectFile), String> {
    let bytes = std::fs::read(file).map_err(|error| cannot_read(&error))?;
    let project =
        rspice_project::persistence::read_without_results(&bytes, file, &folders.variables)
            .map_err(|error| cannot_read(&error))?;
    Ok((bytes, project))
}

#[cfg(not(target_arch = "wasm32"))]
fn cannot_read(error: &dyn std::fmt::Display) -> String {
    format!("The project file could not be read: {error}.")
}

#[cfg(not(target_arch = "wasm32"))]
fn look(project_file: &Path, folders: &OwnFolders, with_results: bool) -> Result<Contents, String> {
    let name = named(project_file.file_name().and_then(|name| name.to_str()))?;
    let (bytes, project) = read_project(project_file, folders)?;
    let folder = project_file.parent().unwrap_or(Path::new("."));
    let itself = project_file.canonicalize().ok();
    let mut linked = BTreeMap::new();
    let mut elsewhere = BTreeMap::new();
    let Beside { files: read, held } = files_beside(&project, project_file, folders);
    for path in read {
        if path.canonicalize().ok() == itself {
            continue;
        }
        let name = path_in_folder(folder, &path)
            .filter(|name| path.is_file() && ProjectFileRole::Linked.allows_name(name));
        match name {
            Some(name) => {
                linked.entry(name).or_insert(path);
            }
            None => {
                let name = path.file_name().unwrap_or(path.as_os_str());
                let name = name.to_string_lossy().into_owned();
                let size = size_of(&path);
                let place = path.canonicalize().unwrap_or(path);
                elsewhere.insert((name.clone(), place), Elsewhere { name, size });
            }
        }
    }
    // Nobody was asked about what is in there of other folders.
    let bytes = held.from(bytes).map_err(|error| cannot_read(&error))?;
    let mut files = vec![Found {
        role: ProjectFileRole::Project,
        name,
        size: bytes.len() as u64,
        place: Place::Memory(Arc::new(bytes)),
    }];
    let results = match with_results {
        true => rspice_formats::project_results::kept_segments(project_file)
            .map_err(|error| format!("The results of the project could not be read: {error}."))?,
        false => Vec::new(),
    };
    let results = (results.into_iter()).map(|(name, path)| (ProjectFileRole::Results, name, path));
    let linked = (linked.into_iter()).map(|(name, path)| (ProjectFileRole::Linked, name, path));
    for (role, name, path) in results.chain(linked) {
        // A file that went away since is no part of the project any more.
        let Ok(about) = path.metadata() else {
            continue;
        };
        if about.len() > 0 || role.allows_part_count(0) {
            files.push(Found {
                role,
                name,
                size: about.len(),
                place: Place::Disk(path, modified(&about)),
            });
        }
    }
    Ok(Contents {
        files,
        elsewhere: elsewhere.into_values().collect(),
    })
}

/// The size of a file, or of all that is in a folder.
#[cfg(not(target_arch = "wasm32"))]
fn size_of(path: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(path) else {
        return path.metadata().map_or(0, |about| about.len());
    };
    (entries.flatten())
        .map(|entry| match entry.file_type() {
            Ok(kind) if kind.is_dir() => size_of(&entry.path()),
            _ => entry.metadata().map_or(0, |about| about.len()),
        })
        .sum()
}

/// The name of the project file in the cloud.
fn named(file: Option<&str>) -> Result<String, String> {
    file.filter(|name| ProjectFileRole::Project.allows_name(name))
        .map(str::to_owned)
        .ok_or_else(|| {
            "The cloud cannot keep a file with the name of this project file.".to_owned()
        })
}

/// When a file changed last, in nanoseconds since 1970.
#[cfg(not(target_arch = "wasm32"))]
fn modified(about: &std::fs::Metadata) -> u64 {
    (about.modified().ok())
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |time| u64::try_from(time.as_nanos()).unwrap_or(u64::MAX))
}

#[cfg(target_arch = "wasm32")]
impl Source {
    /// What the project is made of. The files it reads besides its own are not
    /// in the browser, and stay as they are in `version`.
    pub async fn look(
        &self,
        version: &[ProjectFile],
        with_results: bool,
    ) -> Result<Contents, String> {
        use crate::workbench::lifecycle::project_lifecycle::read_saved_project;
        use rspice_app_state::state::run_store::browser::kept_segments;

        let (name, bytes) = read_saved_project(&self.binding).await?;
        let results = match with_results {
            true => kept_segments(&bytes).await?,
            false => Vec::new(),
        };
        let mut files = vec![Found {
            role: ProjectFileRole::Project,
            name: named(Some(&name))?,
            size: bytes.len() as u64,
            place: Place::Memory(Arc::new(bytes)),
        }];
        files.extend(results.into_iter().map(|(name, digest, size)| Found {
            role: ProjectFileRole::Results,
            name,
            size,
            place: Place::Results(digest),
        }));
        let linked = (version.iter()).filter(|file| file.role == ProjectFileRole::Linked);
        files.extend(linked.map(|file| Found {
            role: ProjectFileRole::Linked,
            name: file.name.clone(),
            size: file.parts.iter().map(|part| part.size_bytes).sum(),
            place: Place::Cloud(file.parts.clone()),
        }));
        Ok(Contents {
            files,
            elsewhere: Vec::new(),
        })
    }

    /// The browser has no other folders.
    pub fn copy_from_elsewhere(&self) -> Result<Option<CopiedFiles>, String> {
        Ok(None)
    }
}

/// The parts of a result in the browser's storage.
#[cfg(target_arch = "wasm32")]
async fn parts_of_results(digest: [u8; 32], file: &Found) -> Result<Vec<ProjectFilePart>, Trouble> {
    let mut parts = Parts::default();
    let mut start = 0;
    while start < file.size {
        let block = (BLOCK as u64).min(file.size - start);
        parts.add(&results(digest, start, block, file).await?);
        start += block;
    }
    Ok(parts.all())
}

#[cfg(target_arch = "wasm32")]
async fn results(
    digest: [u8; 32],
    start: u64,
    size: u64,
    file: &Found,
) -> Result<Vec<u8>, Trouble> {
    let read = rspice_app_state::state::run_store::browser::read_kept(digest, start, size).await;
    read.map_err(|why| {
        log::info!("a result was not read from the browser's storage: {why}");
        Trouble::Changed(file.name.clone())
    })
}
