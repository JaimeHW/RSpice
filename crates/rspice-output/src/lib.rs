//! Transactional publication of native artifacts.
//!
//! A writer receives a buffered stream backed by a uniquely created sibling
//! of the destination. The destination is not changed until serialization and
//! the file durability work have completed. Publication then uses a
//! same-directory atomic replace operation appropriate for the host platform.
//!
//! # Durability
//!
//! An artifact is [`Durability::OnDisk`] unless its writer says otherwise:
//! the complete staging file is flushed and synchronized, the replace itself
//! is durable (`MOVEFILE_WRITE_THROUGH` on Windows), and the published
//! directory entry is synchronized where the host exposes that operation
//! (`fsync` of the parent directory on Unix). A result that another run gives
//! again is [`Durability::WithSystem`] and waits for none of that.
//!
//! Either way the destination holds its old bytes or all of the new ones for
//! every program that reads it, whatever becomes of the writer, and a failed
//! replace removes the staging file rather than leaving a successor behind.
//!
//! # One file or a set
//!
//! [`AtomicArtifactFile`] and [`write_atomic`] publish a single file.
//! [`AtomicArtifactSet`] publishes several files as one transaction: every
//! member is staged and completed first, every predecessor is snapshotted,
//! and a commit failure restores every predecessor byte-identically (or
//! removes destinations that did not exist) before the error is returned.
//!
//! # Recovery
//!
//! Staging files left by a process crash contain [`STAGING_MARKER`], the
//! destination file name, and the owning process id. [`recover_stale_artifacts`]
//! removes the ones whose owning process is gone during a controlled recovery
//! pass.
//! Predecessor snapshots taken by an interrupted [`AtomicArtifactSet`] commit
//! carry [`PREDECESSOR_MARKER`] instead and are never removed automatically,
//! because such a snapshot can be the last copy of a published result.
//!
//! # Qualifying the transaction
//!
//! "Old bytes or no bytes" is a claim about failure, so [`fault`] lets a
//! qualification test arm one deterministic I/O or allocation failure at a
//! named publication phase on its own thread. Nothing is armed unless a caller
//! constructs a guard, and the seam is a thread-local read on the path that
//! already calls `fsync`.

// Native project saves require expected-content checks, writer leases and
// retained recovery journals beyond artifact staging. Keep that protocol opt-in.
#[cfg(feature = "durable-file")]
pub mod durable_file;
#[cfg(feature = "durable-file")]
pub mod source_file;

mod early_flush;
pub mod fault;
mod recovery;
mod set;
#[cfg(test)]
mod transaction_properties;

pub use early_flush::EarlyFlush;
pub use recovery::{
    MAX_RECOVERY_ENTRIES, StagingRecovery, process_liveness, recover_stale_artifacts,
};
pub use set::{
    AtomicArtifactSet, AtomicArtifactSetError, RollbackOutcome, SetMembershipError, StagedArtifact,
};

use std::ffi::{OsStr, OsString};
use std::fs::{File, OpenOptions};
use std::io::{self, BufWriter, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use thiserror::Error;

/// Stable marker used to identify an RSpice staging artifact.
pub const STAGING_MARKER: &str = ".rspice-output-";

/// Stable marker used to identify a predecessor snapshot taken by an
/// [`AtomicArtifactSet`] commit so that it can be restored on rollback.
pub const PREDECESSOR_MARKER: &str = ".rspice-predecessor-";

const MAX_STAGING_ATTEMPTS: u64 = 1_024;
static NEXT_STAGING_ID: AtomicU64 = AtomicU64::new(0);

/// When a complete artifact may take its destination's place.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Durability {
    /// Once it is on the disk: a power cut leaves the old artifact or the new one.
    #[default]
    OnDisk,
    /// Once the system has all of it, which puts it on the disk in its own time, commonly within
    /// seconds. A power cut before then can lose the new artifact and the one it replaced, and an
    /// error the system meets only as it writes, on a network share, goes unseen. This is for
    /// what a run would give again: the disk can take longer than the run did.
    WithSystem,
}

/// Operation that failed while flushing or synchronizing staged data.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FlushOperation {
    FlushBuffer,
    SyncFile,
}

impl std::fmt::Display for FlushOperation {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::FlushBuffer => formatter.write_str("buffer flush"),
            Self::SyncFile => formatter.write_str("file synchronization"),
        }
    }
}

/// Operation that failed while publishing a complete staging artifact.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommitOperation {
    PreCommit,
    Replace,
    SyncParent,
}

impl std::fmt::Display for CommitOperation {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::PreCommit => formatter.write_str("pre-commit validation"),
            Self::Replace => formatter.write_str("atomic replace"),
            Self::SyncParent => formatter.write_str("parent synchronization"),
        }
    }
}

/// Destination state when a commit operation reports an error.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DestinationState {
    /// Publication did not occur; an old destination is byte-identical.
    Unchanged,
    /// Replacement occurred, but synchronizing its directory entry failed.
    PublishedDurabilityUncertain,
}

