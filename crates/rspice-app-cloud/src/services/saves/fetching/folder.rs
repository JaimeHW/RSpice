//! The folder that a version arrives in on the desktop: beside the place
//! where its files belong, and hidden, so that nobody takes it for the
//! project.

use std::fs::{File, OpenOptions};
use std::io::{ErrorKind, Read as _, Seek as _, SeekFrom, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

use rspice_cloud_client::contract::{
    ProjectFilePart, ProjectFileRole, ProjectVersionFiles, StoredProjectFile,
};
use rspice_cloud_live::Uuid;
use sha2::{Digest as _, Sha256};

use super::{Order, Part, Place, Plan, Trouble, content, names, size};
use crate::services::saves::record::{hexadecimal, path_of};

/// What the name of every such folder begins with.
const PREFIX: &str = ".rspice-cloud-";
/// The file in it that says that a running RSpice needs it.
const IN_USE: &str = "in-use";
/// The files that were replaced, until the new version is open.
const REPLACED: &str = "replaced";
/// How much is copied before something else gets its turn.
const BLOCK: usize = 1 << 20;

/// The hidden folder. It goes away with this.
pub(crate) struct Stage {
    folder: PathBuf,
    in_use: Option<File>,
    order: Order,
    /// Whether the project gets a folder of its own, because it has linked
    /// files.
    pub(super) own_folder: bool,
}

impl Stage {
    pub(super) fn is_for(&self, order: &Order) -> bool {
        self.order == *order
    }

    /// Find out what has to come, make room for it, and copy what is on this
    /// computer already. `before` is what arrived for another folder.
    pub(super) async fn plan(
        order: &Order,
        version: ProjectVersionFiles,
        before: Option<&Plan>,
    ) -> Result<Plan, Trouble> {
        let files = &version.files;
        if !files.iter().all(|file| file.role.allows_name(&file.name)) {
            return Err(Trouble::Cloud(crate::services::server::Failure::Server));
        }
        let beside = order.place.folder().to_path_buf();
        std::fs::create_dir_all(&beside).map_err(|error| trouble(&beside, &error))?;
        remove_left_over(&beside);

        let (brought, own_folder) = match &order.place {
            Place::Over(project) => {
                let mut brought = Vec::with_capacity(files.len());
                for (file, place) in files.iter().zip(places(project, files)) {
                    // The project file changes whenever a run ends.
                    let changes = file.role == ProjectFileRole::Project;
                    brought.push(changes || !is_there(file, &place).await);
                }
                (brought, false)
            }
            // The linked files of an earlier version can be the ones that are
            // there. Then the project can stand beside them.
            Place::New { folder, .. } => {
                let mut own_folder = false;
                let somewhere = folder.join("project.rspiceproj");
                for (file, place) in files.iter().zip(places(&somewhere, files)) {
                    own_folder |=
                        file.role == ProjectFileRole::Linked && !is_there(file, &place).await;
                }
                let brought =
                    |file: &StoredProjectFile| own_folder || file.role != ProjectFileRole::Linked;
                (files.iter().map(brought).collect(), own_folder)
            }
        };
        let needs: u64 = (files.iter().zip(&brought))
            .filter(|(_, brought)| **brought)
            .map(|(file, _)| size(file))
            .sum();
        if let Some(free) =
            rspice_results_store::available_bytes(&beside).filter(|free| *free < needs)
        {
            return Err(Trouble::Full { needs, free });
        }

        let stage = Self::make(order.clone(), &beside, own_folder)
            .map_err(|error| trouble(&beside, &error))?;
        for (index, file) in files
            .iter()
            .enumerate()
            .filter(|(index, _)| brought[*index])
        {
            File::create(stage.file(index))
                .and_then(|made| made.set_len(size(file)))
                .map_err(|error| trouble(&beside, &error))?;
        }
        let plan = Plan::new(version, brought, stage);
        plan.copy(before, order.here.as_deref()).await?;
        Ok(plan)
    }

    fn make(order: Order, beside: &Path, own_folder: bool) -> std::io::Result<Self> {
        let folder = beside.join(format!("{PREFIX}{}", Uuid::new_v4().simple()));
        std::fs::create_dir(&folder)?;
        hide(&folder);
        let mut stage = Self {
            folder,
            in_use: None,
            order,
            own_folder,
        };
        let in_use = File::create(stage.folder.join(IN_USE))?;
        in_use.lock()?;
        stage.in_use = Some(in_use);
        Ok(stage)
    }

    /// The file of the version with this index, as long as it is here.
    pub(super) fn file(&self, index: usize) -> PathBuf {
        self.folder.join(index.to_string())
    }

    /// Where a file goes that this version replaces.
    pub(super) fn replaced(&self, index: usize) -> std::io::Result<PathBuf> {
        let folder = self.folder.join(REPLACED);
        std::fs::create_dir_all(&folder)?;
        Ok(folder.join(index.to_string()))
    }

    /// Nothing that was replaced is needed any more.
    pub(super) fn forget_replaced(&self) {
        let _ = std::fs::remove_dir_all(self.folder.join(REPLACED));
    }

    /// A place to write the bytes that belong to all `places`.
    pub(super) fn writer(&self, places: &[(usize, u64)]) -> Result<Writer, Trouble> {
        let files = (places.iter())
            .map(|&(index, at)| {
                let mut file = OpenOptions::new().write(true).open(self.file(index))?;
                file.seek(SeekFrom::Start(at))?;
                Ok(file)
            })
            .collect::<std::io::Result<Vec<File>>>()
            .map_err(|error| trouble(&self.folder, &error))?;
        Ok(Writer {
            files: std::cell::RefCell::new(files),
            folder: self.folder.clone(),
        })
    }

    /// Have the files safe on the disk.
    pub(super) async fn finish(&self, plan: &Plan) -> Result<(), Trouble> {
        for index in (0..plan.brought.len()).filter(|index| plan.brought[*index]) {
            OpenOptions::new()
                .write(true)
                .open(self.file(index))
                .and_then(|file| file.sync_all())
                .map_err(|error| trouble(&self.folder, &error))?;
            tokio::task::yield_now().await;
        }
        if let Place::New {
            name, copy: true, ..
        } = &self.order.place
        {
            let file = self.file(plan.project_file()?);
            let text = std::fs::read_to_string(&file).map_err(|error| content::unread(&error))?;
            std::fs::write(&file, content::as_a_copy(&text, name)?)
                .map_err(|error| trouble(&self.folder, &error))?;
        }
        Ok(())
    }
}

impl Drop for Stage {
    fn drop(&mut self) {
        // Files that were replaced and not put back are nowhere else.
        if self.folder.join(REPLACED).exists() {
            log::error!(
                "files that were replaced are still in {}",
                self.folder.display()
            );
            return;
        }
        self.in_use = None;
        if let Err(error) = std::fs::remove_dir_all(&self.folder)
            && error.kind() != ErrorKind::NotFound
        {
            log::warn!("{} was not removed: {error}", self.folder.display());
        }
    }
}

/// Some files that get the same bytes, each at a place of its own.
pub(super) struct Writer {
    files: std::cell::RefCell<Vec<File>>,
    folder: PathBuf,
}

impl Writer {
    /// Write what comes next, `at` bytes after the start.
    pub(super) async fn write(&self, _at: u64, bytes: Vec<u8>) -> Result<(), Trouble> {
        for file in self.files.borrow_mut().iter_mut() {
            (file.write_all(&bytes)).map_err(|error| trouble(&self.folder, &error))?;
        }
        Ok(())
    }

    pub(super) async fn close(self) -> Result<(), Trouble> {
        Ok(())
    }
}

impl Plan {
    /// Copy the parts that are on this computer already: in `before`, or in
    /// the files of the project file `here`.
    async fn copy(&self, before: Option<&Self>, here: Option<&Path>) -> Result<(), Trouble> {
        let local = here.map(|here| places(here, &self.version.files));
        for part in &self.parts {
            if let Some(before) = before
                && let Some(same) = (before.parts.iter())
                    .find(|same| same.sha256 == part.sha256 && same.here.load(Ordering::Relaxed))
            {
                let (index, at) = same.places[0];
                if self.copy_part(part, &before.stage.file(index), at).await? {
                    let copied = same.copied.load(Ordering::Relaxed);
                    part.copied.store(copied, Ordering::Relaxed);
                    continue;
                }
            }
            for &(index, at) in &part.places {
                if let Some(local) = &local
                    && self.copy_part(part, &local[index], at).await?
                {
                    part.copied.store(true, Ordering::Relaxed);
                    break;
                }
            }
        }
        Ok(())
    }

    /// Copy `part` from `at` in the file `from`. False when it is something
    /// else there.
    async fn copy_part(&self, part: &Part, from: &Path, at: u64) -> Result<bool, Trouble> {
        let Ok(mut from) = File::open(from) else {
            return Ok(false);
        };
        let is_long_enough = from
            .metadata()
            .is_ok_and(|metadata| metadata.is_file() && metadata.len() >= at + part.size);
        if !is_long_enough || from.seek(SeekFrom::Start(at)).is_err() {
            return Ok(false);
        }
        let writer = self.stage.writer(&part.places)?;
        let mut digest = Sha256::new();
        let mut left = part.size;
        while left > 0 {
            let mut block = vec![0; BLOCK.min(usize::try_from(left).unwrap_or(BLOCK))];
            if from.read_exact(&mut block).is_err() {
                return Ok(false);
            }
            digest.update(&block);
            left -= block.len() as u64;
            writer.write(0, block).await?;
            tokio::task::yield_now().await;
        }
        let is_it = hexadecimal(&digest.finalize()) == part.sha256;
        part.here.store(is_it, Ordering::Relaxed);
        Ok(is_it)
    }
}

/// Where the files of a version belong beside the project file `project`.
pub(super) fn places(project: &Path, files: &[StoredProjectFile]) -> Vec<PathBuf> {
    let is_linked = |file: &&StoredProjectFile| file.role == ProjectFileRole::Linked;
    let linked = files
        .iter()
        .filter(is_linked)
        .map(|file| file.name.as_str());
    let mut linked = names::linked(linked).into_iter();
    (files.iter())
        .map(|file| match file.role {
            ProjectFileRole::Linked => {
                let name = linked.next().unwrap_or_else(|| file.name.clone());
                path_of(project, file.role, &name)
            }
            role => path_of(project, role, &file.name),
        })
        .collect()
}

/// Whether `place` has the file already. Results are named after what they
/// hold and never change, so their name and size say it.
async fn is_there(file: &StoredProjectFile, place: &Path) -> bool {
    let same_size = std::fs::metadata(place)
        .is_ok_and(|metadata| metadata.is_file() && metadata.len() == size(file));
    same_size && (file.role == ProjectFileRole::Results || holds(place, file).await)
}

/// Whether the file at `place` consists of the parts of `file`.
async fn holds(place: &Path, file: &StoredProjectFile) -> bool {
    let Ok(mut there) = File::open(place) else {
        return false;
    };
    for part in &file.parts {
        if !is_next(&mut there, &part.sha256, part.size_bytes) {
            return false;
        }
        tokio::task::yield_now().await;
    }
    true
}

/// Whether the file at `path` consists of `parts` and nothing else.
pub(super) fn has_parts(path: &Path, parts: &[ProjectFilePart]) -> bool {
    let length: u64 = parts.iter().map(|part| part.size_bytes).sum();
    std::fs::metadata(path).is_ok_and(|metadata| metadata.len() == length)
        && File::open(path).is_ok_and(|mut file| {
            (parts.iter()).all(|part| is_next(&mut file, &part.sha256, part.size_bytes))
        })
}

/// Whether the next `size` bytes of `file` have the digest `sha256`.
fn is_next(file: &mut File, sha256: &str, size: u64) -> bool {
    let mut digest = Sha256::new();
    let read = std::io::copy(&mut file.take(size), &mut digest);
    read.is_ok_and(|read| read == size) && hexadecimal(&digest.finalize()) == sha256
}

/// What a failed write in `folder` means to the person.
pub(super) fn trouble(folder: &Path, error: &std::io::Error) -> Trouble {
    if matches!(
        error.kind(),
        ErrorKind::StorageFull | ErrorKind::QuotaExceeded
    ) {
        return Trouble::Full {
            needs: 0,
            free: rspice_results_store::available_bytes(folder).unwrap_or(0),
        };
    }
    Trouble::Unwritable(format!(
        "RSpice cannot write in {}: {error}",
        folder.display()
    ))
}

/// Remove what an RSpice left in `beside` that ended in the middle of a
/// download. A folder with replaced files stays: they are nowhere else.
fn remove_left_over(beside: &Path) {
    let Ok(entries) = beside.read_dir() else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        if !name.to_string_lossy().starts_with(PREFIX) {
            continue;
        }
        let folder = entry.path();
        let is_left = File::open(folder.join(IN_USE)).is_ok_and(|file| file.try_lock().is_ok());
        if is_left && !folder.join(REPLACED).exists() {
            let _ = std::fs::remove_dir_all(&folder);
        }
    }
}

/// Have the file manager not show `folder`. Elsewhere the dot at the start of
/// its name does that.
fn hide(folder: &Path) {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt as _;
        use windows_sys::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_HIDDEN, SetFileAttributesW};
        let path: Vec<u16> = folder.as_os_str().encode_wide().chain([0]).collect();
        // SAFETY: `path` ends with a zero and outlives the call.
        let hidden = unsafe { SetFileAttributesW(path.as_ptr(), FILE_ATTRIBUTE_HIDDEN) };
        if hidden == 0 {
            log::debug!("{} is not hidden", folder.display());
        }
    }
    #[cfg(not(windows))]
    let _ = folder;
}
