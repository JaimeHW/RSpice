//! Unix crash recovery for atomic publication.
//!
//! On Unix a publication is made recoverable by a sidecar record written
//! before the rename and retired only after the new content is verified, so an
//! interrupted write always leaves either the old file or a record naming what
//! was in flight — never a half-published target with nothing to explain it. A
//! record whose endpoints are already settled is retired rather than replayed.
//!
//! A publication moves and exchanges files by a flagged rename, in one step.
//! A file system that refuses the flag gets the same by a few plain ones.

use super::*;

pub(super) fn unix_recovery_blocked(
    target: &Path,
    active: &ActiveRecoveryRecord,
    message: impl Into<String>,
) -> PublicationFailure {
    let backup = recovery_backup_path(target, active.record.backup_id);
    PublicationFailure::Uncertain {
        message: message.into(),
        recovery_paths: recovery_paths(&[target, &active.path, &backup]),
    }
}

pub(super) fn retire_unix_recovery_record_exact(
    active: &ActiveRecoveryRecord,
) -> Result<(), PublicationFailure> {
    match read_windows_recovery_record(&active.path) {
        Ok(Some(record)) if record == active.record => {}
        observation => {
            return Err(PublicationFailure::Uncertain {
                message: format!(
                    "native recovery record changed before authenticated retirement: {observation:?}"
                ),
                recovery_paths: recovery_paths(&[&active.path]),
            });
        }
    }
    match std::fs::remove_file(&active.path) {
        Ok(()) => sync_parent_of(&active.path).map_err(PublicationFailure::Safe),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            Err(PublicationFailure::Uncertain {
                message: "native recovery record disappeared during authenticated retirement"
                    .to_owned(),
                recovery_paths: Vec::new(),
            })
        }
        Err(error) => Err(PublicationFailure::Safe(error)),
    }
}

pub(super) fn unix_endpoint_is_settled(role: ObservedFileRole) -> bool {
    // A marker is appended only after the transaction verified how it ended.
    // Any later readable/missing canonical state belongs to the outside world
    // and must be preserved while stale RSpice evidence is retired.
    !matches!(role, ObservedFileRole::Unreadable)
}

pub(super) fn retire_settled_unix_recovery(target: &Path) -> Result<(), PublicationFailure> {
    let Some(active) = select_active_windows_recovery(target)? else {
        return Ok(());
    };
    for (slot_index, slot) in recovery_slot_paths(target).iter().enumerate() {
        if slot_index != active.slot_index && !matches!(slot.try_exists(), Ok(false)) {
            return Err(unix_recovery_blocked(
                target,
                &active,
                format!(
                    "inactive native recovery slot '{}' is still present",
                    slot.display()
                ),
            ));
        }
    }

    let target_role = observe_file_role(
        target,
        active.record.predecessor_digest,
        active.record.successor_digest,
    );
    let endpoint_is_settled = match active.record.state {
        RecoveryRecordState::Resolved(_) => unix_endpoint_is_settled(target_role),
        RecoveryRecordState::Prepared => false,
    };
    let backup = recovery_backup_path(target, active.record.backup_id);
    let backup_role = observe_file_role(
        &backup,
        active.record.predecessor_digest,
        active.record.successor_digest,
    );
    if !endpoint_is_settled || !matches!(backup_role, ObservedFileRole::Missing) {
        return Err(unix_recovery_blocked(
            target,
            &active,
            format!(
                "native recovery is not settled against its exact endpoint ({:?}, {target_role:?}, {backup_role:?})",
                active.record.state
            ),
        ));
    }
    retire_unix_recovery_record_exact(&active)
}