/// Typed failure phases for atomic artifact publication.
#[derive(Debug, Error)]
pub enum AtomicArtifactError<E>
where
    E: std::error::Error + 'static,
{
    #[error("artifact preparation failed: {0}")]
    Prepare(#[source] io::Error),
    #[error("artifact write failed: {0}")]
    Write(#[source] E),
    #[error("artifact {operation} failed: {source}")]
    Flush {
        operation: FlushOperation,
        #[source]
        source: io::Error,
    },
    #[error("artifact {operation} failed: {source}")]
    Commit {
        operation: CommitOperation,
        destination_state: DestinationState,
        #[source]
        source: io::Error,
    },
}

impl AtomicArtifactError<io::Error> {
    /// Collapse a publication failure into one [`io::Error`] that keeps the
    /// failing phase in its message and the underlying error kind.
    #[must_use]
    pub fn into_io_error(self) -> io::Error {
        let kind = match &self {
            Self::Prepare(source) | Self::Write(source) => source.kind(),
            Self::Flush { source, .. } | Self::Commit { source, .. } => source.kind(),
        };
        io::Error::new(kind, self)
    }
}

/// Bytes gathered for one write to an artifact. Each write that lengthens a file is a call into
/// the system, and waits for its turn while the file is being flushed.
const WRITE_BYTES: usize = 256 << 10;

/// Seekable, same-directory staging file for a long-running artifact write.
///
/// All writes target a uniquely created sibling of the destination. Calling
/// [`Self::commit`] flushes the completed file, has it as durable as it is to
/// be, then atomically replaces the destination. Dropping this value without
/// committing closes and removes the staging file, leaving an existing
/// destination byte-identical.
#[derive(Debug)]
pub struct AtomicArtifactFile {
    destination: PathBuf,
    durability: Durability,
    file: Option<File>,
    early_flush: EarlyFlush,
    cleanup: StagingCleanup,
}

/// A completely written and flushed artifact, as durable as it is to be, that
/// has not yet replaced its destination.
///
/// This split phase is what lets [`AtomicArtifactSet`] complete every member
/// of a result before it touches the first destination, and it lets a single
/// publisher re-validate its destination after the bytes are complete but
/// before the namespace changes. Dropping a prepared artifact removes only
/// its staging file and leaves the destination unchanged.
#[derive(Debug)]
pub struct PreparedAtomicArtifact {
    destination: PathBuf,
    durability: Durability,
    cleanup: StagingCleanup,
}

impl AtomicArtifactFile {
    /// Prepare a seekable staging file beside `destination`.
    pub fn prepare(destination: &Path) -> Result<Self, AtomicArtifactError<io::Error>> {
        Self::prepare_impl::<io::Error, _>(destination, Durability::OnDisk, &mut AmbientFaults)
    }

    /// Publish the completed staging file atomically.
    ///
    /// Errors before replacement leave the destination unchanged. A parent
    /// directory synchronization error is reported with
    /// [`DestinationState::PublishedDurabilityUncertain`] because replacement
    /// has already occurred at that point.
    pub fn commit(self) -> Result<(), AtomicArtifactError<io::Error>> {
        self.commit_impl::<io::Error, _, _>(|| Ok(()), &mut AmbientFaults)
    }

    /// Finish all fallible data flushing and synchronization without
    /// publishing the artifact.
    ///
    /// Once this succeeds, [`PreparedAtomicArtifact::commit`] performs only
    /// destination validation, atomic replacement, and parent directory
    /// synchronization.
    pub fn prepare_for_commit(
        self,
    ) -> Result<PreparedAtomicArtifact, AtomicArtifactError<io::Error>> {
        self.prepare_for_commit_impl::<io::Error, _>(&mut AmbientFaults)
    }

    pub(crate) fn prepare_for_commit_impl<E, H>(
        mut self,
        hooks: &mut H,
    ) -> Result<PreparedAtomicArtifact, AtomicArtifactError<E>>
    where
        E: std::error::Error + 'static,
        H: FaultHooks,
    {
        hooks
            .check(FaultPoint::Flush)
            .map_err(|source| AtomicArtifactError::Flush {
                operation: FlushOperation::FlushBuffer,
                source,
            })?;
        self.open_file_mut()
            .and_then(Write::flush)
            .map_err(|source| AtomicArtifactError::Flush {
                operation: FlushOperation::FlushBuffer,
                source,
            })?;
        self.synchronize()
            .map_err(|source| AtomicArtifactError::Flush {
                operation: FlushOperation::SyncFile,
                source,
            })?;
        hooks
            .check(FaultPoint::AfterFlush)
            .map_err(|source| AtomicArtifactError::Flush {
                operation: FlushOperation::SyncFile,
                source,
            })?;
        self.file.take();
        let cleanup = std::mem::replace(&mut self.cleanup, StagingCleanup { path: None });
        Ok(PreparedAtomicArtifact {
            destination: self.destination.clone(),
            durability: self.durability,
            cleanup,
        })
    }

    pub(crate) fn prepare_impl<E, H>(
        destination: &Path,
        durability: Durability,
        hooks: &mut H,
    ) -> Result<Self, AtomicArtifactError<E>>
    where
        E: std::error::Error + 'static,
        H: FaultHooks,
    {
        reject_symlink_destination(destination).map_err(AtomicArtifactError::Prepare)?;
        let (staging_path, file) =
            create_staging_file(destination).map_err(AtomicArtifactError::Prepare)?;
        let artifact = Self {
            destination: destination.to_path_buf(),
            durability,
            file: Some(file),
            early_flush: match durability {
                Durability::OnDisk => EarlyFlush::at(staging_path.clone()),
                Durability::WithSystem => EarlyFlush::never(),
            },
            cleanup: StagingCleanup::new(staging_path),
        };

        hooks
            .check(FaultPoint::AfterPrepare)
            .map_err(AtomicArtifactError::Prepare)?;
        Ok(artifact)
    }

    fn commit_impl<E, R, H>(mut self, ready: R, hooks: &mut H) -> Result<(), AtomicArtifactError<E>>
    where
        E: std::error::Error + 'static,
        R: FnOnce() -> Result<(), E>,
        H: FaultHooks,
    {
        hooks
            .check(FaultPoint::Flush)
            .map_err(|source| AtomicArtifactError::Flush {
                operation: FlushOperation::FlushBuffer,
                source,
            })?;
        self.open_file_mut()
            .and_then(Write::flush)
            .map_err(|source| AtomicArtifactError::Flush {
                operation: FlushOperation::FlushBuffer,
                source,
            })?;
        self.synchronize()
            .map_err(|source| AtomicArtifactError::Flush {
                operation: FlushOperation::SyncFile,
                source,
            })?;

        hooks
            .check(FaultPoint::AfterFlush)
            .map_err(precommit_error)?;
        self.file.take();
        ready().map_err(AtomicArtifactError::Write)?;

        let cleanup = std::mem::replace(&mut self.cleanup, StagingCleanup { path: None });
        PreparedAtomicArtifact {
            destination: self.destination.clone(),
            durability: self.durability,
            cleanup,
        }
        .commit_impl(hooks)
    }

    /// Make every byte written so far as durable as the artifact is to be.
    fn synchronize(&mut self) -> io::Result<()> {
        if self.durability == Durability::WithSystem {
            return Ok(());
        }
        self.early_flush.finish()?;
        self.open_file_mut()?.sync_all()
    }

    fn open_file_mut(&mut self) -> io::Result<&mut File> {
        self.file.as_mut().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::BrokenPipe,
                "atomic artifact staging file is already closed",
            )
        })
    }
}

