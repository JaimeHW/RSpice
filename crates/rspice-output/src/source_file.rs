//! Writing the reader's own source files: decks, the files they include and
//! Verilog-A.
//!
//! A save leaves the file the one it is. It writes where a symbolic link
//! leads, and the file keeps its permissions and, on Windows, its access
//! list. The new text is staged beside the file and takes its place whole,
//! so a save that stops part way leaves the file as it was. Only where the
//! folder takes no new file, or lets none take the place of another, is the
//! text written into the file itself.
//!
//! Each staged file is named for this process and this save, and locked while
//! it is in use, as editors stage under names of their own: two saves never
//! meet on one name, and a writer that is gone, whose files hold no lock,
//! never blocks a later save. What it left is removed when the file is
//! opened or saved again, but a backup that may be the only copy of the
//! file is kept and named.

use std::fs::File;
use std::io::{self, Read as _, Seek as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Write `contents` to the file at `path`, made with its folder when there is
/// none. A file marked read-only is not written.
pub fn write(path: &Path, contents: &[u8]) -> io::Result<()> {
    if let Some(folder) = path.parent() {
        std::fs::create_dir_all(folder)?;
    }
    let target = write_target(path);
    if std::fs::metadata(&target).is_ok_and(|metadata| metadata.permissions().readonly()) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "the file is read-only",
        ));
    }
    NewText::stage(&target, contents)
        .map_err(StageError::into_io)?
        .publish()
}

/// The file a save of `path` writes: where a symbolic link at `path` leads,
/// so the link stays a link, as editors save through one; else `path`. A
/// link whose file is gone leads where the file is written again.
#[must_use]
pub fn write_target(path: &Path) -> PathBuf {
    if !std::fs::symlink_metadata(path).is_ok_and(|metadata| metadata.file_type().is_symlink()) {
        return path.to_owned();
    }
    std::fs::canonicalize(path).unwrap_or_else(|_| match std::fs::read_link(path) {
        Ok(target) => path
            .parent()
            .map_or_else(|| target.clone(), |folder| folder.join(&target)),
        Err(_) => path.to_owned(),
    })
}

/// Why a file's new text could not be put beside it.
#[derive(Debug)]
pub enum StageError {
    /// The file for it, at the path given, could not be made.
    NotCreated(PathBuf, io::Error),
    /// It could not be written.
    NotWritten(io::Error),
}

impl StageError {
    fn into_io(self) -> io::Error {
        match self {
            Self::NotCreated(_, error) | Self::NotWritten(error) => error,
        }
    }
}

/// The new text of a file, written whole beside it and ready to take its
/// place; let go of, it leaves nothing.
#[derive(Debug)]
pub struct NewText<'a> {
    target: &'a Path,
    contents: &'a [u8],
    /// The staged file, locked until it is in place or removed. None where
    /// the folder takes no new file.
    staged: Option<(PathBuf, File)>,
}

impl<'a> NewText<'a> {
    /// Stage `contents` for the file `target`, as [`write_target`] names it.
    /// What a writer that is gone left beside the file is cleared away.
    pub fn stage(target: &'a Path, contents: &'a [u8]) -> Result<Self, StageError> {
        clear_leftovers(target);
        let staged = match create(target, Purpose::Saving) {
            Ok(staged) => Some(staged),
            Err((_, error))
                if error.kind() == io::ErrorKind::PermissionDenied && target.is_file() =>
            {
                None
            }
            Err((path, error)) => return Err(StageError::NotCreated(path, error)),
        };
        let mut new = Self {
            target,
            contents,
            staged,
        };
        if let Some((_, file)) = &mut new.staged {
            file.write_all(contents)
                .and_then(|()| file.sync_all())
                .map_err(StageError::NotWritten)?;
        }
        Ok(new)
    }

    /// Give the new text the place of what the file holds.
    pub fn publish(mut self) -> io::Result<()> {
        let Some((staged, file)) = self.staged.take() else {
            return write_in_place(self.target, self.contents);
        };
        // Windows hands a file's access list on only to one nobody has open.
        #[cfg(windows)]
        drop(file);
        let replaced = replace(&staged, self.target);
        #[cfg(not(windows))]
        drop(file);
        let refused = |error: &io::Error| {
            error.kind() == io::ErrorKind::PermissionDenied && self.target.is_file()
        };
        let written = match replaced {
            Ok(()) => return Ok(()),
            Err(error) if refused(&error) => write_in_place(self.target, self.contents),
            Err(error) => Err(error),
        };
        let _ = std::fs::remove_file(staged);
        written
    }
}