pub(super) fn resolve_unix_recovery_slot(
    target: &Path,
    displaced: Option<&Path>,
    successor_digest: [u8; 32],
    resolution: PublicationResolution,
) -> Result<(), PublicationFailure> {
    let active =
        select_active_windows_recovery(target)?.ok_or_else(|| PublicationFailure::Uncertain {
            message: "native publication has no durable recovery generation".to_owned(),
            recovery_paths: recovery_paths(&[target]),
        })?;
    if active.record.successor_digest != successor_digest {
        return Err(unix_recovery_blocked(
            target,
            &active,
            "native recovery successor does not match the transaction being resolved",
        ));
    }
    let backup = recovery_backup_path(target, active.record.backup_id);
    if displaced.is_some_and(|path| path != backup) {
        return Err(unix_recovery_blocked(
            target,
            &active,
            "displaced predecessor is not the active native recovery sidecar",
        ));
    }
    let target_role = observe_file_role(
        target,
        active.record.predecessor_digest,
        active.record.successor_digest,
    );
    let backup_role = observe_file_role(
        &backup,
        active.record.predecessor_digest,
        active.record.successor_digest,
    );
    let exact_endpoint = match resolution {
        PublicationResolution::Committed => {
            matches!(
                target_role,
                ObservedFileRole::Replacement | ObservedFileRole::Both
            ) && if active.record.before_present {
                matches!(
                    backup_role,
                    ObservedFileRole::Replaced | ObservedFileRole::Both
                )
            } else {
                matches!(backup_role, ObservedFileRole::Missing)
            }
        }
        PublicationResolution::Aborted => {
            if active.record.before_present {
                !matches!(target_role, ObservedFileRole::Unreadable)
                    && matches!(
                        backup_role,
                        ObservedFileRole::Replacement
                            | ObservedFileRole::Both
                            | ObservedFileRole::Missing
                    )
            } else {
                !matches!(target_role, ObservedFileRole::Unreadable)
                    && matches!(
                        backup_role,
                        ObservedFileRole::Replacement | ObservedFileRole::Missing
                    )
            }
        }
    };
    if !exact_endpoint {
        return Err(unix_recovery_blocked(
            target,
            &active,
            format!(
                "native recovery resolution {resolution:?} does not match exact endpoint roles {target_role:?}/{backup_role:?}"
            ),
        ));
    }
    append_windows_recovery_resolution(&active, resolution)
}

pub(super) fn settle_prepared_unix_abort(
    target: &Path,
    active: &ActiveRecoveryRecord,
) -> Result<(), PublicationFailure> {
    append_windows_recovery_resolution(active, PublicationResolution::Aborted)?;
    let backup = recovery_backup_path(target, active.record.backup_id);
    remove_verified_recovery_sidecar(
        &backup,
        ObservedFileRole::Replacement,
        active.record.predecessor_digest,
        active.record.successor_digest,
    )
    .map_err(|error| unix_recovery_blocked(target, active, error.to_string()))?;
    retire_settled_unix_recovery(target)
}