impl PreparedAtomicArtifact {
    /// Publish only if the destination is absent, including at the instant
    /// of publication. Filesystems without hard links return an error and
    /// leave the destination alone. No check-then-replace fallback is safe.
    pub fn commit_new(mut self) -> Result<(), AtomicArtifactError<io::Error>> {
        let stage = self.cleanup.path().map_err(precommit_error)?;
        std::fs::hard_link(stage, &self.destination).map_err(precommit_error)?;
        self.cleanup.remove_now();
        sync_parent(&self.destination, self.durability).map_err(|source| {
            AtomicArtifactError::Commit {
                operation: CommitOperation::SyncParent,
                destination_state: DestinationState::PublishedDurabilityUncertain,
                source,
            }
        })
    }

    /// Atomically replace the destination with this fully prepared artifact.
    pub fn commit(self) -> Result<(), AtomicArtifactError<io::Error>> {
        self.commit_impl::<io::Error, _>(&mut AmbientFaults)
    }

    pub(crate) fn commit_impl<E, H>(mut self, hooks: &mut H) -> Result<(), AtomicArtifactError<E>>
    where
        E: std::error::Error + 'static,
        H: FaultHooks,
    {
        hooks
            .check(FaultPoint::BeforeCommit)
            .map_err(precommit_error)?;
        reject_symlink_destination(&self.destination).map_err(precommit_error)?;

        let staging_path = self.cleanup.path().map_err(precommit_error)?.to_path_buf();
        let replace_result = hooks
            .check(FaultPoint::Replace)
            .and_then(|()| commit_staging_file(&staging_path, &self.destination, self.durability));
        if let Err(source) = replace_result {
            self.cleanup.remove_now();
            return Err(AtomicArtifactError::Commit {
                operation: CommitOperation::Replace,
                destination_state: DestinationState::Unchanged,
                source,
            });
        }
        self.cleanup.disarm();

        hooks
            .check(FaultPoint::SyncParent)
            .and_then(|()| sync_parent(&self.destination, self.durability))
            .map_err(|source| AtomicArtifactError::Commit {
                operation: CommitOperation::SyncParent,
                destination_state: DestinationState::PublishedDurabilityUncertain,
                source,
            })?;
        Ok(())
    }
}

impl Write for AtomicArtifactFile {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        let bytes = self.open_file_mut()?.write(buffer)?;
        self.early_flush.wrote(bytes);
        Ok(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.open_file_mut()?.flush()
    }

    fn write_vectored(&mut self, buffers: &[io::IoSlice<'_>]) -> io::Result<usize> {
        let bytes = self.open_file_mut()?.write_vectored(buffers)?;
        self.early_flush.wrote(bytes);
        Ok(bytes)
    }
}

impl Seek for AtomicArtifactFile {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        self.open_file_mut()?.seek(position)
    }
}

impl Drop for AtomicArtifactFile {
    fn drop(&mut self) {
        // The stage is discarded, and with it whatever a flush had to say about it.
        let _ = self.early_flush.finish();
        self.file.take();
        self.cleanup.remove_now();
    }
}

/// Stream one artifact into a staging file and publish it atomically.
///
/// The closure writes through a buffered stream. Returning an error (including
/// cancellation) leaves the destination unchanged and removes the stage.
pub fn write_atomic<E, F>(destination: &Path, write: F) -> Result<(), AtomicArtifactError<E>>
where
    E: std::error::Error + 'static,
    F: FnOnce(&mut dyn Write) -> Result<(), E>,
{
    write_atomic_when(destination, Durability::OnDisk, write, || Ok(()))
}

/// [`write_atomic`], replacing the destination once the artifact is as durable as `durability`
/// says and `ready` allows it.
///
/// `ready` is asked last. Its error, reported as a failed write, leaves the destination unchanged
/// and removes the stage.
pub fn write_atomic_when<E, F, R>(
    destination: &Path,
    durability: Durability,
    write: F,
    ready: R,
) -> Result<(), AtomicArtifactError<E>>
where
    E: std::error::Error + 'static,
    F: FnOnce(&mut dyn Write) -> Result<(), E>,
    R: FnOnce() -> Result<(), E>,
{
    write_atomic_impl(destination, durability, write, ready, &mut AmbientFaults)
}

/// List crash-left staging files associated with `destination`.
///
/// A returned file may belong to an active writer. Callers must not infer
/// staleness solely from its name.
#[cfg(any(test, feature = "test-support"))]
pub fn stale_artifacts(destination: &Path) -> io::Result<Vec<PathBuf>> {
    let destination_name = destination.file_name().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "artifact destination must name a file",
        )
    })?;
    let parent = destination_parent(destination);
    let mut artifacts = Vec::new();

    for entry in std::fs::read_dir(parent)? {
        let entry = entry?;
        if is_staging_name(&entry.file_name(), destination_name) {
            artifacts.push(entry.path());
        }
    }
    artifacts.sort();
    Ok(artifacts)
}

