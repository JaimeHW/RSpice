//! Which window wrote an autosave, and whether it still runs.
//!
//! An autosave names its writer, and the writer holds a lock beside it for as
//! long as it keeps it. The operating system lets the lock go with the
//! window, however the window ends, so an autosave whose writer holds no lock
//! was left by a crash: it can be offered back, and a save removes it. One
//! whose writer holds its lock is another window's work, and is left alone.

use std::path::{Path, PathBuf};

use uuid::Uuid;

use crate::io::durable_file::open_lease::{
    OpenLease, OpenLeaseAttempt, OpenLeaseHolder, acquire_open_lease, open_lease_holder,
};

/// This window as the writer of its autosaves in one recovery folder.
#[derive(Debug)]
pub struct AutosaveWriter {
    id: Uuid,
    folder: PathBuf,
    /// Held until the window lets its autosaves go. None where the folder
    /// takes no lock: its autosaves then read as left behind.
    lease: Option<OpenLease>,
}

impl Drop for AutosaveWriter {
    fn drop(&mut self) {
        self.lease = None;
        remove_if_empty(&self.folder);
    }
}

impl AutosaveWriter {
    pub(super) fn begin(folder: &Path, now_unix_ms: u64) -> Self {
        let id = Uuid::new_v4();
        let holder = OpenLeaseHolder::this_process(now_unix_ms);
        let lease = match acquire_open_lease(&named(folder, id), &holder) {
            Ok(OpenLeaseAttempt::Held(lease)) => Some(lease),
            Ok(OpenLeaseAttempt::HeldElsewhere(_)) => None,
            Err(error) => {
                log::warn!(
                    "the autosaves in {} have no lock: {error}",
                    folder.display()
                );
                None
            }
        };
        Self {
            id,
            folder: folder.to_path_buf(),
            lease,
        }
    }

    pub const fn id(&self) -> Uuid {
        self.id
    }

    pub(super) fn writes_in(&self, folder: &Path) -> bool {
        self.folder == folder
    }
}

/// Whether the window that wrote autosaves in `folder` as `writer` runs.
pub(super) fn is_running(folder: &Path, writer: Uuid) -> bool {
    open_lease_holder(&named(folder, writer)).is_ok_and(|holder| holder.is_some())
}

/// Remove the lock file `writer` left in `folder` when it crashed: taking a
/// lock nobody holds and letting it go removes its file.
pub(super) fn forget(folder: &Path, writer: Uuid) {
    let _ = acquire_open_lease(&named(folder, writer), &OpenLeaseHolder::this_process(0));
    remove_if_empty(folder);
}

/// A recovery folder with nothing left in it goes; one that holds anything
/// refuses to.
pub(super) fn remove_if_empty(folder: &Path) {
    let _ = std::fs::remove_dir(folder);
}

fn named(folder: &Path, writer: Uuid) -> PathBuf {
    folder.join(writer.to_string())
}