pub(super) fn reconcile_unix_recovery_slots(target: &Path) -> Result<(), PublicationFailure> {
    let Some(active) = select_active_windows_recovery(target)? else {
        return Ok(());
    };
    let backup = recovery_backup_path(target, active.record.backup_id);
    finish_interrupted_exchange(target, &backup).map_err(PublicationFailure::Safe)?;
    if !matches!(active.record.state, RecoveryRecordState::Prepared) {
        let target_role = observe_file_role(
            target,
            active.record.predecessor_digest,
            active.record.successor_digest,
        );
        let backup_role = observe_file_role(
            &backup,
            active.record.predecessor_digest,
            active.record.successor_digest,
        );
        let expected_role = match active.record.state {
            RecoveryRecordState::Resolved(PublicationResolution::Committed) => {
                ObservedFileRole::Replaced
            }
            RecoveryRecordState::Resolved(PublicationResolution::Aborted) => {
                ObservedFileRole::Replacement
            }
            RecoveryRecordState::Prepared => unreachable!(),
        };
        if !unix_endpoint_is_settled(target_role)
            || (!matches!(backup_role, ObservedFileRole::Missing)
                && backup_role != expected_role
                && !matches!(backup_role, ObservedFileRole::Both))
        {
            return Err(unix_recovery_blocked(
                target,
                &active,
                format!(
                    "resolved native recovery cannot be cleaned against endpoint roles {target_role:?}/{backup_role:?}"
                ),
            ));
        }
        remove_verified_recovery_sidecar(
            &backup,
            expected_role,
            active.record.predecessor_digest,
            active.record.successor_digest,
        )
        .map_err(|error| unix_recovery_blocked(target, &active, error.to_string()))?;
        return retire_settled_unix_recovery(target);
    }

    let target_role = observe_file_role(
        target,
        active.record.predecessor_digest,
        active.record.successor_digest,
    );
    let backup_role = observe_file_role(
        &backup,
        active.record.predecessor_digest,
        active.record.successor_digest,
    );
    if active.record.before_present {
        if matches!(
            target_role,
            ObservedFileRole::Replaced | ObservedFileRole::Both
        ) && matches!(
            backup_role,
            ObservedFileRole::Replacement | ObservedFileRole::Both | ObservedFileRole::Missing
        ) {
            return settle_prepared_unix_abort(target, &active);
        }
        if matches!(target_role, ObservedFileRole::Replacement)
            && matches!(backup_role, ObservedFileRole::Replaced)
        {
            exchange_paths_checked(
                target,
                &backup,
                active.record.successor_digest,
                active.record.predecessor_digest,
            )?;
            sync_parent_of(target).map_err(|error| {
                unix_recovery_blocked(
                    target,
                    &active,
                    format!("restart rollback could not be synchronized: {error}"),
                )
            })?;
            return settle_prepared_unix_abort(target, &active);
        }
    } else {
        if matches!(target_role, ObservedFileRole::Missing)
            && matches!(
                backup_role,
                ObservedFileRole::Replacement | ObservedFileRole::Missing
            )
        {
            return settle_prepared_unix_abort(target, &active);
        }
        if matches!(target_role, ObservedFileRole::Replacement)
            && matches!(
                backup_role,
                ObservedFileRole::Missing | ObservedFileRole::Replacement
            )
        {
            if matches!(backup_role, ObservedFileRole::Replacement) {
                // The move by plain steps stopped with the file at both
                // names. The disk may be one that has the flag by now, and
                // its rename would refuse the name that is taken.
                std::fs::remove_file(target).map_err(|error| {
                    unix_recovery_blocked(
                        target,
                        &active,
                        format!("the new file could not be taken back: {error}"),
                    )
                })?;
            } else {
                move_no_replace_checked(target, &backup, active.record.successor_digest)?;
            }
            sync_parent_of(target).map_err(|error| {
                unix_recovery_blocked(
                    target,
                    &active,
                    format!("new-target restart rollback could not be synchronized: {error}"),
                )
            })?;
            return settle_prepared_unix_abort(target, &active);
        }
    }
    // An exchange leaves a file at both names, so a file that is gone, or
    // holds neither version, was removed or written by another program since.
    if matches!(
        target_role,
        ObservedFileRole::Missing | ObservedFileRole::Other
    ) {
        return set_recovery_aside(target, &active);
    }
    Err(unix_recovery_blocked(
        target,
        &active,
        format!(
            "Prepared native recovery cannot be reconciled with exact endpoint roles {target_role:?}/{backup_role:?}; no pathname was changed"
        ),
    ))
}

pub(super) fn prepare_unix_recovery(
    staged: &Path,
    target: &Path,
    predecessor_digest: Option<[u8; 32]>,
    successor_digest: [u8; 32],
) -> Result<(ActiveRecoveryRecord, PathBuf), PublicationFailure> {
    let backup_id = Uuid::new_v4();
    let backup = recovery_backup_path(target, backup_id);
    move_no_replace_checked(staged, &backup, successor_digest)?;
    sync_parent_of(&backup).map_err(|error| PublicationFailure::Uncertain {
        message: format!(
            "native successor sidecar was prepared but its directory entry could not be synchronized: {error}"
        ),
        recovery_paths: recovery_paths(&[staged, &backup, target]),
    })?;
    match install_recovery_bundle(
        target,
        &backup,
        predecessor_digest,
        successor_digest,
        backup_id,
    ) {
        Ok(active) => Ok((active, backup)),
        Err(PublicationFailure::Safe(error)) => {
            move_no_replace_checked(&backup, staged, successor_digest).map_err(|failure| {
                recovery_step_failure(
                    "native recovery installation failed and staging could not be restored",
                    failure,
                    &[staged, &backup, target],
                )
            })?;
            sync_parent_of(staged).map_err(|sync_error| PublicationFailure::Uncertain {
                message: format!(
                    "native recovery installation failed ({error}) and restored staging could not be synchronized: {sync_error}"
                ),
                recovery_paths: recovery_paths(&[staged, target]),
            })?;
            Err(PublicationFailure::Safe(error))
        }
        Err(error @ PublicationFailure::Uncertain { .. }) => Err(error),
    }
}