/// Write `contents` over what the file `target` holds.
fn write_in_place(target: &Path, contents: &[u8]) -> io::Result<()> {
    let mut file = std::fs::OpenOptions::new().write(true).open(target)?;
    file.write_all(contents)?;
    file.set_len(contents.len() as u64)?;
    file.sync_all()
}

impl Drop for NewText<'_> {
    fn drop(&mut self) {
        if let Some((path, file)) = self.staged.take() {
            drop(file);
            let _ = std::fs::remove_file(path);
        }
    }
}

/// Give the staged file `staged`, which stands beside `target`, the place of
/// that file, or of no file. A file replaced keeps what is its own: the staged
/// file was made with its permissions, and Windows hands on the rest, the
/// access list first, once nobody has the staged file open.
pub fn replace(staged: &Path, target: &Path) -> io::Result<()> {
    #[cfg(windows)]
    if target.exists() {
        match replace_file(staged, target) {
            Ok(()) => return Ok(()),
            // A folder of a kind that cannot hand them on, such as some
            // network shares, still takes the file. So does one where the
            // call stopped after the old file was gone.
            Err(error) => log::debug!(
                "'{}' is replaced without its access list: {error}",
                target.display()
            ),
        }
    }
    std::fs::rename(staged, target)
}

#[cfg(windows)]
fn replace_file(staged: &Path, target: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt as _;
    use windows_sys::Win32::Storage::FileSystem::ReplaceFileW;

    // A canonical path is verbatim, which lifts the limit on its length.
    let wide = |path: &Path| -> io::Result<Vec<u16>> {
        let (Some(folder), Some(name)) = (path.parent(), path.file_name()) else {
            return Err(io::ErrorKind::InvalidInput.into());
        };
        let folder = if folder.as_os_str().is_empty() {
            Path::new(".")
        } else {
            folder
        };
        Ok(std::fs::canonicalize(folder)?
            .join(name)
            .as_os_str()
            .encode_wide()
            .chain([0])
            .collect())
    };
    let (target, staged) = (wide(target)?, wide(staged)?);
    // SAFETY: Both paths end in NUL and outlive the call; no backup is asked
    // for, and the two reserved arguments are null as they must be.
    let replaced = unsafe {
        ReplaceFileW(
            target.as_ptr(),
            staged.as_ptr(),
            std::ptr::null(),
            0,
            std::ptr::null(),
            std::ptr::null(),
        )
    };
    if replaced == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

/// What a staged file is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Purpose {
    /// The new text, renamed over the file once it is written whole.
    Saving,
    /// The file as it was before Save As replaced it, until the save ends.
    BeforeSaveAs,
}

impl Purpose {
    const ALL: [Self; 2] = [Self::Saving, Self::BeforeSaveAs];

    const fn suffix(self) -> &'static str {
        match self {
            Self::Saving => "saving",
            Self::BeforeSaveAs => "before-save-as",
        }
    }
}

/// The files this process has staged, counted: what names each its own.
static STAGED: AtomicU64 = AtomicU64::new(0);

/// A new file beside `path` for `purpose`, `.{name}.{process}-{count}.{purpose}`,
/// open to write and read and locked until it is dropped, with the
/// permissions of the file at `path`: its path and the file. When it cannot
/// be made, its path and why.
pub fn create(path: &Path, purpose: Purpose) -> Result<(PathBuf, File), (PathBuf, io::Error)> {
    let staged = path.with_file_name(format!(
        ".{}.{}-{}.{}",
        path.file_name().map_or_else(
            || path.display().to_string(),
            |name| name.to_string_lossy().into_owned()
        ),
        std::process::id(),
        STAGED.fetch_add(1, Ordering::Relaxed),
        purpose.suffix()
    ));
    // Never truncate or remove another writer's file.
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(&staged)
        .map_err(|error| (staged.clone(), error))?;
    // Before anything is written to it, nobody who could not read the file
    // can read this one.
    #[cfg(unix)]
    let ready = file.lock().and_then(|()| match std::fs::metadata(path) {
        Ok(metadata) => file.set_permissions(metadata.permissions()),
        Err(_) => Ok(()),
    });
    #[cfg(not(unix))]
    let ready = file.lock();
    if let Err(error) = ready {
        drop(file);
        let _ = std::fs::remove_file(&staged);
        return Err((staged, error));
    }
    Ok((staged, file))
}