fn write_atomic_impl<E, F, R, H>(
    destination: &Path,
    durability: Durability,
    write: F,
    ready: R,
    hooks: &mut H,
) -> Result<(), AtomicArtifactError<E>>
where
    E: std::error::Error + 'static,
    F: FnOnce(&mut dyn Write) -> Result<(), E>,
    R: FnOnce() -> Result<(), E>,
    H: FaultHooks,
{
    let artifact = AtomicArtifactFile::prepare_impl::<E, _>(destination, durability, hooks)?;
    let mut writer = BufWriter::with_capacity(WRITE_BYTES, artifact);
    if let Err(source) = write(&mut writer) {
        drop(writer);
        return Err(AtomicArtifactError::Write(source));
    }

    let artifact = writer
        .into_inner()
        .map_err(|error| AtomicArtifactError::Flush {
            operation: FlushOperation::FlushBuffer,
            source: error.into_error(),
        })?;
    artifact.commit_impl::<E, _, _>(ready, hooks)
}

fn precommit_error<E>(source: io::Error) -> AtomicArtifactError<E>
where
    E: std::error::Error + 'static,
{
    AtomicArtifactError::Commit {
        operation: CommitOperation::PreCommit,
        destination_state: DestinationState::Unchanged,
        source,
    }
}

pub(crate) fn create_staging_file(destination: &Path) -> io::Result<(PathBuf, File)> {
    create_sibling_file(destination, STAGING_MARKER, ".tmp")
}

/// Create a uniquely named sibling of `destination` whose name records the
/// marker, the owning process id, and a process-local serial number.
pub(crate) fn create_sibling_file(
    destination: &Path,
    marker: &str,
    suffix: &str,
) -> io::Result<(PathBuf, File)> {
    let file_name = destination.file_name().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "artifact destination must name a file",
        )
    })?;
    let parent = destination_parent(destination);
    let process_id = std::process::id();

    for _ in 0..MAX_STAGING_ATTEMPTS {
        let id = NEXT_STAGING_ID.fetch_add(1, Ordering::Relaxed);
        let mut staging_name = sibling_prefix(file_name, marker);
        staging_name.push(format!("{process_id}-{id}{suffix}"));
        let staging_path = parent.join(staging_name);
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&staging_path)
        {
            Ok(file) => return Ok((staging_path, file)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
    }

    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        format!(
            "could not allocate a unique staging artifact beside {}",
            destination.display()
        ),
    ))
}

fn sibling_prefix(destination_name: &OsStr, marker: &str) -> OsString {
    let mut prefix = OsString::from(".");
    prefix.push(destination_name);
    prefix.push(marker);
    prefix
}

#[cfg(any(test, feature = "test-support"))]
fn is_staging_name(candidate: &OsStr, destination_name: &OsStr) -> bool {
    candidate
        .as_encoded_bytes()
        .starts_with(sibling_prefix(destination_name, STAGING_MARKER).as_encoded_bytes())
}

pub(crate) fn destination_parent(destination: &Path) -> &Path {
    match destination.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    }
}

/// Replace `destination` with a complete same-filesystem recovery file using
/// the platform's durable atomic-replace path. On success, `recovery` has
/// been consumed.
pub(crate) fn restore_artifact_durably(recovery: &Path, destination: &Path) -> io::Result<()> {
    reject_symlink_destination(destination)?;
    commit_staging_file(recovery, destination, Durability::OnDisk)?;
    sync_parent_directory(destination)
}

/// Remove an artifact with a durable destination-absence transition.
///
/// Windows first moves the file to a uniquely created RSpice staging name
/// with `MOVEFILE_WRITE_THROUGH`, then deletes that tombstone. If the final
/// tombstone deletion is interrupted, ordinary stale-artifact recovery can
/// remove it without resurrecting the public destination.
pub(crate) fn remove_artifact_durably(destination: &Path) -> io::Result<()> {
    remove_artifact_durably_impl(destination)
}

#[cfg(not(windows))]
fn remove_artifact_durably_impl(destination: &Path) -> io::Result<()> {
    std::fs::remove_file(destination)?;
    sync_parent_directory(destination)
}

#[cfg(windows)]
fn remove_artifact_durably_impl(destination: &Path) -> io::Result<()> {
    let (tombstone, reservation) = create_staging_file(destination)?;
    drop(reservation);
    if let Err(error) = commit_staging_file(destination, &tombstone, Durability::OnDisk) {
        let _ = std::fs::remove_file(&tombstone);
        return Err(error);
    }
    std::fs::remove_file(tombstone)
}

fn reject_symlink_destination(destination: &Path) -> io::Result<()> {
    match std::fs::symlink_metadata(destination) {
        Ok(metadata) if metadata.file_type().is_symlink() => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "refusing to replace symlink artifact destination {}",
                destination.display()
            ),
        )),
        Ok(_) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

#[cfg(not(windows))]
fn commit_staging_file(staging: &Path, destination: &Path, _: Durability) -> io::Result<()> {
    std::fs::rename(staging, destination)
}

#[cfg(windows)]
fn commit_staging_file(
    staging: &Path,
    destination: &Path,
    durability: Durability,
) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{
        MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
    };

    fn wide_path(path: &Path) -> io::Result<Vec<u16>> {
        let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
        if wide.contains(&0) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "artifact path contains an embedded NUL",
            ));
        }
        wide.push(0);
        Ok(wide)
    }

    // `MoveFileExW` takes a path as written, and one whose full spelling
    // passes MAX_PATH (260) fails with "The system cannot find the path
    // specified" unless it is verbatim (`\\?\`), which lifts the cap. A
    // predecessor snapshot's tombstone hangs two RSpice suffixes off a
    // result's name, so a rerun into a deep directory crossed it. A
    // canonical Windows path is verbatim, so canonicalize the parent the two
    // siblings share and rejoin each name (std::fs spells long paths itself).
    fn verbatim(path: &Path) -> io::Result<PathBuf> {
        let name = path.file_name().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "artifact destination must name a file",
            )
        })?;
        Ok(std::fs::canonicalize(destination_parent(path))?.join(name))
    }

    let staging_wide = wide_path(&verbatim(staging)?)?;
    let destination_wide = wide_path(&verbatim(destination)?)?;
    let flags = MOVEFILE_REPLACE_EXISTING
        | match durability {
            Durability::OnDisk => MOVEFILE_WRITE_THROUGH,
            Durability::WithSystem => 0,
        };

    retry_windows_replace(destination, || {
        // SAFETY: Both buffers are NUL-terminated and remain alive through
        // the call. Staging beside the destination guarantees a same-volume move.
        let succeeded =
            unsafe { MoveFileExW(staging_wide.as_ptr(), destination_wide.as_ptr(), flags) };
        if succeeded == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    })
}