pub(super) fn abort_unpublished_unix_recovery(
    staged: &Path,
    target: &Path,
    active: &ActiveRecoveryRecord,
    backup: &Path,
    successor_digest: [u8; 32],
    publication_error: io::Error,
) -> Result<Option<Displaced>, PublicationFailure> {
    move_no_replace_checked(backup, staged, successor_digest).map_err(|failure| {
        recovery_step_failure(
            "native publication failed before mutation and staging could not be restored",
            failure,
            &[staged, backup, target, &active.path],
        )
    })?;
    sync_parent_of(staged).map_err(|error| PublicationFailure::Uncertain {
        message: format!(
            "native publication failed ({publication_error}) and restored staging could not be synchronized: {error}"
        ),
        recovery_paths: recovery_paths(&[staged, target, &active.path]),
    })?;
    append_windows_recovery_resolution(active, PublicationResolution::Aborted)?;
    retire_settled_unix_recovery(target)?;
    Err(PublicationFailure::Safe(publication_error))
}

pub(super) fn publish_retaining_predecessor(
    staged: &Path,
    target: &Path,
    predecessor_digest: Option<[u8; 32]>,
    staged_digest: [u8; 32],
) -> Result<Option<Displaced>, PublicationFailure> {
    let (active, backup) =
        prepare_unix_recovery(staged, target, predecessor_digest, staged_digest)?;
    let publication = match predecessor_digest {
        Some(predecessor_digest) => {
            exchange_paths_capturing_predecessor(&backup, target, staged_digest, predecessor_digest)
                .map(|digest| {
                    Some(Displaced {
                        path: backup.clone(),
                        digest,
                    })
                })
        }
        None => move_no_replace_checked(&backup, target, staged_digest).map(|()| None),
    };
    match publication {
        Ok(displaced) => Ok(displaced),
        Err(PublicationFailure::Safe(error)) => {
            abort_unpublished_unix_recovery(staged, target, &active, &backup, staged_digest, error)
        }
        Err(error @ PublicationFailure::Uncertain { .. }) => Err(error),
    }
}

pub(super) fn rollback_retaining_successor(
    target: &Path,
    predecessor: &Path,
) -> Result<PathBuf, PublicationFailure> {
    let successor_digest = current_digest(target)
        .map_err(PublicationFailure::Safe)?
        .ok_or_else(|| {
            PublicationFailure::Safe(io::Error::new(
                io::ErrorKind::NotFound,
                format!("rollback target '{}' no longer exists", target.display()),
            ))
        })?;
    let predecessor_digest = current_digest(predecessor)
        .map_err(PublicationFailure::Safe)?
        .ok_or_else(|| {
            PublicationFailure::Safe(io::Error::new(
                io::ErrorKind::NotFound,
                format!(
                    "rollback predecessor '{}' no longer exists",
                    predecessor.display()
                ),
            ))
        })?;
    exchange_paths_checked(target, predecessor, successor_digest, predecessor_digest)?;
    Ok(predecessor.to_path_buf())
}

pub(super) fn exchange_paths_capturing_predecessor(
    staged: &Path,
    target: &Path,
    staged_digest: [u8; 32],
    observed_predecessor_digest: [u8; 32],
) -> Result<[u8; 32], PublicationFailure> {
    let raw_result = exchange_raw(target, staged);
    let observed_staged = current_digest(staged);
    let observed_target = current_digest(target);

    // The canonical endpoint now contains the staged successor and the swap
    // pathname captured some complete predecessor. It may differ from the
    // earlier observation because a non-cooperating writer won the final race;
    // the caller compares these captured bytes and rolls them back as a conflict.
    if matches!(observed_target, Ok(Some(digest)) if digest == staged_digest)
        && let Ok(Some(captured)) = observed_staged
    {
        return Ok(captured);
    }

    // The staged inode is still named at its input path, so the exchange did
    // not consume it. Any target change is external and must remain untouched.
    if matches!(observed_staged, Ok(Some(digest)) if digest == staged_digest) {
        return Err(PublicationFailure::Safe(raw_result.err().unwrap_or_else(
            || {
                io::Error::other(format!(
                    "atomic exchange of '{}' and '{}' reported success without consuming staging (previous target digest {observed_predecessor_digest:02x?})",
                    staged.display(),
                    target.display()
                ))
            },
        )));
    }

    let raw_message = match raw_result {
        Ok(()) => "the platform call reported success".to_owned(),
        Err(error) => error.to_string(),
    };
    Err(PublicationFailure::Uncertain {
        message: format!(
            "atomic predecessor capture for '{}' has an unverified postcondition ({raw_message}); swap digest: {observed_staged:?}; target digest: {observed_target:?}",
            target.display()
        ),
        recovery_paths: recovery_paths(&[staged, target, &second_name(staged)]),
    })
}