/// The SHA-256 of what `file` holds, read through it: a file this process
/// holds locked cannot be read through another handle where locks are
/// enforced.
pub fn digest(file: &mut File) -> io::Result<[u8; 32]> {
    use sha2::Digest as _;
    file.rewind()?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    Ok(sha2::Sha256::digest(bytes).into())
}

/// What a file beside another whose name, after the other's name and a
/// dot, is `rest` was staged for, and by which process when its name says:
/// `{process}-{count}.{purpose}` as [`create`] names it, or `{purpose}`
/// alone.
fn leftover(rest: &str) -> Option<(Purpose, Option<u32>)> {
    Purpose::ALL.into_iter().find_map(|purpose| {
        let stamp = rest.strip_suffix(purpose.suffix())?;
        if stamp.is_empty() {
            return Some((purpose, None));
        }
        let (process, count) = stamp.strip_suffix('.')?.split_once('-')?;
        (digits(count) && digits(process))
            .then(|| process.parse().ok())
            .flatten()
            .map(|process| (purpose, Some(process)))
    })
}

fn digits(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit())
}

/// [`clear_leftovers`] beside `path`: on a thread of its own when the frame
/// must not wait, so it never takes a place a read or a save waits for;
/// else at once.
pub fn clear_leftovers_away(path: PathBuf, away: bool) {
    static LEFTOVERS: std::sync::OnceLock<std::sync::mpsc::Sender<PathBuf>> =
        std::sync::OnceLock::new();
    if !away {
        clear_leftovers(&path);
        return;
    }
    let send = LEFTOVERS.get_or_init(|| {
        let (send, receive) = std::sync::mpsc::channel::<PathBuf>();
        // Should the thread not start, the channel is closed and each path
        // is cleared at once below.
        let _ = std::thread::Builder::new()
            .name("deck-leftovers".to_owned())
            .spawn(move || {
                for path in receive {
                    clear_leftovers(&path);
                }
            });
        send
    });
    if let Err(std::sync::mpsc::SendError(path)) = send.send(path) {
        clear_leftovers(&path);
    }
}

/// Remove what writers that are gone left beside `path`: each staged file
/// of its own whose lock can be taken, as a writer still at work holds its
/// own. This process's own are never taken: they are in use, or about to be
/// locked. A backup Save As left is removed only while the file holds the
/// backup's bytes; otherwise it may be the only copy, and it is kept and
/// named once ([`kept_backups`]).
pub fn clear_leftovers(path: &Path) {
    let (Some(folder), Some(name)) = (path.parent(), path.file_name().and_then(|n| n.to_str()))
    else {
        return;
    };
    let Ok(entries) = std::fs::read_dir(folder) else {
        return;
    };
    let prefix = format!(".{name}.");
    for entry in entries.flatten() {
        let Some((purpose, process)) = entry
            .file_name()
            .to_str()
            .and_then(|other| other.strip_prefix(&prefix))
            .and_then(leftover)
        else {
            continue;
        };
        if process == Some(std::process::id()) {
            continue;
        }
        let leftover = entry.path();
        let Ok(mut file) = File::open(&leftover) else {
            continue;
        };
        if file.try_lock().is_err() {
            continue;
        }
        let remove = match purpose {
            Purpose::Saving => true,
            Purpose::BeforeSaveAs => {
                use sha2::Digest as _;
                let backup = digest(&mut file).ok();
                backup.is_some()
                    && std::fs::read(path)
                        .ok()
                        .map(|bytes| <[u8; 32]>::from(sha2::Sha256::digest(bytes)))
                        == backup
            }
        };
        drop(file);
        if remove {
            let _ = std::fs::remove_file(&leftover);
        } else {
            keep(path, leftover);
        }
    }
}

/// Backups of interrupted saves found and kept: those not named yet, each
/// with the file it backs up, and every one named, not named again.
type Kept = (Vec<(PathBuf, PathBuf)>, std::collections::BTreeSet<PathBuf>);
static KEPT: std::sync::Mutex<Kept> =
    std::sync::Mutex::new((Vec::new(), std::collections::BTreeSet::new()));

fn keep(file: &Path, backup: PathBuf) {
    let mut kept = KEPT
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if kept.1.insert(backup.clone()) {
        kept.0.push((file.to_owned(), backup));
    }
}