/// An indexer can briefly hold a freshly closed checkpoint without
/// sharing deletion. Retry only the atomic move, never the writer or a
/// durability operation, and never remove an existing destination.
#[cfg(windows)]
fn retry_windows_replace(
    destination: &Path,
    mut replace: impl FnMut() -> io::Result<()>,
) -> io::Result<()> {
    use windows_sys::Win32::Foundation::ERROR_SHARING_VIOLATION;
    let mut delays = [1, 2, 4, 8, 16, 32, 64].into_iter();
    while let Err(error) = replace() {
        if error.raw_os_error() != Some(ERROR_SHARING_VIOLATION as i32) {
            return Err(error);
        }
        let Some(delay) = delays.next() else {
            return Err(error);
        };
        std::thread::sleep(std::time::Duration::from_millis(delay));
        reject_symlink_destination(destination)?;
    }
    Ok(())
}

/// [`sync_parent_directory`] of an artifact that is to be on the disk.
fn sync_parent(destination: &Path, durability: Durability) -> io::Result<()> {
    match durability {
        Durability::OnDisk => sync_parent_directory(destination),
        Durability::WithSystem => Ok(()),
    }
}

#[cfg(unix)]
pub(crate) fn sync_parent_directory(destination: &Path) -> io::Result<()> {
    File::open(destination_parent(destination))?.sync_all()
}

#[cfg(any(windows, not(any(unix, windows))))]
pub(crate) fn sync_parent_directory(_destination: &Path) -> io::Result<()> {
    // Windows requests write-through on the atomic move itself. Other targets
    // without a directory synchronization primitive honor "where supported".
    Ok(())
}

#[derive(Debug)]
struct StagingCleanup {
    path: Option<PathBuf>,
}

impl StagingCleanup {
    fn new(path: PathBuf) -> Self {
        Self { path: Some(path) }
    }

    fn remove_now(&mut self) {
        if let Some(path) = self.path.take()
            && let Err(error) = std::fs::remove_file(&path)
            && error.kind() != io::ErrorKind::NotFound
        {
            self.path = Some(path);
        }
    }

    fn path(&self) -> io::Result<&Path> {
        self.path.as_deref().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::BrokenPipe,
                "atomic artifact staging path is already disarmed",
            )
        })
    }

    fn disarm(&mut self) {
        self.path = None;
    }
}

impl Drop for StagingCleanup {
    fn drop(&mut self) {
        self.remove_now();
    }
}

/// Injection points consulted during publication.
///
/// Production code runs with [`AmbientFaults`], which forwards to whatever the
/// publishing thread armed through [`fault::ArmedFaults`] — nothing, unless a
/// qualification test asked for a failure. The crate's own transactional tests
/// substitute their own [`FaultHooks`] instead, so they need no ambient state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FaultPoint {
    AfterPrepare,
    Flush,
    AfterFlush,
    BeforeCommit,
    Replace,
    SyncParent,
    /// Staging one member of an [`AtomicArtifactSet`].
    SetStage,
    /// Snapshotting one member's predecessor before any member is committed.
    SetPredecessor,
    /// Committing the set's manifest member, which is always committed last.
    SetManifestCommit,
}

pub(crate) trait FaultHooks {
    fn check(&mut self, point: FaultPoint) -> io::Result<()>;

    /// Announce which set member the following checks belong to, so a test
    /// can target the single-file points of one member.
    fn enter_member(&mut self, _index: usize) {}
}

/// The hooks every production publication uses.
///
/// It reads the publishing thread's armed fault, if any. With nothing armed —
/// the only state a shipped process is ever in — each check is one
/// thread-local read that returns `Ok(())`.
pub(crate) struct AmbientFaults;

impl FaultHooks for AmbientFaults {
    fn check(&mut self, point: FaultPoint) -> io::Result<()> {
        fault::check_armed(point)
    }

    fn enter_member(&mut self, index: usize) {
        fault::enter_armed_member(index);
    }
}

#[cfg(test)]
pub(crate) mod tests_support {
    use super::{AtomicU64, Ordering, Path, PathBuf};

    static NEXT_TEST_DIRECTORY: AtomicU64 = AtomicU64::new(0);

    /// A uniquely named directory removed when the test ends.
    pub(crate) struct TestDirectory(PathBuf);

    impl TestDirectory {
        pub(crate) fn new(tag: &str) -> Self {
            let id = NEXT_TEST_DIRECTORY.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir()
                .join(format!("rspice-output-{}-{id}-{tag}", std::process::id()));
            std::fs::create_dir(&path).expect("create unique atomic-output test directory");
            Self(path)
        }

        pub(crate) fn path(&self) -> &Path {
            &self.0
        }

        pub(crate) fn destination(&self) -> PathBuf {
            self.0.join("result.csv")
        }
    }

    impl Drop for TestDirectory {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::tests_support::TestDirectory;
    use super::*;

    struct InjectFault(FaultPoint);

    impl FaultHooks for InjectFault {
        fn check(&mut self, point: FaultPoint) -> io::Result<()> {
            if self.0 == point {
                Err(io::Error::other(format!("injected {point:?} failure")))
            } else {
                Ok(())
            }
        }
    }