/// Exchange two files whose bytes are known. `left` is never without a whole
/// file.
pub(super) fn exchange_paths_checked(
    left: &Path,
    right: &Path,
    left_digest: [u8; 32],
    right_digest: [u8; 32],
) -> Result<(), PublicationFailure> {
    let raw_result = exchange_raw(left, right);
    let observed_left = current_digest(left);
    let observed_right = current_digest(right);
    if matches!(observed_left, Ok(Some(digest)) if digest == right_digest)
        && matches!(observed_right, Ok(Some(digest)) if digest == left_digest)
    {
        return Ok(());
    }
    if matches!(observed_left, Ok(Some(digest)) if digest == left_digest)
        && matches!(observed_right, Ok(Some(digest)) if digest == right_digest)
    {
        return Err(PublicationFailure::Safe(raw_result.err().unwrap_or_else(
            || {
                io::Error::other(format!(
                    "atomic exchange of '{}' and '{}' reported success without changing either path",
                    left.display(),
                    right.display()
                ))
            },
        )));
    }

    let raw_message = match raw_result {
        Ok(()) => "the platform call reported success".to_owned(),
        Err(error) => error.to_string(),
    };
    Err(PublicationFailure::Uncertain {
        message: format!(
            "atomic exchange of '{}' and '{}' has an unverified postcondition ({raw_message}); left digest: {observed_left:?}; right digest: {observed_right:?}",
            left.display(),
            right.display()
        ),
        recovery_paths: recovery_paths(&[left, right, &second_name(right)]),
    })
}

/// Move `from` to `to`, which no file may have.
pub(super) fn move_no_replace_raw(from: &Path, to: &Path) -> io::Result<()> {
    #[cfg(unix)]
    if let Some(moved) = renamed_by_flag(from, to, rustix::fs::RenameFlags::NOREPLACE) {
        return moved;
    }
    move_in_steps(from, to)
}

/// Exchange the files at `target` and `beside`. `target` is never without a
/// whole file.
fn exchange_raw(target: &Path, beside: &Path) -> io::Result<()> {
    #[cfg(unix)]
    if let Some(exchanged) = renamed_by_flag(target, beside, rustix::fs::RenameFlags::EXCHANGE) {
        return exchanged;
    }
    exchange_in_steps(target, beside)
}

/// Rename in the one step the system has a flag for. `None` where the file
/// system refuses the flag, as NFS, sshfs, the Windows drives of WSL, and
/// macOS's SMB and exFAT disks do.
#[cfg(unix)]
fn renamed_by_flag(
    from: &Path,
    to: &Path,
    flag: rustix::fs::RenameFlags,
) -> Option<io::Result<()>> {
    use rustix::fs::{CWD, renameat_with};
    use rustix::io::Errno;

    #[cfg(test)]
    let refused = DISK.get() != TestDisk::Complete;
    #[cfg(not(test))]
    let refused = false;
    let renamed = if refused {
        Err(Errno::INVAL)
    } else {
        renameat_with(CWD, from, CWD, to, flag)
    };
    match renamed {
        Err(error) if is_refusal(&error.into()) => None,
        renamed => Some(renamed.map_err(io::Error::from)),
    }
}

/// Whether a file system answered that it has no such operation.
#[cfg(unix)]
pub(super) fn is_refusal(error: &io::Error) -> bool {
    use rustix::io::Errno;
    Errno::from_io_error(error).is_some_and(|errno| {
        [Errno::INVAL, Errno::NOSYS, Errno::NOTSUP, Errno::OPNOTSUPP].contains(&errno)
    })
}

/// What the disk a test writes to can do.
#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TestDisk {
    /// What the test machine's own disk can.
    Complete,
    /// It answers a flagged rename with `EINVAL`.
    WithoutFlags,
    /// It makes no hard links either.
    WithoutFlagsOrLinks,
}

#[cfg(test)]
thread_local! {
    pub(super) static DISK: std::cell::Cell<TestDisk> =
        const { std::cell::Cell::new(TestDisk::Complete) };
}

