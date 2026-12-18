//! The files a save writes beside a deck file before it renames them over
//! it: the new text, staged, and for Save As a backup of the file it
//! replaces. Each is named for this process and this save, and locked while
//! it is in use, as editors stage under names of their own: two saves never
//! meet on one name, and a writer that is gone, whose files hold no lock,
//! never blocks a later save. What it left is removed when the file is
//! opened or saved again, but a backup that may be the only copy of the
//! file is kept and named.

use std::fs::File;
use std::io::{self, Read as _, Seek as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// What a staged file is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Purpose {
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
/// open to write and read and locked until it is dropped: its path and the
/// file. When it cannot be made, its path and why.
pub(super) fn create(
    path: &Path,
    purpose: Purpose,
) -> Result<(PathBuf, File), (PathBuf, io::Error)> {
    let staged = path.with_file_name(format!(
        ".{}.{}-{}.{}",
        super::file_name(path),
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
    if let Err(error) = file.lock() {
        drop(file);
        let _ = std::fs::remove_file(&staged);
        return Err((staged, error));
    }
    Ok((staged, file))
}

/// The SHA-256 of what `file` holds, read through it: a file this process
/// holds locked cannot be read through another handle where locks are
/// enforced.
pub(super) fn digest(file: &mut File) -> io::Result<[u8; 32]> {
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
pub(super) fn clear_leftovers_away(path: PathBuf, away: bool) {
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
pub(super) fn clear_leftovers(path: &Path) {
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
pub(super) fn kept_backups(files: &[&Path]) -> Vec<PathBuf> {
    let mut kept = KEPT
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let (named, waiting) = std::mem::take(&mut kept.0)
        .into_iter()
        .partition::<Vec<_>, _>(|(file, _)| files.contains(&file.as_path()));
    kept.0 = waiting;
    named.into_iter().map(|(_, backup)| backup).collect()
}