    #[cfg(windows)]
    #[test]
    fn a_transient_sharing_violation_retries_only_the_atomic_move() {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ;

        let directory = TestDirectory::new("brief-sharing");
        let destination = directory.destination();
        let staging = directory.path().join("prepared");
        std::fs::write(&destination, b"original").unwrap();
        std::fs::write(&staging, b"complete").unwrap();
        let mut reader = Some(
            std::fs::OpenOptions::new()
                .read(true)
                .share_mode(FILE_SHARE_READ)
                .open(&staging)
                .unwrap(),
        );
        retry_windows_replace(&destination, || {
            let result = std::fs::rename(&staging, &destination);
            if let Some(reader) = reader.take() {
                assert!(result.is_err());
                assert_eq!(std::fs::read(&destination).unwrap(), b"original");
                drop(reader);
            }
            result
        })
        .unwrap();
        assert_eq!(std::fs::read(&destination).unwrap(), b"complete");
        assert!(!staging.exists());

        let mut attempts = 0;
        let error = retry_windows_replace(&destination, || {
            attempts += 1;
            Err(io::ErrorKind::PermissionDenied.into())
        })
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(attempts, 1);
    }

    #[test]
    fn explicit_parent_synchronization_accepts_an_artifact_destination() {
        let directory = TestDirectory::new("parent-sync");
        let destination = directory.destination();
        std::fs::write(&destination, b"complete").expect("write synchronized fixture");
        sync_parent_directory(&destination).expect("synchronize artifact parent");
    }

    #[test]
    fn durable_recovery_replace_consumes_the_predecessor_snapshot() {
        let directory = TestDirectory::new("durable-restore");
        let destination = directory.destination();
        let recovery = directory.path().join("recovery.csv");
        std::fs::write(&destination, b"successor").expect("write successor");
        std::fs::write(&recovery, b"predecessor").expect("write recovery snapshot");

        restore_artifact_durably(&recovery, &destination).expect("restore predecessor durably");

        assert_eq!(
            std::fs::read(&destination).expect("read restored predecessor"),
            b"predecessor"
        );
        assert!(!recovery.exists());
    }

    #[test]
    fn durable_remove_leaves_no_public_or_staging_artifact() {
        let directory = TestDirectory::new("durable-remove");
        let destination = directory.destination();
        std::fs::write(&destination, b"published").expect("write published artifact");

        remove_artifact_durably(&destination).expect("remove artifact durably");

        assert!(!destination.exists());
        assert!(
            stale_artifacts(&destination)
                .expect("list durable-remove stages")
                .is_empty()
        );
    }

    /// Only one that is to be on the disk is flushed as it is written.
    #[test]
    fn a_large_artifact_is_published_whole() {
        for durability in [Durability::OnDisk, Durability::WithSystem] {
            let directory = TestDirectory::new("early-flush");
            let destination = directory.destination();
            std::fs::write(&destination, b"predecessor").expect("write predecessor");
            let block: Vec<u8> = (0..65_536_u32).map(|index| (index % 251) as u8).collect();
            let blocks = 400;
            let mut artifact = AtomicArtifactFile::prepare_impl::<io::Error, _>(
                &destination,
                durability,
                &mut AmbientFaults,
            )
            .expect("prepare artifact");
            for _ in 0..blocks {
                artifact.write_all(&block).expect("write a block");
            }
            assert_eq!(
                artifact.early_flush.has_started(),
                durability == Durability::OnDisk
            );
            assert_eq!(
                std::fs::read(&destination).expect("read predecessor"),
                b"predecessor"
            );

            artifact.commit().expect("publish a large artifact");

            let published = std::fs::read(&destination).expect("read the published artifact");
            assert_eq!(published.len(), blocks * block.len());
            assert!(published.chunks(block.len()).all(|read| read == block));
            assert!(
                stale_artifacts(&destination)
                    .expect("list stages")
                    .is_empty()
            );
        }
    }

    #[test]
    fn an_abandoned_large_artifact_leaves_no_stage() {
        let directory = TestDirectory::new("early-flush-abandoned");
        let destination = directory.destination();
        std::fs::write(&destination, b"predecessor").expect("write predecessor");
        let mut artifact = AtomicArtifactFile::prepare(&destination).expect("prepare artifact");
        artifact
            .write_all(&vec![7; 9 << 20])
            .expect("write enough to start a flush");
        assert!(artifact.early_flush.has_started());

        drop(artifact);

        assert_eq!(
            std::fs::read(&destination).expect("read predecessor"),
            b"predecessor"
        );
        assert!(
            stale_artifacts(&destination)
                .expect("list stages")
                .is_empty()
        );
    }

    #[test]
    fn a_flush_that_fails_while_the_artifact_is_written_stops_its_publication() {
        for prepared_first in [false, true] {
            let directory = TestDirectory::new("early-flush-fails");
            let destination = directory.destination();
            std::fs::write(&destination, b"predecessor").expect("write predecessor");
            let mut artifact = AtomicArtifactFile::prepare(&destination).expect("prepare artifact");
            artifact.write_all(b"successor").expect("write successor");
            artifact.early_flush = EarlyFlush::failed(io::Error::other("lost bytes"));

            let error = if prepared_first {
                artifact.prepare_for_commit().map(|_| ())
            } else {
                artifact.commit()
            }
            .expect_err("a failed flush stops the publication");

            assert!(matches!(
                error,
                AtomicArtifactError::Flush {
                    operation: FlushOperation::SyncFile,
                    ..
                }
            ));
            assert_eq!(
                std::fs::read(&destination).expect("read predecessor"),
                b"predecessor"
            );
            assert!(
                stale_artifacts(&destination)
                    .expect("list stages")
                    .is_empty()
            );
        }
    }