fn hard_link(file: &Path, name: &Path) -> io::Result<()> {
    #[cfg(test)]
    if DISK.get() == TestDisk::WithoutFlagsOrLinks {
        return Err(io::ErrorKind::Unsupported.into());
    }
    std::fs::hard_link(file, name)
}

/// [`move_no_replace_raw`] without the flag. A hard link takes the name only
/// while it is free, so a file another program puts there at the last instant
/// stays. A disk without hard links leaves only a look before the rename.
fn move_in_steps(from: &Path, to: &Path) -> io::Result<()> {
    match hard_link(from, to) {
        Ok(()) => {
            return std::fs::remove_file(from).inspect_err(|_| {
                let _ = std::fs::remove_file(to);
            });
        }
        // One file under both names is a move that stopped here.
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            match (current_digest(from), current_digest(to)) {
                (Ok(Some(moving)), Ok(Some(moved))) if moving == moved => {}
                _ => return Err(error),
            }
        }
        Err(_) => {
            return match to.symlink_metadata() {
                Ok(_) => Err(io::ErrorKind::AlreadyExists.into()),
                Err(error) if error.kind() == io::ErrorKind::NotFound => std::fs::rename(from, to),
                Err(error) => Err(error),
            };
        }
    }
    std::fs::remove_file(from)
}

/// [`exchange_raw`] without the flag. The file at `target` gets a second name
/// or is copied to it, `beside` is renamed over `target`, and the second name
/// becomes `beside`. Each step is on the disk before the next, and
/// [`finish_interrupted_exchange`] knows by the second name where one stopped.
fn exchange_in_steps(target: &Path, beside: &Path) -> io::Result<()> {
    let second = second_name(beside);
    loop {
        keep_under_second_name(target, &second)?;
        // Another program may have put a new file at `target` meanwhile, and
        // that is the one to keep.
        let kept = sync_parent_of(target)
            .and_then(|()| Ok(current_digest(target)? == current_digest(&second)?))
            .and_then(|current| {
                if current {
                    std::fs::rename(beside, target)?;
                }
                Ok(current)
            });
        match kept {
            Ok(true) => break,
            Ok(false) => std::fs::remove_file(&second)?,
            Err(error) => {
                // A network folder can answer with an error and have made the
                // rename; the second name is then the old file's only one.
                if matches!(beside.try_exists(), Ok(true)) {
                    let _ = std::fs::remove_file(&second);
                }
                return Err(error);
            }
        }
    }
    let synced = sync_parent_of(target);
    std::fs::rename(&second, beside)?;
    synced
}

fn second_name(beside: &Path) -> PathBuf {
    path_with_suffix(beside, RECOVERY_SECOND_NAME_SUFFIX)
}

/// Give `file` the free name `name` too, or put a whole copy there on a disk
/// without hard links.
fn keep_under_second_name(file: &Path, name: &Path) -> io::Result<()> {
    match hard_link(file, name) {
        Err(error)
            if !matches!(
                error.kind(),
                io::ErrorKind::AlreadyExists | io::ErrorKind::NotFound
            ) => {}
        linked => return linked,
    }
    let mut source = File::open(file)?;
    let mut copy = OpenOptions::new().write(true).create_new(true).open(name)?;
    let copied = source
        .metadata()
        .and_then(|metadata| copy.set_permissions(metadata.permissions()))
        .and_then(|()| io::copy(&mut source, &mut copy))
        .and_then(|_| sync_file(&copy));
    drop(copy);
    if copied.is_err() {
        let _ = std::fs::remove_file(name);
    }
    copied
}

/// Go on with an exchange of `target` and `backup` that stopped between its
/// steps, so that a file is at both names again. While `backup` is there,
/// `target` was not touched yet and the second name is only its double.
fn finish_interrupted_exchange(target: &Path, backup: &Path) -> io::Result<()> {
    let second = second_name(backup);
    if matches!(second.try_exists(), Ok(false)) {
        return Ok(());
    }
    if backup.try_exists()? {
        std::fs::remove_file(&second)?;
    } else {
        std::fs::rename(&second, backup)?;
    }
    sync_parent_of(target)
}

/// Flush a folder's names to its disk. A file system that has no flush for a
/// folder writes them in its own time.
#[cfg(unix)]
pub(super) fn sync_parent_directory(parent: &Path) -> io::Result<()> {
    match sync_file(&File::open(parent)?) {
        Err(error) if is_refusal(&error) => Ok(()),
        synced => synced,
    }
}