/// The backups kept beside any of `files` and not named yet, each named
/// once.
pub fn kept_backups(files: &[&Path]) -> Vec<PathBuf> {
    let mut kept = KEPT
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let (named, waiting) = std::mem::take(&mut kept.0)
        .into_iter()
        .partition::<Vec<_>, _>(|(file, _)| files.contains(&file.as_path()));
    kept.0 = waiting;
    named.into_iter().map(|(_, backup)| backup).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A folder of its own for one test, gone when it ends.
    struct Folder(PathBuf);

    impl Folder {
        fn new(label: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "rspice-source-file-{label}-{}-{}",
                std::process::id(),
                STAGED.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir_all(&path).expect("the folder");
            Self(path)
        }

        fn file(&self, name: &str, text: &str) -> PathBuf {
            let path = self.0.join(name);
            std::fs::write(&path, text).expect("the file");
            path
        }

        fn names(&self) -> Vec<String> {
            let mut names = std::fs::read_dir(&self.0)
                .expect("the folder")
                .map(|entry| {
                    let name = entry.expect("an entry").file_name();
                    name.to_string_lossy().into_owned()
                })
                .collect::<Vec<_>>();
            names.sort();
            names
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn text(path: &Path) -> String {
        std::fs::read_to_string(path).expect("the file")
    }

    #[cfg(windows)]
    fn icacls(path: &Path, arguments: &[&str]) -> String {
        let output = std::process::Command::new("icacls")
            .arg(path)
            .args(arguments)
            .output()
            .expect("icacls runs");
        assert!(output.status.success(), "{output:?}");
        String::from_utf8_lossy(&output.stdout).into_owned()
    }

    /// A file with an access list of its own, or a mode, has it after a
    /// save as before it.
    #[test]
    fn a_file_written_again_keeps_who_may_read_and_write_it() {
        let folder = Folder::new("access");
        let path = folder.file("amp.cir", "old");
        #[cfg(windows)]
        let access = {
            // Everyone, by the name every language of Windows knows.
            icacls(&path, &["/grant", "*S-1-1-0:(R)"]);
            icacls(&path, &[])
        };
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o620)).expect("mode");
        }
        write(&path, b"new text").expect("the file is written");
        assert_eq!(text(&path), "new text");
        #[cfg(windows)]
        assert_eq!(icacls(&path, &[]), access);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&path)
                .expect("the file")
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o620);
        }
        assert_eq!(folder.names(), ["amp.cir"]);
    }

    /// Where the folder takes no new file, a file there that may be written
    /// is written as it stands, a shorter text leaving nothing of the longer.
    #[test]
    fn a_file_in_a_folder_that_takes_no_new_file_is_written_in_place() {
        let folder = Folder::new("closed");
        let path = folder.file("amp.cir", "the longer old text");
        #[cfg(windows)]
        icacls(&folder.0, &["/deny", "*S-1-1-0:(WD)"]);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&folder.0, std::fs::Permissions::from_mode(0o555))
                .expect("mode");
        }
        let written = write(&path, b"new");
        let refused = write(&folder.0.join("other.cir"), b"new");
        #[cfg(windows)]
        icacls(&folder.0, &["/remove:d", "*S-1-1-0"]);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&folder.0, std::fs::Permissions::from_mode(0o755))
                .expect("mode");
        }
        written.expect("the file is written");
        assert_eq!(text(&path), "new");
        // The administrator of a Unix machine may write anywhere.
        if refused.is_err() {
            assert_eq!(folder.names(), ["amp.cir"]);
        }
    }

    /// A save through a symbolic link writes the file it leads to, and the
    /// link stays a link.
    #[test]
    fn a_save_through_a_link_writes_the_file_it_leads_to() {
        let folder = Folder::new("link");
        let shared = folder.file("shared.va", "old");
        let link = folder.0.join("amp.va");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&shared, &link).expect("the link");
        #[cfg(windows)]
        if let Err(error) = std::os::windows::fs::symlink_file(&shared, &link) {
            eprintln!("skipped: this account may not make a symbolic link: {error}");
            return;
        }
        write(&link, b"new").expect("the file is written");
        assert_eq!(text(&shared), "new");
        assert!(
            std::fs::symlink_metadata(&link)
                .expect("the link")
                .file_type()
                .is_symlink()
        );
    }
}