    #[test]
    fn dropping_prepared_artifact_preserves_destination_and_cleans_stage() {
        let directory = TestDirectory::new("prepared-drop");
        let destination = directory.path().join("result.bin");
        std::fs::write(&destination, b"predecessor").expect("write predecessor");
        let mut artifact =
            AtomicArtifactFile::prepare(&destination).expect("prepare split-phase artifact");
        artifact.write_all(b"successor").expect("write successor");
        let prepared = artifact
            .prepare_for_commit()
            .expect("finish split-phase staging");
        drop(prepared);

        assert_eq!(
            std::fs::read(&destination).expect("read predecessor"),
            b"predecessor"
        );
        assert!(
            stale_artifacts(&destination)
                .expect("list stages")
                .is_empty()
        );
    }

    #[test]
    fn commit_new_never_replaces_a_file_created_during_staging() {
        let directory = TestDirectory::new("prepared-new");
        let destination = directory.destination();
        for occupied in [true, false] {
            let mut artifact = AtomicArtifactFile::prepare(&destination).unwrap();
            artifact.write_all(b"complete").unwrap();
            let prepared = artifact.prepare_for_commit().unwrap();
            if occupied {
                std::fs::write(&destination, b"other").unwrap();
                prepared.commit_new().unwrap_err();
                assert_eq!(std::fs::read(&destination).unwrap(), b"other");
                std::fs::remove_file(&destination).unwrap();
            } else {
                prepared.commit_new().unwrap();
                assert_eq!(std::fs::read(&destination).unwrap(), b"complete");
            }
            assert_no_stages(&destination);
        }
    }

    #[test]
    fn prepared_artifact_commit_replaces_destination() {
        let directory = TestDirectory::new("prepared-commit");
        let destination = directory.path().join("result.bin");
        std::fs::write(&destination, b"predecessor").expect("write predecessor");
        let mut artifact =
            AtomicArtifactFile::prepare(&destination).expect("prepare split-phase artifact");
        artifact.write_all(b"successor").expect("write successor");
        artifact
            .prepare_for_commit()
            .expect("finish split-phase staging")
            .commit()
            .expect("commit prepared artifact");

        assert_eq!(
            std::fs::read(&destination).expect("read successor"),
            b"successor"
        );
        assert!(
            stale_artifacts(&destination)
                .expect("list stages")
                .is_empty()
        );
    }

    #[test]
    fn prepared_commit_failure_preserves_invalid_destination_and_cleans_stage() {
        let directory = TestDirectory::new("prepared-invalid-destination");
        let destination = directory.path().join("result.bin");
        std::fs::create_dir(&destination).expect("create conflicting destination directory");
        let mut artifact =
            AtomicArtifactFile::prepare(&destination).expect("prepare split-phase artifact");
        artifact.write_all(b"successor").expect("write successor");
        let error = artifact
            .prepare_for_commit()
            .expect("finish split-phase staging")
            .commit()
            .expect_err("directory replacement must fail");

        assert!(matches!(
            error,
            AtomicArtifactError::Commit {
                destination_state: DestinationState::Unchanged,
                ..
            }
        ));
        assert!(destination.is_dir());
        assert!(
            stale_artifacts(&destination)
                .expect("list stages")
                .is_empty()
        );
    }

    fn seed(destination: &Path, preexisting: bool) {
        if preexisting {
            std::fs::write(destination, b"old complete artifact").expect("seed existing artifact");
        }
    }

    fn assert_old_or_absent(destination: &Path, preexisting: bool) {
        if preexisting {
            assert_eq!(
                std::fs::read(destination).expect("read preserved artifact"),
                b"old complete artifact"
            );
        } else {
            assert!(!destination.exists(), "failed write published an artifact");
        }
    }

    fn assert_no_stages(destination: &Path) {
        assert_eq!(
            stale_artifacts(destination).expect("inspect staging artifacts"),
            Vec::<PathBuf>::new()
        );
    }

    #[test]
    fn persistent_staging_drop_is_transactional() {
        for preexisting in [false, true] {
            let directory = TestDirectory::new("persistent-drop");
            let destination = directory.destination();
            seed(&destination, preexisting);

            let mut artifact =
                AtomicArtifactFile::prepare(&destination).expect("prepare persistent staging file");
            artifact
                .write_all(b"partial replacement")
                .expect("write staged bytes");
            assert_eq!(
                stale_artifacts(&destination)
                    .expect("inspect active persistent staging artifact")
                    .len(),
                1
            );
            drop(artifact);

            assert_old_or_absent(&destination, preexisting);
            assert_no_stages(&destination);
        }
    }

    #[test]
    fn persistent_staging_commit_faults_are_transactional() {
        for preexisting in [false, true] {
            for fault in [
                FaultPoint::Flush,
                FaultPoint::AfterFlush,
                FaultPoint::BeforeCommit,
                FaultPoint::Replace,
            ] {
                let directory = TestDirectory::new("persistent-fault");
                let destination = directory.destination();
                seed(&destination, preexisting);
                let mut artifact = AtomicArtifactFile::prepare(&destination)
                    .expect("prepare persistent staging file");
                artifact
                    .write_all(b"complete replacement")
                    .expect("write staged bytes");

                artifact
                    .commit_impl::<io::Error, _, _>(|| Ok(()), &mut InjectFault(fault))
                    .expect_err("injected pre-publication fault must propagate");

                assert_old_or_absent(&destination, preexisting);
                assert_no_stages(&destination);
            }
        }
    }

    #[test]
    fn persistent_staging_commit_replaces_only_with_complete_bytes() {
        for preexisting in [false, true] {
            let directory = TestDirectory::new("persistent-success");
            let destination = directory.destination();
            seed(&destination, preexisting);
            let mut artifact =
                AtomicArtifactFile::prepare(&destination).expect("prepare persistent staging file");
            artifact
                .write_all(b"new complete artifact")
                .expect("write complete staged artifact");

            artifact.commit().expect("commit persistent artifact");

            assert_eq!(
                std::fs::read(&destination).expect("read committed artifact"),
                b"new complete artifact"
            );
            assert_no_stages(&destination);
        }
    }

    #[test]
    fn after_prepare_header_and_mid_write_failures_are_transactional() {
        for preexisting in [false, true] {
            let directory = TestDirectory::new("after-prepare");
            let destination = directory.destination();
            seed(&destination, preexisting);
            let error = write_atomic_impl::<io::Error, _, _, _>(
                &destination,
                Durability::OnDisk,
                |_| Ok(()),
                || Ok(()),
                &mut InjectFault(FaultPoint::AfterPrepare),
            )
            .expect_err("post-prepare failure must propagate");
            assert!(matches!(error, AtomicArtifactError::Prepare(_)));
            assert_old_or_absent(&destination, preexisting);
            assert_no_stages(&destination);

            for (tag, partial) in [
                ("after-header", b"time,V(out)\n".as_slice()),
                ("mid-write", b"time,V(out)\n0,1\n1,".as_slice()),
            ] {
                let directory = TestDirectory::new(tag);
                let destination = directory.destination();
                seed(&destination, preexisting);
                let error = write_atomic(&destination, |writer| -> io::Result<()> {
                    writer.write_all(partial)?;
                    Err(io::Error::other("injected serializer failure"))
                })
                .expect_err("writer failure must propagate");
                assert!(matches!(error, AtomicArtifactError::Write(_)));
                assert_old_or_absent(&destination, preexisting);
                assert_no_stages(&destination);
            }
        }
    }

    #[test]
    fn flush_after_flush_and_precommit_failures_are_transactional() {
        for preexisting in [false, true] {
            for fault in [
                FaultPoint::Flush,
                FaultPoint::AfterFlush,
                FaultPoint::BeforeCommit,
            ] {
                let directory = TestDirectory::new("publication-fault");
                let destination = directory.destination();
                seed(&destination, preexisting);
                let error = write_atomic_impl(
                    &destination,
                    Durability::OnDisk,
                    |writer| writer.write_all(b"new complete artifact"),
                    || Ok(()),
                    &mut InjectFault(fault),
                )
                .expect_err("publication fault must propagate");
                if fault == FaultPoint::Flush {
                    assert!(matches!(error, AtomicArtifactError::Flush { .. }));
                } else {
                    assert!(matches!(
                        error,
                        AtomicArtifactError::Commit {
                            operation: CommitOperation::PreCommit,
                            destination_state: DestinationState::Unchanged,
                            ..
                        }
                    ));
                }
                assert_old_or_absent(&destination, preexisting);
                assert_no_stages(&destination);
            }
        }
    }

    #[test]
    fn successful_commit_replaces_only_with_complete_bytes() {
        for preexisting in [false, true] {
            let directory = TestDirectory::new("success");
            let destination = directory.destination();
            seed(&destination, preexisting);

            write_atomic(&destination, |writer| {
                writer.write_all(b"new complete artifact")
            })
            .expect("atomic artifact publication succeeds");

            assert_eq!(
                std::fs::read(&destination).expect("read committed artifact"),
                b"new complete artifact"
            );
            assert_no_stages(&destination);
        }
    }

    #[test]
    fn an_artifact_that_is_not_allowed_to_replace_leaves_its_predecessor() {
        for preexisting in [false, true] {
            let directory = TestDirectory::new("not-ready");
            let destination = directory.destination();
            seed(&destination, preexisting);
            let error = write_atomic_when(
                &destination,
                Durability::OnDisk,
                |writer| writer.write_all(b"new complete artifact"),
                || {
                    assert_old_or_absent(&destination, preexisting);
                    Err(io::Error::other("what it depends on failed"))
                },
            )
            .expect_err("the refusal must propagate");
            assert!(matches!(error, AtomicArtifactError::Write(_)));
            assert_old_or_absent(&destination, preexisting);
            assert_no_stages(&destination);
        }
    }

    #[test]
    fn replace_failure_removes_the_successor_and_keeps_the_predecessor() {
        for preexisting in [false, true] {
            let directory = TestDirectory::new("replace-failure");
            let destination = directory.destination();
            seed(&destination, preexisting);
            let error = write_atomic_impl(
                &destination,
                Durability::OnDisk,
                |writer| writer.write_all(b"new complete artifact"),
                || Ok(()),
                &mut InjectFault(FaultPoint::Replace),
            )
            .expect_err("replace failure must propagate");

            assert!(matches!(
                error,
                AtomicArtifactError::Commit {
                    operation: CommitOperation::Replace,
                    destination_state: DestinationState::Unchanged,
                    ..
                }
            ));
            assert_old_or_absent(&destination, preexisting);
            assert_no_stages(&destination);
        }
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn symlink_destination_is_rejected_without_modifying_target() {
        let directory = TestDirectory::new("symlink");
        let target = directory.path().join("target.csv");
        let destination = directory.destination();
        std::fs::write(&target, b"symlink target").expect("write symlink target");

        #[cfg(unix)]
        std::os::unix::fs::symlink(&target, &destination).expect("create artifact symlink");
        #[cfg(windows)]
        if let Err(error) = std::os::windows::fs::symlink_file(&target, &destination) {
            if error.kind() == io::ErrorKind::PermissionDenied || error.raw_os_error() == Some(1314)
            {
                eprintln!("Windows symlink privilege unavailable; skipping the assertion: {error}");
                return;
            }
            panic!("create artifact symlink: {error}");
        }

        let error = write_atomic(&destination, |writer| writer.write_all(b"replacement"))
            .expect_err("symlink destination must be rejected");
        assert!(matches!(error, AtomicArtifactError::Prepare(_)));
        assert_eq!(
            std::fs::read(&target).expect("read symlink target"),
            b"symlink target"
        );
        assert!(destination.is_symlink());
        assert_no_stages(&destination);
    }
}
